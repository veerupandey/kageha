//! Owner-paired Gmail as an input channel for the shared Kageha workspace.
mod context;
mod delivery;
pub(crate) use kageha_channels::email_message as message;
mod personal_delivery;
mod receipts;

pub(crate) use delivery::{claim_approval, Approval};
pub(crate) use context::{historical_context, memory_scope};
pub(crate) use message::Thread;

use crate::{
    gmail_send, native_auth, ui_channel_handoff as handoff, ui_credentials, ui_store as store, ui_uploads,
    webui::{self, Database},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, net::IpAddr, time::Duration};
use store::{db_error, ApiResult};
use crate::http::{ListenAddr, Method, Request};

pub(crate) const REQUEST_PREFIX: &str = "gmail-in-";
const KIND: &str = "gmail-command-channel";
const KEY: &str = "home";
const VERIFY_WINDOW: f64 = 180.0;
const HANDOFF_VERIFY_WINDOW: f64 = 90.0;
const OUTSIDE_INBOX: &str = "This message is outside the paired Gmail inbox.";
const ALREADY_ACCEPTED: &str = "Kageha already accepted this Sent message.";
const WAITING_FOR_SENT_COPY: &str = "Waiting for Gmail’s Sent copy.";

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
            can_recheck INTEGER NOT NULL DEFAULT 0,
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
            state TEXT NOT NULL DEFAULT 'ready', started REAL, provider TEXT, provider_thread TEXT,
            receipt_check_after REAL NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS ui_email_output_queue ON ui_email_output(pair,state);
         CREATE TABLE IF NOT EXISTS ui_email_approvals (
            draft TEXT PRIMARY KEY, pair TEXT NOT NULL, fingerprint TEXT NOT NULL, code TEXT NOT NULL UNIQUE,
            notice TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'notifying',
            thread TEXT, parent TEXT, expires REAL
         );
         CREATE TABLE IF NOT EXISTS ui_email_workspace_approvals (
            approval_id TEXT PRIMARY KEY, pair TEXT NOT NULL, chat TEXT NOT NULL,
            thread TEXT NOT NULL, code TEXT NOT NULL, notice TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'waiting', expires REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS ui_email_ws_approvals_thread
             ON ui_email_workspace_approvals(pair,thread,state);
         CREATE INDEX IF NOT EXISTS ui_email_output_thread ON ui_email_output(pair,provider_thread,state);
         CREATE INDEX IF NOT EXISTS ui_email_output_subject
             ON ui_email_output(pair,lower(json_extract(message,'$.subject')),state)
             WHERE json_valid(message);",
    )?;
    handoff::ensure_column(db, "ui_email_output", "receipt_check_after", "REAL NOT NULL DEFAULT 0")?;
    db.execute("CREATE INDEX IF NOT EXISTS ui_email_output_receipt_due
                ON ui_email_output(pair,receipt_check_after) WHERE state IN ('uncertain','dispatching')", [])?;
    handoff::ensure_column(db, "ui_email_commands", "reply_to", "TEXT")?;
    if !handoff::column_exists(db, "ui_email_commands", "can_recheck")? {
        let tx = db.unchecked_transaction()?;
        handoff::ensure_column(&tx, "ui_email_commands", "can_recheck", "INTEGER NOT NULL DEFAULT 0")?;
        tx.execute(
            "UPDATE ui_email_commands SET can_recheck=1 WHERE state='held' AND chat IS NULL
             AND reason IN (?, 'Gmail message needs a plain text command', 'Invalid recipient',
                             'The incoming Gmail message does not match the owner’s Sent copy.')",
            [WAITING_FOR_SENT_COPY],
        )?;
        tx.commit()?;
    }
    if db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ui_email_imessage')",
        [], |row| row.get::<_, bool>(0))? {
        let tx = db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO ui_email_personal_delivery(turn,channel,binding,state,deadline,poll_after)
             SELECT turn,'imessage',binding,state,deadline,poll_after FROM ui_email_imessage WHERE true
             ON CONFLICT(turn) DO NOTHING",
            [],
        )?;
        tx.execute("DROP TABLE ui_email_imessage", [])?;
        tx.commit()?;
    }
    Ok(())
}

pub(crate) use personal_delivery::{delivery_status, project_delivery};

fn configured(db: &Connection) -> ApiResult<Option<Pair>> {
    store::get(db, KIND, KEY)
        .map_err(db_error)?
        .map(|value| serde_json::from_value(value).map_err(db_error))
        .transpose()
}

pub(crate) fn paired_gmail_accounts(db: &Connection) -> Option<(String, String, String)> {
    configured(db).ok().flatten().map(|p| (p.owner.account, p.owner.address, p.mailbox.account))
}

pub(crate) fn paired_sender(db: &Connection, account: &str) -> ApiResult<bool> {
    Ok(configured(db)?.is_some_and(|pair| pair.mailbox.account == account))
}

// Run in the transaction that records the verified Google profile. Keep the
// pair ID and its Gmail threads, since neither mailbox changed.
pub(crate) fn renew_gmail_binding(
    db: &Connection,
    account: &str,
    authority: &str,
    profile: &Value,
) -> ApiResult<()> {
    let Some(mut pair) = configured(db)? else {
        return Ok(());
    };
    let sender = pair.mailbox.account == account;
    let previous = if sender {
        &mut pair.mailbox
    } else if pair.owner.account == account {
        &mut pair.owner
    } else {
        return Ok(());
    };
    if previous.authority == authority
        || !profile["email"].as_str().is_some_and(|email| previous.address.eq_ignore_ascii_case(email))
        || !native_auth::same_gmail_identity(db, account, &previous.authority, profile)?
        || (sender && gmail_send::permitted(db, account, None)?.as_deref() != Some(authority))
    {
        return Ok(());
    }
    previous.authority = authority.into();
    store::put(db, KIND, KEY, json!(pair)).map_err(db_error)?;
    Ok(())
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

pub(crate) fn handoff_destinations(db: &Database) -> ApiResult<Vec<handoff::Destination>> {
    let c = db.lock().map_err(db_error)?;
    let Some(pair) = configured(&c)? else {
        return Ok(Vec::new());
    };
    if !same_pair(&c, &pair)? {
        return Ok(Vec::new());
    }
    Ok(vec![handoff_destination(&pair)])
}

fn handoff_destination(pair: &Pair) -> handoff::Destination {
    let (user, domain) = pair.owner.address.split_once('@').unwrap_or(("", ""));
    let initial = user.chars().next().unwrap_or('•');
    handoff::Destination {
        channel: "email".into(),
        binding: pair.id.clone(),
        label: "Email".into(),
        detail: format!("{initial}•••@{domain}"),
    }
}

pub(crate) fn handoff_send(
    db: &Database,
    id: &str,
    binding: &str,
    chat: &str,
    target: &handoff::Target,
    link: &str,
    follow_from: Option<&str>,
) -> ApiResult<handoff::Receipt> {
    if let Some(source) = follow_from {
        ensure_handoff_parent(db, binding, chat, source)?;
    }
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let pair = configured(&tx)?
        .filter(|pair| pair.id == binding)
        .ok_or((409, "The Gmail pairing changed.".into()))?;
    require_pair(&tx, &pair)?;
    let origin = if let Some(source) = follow_from {
        Some(handoff_return_thread(&tx, &pair, chat, source)?)
    } else {
        let origin: Option<String> = tx.query_row(
            "SELECT thread FROM ui_email_commands WHERE pair=?1 AND chat=?2 AND thread IS NOT NULL
             ORDER BY (turn=?3) DESC,rowid DESC LIMIT 1",
            params![pair.id, chat, target.turn], |r| r.get(0),
        ).optional().map_err(db_error)?;
        origin.map(|v| serde_json::from_str::<Thread>(&v)).transpose().map_err(db_error)?
    };
    let from_email = if let Some(thread) = origin.as_ref() {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_email_commands WHERE pair=? AND chat=? AND json_extract(thread,'$.id')=?)",
            params![pair.id, chat, thread.id], |row| row.get::<_, bool>(0),
        ).map_err(db_error)?
    } else { false };
    let email_reply_only = reply_only_handoff(&tx, id, binding, chat)?;
    let body = if email_reply_only {
        email_handoff_body(&tx, chat, target, "")?
    } else if from_email && (target.kind == handoff::TargetKind::Question || follow_from.is_some()) {
        email_handoff_body(&tx, chat, target, link)?
    } else if link.is_empty() {
        "Open the original task in Kageha to continue.".to_owned()
    } else {
        handoff::notice_body(target, link, follow_from.is_some())
    };
    let subject = if email_reply_only {
        // Give a new question its own Gmail conversation. Replies reuse the saved subject.
        format!("Kageha question ({})", id.get(id.len().saturating_sub(10)..).unwrap_or(id))
    } else {
        "Continue in Kageha".into()
    };
    delivery::queue(
        &tx,
        &pair,
        id,
        &subject,
        &body,
        origin.as_ref(),
        &Value::Null,
    )?;
    let (state, provider, thread): (String, Option<String>, Option<String>) = tx
        .query_row(
            "SELECT state,provider,provider_thread FROM ui_email_output WHERE pair=? AND id=?",
            params![pair.id, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    drop(c);
    let parent = if state == "sent" {
        match (provider.as_deref(), thread.as_deref()) {
            (Some(provider), Some(thread)) => gmail_notice_parent(db, &pair, provider, thread)?,
            _ => None,
        }
    } else {
        None
    };
    let state = match state.as_str() {
        "sent" if parent.is_some() => "sent",
        "failed" => "failed",
        "uncertain" | "sent" => "uncertain",
        _ => "pending",
    };
    Ok(handoff::Receipt {
        state: state.into(),
        parent,
        conversation: thread,
    })
}

fn reply_only_handoff(c: &Connection, id: &str, binding: &str, chat: &str) -> ApiResult<bool> {
    // Empty links on later receipts can also come from a removed workspace URL.
    // The first question records the owner's choice to continue entirely by email.
    c.query_row(
        "WITH RECURSIVE chain(id,kind,link,follow_from) AS (
           SELECT id,kind,link,follow_from FROM ui_channel_handoffs
             WHERE id=?1 AND channel='email' AND binding=?2 AND chat=?3
           UNION
           SELECT h.id,h.kind,h.link,h.follow_from FROM ui_channel_handoffs h JOIN chain ON h.id=chain.follow_from
             WHERE h.channel='email' AND h.binding=?2 AND h.chat=?3
         ) SELECT EXISTS(SELECT 1 FROM chain WHERE follow_from IS NULL AND kind='question' AND link='')",
        params![id,binding,chat], |row| row.get(0),
    ).map_err(db_error)
}

fn email_handoff_body(
    c: &Connection,
    chat: &str,
    target: &handoff::Target,
    link: &str,
) -> ApiResult<String> {
    let mut body = match target.kind {
        handoff::TargetKind::Question => {
            let (question, options): (String, String) = c.query_row(
                "SELECT question,options FROM ui_questions WHERE chat=? AND turn=? AND id=? AND response IS NULL",
                params![chat, target.turn, target.item], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional().map_err(db_error)?.ok_or((409, "This question is no longer waiting.".into()))?;
            let mut body = question;
            for choice in serde_json::from_str::<Vec<String>>(&options).unwrap_or_default() {
                body.push_str(&format!("\n• {choice}"));
            }
            body.push_str("\n\nReply to this email to answer the waiting question.");
            body
        }
        handoff::TargetKind::Result => {
            let mut body = "The result is ready in Kageha.".to_owned();
            if let Some((_, _, Some(answer), status)) = crate::ui_task_review::exact_saved_turn(c, chat, &target.turn).map_err(db_error)? {
                if status == "completed" && !answer.trim().is_empty() {
                    body.push_str(&format!("\n\n{answer}"));
                }
            }
            body.push_str("\n\nReply to this email to request a revision.");
            body
        }
        handoff::TargetKind::Task => "This task needs your attention in Kageha.".into(),
    };
    if !link.is_empty() {
        body.push_str(&format!("\n\n{}\n{link}", handoff::PRIVATE_LINK));
    }
    Ok(body)
}

fn gmail_notice_parent(
    db: &Database,
    pair: &Pair,
    provider: &str,
    thread: &str,
) -> ApiResult<Option<String>> {
    match receipts::metadata(db, &pair.mailbox.account, &pair.mailbox.authority, provider, Some(thread)) {
        Ok(notice) => Ok(notice.map(|notice| notice.header)),
        Err((404, _)) => Ok(None),
        Err(error) => Err(error),
    }
}

fn verify_handoff_parent(
    db: &Database, pair: &Pair, id: &str, provider: &str, thread: &str,
) -> ApiResult<Option<String>> {
    let Some(parent) = gmail_notice_parent(db, pair, provider, thread)? else { return Ok(None) };
    let c = db.lock().map_err(db_error)?;
    require_pair(&c, pair)?;
    handoff::observe_reply_parent(&c, id, "email", &pair.id, thread, &parent)?;
    Ok(Some(parent))
}

fn ensure_handoff_parent(db: &Database, binding: &str, chat: &str, source: &str) -> ApiResult<()> {
    let unverified = {
        let c = db.lock().map_err(db_error)?;
        let pair = configured(&c)?.filter(|pair| pair.id == binding)
            .ok_or((409, "The Gmail pairing changed.".into()))?;
        let pending = c.query_row(
            "SELECT o.provider,o.provider_thread FROM ui_email_output o
             JOIN ui_channel_handoffs h ON h.id=o.id
             WHERE h.id=? AND h.chat=? AND h.channel='email' AND h.binding=? AND o.pair=h.binding
               AND h.parent_verified=0 AND o.state='sent' AND o.provider IS NOT NULL AND o.provider_thread IS NOT NULL",
            params![source,chat,binding], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)),
        ).optional().map_err(db_error)?;
        pending.map(|(provider,thread)| (pair,provider,thread))
    };
    if let Some((pair,provider,thread)) = unverified {
        if verify_handoff_parent(db, &pair, source, &provider, &thread)?.is_none() {
            return Err((503, "Waiting to verify the original private email.".into()));
        }
    }
    Ok(())
}

fn handoff_return_thread(c: &Connection, pair: &Pair, chat: &str, source: &str) -> ApiResult<Thread> {
    let (id, parent, subject, previous): (String, String, String, Option<String>) = c.query_row(
        "SELECT o.provider_thread,h.parent,json_extract(o.message,'$.subject'),o.thread
         FROM ui_email_output o JOIN ui_channel_handoffs h ON h.id=o.id
         WHERE o.id=?1 AND o.pair=?2 AND o.state='sent' AND h.chat=?3
           AND h.channel='email' AND h.binding=?2 AND h.conversation=o.provider_thread AND h.parent_verified=1",
        params![source, pair.id, chat], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).optional().map_err(db_error)?
        .ok_or((409, "The original private Gmail conversation is unavailable.".into()))?;
    let mut references = if let Some(previous) = previous {
        let previous: Thread = serde_json::from_str(&previous).map_err(db_error)?;
        let mut references = previous.references;
        references.push(previous.parent);
        references
    } else {
        Vec::new()
    };
    references.drain(..references.len().saturating_sub(16));
    let thread = Thread { id, parent, subject, references };
    if !thread.valid() {
        return Err((409, "The original private Gmail conversation is invalid.".into()));
    }
    Ok(thread)
}

fn handoff_reply(
    db: &Database,
    pair: &Pair,
    item: &InboxItem,
    incoming: &message::Incoming,
) -> ApiResult<bool> {
    let Some(parent) = incoming.in_reply_to.as_deref() else {
        return Ok(false);
    };
    let thread = &incoming.thread.id;
    let synthetic = parent.strip_prefix('<').and_then(|id| id.strip_suffix("@kageha.local>"));
    let (known, matching_thread, unverified, pending) = {
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        let (known, matching_thread): (bool, bool) = c
            .query_row(
                "SELECT COUNT(*)>0,COALESCE(MAX(conversation=?3
                    AND state IN ('sent','delivered')),0) FROM ui_channel_handoffs
                 WHERE channel='email' AND binding=?1 AND parent=?2
                   AND parent_verified=1",
                params![pair.id, parent, thread],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(db_error)?;
        let mut unverified = Vec::new();
        let mut pending = false;
        if !known {
            unverified = handoff::query_rows(&c,
                "SELECT h.id,o.provider FROM ui_email_output o JOIN ui_channel_handoffs h ON h.id=o.id
                 WHERE o.pair=?1 AND o.provider_thread=?2 AND o.state='sent'
                   AND o.provider IS NOT NULL AND h.channel='email' AND h.binding=?1
                   AND h.dispatch_started=1 AND h.parent_verified=0",
                params![pair.id, thread], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
            pending = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM ui_email_output o JOIN ui_channel_handoffs h ON h.id=o.id
                 WHERE o.pair=?1 AND h.binding=o.pair AND h.channel='email' AND h.dispatch_started=1
                   AND o.state IN ('ready','dispatching','uncertain')
                   AND (h.conversation=?2 OR o.provider_thread=?2 OR json_extract(o.thread,'$.id')=?2
                        OR (h.id=?3 AND o.thread IS NULL)))",
                params![pair.id, thread, synthetic], |r| r.get(0),
            ).map_err(db_error)?;
        }
        (known, matching_thread, unverified, pending)
    };
    let mut eligible = matching_thread;
    let mut awaiting_proof = false;
    // Match the ID recorded by Gmail in the paired mailbox. It may differ from
    // the Message-ID we supplied when creating the message.
    for (id, provider) in unverified {
        match verify_handoff_parent(db, pair, &id, &provider, thread)? {
            Some(observed) => eligible |= observed == parent,
            None => awaiting_proof = true,
        }
    }
    if !known && !eligible {
        if awaiting_proof || pending {
            return Err(if store::now() - item.queued < HANDOFF_VERIFY_WINDOW {
                (425, "Waiting to verify the original private email.".into())
            } else {
                (422, "The original private email could not be verified.".into())
            });
        }
        let Some(id) = synthetic else {
            return Ok(false);
        };
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        if !id.starts_with(handoff::HANDOFF_PREFIX) && !handoff::known_output(&c, id, "email")? {
            return Ok(false);
        }
    }
    let reply = if eligible && incoming.to.len() == 1 {
        handoff::register_reply(
            db,
            &handoff::Reply {
                channel: "email".into(),
                binding: pair.id.clone(),
                conversation: incoming.thread.id.clone(),
                parent: parent.into(),
                message: item.id.clone(),
                text: if incoming.files.is_empty() {
                    incoming.text.clone()
                } else {
                    String::new()
                },
            },
        )?
    } else {
        None
    };
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    require_pair(&tx, pair)?;
    // Avoid sending to a thread whose authority could not be verified.
    if let Some(reply) = reply {
        let receipt = format!(
            "mail-{}",
            webui::turn_id(&pair.id, &format!("handoff-reply-{}", item.id))
        );
        delivery::queue(
            &tx,
            pair,
            &receipt,
            "Continue in Kageha",
            &reply,
            Some(&incoming.thread),
            &Value::Null,
        )?;
    }
    tx.execute(
        "UPDATE ui_email_commands SET state='done',reason=NULL WHERE pair=? AND message=?",
        params![pair.id, item.id],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(true)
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
    let recent_holds = handoff::query_rows(&connection,
        "SELECT message,queued,reason,can_recheck AND chat IS NULL AS recheckable
           FROM ui_email_commands WHERE pair=? AND state='held'
           AND reason IS NOT NULL AND reason NOT IN (?,?) ORDER BY recheckable DESC, queued DESC LIMIT 5",
        params![pair.id, OUTSIDE_INBOX, ALREADY_ACCEPTED], |row| {
        Ok(json!({"id":row.get::<_, String>(0)?,"received_at":row.get::<_, f64>(1)?,
            "reason":row.get::<_, String>(2)?,"can_recheck":current && pair.enabled && row.get::<_, bool>(3)?}))
    })?;
    Ok(
        json!({"state":if !current {"reconnect"} else if !pair.enabled {"paused"} else {"enabled"},
        "owner":pair.owner.account,"mailbox":pair.mailbox.account,"mailbox_email":pair.mailbox.address,
        "owner_email":pair.owner.address,"last_checked":checked,"error":error,"pending":waiting,"held":held,
        "recent_holds":recent_holds,"accounts":accounts}),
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
            require_pair(&c, &pair)?;
            // This only schedules a fresh verification. The inbox worker still
            // needs both Gmail grants and verifies the original Sent message.
            let updated = c.execute(
                "UPDATE ui_email_commands SET state='queued',retry=0,reason=NULL,can_recheck=0
                 WHERE pair=? AND message=? AND state='held' AND chat IS NULL AND can_recheck=1",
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
    handoff::respond(request, result)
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

enum Verification {
    Accepted(VerifiedCommand),
    AwaitingSentCopy,
    Held {
        sent_id: String,
        thread: Thread,
        reason: String,
    },
}

fn verify(db: &Database, pair: &Pair, id: &str) -> ApiResult<Verification> {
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
        return Err((422, OUTSIDE_INBOX.into()));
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
        [] => return Ok(Verification::AwaitingSentCopy),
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
    if sent["id"] != owner_id || !sent["labelIds"].as_array()
        .is_some_and(|labels| labels.iter().any(|label| label == "SENT")) {
        return Err((422, "Gmail could not confirm the matching message is in your Sent folder.".into()));
    }
    if sent_at.is_none_or(|at| at <= pair.started) {
        return Err((422, "Gmail could not confirm the Sent copy was sent after this pairing was set up.".into()));
    }
    if !message::same_conversation(&info, &proof) {
        return Err((
            422,
            "The message headers differ from your Gmail Sent copy.".into(),
        ));
    }
    match verified_files(db, pair, id, owner_id, &info, &proof) {
        Ok(files) => Ok(Verification::Accepted(VerifiedCommand {
            mail: info,
            sent_id: owner_id.into(),
            files,
        })),
        // The two copies identify the same owner conversation. Report a permanent
        // content failure there without using any of the unverified content.
        Err((404 | 422, reason)) => Ok(Verification::Held {
            sent_id: owner_id.into(),
            thread: info.thread,
            reason,
        }),
        Err(error) => Err(error),
    }
}

fn verified_files(
    db: &Database,
    pair: &Pair,
    id: &str,
    owner_id: &str,
    info: &message::Incoming,
    proof: &message::Incoming,
) -> ApiResult<Vec<(String, Vec<u8>)>> {
    if info.text != proof.text {
        return Err((422, "The command text differs from your Gmail Sent copy.".into()));
    }
    if !info.files.iter().map(|file| (&file.name, file.length))
        .eq(proof.files.iter().map(|file| (&file.name, file.length))) {
        return Err((422, "The attachment names or sizes differ from your Gmail Sent copy.".into()));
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
    Ok(files)
}

fn hold_verified(
    db: &Database, pair: &Pair, item: &InboxItem, sent_id: &str, thread: &Thread, reason: &str,
) -> ApiResult<()> {
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    require_pair(&tx, pair)?;
    let held = tx.execute(
        "UPDATE ui_email_commands SET state='held',reason=? WHERE pair=? AND message=?
         AND state IN ('queued','admitting')",
        params![reason, pair.id, item.id],
    ).map_err(db_error)?;
    let claimed: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_email_sent_claims WHERE pair=? AND sent=?)",
        params![pair.id, sent_id],
        |r| r.get(0),
    ).map_err(db_error)?;
    if held == 1 && !claimed {
        let notice = format!("mail-{}", hash(format!("command-held\0{}\0{sent_id}", pair.id)));
        let body = format!("Kageha put this email command on hold before starting a task.\n\n{reason}");
        delivery::queue(&tx, pair, &notice, "Email command on hold", &body, Some(thread), &Value::Null)?;
    }
    tx.commit().map_err(db_error)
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
    required_attachments: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    exact_attachments: bool,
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
        required_attachments: Vec::new(),
        exact_attachments: false,
    };
    Ok(Some(serde_json::to_string(&value).map_err(db_error)?))
}

pub(crate) fn scheduled_destination(binding: &str) -> Option<Value> {
    let target: ScheduledReply = serde_json::from_str(binding).ok()?;
    Some(
        json!({"account":target.account,"to":target.to,"approval_required":false,"reply_in_thread":true}),
    )
}

pub(crate) fn scheduled_binding_warning(db: &Connection, binding: &str) -> Option<String> {
    let target: ScheduledReply = serde_json::from_str(binding).ok()?;
    let pair = match delivery::scheduled_pair(db, &target) {
        Ok(pair) => pair,
        Err((_, error)) => return Some(error),
    };
    if !pair.enabled {
        return Some("Email commands are paused.".into());
    }
    require_pair(db, &pair).err().map(|(_, error)| error)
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

pub(crate) fn scheduled_result_can_continue(db: &Connection, turn: &str, binding: &str) -> Option<ApiResult<bool>> {
    let target: ScheduledReply = serde_json::from_str(binding).ok()?;
    Some(delivery::scheduled_result_can_continue(db, &target, turn))
}

pub(crate) fn saved_scheduled_delivery(
    db: &Connection, turn: &str, binding: &str,
) -> Option<ApiResult<Option<(&'static str, Option<String>)>>> {
    let target: ScheduledReply = serde_json::from_str(binding).ok()?;
    Some(delivery::saved_scheduled_result(db, &target, turn))
}

pub(crate) fn scheduled_receipt(
    db: &Connection, turn: &str, binding: &str,
) -> Option<rusqlite::Result<Option<String>>> {
    let target: ScheduledReply = serde_json::from_str(binding).ok()?;
    Some(delivery::scheduled_receipt(db, &target, turn))
}

pub(crate) fn sent_receipt(
    db: &Database, account: &str, authority: &str, stable_id: &str,
    provider_id: Option<&str>, expected_thread: Option<&str>,
) -> ApiResult<Option<gmail_send::SendReceipt>> {
    let result = match provider_id {
        Some(id) => receipts::metadata(db, account, authority, id, expected_thread)
            .map(|proof| proof.map(|proof| proof.receipt)),
        None => receipts::find_by_header(db, account, authority, &format!("<{stable_id}@kageha.local>"), expected_thread),
    };
    match result {
        Err((404, _)) => Ok(None),
        result => result,
    }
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
    let VerifiedCommand { mail: incoming, sent_id, files } = match verify(db, pair, &item.id)? {
        Verification::Accepted(command) => command,
        Verification::AwaitingSentCopy => {
            let now = store::now();
            let expired = now - item.queued > VERIFY_WINDOW;
            let c = db.lock().map_err(db_error)?;
            require_pair(&c, pair)?;
            c.execute(
                "UPDATE ui_email_commands SET state=CASE WHEN ?1 THEN 'held' ELSE state END,
                   retry=?2,reason=?3,can_recheck=(?1 AND chat IS NULL)
                 WHERE pair=?4 AND message=?5 AND state IN ('queued','admitting')",
                params![expired, now + 10.0, WAITING_FOR_SENT_COPY, pair.id, item.id],
            ).map_err(db_error)?;
            return Ok(());
        }
        Verification::Held { sent_id, thread, reason } =>
            return hold_verified(db, pair, item, &sent_id, &thread, &reason),
    };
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
            return Err((422, ALREADY_ACCEPTED.into()));
        }
    }
    if handoff_reply(db, pair, item, &incoming)? || delivery::approval_reply(db, pair, item, &incoming)? {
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
            crate::runtime_host::LIVE_STATUSES),[&chat],|r|r.get(0)).map_err(db_error)?;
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
        let rows = handoff::query_rows(&c,
            "SELECT message,queued FROM ui_email_commands
            WHERE pair=? AND state IN ('queued','admitting') AND retry<=? ORDER BY rowid LIMIT 4",
            params![pair.id, store::now()], |r| {
                Ok(InboxItem {
                    id: r.get(0)?,
                    queued: r.get(1)?,
                })
            })?;
        rows
    };
    for item in items {
        if let Err((code, error)) = submit(db, pair, &item, api) {
            let now = store::now();
            let rejected = matches!(code, 400 | 404 | 422);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_retry_migration_preserves_outbox_state_and_saved_check_times() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE ui_email_output (
                id TEXT PRIMARY KEY, pair TEXT NOT NULL, message TEXT NOT NULL, thread TEXT,
                state TEXT NOT NULL DEFAULT 'ready', started REAL, provider TEXT, provider_thread TEXT
             );
             INSERT INTO ui_email_output VALUES
                ('uncertain-receipt','fixture','{}',NULL,'uncertain',12,'partial-id',NULL),
                ('sent-receipt','fixture','{}',NULL,'sent',15,'provider-id','provider-thread');",
        ).unwrap();
        initialize(&db).unwrap();
        db.execute("UPDATE ui_email_output SET receipt_check_after=42 WHERE id='uncertain-receipt'", []).unwrap();
        initialize(&db).unwrap();
        let mut query = db.prepare(
            "SELECT state,started,provider,provider_thread,receipt_check_after FROM ui_email_output ORDER BY id",
        ).unwrap();
        let saved = query.query_map([], |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, f64>(1)?, row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?, row.get::<_, f64>(4)?,
        ))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(saved, vec![
            ("sent".into(),15.0,Some("provider-id".into()),Some("provider-thread".into()),0.0),
            ("uncertain".into(),12.0,Some("partial-id".into()),None,42.0),
        ]);
    }

    #[test]
    fn migrates_personal_delivery_once_and_preserves_newer_rows() {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        db.execute_batch(
            "CREATE TABLE ui_email_imessage(
                turn TEXT PRIMARY KEY,binding TEXT,state TEXT NOT NULL,deadline REAL,poll_after REAL NOT NULL
             );
             INSERT INTO ui_email_imessage VALUES
                ('pending-turn','original-binding','pending',100,50),
                ('completed-turn','stale-binding','pending',100,50);
             INSERT INTO ui_email_personal_delivery VALUES
                ('completed-turn','imessage','active-binding','delivered',80,0);",
        ).unwrap();
        initialize(&db).unwrap();
        initialize(&db).unwrap();

        let mut rows = db.prepare(
            "SELECT turn,channel,binding,state,deadline,poll_after
             FROM ui_email_personal_delivery ORDER BY turn",
        ).unwrap();
        let saved = rows.query_map([], |r| Ok((
            r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
            r.get::<_, String>(3)?, r.get::<_, f64>(4)?, r.get::<_, f64>(5)?,
        ))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(saved, vec![
            ("completed-turn".into(), "imessage".into(), "active-binding".into(), "delivered".into(), 80.0, 0.0),
            ("pending-turn".into(), "imessage".into(), "original-binding".into(), "pending".into(), 100.0, 50.0),
        ]);
        assert!(!db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='ui_email_imessage')",
            [], |row| row.get::<_, bool>(0),
        ).unwrap());
    }
}
