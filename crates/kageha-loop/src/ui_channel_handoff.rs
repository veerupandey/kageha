//! Owner-approved links and exact replies to an existing workspace task.
use crate::{
    server, ui_approvals, ui_questions, ui_store,
    ui_store::{db_error, ApiResult},
    ui_task_review,
    webui::{self, Database},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, net::IpAddr, time::Duration};
use tiny_http::{ListenAddr, Method, Request};
use url::Url;

const PERSONAL: &str = "/internal/task-handoff";
const RETRY: f64 = 2.0;
pub(crate) const CLOSED: &str =
    "This item is no longer waiting. Open the task for its current status.";
pub(crate) const PRIVATE_LINK: &str = "Open your private Kageha task:";
pub(crate) const HANDOFF_PREFIX: &str = "kageha-handoff-";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TargetKind {
    Task,
    Question,
    Result,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Target {
    pub turn: String,
    pub kind: TargetKind,
    #[serde(default)]
    pub item: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Destination {
    pub channel: String,
    pub binding: String,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Reply {
    pub channel: String,
    pub binding: String,
    pub conversation: String,
    pub parent: String,
    pub message: String,
    pub text: String,
}

struct Handoff {
    id: String,
    chat: String,
    target: Target,
    destination: Destination,
    link: String,
    follow_from: Option<String>,
}

pub(crate) struct Receipt {
    pub state: String,
    pub conversation: Option<String>,
    pub parent: Option<String>,
}

struct Adapter {
    destinations: fn(&Database) -> ApiResult<Vec<Destination>>,
    dispatch: fn(&Database, &Handoff) -> ApiResult<Receipt>,
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_channel_handoffs(
            id TEXT PRIMARY KEY, chat TEXT NOT NULL, turn TEXT NOT NULL, kind TEXT NOT NULL, item TEXT NOT NULL,
            channel TEXT NOT NULL, binding TEXT NOT NULL, label TEXT NOT NULL, detail TEXT NOT NULL, link TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'pending', retry REAL NOT NULL DEFAULT 0,
            conversation TEXT, parent TEXT, created REAL NOT NULL, dispatch_started INTEGER NOT NULL DEFAULT 0,
            follow_from TEXT
         );
         CREATE INDEX IF NOT EXISTS ui_channel_handoffs_queue ON ui_channel_handoffs(state,retry);
         CREATE INDEX IF NOT EXISTS ui_channel_handoffs_chat ON ui_channel_handoffs(chat,turn);
         CREATE INDEX IF NOT EXISTS ui_channel_handoffs_reply ON ui_channel_handoffs(channel,binding,conversation,parent);
         CREATE TABLE IF NOT EXISTS ui_channel_handoff_replies(
            id TEXT PRIMARY KEY, handoff TEXT NOT NULL, text TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'queued', retry REAL NOT NULL DEFAULT 0, return_at REAL
         );
         CREATE INDEX IF NOT EXISTS ui_channel_handoff_replies_queue ON ui_channel_handoff_replies(state,retry);
         CREATE INDEX IF NOT EXISTS ui_channel_handoff_replies_parent ON ui_channel_handoff_replies(handoff);",
    )?;
    for (table, column, kind) in [
        ("ui_channel_handoffs", "follow_from", "TEXT"),
        ("ui_channel_handoff_replies", "return_at", "REAL"),
    ] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            [table, column],
            |row| row.get(0),
        )?;
        if !exists {
            db.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"),
                [],
            )?;
        }
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS ui_channel_handoff_return_queue
        ON ui_channel_handoff_replies(return_at) WHERE return_at IS NOT NULL;",
    )
}

pub(crate) fn erase_chat(c: &Connection, chat: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM ui_channel_handoff_replies WHERE handoff IN (SELECT id FROM ui_channel_handoffs WHERE chat=?)",[chat])?;
    c.execute("DELETE FROM ui_channel_handoffs WHERE chat=?", [chat])?;
    c.execute(
        "DELETE FROM ui_telegram_private_origins WHERE chat=?",
        [chat],
    )?;
    Ok(())
}

fn fingerprint(parts: &[&str]) -> String {
    let bytes = serde_json::to_vec(parts).expect("strings serialize");
    format!("{:x}", Sha256::digest(bytes))[..32].into()
}

fn trusted_origin(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && matches!(url.path(), "/" | "/workspace" | "/workspace/"))
    .then_some(url)
}

fn personal_status() -> ApiResult<Value> {
    crate::ui_schedules::personal_request(PERSONAL, &json!({"op":"destinations"}))
}

pub(crate) fn public_link(base: &Url, chat: &str, target: &Target) -> String {
    let mut url = base.clone();
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("session", chat);
        match target.kind {
            TargetKind::Task => {}
            TargetKind::Question | TargetKind::Result => {
                query.append_pair("turn", &target.turn);
                query.append_pair(
                    "workItem",
                    if target.kind == TargetKind::Question {
                        &target.item
                    } else {
                        &target.turn
                    },
                );
                query.append_pair(
                    "focus",
                    if target.kind == TargetKind::Question {
                        "question"
                    } else {
                        "result"
                    },
                );
            }
        }
    }
    url.into()
}

pub(crate) fn notice_body(target: &Target, link: &str, follow_up: bool) -> String {
    let heading = match (&target.kind, follow_up) {
        (TargetKind::Result, true) => "The result is ready in Kageha.\n\n",
        (TargetKind::Question, true) => "Kageha has another question.\n\n",
        (TargetKind::Task, true) => "The task needs your review in Kageha.\n\n",
        (_, false) => "",
    };
    let instruction = match target.kind {
        TargetKind::Question => "\n\nReply to this message to answer the waiting question.",
        TargetKind::Result => "\n\nReply to this message to request a revision of this result.",
        TargetKind::Task => "",
    };
    format!("{heading}{PRIVATE_LINK}\n{link}{instruction}")
}

fn configured_origin() -> Option<Url> {
    std::env::var("KAGEHA_HANDOFF_ORIGIN")
        .ok()
        .and_then(|s| trusted_origin(&s))
}
pub(crate) fn origin() -> Option<Url> {
    configured_origin().or_else(|| {
        personal_status()
            .ok()
            .and_then(|v| v["origin"].as_str().and_then(trusted_origin))
    })
}

fn personal_destinations(_: &Database) -> ApiResult<Vec<Destination>> {
    decode_personal(personal_status()?)
}
fn decode_personal(v: Value) -> ApiResult<Vec<Destination>> {
    let targets: Vec<Destination> =
        serde_json::from_value(v["destinations"].clone()).map_err(db_error)?;
    Ok(targets
        .into_iter()
        .filter(|d| matches!(d.channel.as_str(), "imessage" | "whatsapp"))
        .collect())
}

fn personal_dispatch(_: &Database, handoff: &Handoff) -> ApiResult<Receipt> {
    let v = crate::ui_schedules::personal_request(
        PERSONAL,
        &json!({
            "op":"track","id":handoff.id,"channel":handoff.destination.channel,
            "binding":handoff.destination.binding,"link":handoff.link,
            "session":handoff.chat,"target":handoff.target,"follow_up":handoff.follow_from.is_some()
        }),
    )?;
    let state = match v["state"].as_str() {
        Some("sent" | "delivered" | "failed" | "uncertain" | "pending") => {
            v["state"].as_str().unwrap()
        }
        _ => return Err((502, "Invalid delivery receipt".into())),
    };
    Ok(Receipt {
        state: state.into(),
        conversation: v["conversation"].as_str().map(str::to_owned),
        parent: v["parent"].as_str().map(str::to_owned),
    })
}

fn email_dispatch(db: &Database, handoff: &Handoff) -> ApiResult<Receipt> {
    crate::ui_email::handoff_send(
        db,
        &handoff.id,
        &handoff.destination.binding,
        &handoff.chat,
        &handoff.target,
        &handoff.link,
        handoff.follow_from.as_deref(),
    )
}

fn telegram_dispatch(db: &Database, handoff: &Handoff) -> ApiResult<Receipt> {
    crate::native_channels::handoff_send(
        db,
        &handoff.id,
        &handoff.destination.binding,
        &handoff.target,
        &handoff.link,
        handoff.follow_from.is_some(),
    )
}

const PERSONAL_ADAPTER: Adapter = Adapter {
    destinations: personal_destinations,
    dispatch: personal_dispatch,
};
const EMAIL_ADAPTER: Adapter = Adapter {
    destinations: crate::ui_email::handoff_destinations,
    dispatch: email_dispatch,
};
const TELEGRAM_ADAPTER: Adapter = Adapter {
    destinations: crate::native_channels::handoff_destinations,
    dispatch: telegram_dispatch,
};

fn adapter(channel: &str) -> Option<&'static Adapter> {
    match channel {
        "imessage" | "whatsapp" => Some(&PERSONAL_ADAPTER),
        "email" => Some(&EMAIL_ADAPTER),
        "telegram" => Some(&TELEGRAM_ADAPTER),
        #[cfg(test)]
        "slack_fixture" => Some(&tests::SLACK_FIXTURE_ADAPTER),
        _ => None,
    }
}

pub(crate) fn target_exists(c: &Connection, chat: &str, target: &Target) -> ApiResult<bool> {
    if ui_approvals::owned(c)
        .map_err(db_error)?
        .session_erased(chat)
        .map_err(db_error)?
    {
        return Ok(false);
    }
    let Some((_, _, answer, native)) =
        ui_task_review::exact_saved_turn(c, chat, &target.turn).map_err(db_error)?
    else {
        return Ok(false);
    };
    match target.kind {
        TargetKind::Task => Ok(target.item.is_empty()),
        TargetKind::Result if target.item.is_empty() && native == "completed" => {
            if answer.is_some_and(|v| !v.trim().is_empty()) {
                return Ok(true);
            }
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM ui_turn_artifacts WHERE chat_id=? AND turn_id=?)",
                params![chat, target.turn],
                |r| r.get(0),
            )
            .map_err(db_error)?)
        }
        TargetKind::Question if server::identifier(&target.item) => {
            let pending:bool = c.query_row("SELECT EXISTS(SELECT 1 FROM ui_questions WHERE chat=? AND turn=? AND id=? AND response IS NULL)",
                params![chat,target.turn,target.item], |r|r.get(0)).map_err(db_error)?;
            Ok(pending && ui_questions::active(c, chat, &target.turn).map_err(db_error)?)
        }
        _ => Ok(false),
    }
}

const SELECT: &str =
    "SELECT id,chat,turn,kind,item,channel,binding,label,detail,link,follow_from FROM ui_channel_handoffs";

fn stored(row: &rusqlite::Row<'_>) -> rusqlite::Result<Handoff> {
    let kind = match row.get::<_, String>(3)?.as_str() {
        "question" => TargetKind::Question,
        "result" => TargetKind::Result,
        _ => TargetKind::Task,
    };
    Ok(Handoff {
        id: row.get(0)?,
        chat: row.get(1)?,
        target: Target {
            turn: row.get(2)?,
            kind,
            item: row.get(4)?,
        },
        destination: Destination {
            channel: row.get(5)?,
            binding: row.get(6)?,
            label: row.get(7)?,
            detail: row.get(8)?,
        },
        link: row.get(9)?,
        follow_from: row.get(10)?,
    })
}

fn latest_receipts(c: &Connection, chat: &str, turn: &str) -> ApiResult<Vec<Value>> {
    let mut q = c
        .prepare(
            "SELECT id,channel,label,kind,item,state,detail FROM ui_channel_handoffs
        WHERE chat=? AND turn=? AND id LIKE 'kageha-handoff-%' ORDER BY created DESC LIMIT 12",
        )
        .map_err(db_error)?;
    let rows = q.query_map(params![chat,turn],|r| Ok(json!({
        "id":r.get::<_,String>(0)?,"channel":r.get::<_,String>(1)?,"label":r.get::<_,String>(2)?,
        "kind":r.get::<_,String>(3)?,"item":r.get::<_,String>(4)?,"state":r.get::<_,String>(5)?,
        "detail":r.get::<_,String>(6)?
    }))).map_err(db_error)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_error)
}

pub(crate) fn origin_delivery(
    c: &Connection,
    chat: &str,
    target: &Target,
    destination: &Destination,
    link: &str,
) -> ApiResult<()> {
    if !target_exists(c, chat, target)? {
        return Ok(());
    }
    insert(c, chat, target, destination, link, None)?;
    Ok(())
}

pub(crate) fn record_origin_output(
    c: &Connection,
    id: &str,
    chat: &str,
    target: &Target,
    destination: &Destination,
    link: &str,
) -> ApiResult<()> {
    if !target_exists(c, chat, target)? {
        return Ok(());
    }
    c.execute(
        "INSERT OR IGNORE INTO ui_channel_handoffs
         (id,chat,turn,kind,item,channel,binding,label,detail,link,state,dispatch_started,created)
         VALUES (?,?,?,'result','',?,?,?,?,?,'origin_output',1,?)",
        params![
            id,
            chat,
            target.turn,
            destination.channel,
            destination.binding,
            destination.label,
            destination.detail,
            link,
            ui_store::now()
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn known_output(c: &Connection, id: &str, channel: &str) -> ApiResult<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_channel_handoffs WHERE id=? AND channel=?)",
        params![id, channel],
        |r| r.get(0),
    )
    .map_err(db_error)
}

fn insert(
    c: &Connection,
    chat: &str,
    target: &Target,
    destination: &Destination,
    link: &str,
    follow_from: Option<&str>,
) -> ApiResult<()> {
    let kind = match target.kind {
        TargetKind::Task => "task",
        TargetKind::Question => "question",
        TargetKind::Result => "result",
    };
    let thread = if destination.channel == "email" {
        // An ordinary send can create a new Gmail thread. A return must still
        // go back to the thread where the owner replied.
        let thread: Option<String> = if let Some(source) = follow_from {
            c.query_row(
                "SELECT conversation FROM ui_channel_handoffs WHERE id=? AND chat=? AND channel='email' AND binding=?",
                params![source, chat, destination.binding], |row| row.get(0),
            ).optional().map_err(db_error)?.flatten()
        } else {
            None
        };
        let exists: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_channel_handoffs h
                LEFT JOIN ui_channel_handoffs source ON source.id=h.follow_from
                WHERE h.chat=? AND h.turn=? AND h.kind=? AND h.item=? AND h.channel='email' AND h.binding=? AND h.state!='failed'
                  AND CASE WHEN ?6 IS NULL THEN h.follow_from IS NOT NULL
                           ELSE h.conversation=?6 OR source.conversation=?6 END)",
            params![chat, target.turn, kind, target.item, destination.binding, thread], |row| row.get(0),
        ).map_err(db_error)?;
        if exists {
            return Ok(());
        }
        thread
    } else {
        None
    };
    let mut scope = vec![
        chat,
        &target.turn,
        kind,
        &target.item,
        &destination.channel,
        &destination.binding,
    ];
    if let Some(thread) = &thread {
        scope.push(thread);
    }
    let id = format!("{HANDOFF_PREFIX}{}", fingerprint(&scope));
    c.execute(
        "INSERT OR IGNORE INTO ui_channel_handoffs
        (id,chat,turn,kind,item,channel,binding,label,detail,link,created,follow_from)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            id,
            chat,
            target.turn,
            kind,
            target.item,
            destination.channel,
            destination.binding,
            destination.label,
            destination.detail,
            link,
            ui_store::now(),
            follow_from,
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

fn enqueue(db: &Database, chat: &str, body: Value) -> ApiResult<Value> {
    let target: Target = serde_json::from_value(body["target"].clone())
        .map_err(|_| (400, "Invalid task reference".into()))?;
    let channel = body["channel"]
        .as_str()
        .ok_or((400, "Choose a channel".into()))?;
    let binding = body["binding"]
        .as_str()
        .ok_or((400, "Choose a paired destination".into()))?;
    let handler = adapter(channel).ok_or((400, "Unknown continuation channel".into()))?;
    {
        let c = db.lock().map_err(db_error)?;
        if !target_exists(&c, chat, &target)? {
            return Err((409, "This task item is unavailable or has changed".into()));
        }
    }
    let destination = (handler.destinations)(db)?
        .into_iter()
        .find(|d| d.channel == channel && d.binding == binding)
        .ok_or((
            409,
            "This destination changed. Choose a current paired destination.".into(),
        ))?;
    let base = origin().ok_or((
        409,
        "Connect a private HTTPS workspace link before sending a handoff.".into(),
    ))?;
    let link = public_link(&base, chat, &target);
    let c = db.lock().map_err(db_error)?;
    if !target_exists(&c, chat, &target)? {
        return Err((409, "This task item is unavailable or has changed".into()));
    }
    insert(&c, chat, &target, &destination, &link, None)?;
    Ok(json!({"handoffs":latest_receipts(&c,chat,&target.turn)?}))
}

pub(crate) fn handle(mut req: Request, db: &Database, chat: &str) -> io::Result<()> {
    let result = (|| -> ApiResult<Value> {
        let turn = webui::query(req.url(), "turn");
        match *req.method() {
            Method::Get => {
                let handoffs = {
                    let c = db.lock().map_err(db_error)?;
                    let target = Target {
                        turn: turn.clone(),
                        kind: TargetKind::Task,
                        item: String::new(),
                    };
                    if !target_exists(&c, chat, &target)? {
                        return Err((404, "Task unavailable".into()));
                    }
                    if webui::query(req.url(), "check") == "1" {
                        let item = webui::query(req.url(), "workItem");
                        let (kind, item) = match webui::query(req.url(), "focus").as_str() {
                            "question" => (TargetKind::Question, item),
                            "result" if item == turn => (TargetKind::Result, String::new()),
                            _ => return Err((400, "Invalid task item".into())),
                        };
                        return Ok(
                            json!({"current":target_exists(&c,chat,&Target {turn,kind,item})?}),
                        );
                    }
                    latest_receipts(&c, chat, &turn)?
                };
                if webui::query(req.url(), "receipts") == "1" {
                    return Ok(json!({"handoffs":handoffs}));
                }
                let personal = personal_status().ok();
                let personal_origin = personal
                    .as_ref()
                    .and_then(|v| v["origin"].as_str().and_then(trusted_origin));
                let origin = configured_origin().or_else(|| personal_origin.clone());
                let mut destinations = Vec::new();
                if origin.is_some() {
                    if origin == personal_origin {
                        if let Some(personal) = personal {
                            destinations = decode_personal(personal).unwrap_or_default();
                        }
                    }
                    for handler in [&EMAIL_ADAPTER, &TELEGRAM_ADAPTER] {
                        if let Ok(found) = (handler.destinations)(db) {
                            destinations.extend(found);
                        }
                    }
                }
                Ok(
                    json!({"handoffs":handoffs,"destinations":destinations,"link_available":origin.is_some()}),
                )
            }
            Method::Post => enqueue(
                db,
                chat,
                webui::body(&mut req).map_err(|_| (400, "Invalid handoff request".into()))?,
            ),
            _ => Err((405, "Use GET or POST".into())),
        }
    })();
    match result {
        Ok(payload) => server::response(req, 200, payload),
        Err((status, error)) => server::response(req, status, json!({"error":error})),
    }
    Ok(())
}

// A verified adapter may publish a receipt before the polling worker observes it.
pub(crate) fn observe_reply_parent(
    c: &Connection,
    id: &str,
    channel: &str,
    binding: &str,
    conversation: &str,
    parent: &str,
) -> ApiResult<()> {
    c.execute(
        "UPDATE ui_channel_handoffs SET conversation=?,parent=?,
         state=CASE WHEN state='delivered' THEN state ELSE 'sent' END
         WHERE id=? AND channel=? AND binding=? AND dispatch_started=1
         AND state IN ('pending','sent','uncertain','delivered','origin_output')
         AND (conversation IS NULL OR conversation=?)
         AND (parent IS NULL OR parent=? OR (channel='email' AND parent='<'||id||'@kageha.local>'))",
        params![
            conversation,
            parent,
            id,
            channel,
            binding,
            conversation,
            parent
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn register_reply(db: &Database, reply: &Reply) -> ApiResult<Option<String>> {
    if adapter(&reply.channel).is_none()
        || [
            &reply.binding,
            &reply.conversation,
            &reply.parent,
            &reply.message,
        ]
        .iter()
        .any(|v| v.is_empty() || v.len() > 256)
    {
        return Err((400, "Invalid continuation reply".into()));
    }
    let c = db.lock().map_err(db_error)?;
    let query = format!(
        "{SELECT} WHERE channel=? AND binding=? AND conversation=? AND parent=?
        AND state IN ('sent','delivered') ORDER BY created DESC LIMIT 2"
    );
    let mut q = c.prepare(&query).map_err(db_error)?;
    let rows = q
        .query_map(
            params![
                reply.channel,
                reply.binding,
                reply.conversation,
                reply.parent
            ],
            stored,
        )
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    let [handoff] = rows.as_slice() else {
        if !rows.is_empty() {
            return Err((409, "Open the original task to choose the item".into()));
        }
        return Ok(None);
    };
    if reply.text.trim().is_empty() || reply.text.len() > 4096 {
        return Ok(Some(
            "Reply with a short text answer, or open the private task link.".into(),
        ));
    }
    if handoff.target.kind == TargetKind::Task {
        return Ok(Some(
            "Open the private link to choose an exact question or result.".into(),
        ));
    }
    let id = fingerprint(&[
        &reply.channel,
        &reply.binding,
        &reply.conversation,
        &reply.message,
    ]);
    let state = if target_exists(&c, &handoff.chat, &handoff.target)? {
        "queued"
    } else {
        "closed"
    };
    c.execute(
        "INSERT OR IGNORE INTO ui_channel_handoff_replies(id,handoff,text,state) VALUES(?,?,?,?)",
        params![id, handoff.id, reply.text.trim(), state],
    )
    .map_err(db_error)?;
    let state: String = c
        .query_row(
            "SELECT state FROM ui_channel_handoff_replies WHERE id=?",
            [&id],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    Ok(Some(
        match state.as_str() {
            "applied" => "This reply is already on the task.",
            "closed" => CLOSED,
            _ => "I’ll continue in the original Kageha task.",
        }
        .into(),
    ))
}

pub(crate) fn handle_reply(
    mut req: Request,
    db: &Database,
    trusted: fn(&Request) -> bool,
) -> io::Result<()> {
    let result = (|| -> ApiResult<Value> {
        if req.method() != &Method::Post || !trusted(&req) {
            return Err((403, "Use the private gateway".into()));
        }
        let body = webui::body(&mut req).map_err(|_| (400, "Invalid continuation reply".into()))?;
        let reply: Reply = serde_json::from_value(body.clone())
            .map_err(|_| (400, "Invalid continuation reply".into()))?;
        if matches!(reply.channel.as_str(), "imessage" | "whatsapp") {
            if let Some(id) = body["handoff"].as_str() {
                let c = db.lock().map_err(db_error)?;
                observe_reply_parent(
                    &c,
                    id,
                    &reply.channel,
                    &reply.binding,
                    &reply.conversation,
                    &reply.parent,
                )?;
            }
        }
        Ok(json!({"reply":register_reply(db,&reply)?}))
    })();
    match result {
        Ok(payload) => server::response(req, 200, payload),
        Err((status, error)) => server::response(req, status, json!({"error":error})),
    }
    Ok(())
}

fn send_one(db: &Database) -> ApiResult<()> {
    let item = {
        let c = db.lock().map_err(db_error)?;
        c.query_row(&format!("{SELECT} WHERE (state='pending' OR (state='sent' AND channel IN ('imessage','whatsapp'))
            OR (state='uncertain' AND channel IN ('email','imessage','whatsapp'))) AND retry BETWEEN 0 AND ? ORDER BY retry ASC,created ASC LIMIT 1"),
            [ui_store::now()],stored).optional().map_err(db_error)?
    };
    let Some(item) = item else { return Ok(()) };
    let c = db.lock().map_err(db_error)?;
    // Once dispatch starts, let the adapter reconcile its original intent.
    let (started, previous): (bool, String) = c
        .query_row(
            "SELECT dispatch_started,state FROM ui_channel_handoffs WHERE id=?",
            [&item.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db_error)?;
    if !started {
        if !target_exists(&c, &item.chat, &item.target)? {
            c.execute(
                "UPDATE ui_channel_handoffs SET state='failed' WHERE id=?",
                [&item.id],
            )
            .map_err(db_error)?;
            return Ok(());
        }
        c.execute(
            "UPDATE ui_channel_handoffs SET dispatch_started=1 WHERE id=?",
            [&item.id],
        )
        .map_err(db_error)?;
    }
    drop(c);
    let outcome = match adapter(&item.destination.channel) {
        Some(handler) => (handler.dispatch)(db, &item),
        None => Err((400, "Channel unavailable".into())),
    };
    let (state, conversation, parent, retry) = match outcome {
        Ok(receipt) => {
            let interval = if receipt.state == "pending" {
                RETRY
            } else {
                12.0
            };
            (
                Some(receipt.state),
                receipt.conversation,
                receipt.parent,
                interval,
            )
        }
        Err((400..=499, _)) => {
            let state = if previous == "pending" {
                "failed".into()
            } else {
                previous
            };
            (Some(state), None, None, -1.0)
        }
        Err(_) => (None, None, None, 7.0),
    };
    let c = db.lock().map_err(db_error)?;
    c.execute("UPDATE ui_channel_handoffs SET state=CASE WHEN state='delivered' OR (state='sent' AND ?1='pending') THEN state ELSE COALESCE(?1,state) END, conversation=COALESCE(?2,conversation),
        parent=COALESCE(?3,parent),retry=?4 WHERE id=?5",
        params![state,conversation,parent,if retry < 0.0 { retry } else { ui_store::now()+retry },item.id]).map_err(db_error)?;
    Ok(())
}

fn apply_one(
    db: &Database,
    endpoint: &str,
    token: &str,
    client: &reqwest::blocking::Client,
) -> ApiResult<()> {
    let item = {
        let c = db.lock().map_err(db_error)?;
        c.query_row("SELECT id,handoff,text FROM ui_channel_handoff_replies WHERE state='queued' AND retry<=? ORDER BY rowid LIMIT 1",
            [ui_store::now()], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))
            .optional().map_err(db_error)?
    };
    let Some((id, reference, text)) = item else {
        return Ok(());
    };
    let handoff = {
        let c = db.lock().map_err(db_error)?;
        c.query_row(&format!("{SELECT} WHERE id=?"), [reference], stored)
            .optional()
            .map_err(db_error)?
    };
    let Some(handoff) = handoff else {
        return Ok(());
    };
    let binding = match adapter(&handoff.destination.channel).map(|a| (a.destinations)(db)) {
        Some(Ok(destinations)) => destinations.iter().any(|d| {
            d.channel == handoff.destination.channel && d.binding == handoff.destination.binding
        }),
        None | Some(Err((400..=499, _))) => false,
        Some(Err(_)) => {
            reschedule_reply(db, &id, "queued")?;
            return Ok(());
        }
    };
    let state = if !binding {
        "closed"
    } else {
        match handoff.target.kind {
            TargetKind::Question => match ui_questions::answer(
                db,
                &handoff.chat,
                &handoff.target.item,
                &json!({"answer":text}),
            ) {
                Ok(_) => "applied",
                Err((400..=499, _)) => "closed",
                Err(e) => return Err(e),
            },
            TargetKind::Result => {
                let request = format!("handoff-reply-{id}");
                let admission = {
                    let c = db.lock().map_err(db_error)?;
                    let present: bool = c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=? AND request_id=?)",
                        params![handoff.chat, request], |r| r.get(0),
                    ).map_err(db_error)?;
                    if present {
                        Some("applied")
                    } else if !target_exists(&c, &handoff.chat, &handoff.target)?
                        || crate::ui_session_lifecycle::status(&c, &handoff.chat)
                            .map_err(db_error)?["status"]
                            != "open"
                    {
                        Some("closed")
                    } else {
                        let busy: bool = c.query_row(
                            &format!("SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=? AND status IN {})",
                                crate::ui_turn_resume::LIVE_STATUSES),
                            [&handoff.chat], |r|r.get(0),
                        ).map_err(db_error)?;
                        if busy {
                            Some("queued")
                        } else {
                            // A crashed admission wrote no turn. Retry this same durable request.
                            c.execute("DELETE FROM ui_pending_admissions WHERE chat_id=? AND request_id=? AND interrupted=1",
                                params![handoff.chat,request]).map_err(db_error)?;
                            None
                        }
                    }
                };
                if let Some(admission) = admission {
                    admission
                } else {
                    let result = client
                    .post(endpoint)
                    .bearer_auth(token)
                    .json(&json!({
                        "session_id":handoff.chat,"client_request_id":request,"message":text,
                        "revision_source_turn_id":handoff.target.turn,"auto_approve":false,"event_stream":"session"
                    }))
                    .send();
                    match result {
                        Ok(response) => match response.status().as_u16() {
                            200..=299 => "applied",
                            400 | 404 => "closed",
                            409 if !target_exists(
                                &*db.lock().map_err(db_error)?,
                                &handoff.chat,
                                &handoff.target,
                            )? =>
                            {
                                "closed"
                            }
                            _ => "queued",
                        },
                        Err(_) => "queued",
                    }
                }
            }
            TargetKind::Task => "closed",
        }
    };
    reschedule_reply(db, &id, state)
}

fn reschedule_reply(db: &Database, id: &str, state: &str) -> ApiResult<()> {
    let now = ui_store::now();
    db.lock()
        .map_err(db_error)?
        .execute(
            "UPDATE ui_channel_handoff_replies SET state=?1,retry=?2,
             text=CASE WHEN ?1='queued' THEN text ELSE '' END,
             return_at=CASE WHEN ?1='applied' THEN ?3 END WHERE id=?4",
            params![state, now + RETRY, now, id],
        )
        .map_err(db_error)?;
    Ok(())
}

fn return_notice(db: &Database) -> ApiResult<()> {
    let now = ui_store::now();
    let mut connection = db.lock().map_err(db_error)?;
    let next: Option<(String, String)> = connection
        .query_row(
            "SELECT id,handoff FROM ui_channel_handoff_replies WHERE return_at<=? ORDER BY return_at LIMIT 1",
            [now], |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional().map_err(db_error)?;
    let Some((reply, source)) = next else {
        return Ok(());
    };
    let tx = connection.transaction().map_err(db_error)?;
    let handoff = tx
        .query_row(&format!("{SELECT} WHERE id=?"), [&source], stored)
        .optional()
        .map_err(db_error)?;
    let mut return_at = None;
    if let Some(handoff) = handoff {
        let turn = if handoff.target.kind == TargetKind::Question {
            handoff.target.turn.clone()
        } else {
            webui::turn_id(&handoff.chat, &format!("handoff-reply-{reply}"))
        };
        if let Some((_, _, _, status)) =
            ui_task_review::exact_saved_turn(&tx, &handoff.chat, &turn).map_err(db_error)?
        {
            let live = matches!(status.as_str(), "running" | "waiting_for_unlock");
            let result = Target {
                turn: turn.clone(),
                kind: TargetKind::Result,
                item: String::new(),
            };
            let target = if live {
                return_at = Some(now + RETRY);
                ui_questions::pending(&tx, &handoff.chat)
                    .map_err(db_error)?
                    .filter(|q| q["turn_id"] == turn)
                    .and_then(|q| {
                        let item = q["approval_id"].as_str()?;
                        (item != handoff.target.item).then(|| Target {
                            turn: turn.clone(),
                            kind: TargetKind::Question,
                            item: item.into(),
                        })
                    })
            } else if target_exists(&tx, &handoff.chat, &result)? {
                Some(result)
            } else {
                Some(Target {
                    turn,
                    kind: TargetKind::Task,
                    item: String::new(),
                })
            };
            if let Some(target) = target {
                if target_exists(&tx, &handoff.chat, &target)?
                    && !native_return_exists(&tx, &handoff, &target)?
                {
                    let mut link = Url::parse(&handoff.link).map_err(db_error)?;
                    link.set_query(None);
                    if let Some(base) = trusted_origin(link.as_str()) {
                        let link = public_link(&base, &handoff.chat, &target);
                        insert(
                            &tx,
                            &handoff.chat,
                            &target,
                            &handoff.destination,
                            &link,
                            Some(&source),
                        )?;
                    }
                }
            }
        }
    }
    tx.execute(
        "UPDATE ui_channel_handoff_replies SET return_at=? WHERE id=?",
        params![return_at, reply],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)
}

fn native_return_exists(c: &Connection, handoff: &Handoff, target: &Target) -> ApiResult<bool> {
    // Native origin delivery already sends successful results to this conversation.
    if target.kind != TargetKind::Result {
        return Ok(false);
    }
    let sql = match handoff.destination.channel.as_str() {
        "email" => "SELECT EXISTS(SELECT 1 FROM ui_email_commands e JOIN ui_channel_handoffs h ON h.id=?3
                    WHERE e.turn=?1 AND e.pair=?2 AND json_extract(e.thread,'$.id')=h.conversation
                    AND NOT EXISTS (SELECT 1 FROM ui_email_personal_delivery d WHERE d.turn=e.turn))",
        "telegram" => "SELECT EXISTS(SELECT 1 FROM ui_telegram_private_origins t JOIN ui_channel_handoffs h ON h.id=?3
                       WHERE t.turn=?1 AND t.binding=?2 AND t.chat=h.chat)",
        _ => return Ok(false),
    };
    c.query_row(
        sql,
        params![target.turn, handoff.destination.binding, handoff.id],
        |row| row.get(0),
    )
    .map_err(db_error)
}

pub(crate) fn start(db: Database, address: ListenAddr, token: &str) -> io::Result<()> {
    let mut address = address
        .to_ip()
        .ok_or_else(|| io::Error::other("Handoff requires a local workspace listener"))?;
    if !address.ip().is_loopback() {
        address.set_ip(if address.is_ipv4() {
            IpAddr::from([127, 0, 0, 1])
        } else {
            IpAddr::from(std::net::Ipv6Addr::LOCALHOST)
        });
    }
    let endpoint = format!("http://{address}/api/chat/stream");
    let token = zeroize::Zeroizing::new(token.to_owned());
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(io::Error::other)?;
    let outgoing = db.clone();
    std::thread::spawn(move || loop {
        if let Err((_, error)) = send_one(&outgoing) {
            eprintln!("Could not process channel handoff: {error}");
        }
        std::thread::sleep(Duration::from_millis(500));
    });
    std::thread::spawn(move || loop {
        if let Err((_, error)) = apply_one(&db, &endpoint, &token, &client) {
            eprintln!("Could not process channel reply: {error}");
        }
        if let Err((_, error)) = return_notice(&db) {
            eprintln!("Could not return the task to its channel: {error}");
        }
        std::thread::sleep(Duration::from_millis(450));
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) const SLACK_FIXTURE_ADAPTER: Adapter = Adapter {
        destinations: |_| {
            Ok(vec![Destination {
                channel: "slack_fixture".into(),
                binding: "installation-T123-owner-U123".into(),
                label: "Fixture Slack".into(),
                detail: "Private app conversation".into(),
            }])
        },
        dispatch: |_, _| {
            Ok(Receipt {
                state: "sent".into(),
                conversation: Some("D123".into()),
                parent: Some("1890000000.000123".into()),
            })
        },
    };

    #[test]
    fn gmail_return_is_pinned_when_an_ordinary_handoff_already_sent_the_result() {
        let c = Connection::open_in_memory().unwrap();
        initialize(&c).unwrap();
        let destination = Destination {
            channel: "email".into(),
            binding: "owner".into(),
            label: "Email".into(),
            detail: "Private email".into(),
        };
        let base = trusted_origin("https://desk.example.test/").unwrap();
        let question = Target {
            turn: "turn".into(),
            kind: TargetKind::Question,
            item: "question".into(),
        };
        insert(
            &c,
            "chat",
            &question,
            &destination,
            &public_link(&base, "chat", &question),
            None,
        )
        .unwrap();
        let source: String = c
            .query_row("SELECT id FROM ui_channel_handoffs", [], |row| row.get(0))
            .unwrap();
        c.execute(
            "UPDATE ui_channel_handoffs SET state='sent',conversation='gmail-original' WHERE id=?",
            [&source],
        )
        .unwrap();

        let result = Target {
            turn: "turn".into(),
            kind: TargetKind::Result,
            item: String::new(),
        };
        let link = public_link(&base, "chat", &result);
        insert(&c, "chat", &result, &destination, &link, None).unwrap();
        c.execute("UPDATE ui_channel_handoffs SET state='sent',conversation='gmail-new-thread' WHERE kind='result'", []).unwrap();
        insert(&c, "chat", &result, &destination, &link, Some(&source)).unwrap();
        insert(&c, "chat", &result, &destination, &link, Some(&source)).unwrap();
        insert(&c, "chat", &result, &destination, &link, None).unwrap();
        let returned: String = c.query_row("SELECT follow_from FROM ui_channel_handoffs WHERE kind='result' AND follow_from IS NOT NULL", [], |row| row.get(0)).unwrap();
        assert_eq!(returned, source);
        let count: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM ui_channel_handoffs WHERE kind='result'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn upgrading_leaves_preexisting_answers_without_return_notifications() {
        let c = Connection::open_in_memory().unwrap();
        initialize(&c).unwrap();
        c.execute_batch(
            "DROP INDEX ui_channel_handoff_return_queue;
             ALTER TABLE ui_channel_handoff_replies DROP COLUMN return_at;
             ALTER TABLE ui_channel_handoffs DROP COLUMN follow_from;
             INSERT INTO ui_channel_handoff_replies(id,handoff,text,state) VALUES('previous-answer','previous-handoff','','applied');",
        ).unwrap();
        initialize(&c).unwrap();
        initialize(&c).unwrap();
        let return_at: Option<f64> = c
            .query_row(
                "SELECT return_at FROM ui_channel_handoff_replies WHERE id='previous-answer'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(return_at, None);
    }

    #[test]
    fn private_adapter_needs_installation_conversation_and_exact_parent() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);
            INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES ('chat','request','Fixture objective','Saved result','completed');").unwrap();
        webui::initialize(&c).unwrap();
        let db = crate::agent_host::DatabaseState::open(c).unwrap();
        let target = Target {
            turn: webui::turn_id("chat", "request"),
            kind: TargetKind::Result,
            item: String::new(),
        };
        let mut destinations = (adapter("slack_fixture").unwrap().destinations)(&db).unwrap();
        let dest = destinations.pop().unwrap();
        let base = trusted_origin("https://desk.example.test/workspace/").unwrap();
        let link = public_link(&base, "chat", &target);
        let c = db.lock().unwrap();
        insert(&c, "chat", &target, &dest, &link, None).unwrap();
        insert(&c, "chat", &target, &dest, &link, None).unwrap();
        assert_eq!(latest_receipts(&c, "chat", &target.turn).unwrap().len(), 1);
        drop(c);
        send_one(&db).unwrap();
        let reply = Reply {
            channel: dest.channel,
            binding: dest.binding,
            conversation: "D123".into(),
            parent: "1890000000.000123".into(),
            message: "1890000001.000001".into(),
            text: "Revise the exact result.".into(),
        };
        for wrong in [
            Reply {
                binding: "installation-T999-owner-U123".into(),
                ..reply.clone()
            },
            Reply {
                conversation: "D999".into(),
                ..reply.clone()
            },
            Reply {
                parent: "1890000000.000124".into(),
                ..reply.clone()
            },
        ] {
            assert_eq!(register_reply(&db, &wrong).unwrap(), None);
        }
        assert!(register_reply(&db, &reply).unwrap().is_some());
        assert!(register_reply(&db, &reply).unwrap().is_some());
        let c = db.lock().unwrap();
        let count: i64 = c
            .query_row("SELECT COUNT(*) FROM ui_channel_handoff_replies", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn a_waiting_question_resolves_once_when_two_verified_replies_arrive_together() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);
            INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES ('chat','request','Fixture objective','running');").unwrap();
        webui::initialize(&c).unwrap();
        let db = crate::agent_host::DatabaseState::open(c).unwrap();
        let turn = webui::turn_id("chat", "request");
        let target = Target {
            turn: turn.clone(),
            kind: TargetKind::Question,
            item: "question-123".into(),
        };
        let destination = (adapter("slack_fixture").unwrap().destinations)(&db)
            .unwrap()
            .pop()
            .unwrap();
        let c = db.lock().unwrap();
        c.execute(
            "INSERT INTO ui_questions VALUES (?,'chat',?,'Which finish?','[]',NULL)",
            params![target.item, turn],
        )
        .unwrap();
        let link = public_link(
            &trusted_origin("https://desk.example.test/").unwrap(),
            "chat",
            &target,
        );
        insert(&c, "chat", &target, &destination, &link, None).unwrap();
        drop(c);
        send_one(&db).unwrap();
        std::thread::scope(|scope| {
            for (message, text) in [("reply-1", "Cobalt"), ("reply-2", "Amber")] {
                let reply = Reply {
                    channel: destination.channel.clone(),
                    binding: destination.binding.clone(),
                    conversation: "D123".into(),
                    parent: "1890000000.000123".into(),
                    message: message.into(),
                    text: text.into(),
                };
                let db = db.clone();
                scope.spawn(move || assert!(register_reply(&db, &reply).unwrap().is_some()));
            }
        });
        let client = reqwest::blocking::Client::new();
        for _ in 0..2 {
            apply_one(&db, "http://127.0.0.1:1", "test", &client).unwrap();
        }
        let c = db.lock().unwrap();
        for state in ["applied", "closed"] {
            let count: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM ui_channel_handoff_replies WHERE state=?",
                    [state],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 1);
        }
        let history = ui_questions::history(&c, "chat", &turn).unwrap();
        assert_eq!(history.len(), 1);
        assert!(["Cobalt", "Amber"].contains(&history[0].1.as_str()));
    }

    #[test]
    fn only_configured_https_workspace_roots_can_build_links() {
        assert!(trusted_origin("https://desk.example.test/").is_some());
        assert!(trusted_origin("https://desk.example.test/workspace/").is_some());
        for raw in [
            "http://desk.example.test/",
            "https://a:b@desk.example.test/",
            "https://desk.example.test/login",
            "https://desk.example.test/?session=other",
            "https://desk.example.test/#workspace",
        ] {
            assert!(trusted_origin(raw).is_none(), "accepted {raw}");
        }
    }
}
