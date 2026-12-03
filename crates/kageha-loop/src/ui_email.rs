//! Owner-paired Gmail as an input channel for the shared Kageha workspace.
mod context;
mod delivery;
mod message;
mod personal_delivery;

pub(crate) use delivery::{claim_approval, Approval};
pub(crate) use context::{historical_context, memory_scope};
pub(crate) use message::Thread;

use crate::{
    gmail_send, native_auth, server, ui_credentials, ui_store as store, ui_uploads,
    webui::{self, Database},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, net::IpAddr, time::Duration};
use store::{db_error, ApiResult};
use tiny_http::{ListenAddr, Method, Request};

pub(crate) const REQUEST_PREFIX: &str = "gmail-in-";
pub(crate) const UNATTENDED_GUIDANCE: &str = "This run delivers by email and the owner may be away from Kageha. Resolve routine choices using the request, saved preferences, and reasonable defaults. Try authorized alternatives for missing sources or files. For requested HTML and PDF reports, create both in this run's outputs so the backend can attach them. Start the final email with the result, next scheduled time, or useful takeaway. Keep internal attempts, paths, and tool diagnostics in the run history. Track the requested content, files, and schedule changes as outcomes. The backend attaches files and sends the email after the final response. Finish the turn as soon as its deliverables are ready. Do not register that automatic email as an action outcome, create a second draft, or wait for the backend's send receipt. If essential input is still missing, finish the independent work and put a specific question and any verified results in your final email. Save partial work outside outputs/ when it still needs that answer before it is ready to deliver. For schedules, use the stated timezone or let the backend resolve the owner's default. A mail header's UTC offset does not establish the owner's timezone. Follow the existing approval requirements for outside actions.";
const KIND: &str = "gmail-command-channel";
const KEY: &str = "home";
const VERIFY_WINDOW: f64 = 180.0;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Mailbox {
    account: String,
    address: String,
    authority: String,
}

impl Mailbox {
    fn get(&self, db: &Database, path: &str, query: &[(&str, &str)]) -> ApiResult<Value> {
        native_auth::gmail_channel_get(db, &self.account, &self.authority, path, query)
    }

    fn message(&self, db: &Database, id: &str) -> ApiResult<Value> {
        if !message::provider_id(id) {
            return Err((502, "Invalid Gmail message ID.".into()));
        }
        self.get(db, &format!("messages/{id}"), &[("format", "full")])
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Pair {
    id: String,
    owner: Mailbox,
    mailbox: Mailbox,
    enabled: bool,
    started: i64,
}

struct InboxItem {
    id: String,
    queued: f64,
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_email_sync (
            pair TEXT PRIMARY KEY, history TEXT NOT NULL, page TEXT, recovery TEXT,
            checked REAL, error TEXT
         );
         CREATE TABLE IF NOT EXISTS ui_email_commands (
            pair TEXT NOT NULL, message TEXT NOT NULL, queued REAL NOT NULL,
            state TEXT NOT NULL DEFAULT 'queued', retry REAL NOT NULL DEFAULT 0, reason TEXT,
            chat TEXT, request TEXT, turn TEXT, thread TEXT, intake_hash TEXT, reply_to TEXT,
            PRIMARY KEY(pair,message), UNIQUE(chat,request), UNIQUE(turn)
         );
         CREATE INDEX IF NOT EXISTS ui_email_command_queue ON ui_email_commands(pair,state,retry);
         CREATE TABLE IF NOT EXISTS ui_email_personal_delivery (
             turn TEXT PRIMARY KEY, channel TEXT NOT NULL CHECK(channel IN ('imessage','whatsapp')),
             binding TEXT, state TEXT NOT NULL DEFAULT 'waiting',
             deadline REAL, poll_after REAL NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS ui_email_personal_delivery_poll ON ui_email_personal_delivery(state,poll_after);
         CREATE TABLE IF NOT EXISTS ui_email_sent_claims (
            pair TEXT NOT NULL, sent TEXT NOT NULL, incoming TEXT NOT NULL,
            PRIMARY KEY(pair,sent)
         );
         CREATE TABLE IF NOT EXISTS ui_email_threads (
            pair TEXT NOT NULL, thread TEXT NOT NULL, chat TEXT UNIQUE NOT NULL,
            PRIMARY KEY(pair,thread)
         );
         CREATE TABLE IF NOT EXISTS ui_email_output (
            id TEXT PRIMARY KEY, pair TEXT NOT NULL, message TEXT NOT NULL, thread TEXT,
            state TEXT NOT NULL DEFAULT 'ready', started REAL, provider TEXT, provider_thread TEXT
         );
         CREATE INDEX IF NOT EXISTS ui_email_output_queue ON ui_email_output(pair,state);
         CREATE TABLE IF NOT EXISTS ui_email_approvals (
            draft TEXT PRIMARY KEY, pair TEXT NOT NULL, fingerprint TEXT NOT NULL, code TEXT NOT NULL UNIQUE,
            notice TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'notifying',
            thread TEXT, parent TEXT, expires REAL
         );
         CREATE INDEX IF NOT EXISTS ui_email_output_thread ON ui_email_output(pair,provider_thread,state);
         CREATE INDEX IF NOT EXISTS ui_email_output_subject
             ON ui_email_output(pair,lower(json_extract(message,'$.subject')),state)
             WHERE json_valid(message);",
    )?;
    let has_reply_parent = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ui_email_commands') WHERE name='reply_to')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !has_reply_parent {
        db.execute("ALTER TABLE ui_email_commands ADD COLUMN reply_to TEXT", [])?;
    }
    if db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ui_email_imessage')",
        [], |row| row.get::<_, bool>(0))? {
        db.execute("INSERT OR IGNORE INTO ui_email_personal_delivery(turn,channel,binding,state,deadline,poll_after)
            SELECT turn,'imessage',binding,state,deadline,poll_after FROM ui_email_imessage", [])?;
    }
    Ok(())
}

pub(crate) use personal_delivery::{delivery_status, pin_artifacts, project_delivery};

fn configured(db: &Connection) -> ApiResult<Option<Pair>> {
    store::get(db, KIND, KEY)
        .map_err(db_error)?
        .map(|value| serde_json::from_value(value).map_err(db_error))
        .transpose()
}

fn mailbox(db: &Connection, id: &str, send: bool) -> ApiResult<Mailbox> {
    native_auth::gmail_account(&json!({"account":id}))?;
    let row = store::get(db, "integration", id)
        .map_err(db_error)?
        .unwrap_or_default();
    let authority = ui_credentials::oauth_authority(db, id)?
        .filter(|grant| row["authorization_id"].as_str() == Some(grant))
        .ok_or((
            403,
            "Connect and verify the selected Gmail account first.".into(),
        ))?;
    if !ui_credentials::oauth_ready(db, id)? {
        return Err((403, "Reconnect the selected Gmail account.".into()));
    }
    if send && gmail_send::permitted(db, id, None)?.as_deref() != Some(&authority) {
        return Err((
            403,
            "Enable Gmail sending for the dedicated mailbox.".into(),
        ));
    }
    let profile = ui_credentials::account_metadata(db, id)?;
    let address = profile["email"]
        .as_str()
        .filter(|value| gmail_send::address(value))
        .ok_or((403, "Verify the Gmail account address first.".into()))?;
    Ok(Mailbox {
        account: id.into(),
        address: address.to_ascii_lowercase(),
        authority,
    })
}

fn same_pair(db: &Connection, pair: &Pair) -> ApiResult<bool> {
    Ok(configured(db)?.as_ref() == Some(pair)
        && pair.enabled
        && mailbox(db, &pair.owner.account, false)? == pair.owner
        && mailbox(db, &pair.mailbox.account, true)? == pair.mailbox)
}

fn require_pair(db: &Connection, pair: &Pair) -> ApiResult<()> {
    if same_pair(db, pair)? {
        Ok(())
    } else {
        Err((
            409,
            "The email command connection changed. Check both Gmail accounts in Settings.".into(),
        ))
    }
}

fn channel_status(db: &Database) -> ApiResult<Value> {
    let connection = db.lock().map_err(db_error)?;
    let pair = configured(&connection)?;
    let accounts = native_auth::account_ids(&connection, "gmail")?.into_iter()
        .filter_map(|id| {
            let account = mailbox(&connection, &id, false).ok()?;
            Some(json!({"id":id,"email":account.address,
                "send_enabled":gmail_send::permitted(&connection, &id, None).ok().flatten().is_some()}))
        }).collect::<Vec<_>>();
    let Some(pair) = pair else {
        return Ok(json!({"state":"unconfigured","accounts":accounts}));
    };
    let (checked, error): (Option<f64>, Option<String>) = connection
        .query_row(
            "SELECT checked,error FROM ui_email_sync WHERE pair=?",
            [&pair.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(db_error)?;
    let (waiting, held): (u64, u64) = connection
        .query_row(
            "SELECT
        COUNT(CASE WHEN state IN ('queued','admitting','submitted','delivering') THEN 1 END),
        COUNT(CASE WHEN state='held' THEN 1 END) FROM ui_email_commands WHERE pair=?",
            [&pair.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db_error)?;
    let current = mailbox(&connection, &pair.owner.account, false)
        .ok()
        .as_ref()
        == Some(&pair.owner)
        && mailbox(&connection, &pair.mailbox.account, true)
            .ok()
            .as_ref()
            == Some(&pair.mailbox);
    Ok(
        json!({"state":if !current {"reconnect"} else if !pair.enabled {"paused"} else {"enabled"},
        "owner":pair.owner.account,"mailbox":pair.mailbox.account,"mailbox_email":pair.mailbox.address,
        "owner_email":pair.owner.address,"last_checked":checked,"error":error,"pending":waiting,"held":held,"accounts":accounts}),
    )
}

fn update(db: &Database, value: &Value) -> ApiResult<Value> {
    match value["op"].as_str() {
        Some("configure") => {
            let owner = store::text(value, "owner", 64)?;
            let bot = store::text(value, "mailbox", 64)?;
            let (prior, owner, bot) = {
                let c = db.lock().map_err(db_error)?;
                (
                    configured(&c)?,
                    mailbox(&c, owner, false)?,
                    mailbox(&c, bot, true)?,
                )
            };
            if owner.account == bot.account || owner.address == bot.address {
                return Err((
                    400,
                    "Choose a dedicated Kageha mailbox separate from the owner Gmail.".into(),
                ));
            }
            if prior
                .as_ref()
                .is_some_and(|pair| pair.owner == owner && pair.mailbox == bot)
            {
                return channel_status(db);
            }
            if prior.as_ref().is_some_and(|pair| pair.enabled) {
                return Err((409, "Pause email commands before changing accounts.".into()));
            }
            let profile = bot.get(db, "profile", &[])?;
            let history = history_id(&profile)?;
            if profile["emailAddress"]
                .as_str()
                .map(str::to_ascii_lowercase)
                .as_ref()
                != Some(&bot.address)
            {
                return Err((
                    409,
                    "Gmail returned another dedicated mailbox address.".into(),
                ));
            }
            let mut c = db.lock().map_err(db_error)?;
            let tx = c.transaction().map_err(db_error)?;
            if configured(&tx)? != prior
                || mailbox(&tx, &owner.account, false)? != owner
                || mailbox(&tx, &bot.account, true)? != bot
            {
                return Err((
                    409,
                    "The Gmail pairing changed during setup. Reload and try again.".into(),
                ));
            }
            let pair = Pair {
                id: uuid::Uuid::new_v4().simple().to_string(),
                owner,
                mailbox: bot,
                enabled: false,
                started: (store::now() * 1000.0) as i64,
            };
            store::put(&tx, KIND, KEY, json!(pair)).map_err(db_error)?;
            tx.execute(
                "INSERT INTO ui_email_sync(pair,history) VALUES (?,?)",
                params![pair.id, history],
            )
            .map_err(db_error)?;
            tx.commit().map_err(db_error)?;
        }
        Some("enable" | "pause") => {
            let c = db.lock().map_err(db_error)?;
            let mut pair =
                configured(&c)?.ok_or((409, "Set up a dedicated Gmail mailbox first.".into()))?;
            pair.enabled = value["op"] == "enable";
            if pair.enabled
                && (mailbox(&c, &pair.owner.account, false)? != pair.owner
                    || mailbox(&c, &pair.mailbox.account, true)? != pair.mailbox)
            {
                return Err((
                    409,
                    "Pair the verified Gmail accounts again before enabling commands.".into(),
                ));
            }
            store::put(&c, KIND, KEY, json!(pair)).map_err(db_error)?;
        }
        Some("retry") => {
            let id = store::text(value, "message_id", 128)?;
            if !message::provider_id(id) {
                return Err((400, "Invalid Gmail message ID.".into()));
            }
            let c = db.lock().map_err(db_error)?;
            let pair = configured(&c)?.ok_or((409, "Set up a dedicated Gmail mailbox first.".into()))?;
            if !pair.enabled {
                return Err((409, "Enable this email pairing before retrying delivery.".into()));
            }
            // This only schedules a fresh verification. The inbox worker still
            // needs both Gmail grants and verifies the original Sent message.
            let updated = c.execute(
                "UPDATE ui_email_commands SET state='queued',retry=0,reason=NULL
                 WHERE pair=? AND message=? AND state='held' AND chat IS NULL
                   AND reason IN ('Gmail message needs a plain text command','Invalid recipient')",
                params![pair.id, id],
            ).map_err(db_error)?;
            if updated == 0 {
                return Err((409, "That Gmail message is not eligible for re-verification.".into()));
            }
        }
        _ => return Err((400, "Use configure, enable, pause, or retry.".into())),
    }
    channel_status(db)
}

pub(crate) fn handle(mut request: Request, db: &Database) -> io::Result<()> {
    let result = match *request.method() {
        Method::Get => channel_status(db),
        Method::Post => webui::body(&mut request)
            .map_err(|_| (400, "Invalid email command settings.".into()))
            .and_then(|value| update(db, &value)),
        _ => Err((405, "Use GET or POST.".into())),
    };
    match result {
        Ok(value) => server::response(request, 200, value),
        Err((code, error)) => server::response(request, code, json!({"error":error})),
    }
    Ok(())
}

fn history_id(value: &Value) -> ApiResult<&str> {
    value["historyId"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_digit()))
        .ok_or((502, "Gmail did not return a sync position.".into()))
}

fn sync(db: &Database, pair: &Pair) -> ApiResult<()> {
    let (start, page, recovery) = {
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        c.query_row(
            "SELECT history,page,recovery FROM ui_email_sync WHERE pair=?",
            [&pair.id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .map_err(db_error)?
    };
    let mut query = vec![("maxResults", "100")];
    if let Some(page) = &page {
        query.push(("pageToken", page));
    }
    let response = if recovery.is_some() {
        let since = format!("after:{}", pair.started / 1000);
        query.extend([("labelIds", "INBOX"), ("q", since.as_str())]);
        pair.mailbox.get(db, "messages", &query)?
    } else {
        query.extend([
            ("historyTypes", "messageAdded"),
            ("labelId", "INBOX"),
            ("startHistoryId", start.as_str()),
        ]);
        match pair.mailbox.get(db, "history", &query) {
            Ok(value) => value,
            Err((404, _)) => {
                let profile = pair.mailbox.get(db, "profile", &[])?;
                let c = db.lock().map_err(db_error)?;
                require_pair(&c, pair)?;
                c.execute(
                    "UPDATE ui_email_sync SET recovery=?,page=NULL WHERE pair=?",
                    params![history_id(&profile)?, pair.id],
                )
                .map_err(db_error)?;
                return Ok(());
            }
            Err(error) => return Err(error),
        }
    };
    let ids = if recovery.is_some() {
        response["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v["id"].as_str())
            .collect::<Vec<_>>()
    } else {
        response["history"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|h| h["messagesAdded"].as_array().into_iter().flatten())
            .filter_map(|v| v["message"]["id"].as_str())
            .collect()
    };
    let next = response["nextPageToken"].as_str();
    let (history, recovery) = if next.is_none() {
        (
            match recovery.as_deref() {
                Some(id) => id,
                None => history_id(&response)?,
            },
            None,
        )
    } else {
        (start.as_str(), recovery.as_deref())
    };
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    require_pair(&tx, pair)?;
    for id in ids.into_iter().filter(|id| message::provider_id(id)) {
        tx.execute(
            "INSERT OR IGNORE INTO ui_email_commands(pair,message,queued) VALUES (?,?,?)",
            params![pair.id, id, store::now()],
        )
        .map_err(db_error)?;
    }
    tx.execute(
        "UPDATE ui_email_sync SET history=?,page=?,recovery=?,checked=?,error=NULL WHERE pair=?",
        params![history, next, recovery, store::now(), pair.id],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)
}

struct VerifiedCommand {
    mail: message::Incoming,
    sent_id: String,
    files: Vec<(String, Vec<u8>)>,
}

fn verify(db: &Database, pair: &Pair, id: &str) -> ApiResult<VerifiedCommand> {
    let incoming = pair.mailbox.message(db, id)?;
    let info = message::parse(&incoming).map_err(|e| (422, e.into()))?;
    let created = incoming["internalDate"]
        .as_str()
        .and_then(|v| v.parse::<i64>().ok());
    if incoming["id"] != id
        || info.from != pair.owner.address
        || !info.addressed_to(&pair.owner.address, &pair.mailbox.address)
        || !incoming["labelIds"]
            .as_array()
            .is_some_and(|labels| labels.iter().any(|label| label == "INBOX"))
        || created.is_none_or(|time| time <= pair.started)
    {
        return Err((
            422,
            "This message is outside the paired Gmail inbox.".into(),
        ));
    }
    let search = format!("rfc822msgid:{}", info.thread.parent);
    let matches = pair.owner.get(
        db,
        "messages",
        &[("labelIds", "SENT"), ("q", &search), ("maxResults", "2")],
    )?;
    let found = matches["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let owner_id = match found {
        [] => return Err((425, "Waiting for Gmail’s Sent copy.".into())),
        [one] if matches["nextPageToken"].is_null() => one["id"]
            .as_str()
            .ok_or((502, "Invalid Gmail message ID.".into()))?,
        _ => {
            return Err((
                422,
                "The owner Gmail has more than one matching Sent copy.".into(),
            ))
        }
    };
    let sent = pair.owner.message(db, owner_id)?;
    let proof = message::parse(&sent).map_err(|e| (422, e.into()))?;
    let sent_at = sent["internalDate"]
        .as_str()
        .and_then(|v| v.parse::<i64>().ok());
    if sent["id"] != owner_id
        || sent_at.is_none_or(|at| at <= pair.started)
        || !sent["labelIds"]
            .as_array()
            .is_some_and(|labels| labels.iter().any(|label| label == "SENT"))
        || !message::same_command(&info, &proof)
    {
        return Err((
            422,
            "The incoming Gmail message does not match the owner’s Sent copy.".into(),
        ));
    }
    let mut files = Vec::new();
    for (received, original) in info.files.iter().zip(&proof.files) {
        let bytes = file_content(db, &pair.mailbox, id, received)?;
        if bytes != file_content(db, &pair.owner, owner_id, original)? {
            return Err((
                422,
                "The received attachment does not match the owner’s Sent copy.".into(),
            ));
        }
        files.push((received.name.clone(), bytes));
    }
    Ok(VerifiedCommand {
        mail: info,
        sent_id: owner_id.into(),
        files,
    })
}

fn file_content(
    db: &Database,
    account: &Mailbox,
    id: &str,
    file: &message::File,
) -> ApiResult<Vec<u8>> {
    let value = if let Some(data) = file.data["data"].as_str() {
        data.to_owned()
    } else {
        let part = file.data["attachmentId"]
            .as_str()
            .filter(|id| {
                id.len() <= 512
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            })
            .ok_or((422, "Invalid Gmail attachment ID.".into()))?;
        account.get(db, &format!("messages/{id}/attachments/{part}"), &[])?["data"]
            .as_str()
            .ok_or((502, "Gmail returned an empty attachment.".into()))?
            .to_owned()
    };
    let bytes = message::decode(&value, message::MAX_FILE_BYTES).map_err(|e| (422, e.into()))?;
    if bytes.len() != file.length {
        return Err((422, "Gmail attachment size changed.".into()));
    }
    Ok(bytes)
}

fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn admission_hash(payload: &Value) -> String {
    hash(payload.to_string())
}

pub(crate) fn admission_allowed(
    db: &Connection,
    chat: &str,
    request: &str,
    payload: &Value,
) -> rusqlite::Result<bool> {
    let pair = match configured(db) {
        Ok(Some(pair)) if same_pair(db, &pair) == Ok(true) => pair,
        _ => return Ok(false),
    };
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_email_commands WHERE pair=? AND chat=? AND request=?
         AND state IN ('admitting','submitted') AND intake_hash=?)",
        params![pair.id, chat, request, admission_hash(payload)],
        |r| r.get(0),
    )
}

pub(crate) fn origin_account(db: &Connection, chat: &str, turn: &str) -> ApiResult<Option<String>> {
    let pair: Option<String> = db
        .query_row(
            "SELECT pair FROM ui_email_commands WHERE chat=? AND turn=?",
            params![chat, turn],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    let Some(pair) = pair else { return Ok(None) };
    let active = configured(db)?
        .filter(|v| v.id == pair)
        .ok_or((409, "The original email connection changed.".into()))?;
    require_pair(db, &active)?;
    Ok(Some(active.mailbox.account))
}

pub(crate) fn automatic_recipient_matches(
    db: &Connection,
    chat: &str,
    turn: &str,
    to: &str,
    account: Option<&str>,
    origin_account: Option<&str>,
) -> ApiResult<bool> {
    if let Some(origin) = origin_account {
        if account.is_none_or(|account| account == origin)
            && configured(db)?.is_some_and(|pair| pair.owner.address.eq_ignore_ascii_case(to))
        {
            return Ok(true);
        }
    }
    let binding: Option<String> = db
        .query_row(
            "SELECT binding FROM ui_schedule_runs WHERE session=? AND turn=? AND channel='email'",
            params![chat, turn],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?
        .flatten();
    let target = binding.and_then(|value| serde_json::from_str::<Value>(&value).ok());
    Ok(target.is_some_and(|target| {
        target["to"].as_str().is_some_and(|address| address.eq_ignore_ascii_case(to))
            && account.is_none_or(|account| target["account"].as_str() == Some(account))
    }))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ScheduledReply {
    pair: String,
    account: String,
    to: String,
    gmail_reply: Thread,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    inline_report: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    media_followup: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_pdfs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_attachments: Vec<String>,
}

pub(crate) fn scheduled_binding(
    db: &Connection,
    options: Option<&gmail_send::ScheduledAddress>,
    origin: Option<(&str, &str)>,
    keep: Option<&str>,
) -> ApiResult<Option<String>> {
    if let Some(previous) = keep.filter(|value| {
        serde_json::from_str::<Value>(value)
            .is_ok_and(|value| value["gmail_reply"].is_object() || value["origin_pair"].is_string())
    }) {
        return Ok(Some(previous.to_owned()));
    }
    let Some((chat, turn)) = origin else {
        return Ok(None);
    };
    let reference: Option<(String, String)> = db
        .query_row(
            "SELECT pair,thread FROM ui_email_commands WHERE chat=? AND turn=?",
            params![chat, turn],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((pair, thread)) = reference else {
        return Ok(None);
    };
    let pair = configured(db)?
        .filter(|active| active.id == pair)
        .ok_or((409, "The original Gmail command connection changed.".into()))?;
    require_pair(db, &pair)?;
    let thread: Thread = serde_json::from_str(&thread).map_err(db_error)?;
    if options
        .and_then(|value| value.to.as_deref())
        .is_some_and(|to| !to.eq_ignore_ascii_case(&pair.owner.address))
        || options
            .and_then(|value| value.account.as_deref())
            .is_some_and(|id| id != pair.mailbox.account)
    {
        let address = gmail_send::ScheduledAddress {
            account: options
                .and_then(|value| value.account.clone())
                .or_else(|| Some(pair.mailbox.account)),
            to: options
                .and_then(|value| value.to.clone())
                .or_else(|| Some(pair.owner.address)),
        };
        let mut normal: Value =
            serde_json::from_str(&gmail_send::scheduled_binding(db, Some(&address))?)
                .map_err(db_error)?;
        normal["origin_pair"] = json!(pair.id);
        normal["origin_thread"] = json!(thread);
        return Ok(Some(normal.to_string()));
    }
    let value = ScheduledReply {
        pair: pair.id,
        account: pair.mailbox.account,
        to: pair.owner.address,
        gmail_reply: thread,
        inline_report: false,
        media_followup: false,
        required_pdfs: Vec::new(),
        required_attachments: Vec::new(),
    };
    Ok(Some(serde_json::to_string(&value).map_err(db_error)?))
}

pub(crate) fn scheduled_destination(binding: &str) -> Option<Value> {
    let target: ScheduledReply = serde_json::from_str(binding).ok()?;
    Some(
        json!({"account":target.account,"to":target.to,"approval_required":false,"reply_in_thread":true}),
    )
}

pub(crate) fn scheduled_delivery(
    db: &Database,
    turn: &str,
    session: &str,
    request: &str,
    name: &str,
    binding: &str,
    missed: bool,
    reason: Option<&str>,
) -> Option<ApiResult<&'static str>> {
    let target: ScheduledReply = serde_json::from_str(binding).ok()?;
    Some(delivery::scheduled_result(
        db, &target, turn, session, request, name, missed, reason,
    ))
}

pub(crate) fn scheduled_media_parent(
    db: &Connection, binding: &str, turn: &str,
) -> Option<ApiResult<Option<crate::ui_media_queue::Parent>>> {
    let target: ScheduledReply = serde_json::from_str(binding).ok()?;
    Some(delivery::scheduled_media_parent(db, &target, turn))
}

pub(crate) fn report_reply_thread(db: &Database, target: &crate::ui_media_queue::Parent) -> ApiResult<Thread> {
    if !message::provider_id(&target.message_id) {
        return Err((409, "The original Gmail message ID is unavailable.".into()));
    }
    let original = native_auth::gmail_channel_get(db, &target.account, &target.authority,
        &format!("messages/{}", target.message_id), &[("format","metadata"),("metadataHeaders","Message-ID")])?;
    let thread_id = original["threadId"].as_str().filter(|id| message::provider_id(id));
    let parent = message::header(&original["payload"], "Message-ID").ok().flatten();
    if original["id"] != target.message_id || target.thread_id.as_deref().is_some_and(|expected| Some(expected) != thread_id) {
        return Err((409, "The original Gmail message or thread could not be verified.".into()));
    }
    let thread = Thread { id:thread_id.unwrap_or_default().into(), parent:parent.unwrap_or_default().into(),
        subject:target.subject.clone(), references:Vec::new() };
    if !thread.valid() {
        return Err((409, "The original Gmail reply headers are unavailable.".into()));
    }
    Ok(thread)
}

pub(crate) fn sent_receipt(
    db: &Database, account: &str, authority: &str, stable_id: &str, expected_thread: Option<&str>,
) -> ApiResult<Option<(String, String)>> {
    let needle = format!("<{stable_id}@kageha.local>");
    let search = format!("rfc822msgid:{needle}");
    let listing = native_auth::gmail_channel_get(db, account, authority, "messages",
        &[("labelIds","SENT"),("q",&search),("maxResults","2")])?;
    let Some([item]) = listing["messages"].as_array().map(Vec::as_slice) else { return Ok(None) };
    if !listing["nextPageToken"].is_null() { return Ok(None); }
    let Some(provider) = item["id"].as_str().filter(|id| message::provider_id(id)) else { return Ok(None) };
    let Some(thread) = item["threadId"].as_str().filter(|id| message::provider_id(id)) else { return Ok(None) };
    if expected_thread.is_some_and(|expected| expected != thread) { return Ok(None); }
    let proof = native_auth::gmail_channel_get(db, account, authority, &format!("messages/{provider}"),
        &[("format","metadata"),("metadataHeaders","Message-ID")])?;
    let confirmed = proof["threadId"] == thread &&
        message::header(&proof["payload"], "Message-ID").ok().flatten()==Some(&needle)
        && proof["labelIds"].as_array().is_some_and(|labels| labels.iter().any(|label| label=="SENT"));
    Ok(confirmed.then(|| (provider.to_owned(),thread.to_owned())))
}

pub(crate) fn outside_review_binding(
    db: &Connection,
    recipient: &str,
) -> ApiResult<Option<String>> {
    Ok(configured(db)?
        .filter(|pair| pair.enabled && !pair.owner.address.eq_ignore_ascii_case(recipient))
        .map(|pair| pair.id))
}

struct ChatAdmission {
    client: reqwest::blocking::Client,
    url: String,
    token: zeroize::Zeroizing<String>,
}

impl ChatAdmission {
    fn reply(&self, payload: &Value) -> ApiResult<()> {
        let response = self
            .client
            .post(&self.url)
            .bearer_auth(&*self.token)
            .json(payload)
            .send()
            .map_err(|_| (503, "Kageha chat could not accept the email yet.".into()))?;
        if response.status().is_success() {
            return Ok(());
        }
        let status = response.status().as_u16();
        let error = response
            .json::<Value>()
            .ok()
            .and_then(|value| value["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "Kageha chat could not accept the email.".into());
        Err((status, error))
    }
}

fn submit(db: &Database, pair: &Pair, item: &InboxItem, chat_api: &ChatAdmission) -> ApiResult<()> {
    let VerifiedCommand {
        mail: incoming,
        sent_id,
        files,
    } = verify(db, pair, &item.id)?;
    {
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        c.execute(
            "INSERT OR IGNORE INTO ui_email_sent_claims VALUES (?,?,?)",
            params![pair.id, sent_id, item.id],
        )
        .map_err(db_error)?;
        let original: String = c
            .query_row(
                "SELECT incoming FROM ui_email_sent_claims WHERE pair=? AND sent=?",
                params![pair.id, sent_id],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if original != item.id {
            return Err((422, "Kageha already accepted this Sent message.".into()));
        }
    }
    if delivery::approval_reply(db, pair, item, &incoming)? {
        return Ok(());
    }
    let chat = format!("gmail-{}", webui::turn_id(&pair.id, &incoming.thread.id));
    let request = format!("{REQUEST_PREFIX}{}", webui::turn_id(&pair.id, &item.id));
    let turn = webui::turn_id(&chat, &request);
    {
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        require_pair(&tx, pair)?;
        let present: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=? AND request_id=?)",
                params![chat, request],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if present {
            tx.execute(
                "UPDATE ui_email_commands SET state='submitted' WHERE pair=? AND message=?",
                params![pair.id, item.id],
            )
            .map_err(db_error)?;
            return tx.commit().map_err(db_error);
        }
        let busy: bool = tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=? AND status IN {})",
            crate::ui_turn_resume::LIVE_STATUSES),[&chat],|r|r.get(0)).map_err(db_error)?;
        if busy {
            return Err((
                425,
                "Waiting for the previous email command in this thread.".into(),
            ));
        }
        tx.execute(
            "INSERT OR IGNORE INTO ui_email_threads VALUES (?,?,?)",
            params![pair.id, incoming.thread.id, chat],
        )
        .map_err(db_error)?;
        let title = format!(
            "Email · {}",
            incoming.thread.subject.chars().take(70).collect::<String>()
        );
        tx.execute(
            "INSERT OR IGNORE INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,?,?)",
            params![chat, title, store::now(), store::now()],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
    }
    let paths = files
        .iter()
        .map(|(name, bytes)| ui_uploads::email_input(db, &chat, name, bytes).map_err(db_error))
        .collect::<ApiResult<Vec<_>>>()?;
    let payload = json!({"session_id":chat,"client_request_id":request,"message":incoming.text,
        "attachments":paths,"event_stream":"session"});
    let destination = personal_delivery::requested(&incoming.text)
        .map(|channel| personal_delivery::pin(db, &turn, channel).map(|binding| (channel, binding)))
        .transpose()?;
    {
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        require_pair(&tx, pair)?;
        tx.execute("UPDATE ui_email_commands SET state='admitting',chat=?,request=?,turn=?,thread=?,intake_hash=?,reply_to=?
            WHERE pair=? AND message=? AND state IN ('queued','admitting')",
            params![chat,request,turn,serde_json::to_string(&incoming.thread).map_err(db_error)?,
                admission_hash(&payload),incoming.in_reply_to,pair.id,item.id]).map_err(db_error)?;
        if let Some((channel, binding)) = destination {
            tx.execute("INSERT OR IGNORE INTO ui_email_personal_delivery(turn,channel,binding) VALUES (?,?,?)",
                params![turn,channel.key(),binding]).map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
    }
    chat_api.reply(&payload)?;
    let c = db.lock().map_err(db_error)?;
    c.execute(
        "UPDATE ui_email_commands SET state='submitted' WHERE pair=? AND message=?",
        params![pair.id, item.id],
    )
    .map_err(db_error)?;
    Ok(())
}

fn ingest(db: &Database, pair: &Pair, api: &ChatAdmission) -> ApiResult<()> {
    let items = {
        let c = db.lock().map_err(db_error)?;
        let mut q = c
            .prepare(
                "SELECT message,queued FROM ui_email_commands
            WHERE pair=? AND state IN ('queued','admitting') AND retry<=? ORDER BY rowid LIMIT 4",
            )
            .map_err(db_error)?;
        let rows = q
            .query_map(params![pair.id, store::now()], |r| {
                Ok(InboxItem {
                    id: r.get(0)?,
                    queued: r.get(1)?,
                })
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    for item in items {
        if let Err((code, error)) = submit(db, pair, &item, api) {
            let now = store::now();
            let waiting_for_sent = code == 425 && error.starts_with("Waiting for Gmail");
            let rejected = matches!(code, 400 | 404 | 422)
                || waiting_for_sent && now - item.queued > VERIFY_WINDOW;
            let c = db.lock().map_err(db_error)?;
            c.execute(
                "UPDATE ui_email_commands SET state=CASE WHEN ? THEN 'held' ELSE state END,
                retry=?,reason=? WHERE pair=? AND message=? AND state IN ('queued','admitting')",
                params![rejected, now + 10.0, error, pair.id, item.id],
            )
            .map_err(db_error)?;
            if code == 403 {
                return Err((code, "Reconnect Gmail to resume email commands.".into()));
            }
        }
    }
    Ok(())
}

pub(crate) fn start(db: Database, listen: ListenAddr, token: &str) -> io::Result<()> {
    let Some(mut address) = listen.to_ip() else {
        return Ok(());
    };
    if address.ip().is_unspecified() {
        address.set_ip(if address.is_ipv4() {
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        });
    }
    let api = ChatAdmission {
        client: reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(io::Error::other)?,
        url: format!("http://{address}/api/chat/stream"),
        token: zeroize::Zeroizing::new(token.into()),
    };
    std::thread::Builder::new()
        .name("gmail-commands".into())
        .spawn(move || loop {
            let pair = db
                .lock()
                .ok()
                .and_then(|c| configured(&c).ok().flatten())
                .filter(|pair| pair.enabled);
            if let Some(pair) = pair {
                let intake = sync(&db, &pair).and_then(|()| ingest(&db, &pair, &api));
                let result = delivery::tick(&db, &pair).and(intake);
                if let (Err((_, message)), Ok(c)) = (result, db.lock()) {
                    let _ = c.execute(
                        "UPDATE ui_email_sync SET error=? WHERE pair=?",
                        params![message, pair.id],
                    );
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        })?;
    Ok(())
}
