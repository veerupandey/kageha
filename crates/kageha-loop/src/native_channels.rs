//! Native channel adapters, durable incoming messages and non-replayed delivery intents.
mod gateway_inbox;

use gateway_inbox::GatewayInbox;
use crate::{
    native_io, ui_channel_handoff as handoff, ui_settings,
    ui_store::{self as store, db_error, ApiResult},
    webui::{self, Database},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io, path::Path, sync::atomic::AtomicBool, time::Duration};
use crate::http::{Method, Request};
const KIND: &str = "channel";
const CHANNELS: [(&str, &str); 3] = [
    ("telegram", "Telegram"),
    ("imessage", "iMessage"),
    ("phone", "Phone"),
];
const TELEGRAM_ROUTE: &str = "telegram_private_route";
const TELEGRAM_WEB_LINK: &str = "Open in Kageha Web (sign-in may be required)";
const TELEGRAM_OPTIONAL_WEB_LINK: &str = "Optional Kageha Web link (sign-in may be required)";
const TELEGRAM_WEB_QUESTION: &str = "View the question in Kageha Web (sign-in may be required)";
const TELEGRAM_ANSWER: &str = "Reply to this message to answer in Telegram.";
const TELEGRAM_REVISE: &str = "Reply to this message to revise the result in Telegram.";
const TELEGRAM_INBOX_CONFLICT: &str =
    "Another listener or webhook is using this bot. Use a bot dedicated to this workspace.";
// Telegram can reseed update IDs after a week. A received update can already
// be a day old, so stop acknowledging against that cursor after six days.
const TELEGRAM_CURSOR_MAX_AGE: f64 = 6.0 * 24.0 * 60.0 * 60.0;

pub(crate) fn initialize(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS ui_channel_state(id TEXT PRIMARY KEY,connected INTEGER NOT NULL,error TEXT NOT NULL,observed REAL NOT NULL);
        CREATE TABLE IF NOT EXISTS ui_telegram_inboxes(bot TEXT PRIMARY KEY,offset INTEGER NOT NULL,
            namespace TEXT,last_advance REAL,generation INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS ui_telegram_private_origins(turn TEXT PRIMARY KEY,binding TEXT NOT NULL,chat TEXT NOT NULL);")?;
    let tx = db.unchecked_transaction()?;
    gateway_inbox::initialize(&tx)?;
    for (column, definition) in [
        ("namespace", "TEXT"),
        ("last_advance", "REAL"),
        ("generation", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        handoff::ensure_column(&tx, "ui_telegram_inboxes", column, definition)?;
    }
    let old_namespace_flag = handoff::column_exists(&tx, "ui_telegram_inboxes", "legacy_chats")?;
    if old_namespace_flag {
        tx.execute_batch(
            "UPDATE ui_telegram_inboxes SET namespace=CASE WHEN legacy_chats=0 THEN bot ELSE NULL END;
             ALTER TABLE ui_telegram_inboxes DROP COLUMN legacy_chats;",
        )?;
    }
    let configured = store::get(&tx, KIND, "telegram")?;
    if handoff::ensure_column(&tx, "ui_channel_state", "telegram_private_binding", "TEXT")? {
        if let Some(owner) = configured.as_ref()
            .filter(|cfg| cfg["enabled"] == true && native_telegram(cfg))
            .and_then(telegram_allowed_owner)
        {
            if let Some(record) = store::get(&tx, "channel-private", "telegram")? {
                if let Some(binding) = record["binding"].as_str().filter(|_| record["chat"] == owner) {
                    remember_telegram_pair(&tx, binding)?;
                }
            }
        }
    }
    handoff::ensure_column(&tx, "ui_channel_state", "telegram_bot_username", "TEXT")?;
    tx.execute("DELETE FROM ui_documents WHERE kind='channel-private' AND id='telegram'", [])?;
    tx.execute(
        "DELETE FROM ui_document_history WHERE id='telegram'
         AND kind IN ('channel-private','channel-offset')",
        [],
    )?;
    if configured.as_ref().is_none_or(|cfg| cfg["enabled"] != true && cfg["protocol"] != "gateway") {
        clear_telegram_link(&tx)?;
    }
    tx.commit()
}
fn field(key: &str, label: &str, secret: bool, required: bool) -> Value {
    json!({"key":key,"label":label,"secret":secret,"required":required,"placeholder":"","help_text":""})
}

fn config(db: &Database, id: &str) -> ApiResult<Value> {
    let c = db.lock().map_err(db_error)?;
    config_from_connection(&c, id)
}
fn config_from_connection(c: &Connection, id: &str) -> ApiResult<Value> {
    let mut row = store::get(c, KIND, id)
        .map_err(db_error)?
        .unwrap_or(json!({"id":id,"enabled":false}));
    let secret = ui_settings::secret(c, &format!("channel:{id}")).unwrap_or_default();
    row["secret"] = json!(secret);
    Ok(row)
}

struct TelegramInbox {
    bot: String,
    offset: u64,
    namespace: Option<String>,
    generation: i64,
}

impl TelegramInbox {
    fn open(db: &Connection, cfg: &Value) -> ApiResult<Self> {
        let bot = telegram_bot(cfg)
            .ok_or((403, "Channel credential is revoked or unavailable".into()))?;
        let saved = db.query_row(
            "SELECT offset,namespace,last_advance,generation FROM ui_telegram_inboxes WHERE bot=?",
            [&bot],
            |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<f64>>(2)?, row.get::<_, i64>(3)?)),
        ).optional().map_err(db_error)?;
        if let Some((offset, namespace, last_advance, generation)) = saved {
            let now = store::now();
            let (offset, generation) = match last_advance {
                Some(at) if now - at >= TELEGRAM_CURSOR_MAX_AGE => {
                    let next = generation.checked_add(1)
                        .ok_or((500, "Telegram inbox generation exceeded its limit".into()))?;
                    db.execute(
                        "UPDATE ui_telegram_inboxes SET offset=0,last_advance=NULL,generation=? WHERE bot=?",
                        params![next, bot],
                    ).map_err(db_error)?;
                    (0, next)
                }
                Some(at) if at > now => {
                    db.execute("UPDATE ui_telegram_inboxes SET last_advance=NULL WHERE bot=?", [&bot])
                        .map_err(db_error)?;
                    (0, generation)
                }
                Some(_) => (offset, generation),
                // An upgraded cursor has no timestamp. Read the unconfirmed
                // queue using the existing request IDs to suppress duplicates.
                None => (0, generation),
            };
            return Ok(Self { bot, offset, namespace, generation });
        }

        // A configured bot can adopt the cursor and chat IDs from older builds.
        // Settings consumes or discards this cursor before changing accounts.
        let saved_offset = store::get(db, "channel-offset", "telegram").map_err(db_error)?
            .and_then(|row| row["offset"].as_i64()).filter(|offset| *offset >= 0);
        let namespace = saved_offset.is_none().then(|| bot.clone());
        db.execute("INSERT INTO ui_telegram_inboxes(bot,offset,namespace) VALUES (?,?,?)",
            params![bot, saved_offset.unwrap_or_default(), namespace]).map_err(db_error)?;
        db.execute_batch("DELETE FROM ui_documents WHERE kind='channel-offset' AND id='telegram';
            DELETE FROM ui_document_history WHERE kind='channel-offset' AND id='telegram';")
            .map_err(db_error)?;
        Ok(Self { bot, offset: 0, namespace, generation: 0 })
    }

    fn chat(&self, peer: &str) -> String {
        conversation_id("telegram", self.namespace.as_deref(), peer)
    }

    fn request(&self, update: u64) -> String {
        if self.generation == 0 {
            format!("channel-telegram-{update}")
        } else {
            format!("channel-telegram-{}-{update}", self.generation)
        }
    }

    fn advance(&self, db: &Connection, update: u64, polled_at: f64) -> ApiResult<()> {
        let next = update.checked_add(1).ok_or((502, "Invalid Telegram update ID".into()))?;
        let changed = db.execute(
            "UPDATE ui_telegram_inboxes
             SET offset=CASE WHEN last_advance IS NULL THEN ?2 ELSE MAX(offset,?2) END,
                 last_advance=?3
             WHERE bot=?1 AND generation=?4",
            params![self.bot, next, polled_at, self.generation],
        ).map_err(db_error)?;
        if changed != 1 {
            return Err((409, "Telegram inbox changed during polling".into()));
        }
        Ok(())
    }
}

fn conversation_id(channel: &str, namespace: Option<&str>, peer: &str) -> String {
    let key = namespace.map_or_else(|| peer.to_owned(), |scope| json!([scope, peer]).to_string());
    format!("ch-{}", &webui::turn_id(channel, &key)[..24])
}

fn native_telegram(cfg: &Value) -> bool {
    cfg["id"] == "telegram" && cfg["protocol"] != "gateway"
}

fn telegram_bot(cfg: &Value) -> Option<String> {
    let token = cfg["secret"].as_str().filter(|token| !token.is_empty())?;
    // A reissued token keeps the bot ID and the Telegram chat history.
    let identity = token.split_once(':')
        .map(|(id, _)| id)
        .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        .unwrap_or(token);
    let base = cfg["base_url"].as_str().filter(|base| !base.is_empty())
        .unwrap_or("https://api.telegram.org").trim_end_matches('/');
    Some(format!("{:x}", Sha256::digest(json!([base, identity]).to_string())))
}

fn save_telegram_route(db: &Connection, prior: &Value, next: &mut Value, token: &str) -> ApiResult<()> {
    let old_scope = telegram_owner(prior).and_then(|owner| telegram_scope(prior, owner));
    let mut effective = next.clone();
    effective["secret"] = if token.is_empty() { prior["secret"].clone() } else { json!(token) };
    let next_route = telegram_owner(&effective).and_then(|owner| telegram_scope(&effective, owner).map(|scope| (owner, scope)));
    if let Some((owner, scope)) = next_route {
        if old_scope.as_ref() == Some(&scope) {
            next[TELEGRAM_ROUTE] = json!({"scope":scope,"binding":telegram_binding(prior, owner)});
            if !token.is_empty() && prior["secret"] != token {
                db.execute("UPDATE ui_channel_state SET connected=0,error='',observed=0,telegram_bot_username=NULL WHERE id='telegram'", [])
                    .map_err(db_error)?;
            }
            return Ok(());
        }
        next[TELEGRAM_ROUTE] = json!({"scope":scope,"binding":uuid::Uuid::new_v4().simple().to_string()});
    } else {
        next.as_object_mut().unwrap().remove(TELEGRAM_ROUTE);
    }
    if native_telegram(prior) || native_telegram(next) {
        reset_telegram_link(db, prior)?;
    }
    Ok(())
}

fn reset_telegram_link(db: &Connection, current: &Value) -> ApiResult<()> {
    if native_telegram(current) && current["enabled"] == true
        && current["secret"].as_str().is_some_and(|token| !token.is_empty())
    {
        TelegramInbox::open(db, current)?;
    }
    clear_telegram_link(db).map_err(db_error)
}

fn clear_telegram_link(db: &Connection) -> rusqlite::Result<()> {
    db.execute("DELETE FROM ui_documents WHERE id='telegram' AND kind='channel-offset'", [])?;
    db.execute("DELETE FROM ui_document_history WHERE id='telegram' AND kind='channel-offset'", [])?;
    db.execute("DELETE FROM ui_channel_state WHERE id='telegram'", [])?;
    Ok(())
}

struct ChannelObservation {
    connected: bool,
    error: String,
    time: f64,
    telegram_private_binding: Option<String>,
    telegram_bot_username: Option<String>,
}

fn channel_observation(db: &Connection, id: &str) -> ApiResult<Option<ChannelObservation>> {
    db.query_row(
        "SELECT connected,error,observed,telegram_private_binding,telegram_bot_username FROM ui_channel_state WHERE id=?",
        [id],
        |row| Ok(ChannelObservation {
            connected: row.get(0)?,
            error: row.get(1)?,
            time: row.get(2)?,
            telegram_private_binding: row.get(3)?,
            telegram_bot_username: row.get(4)?,
        }),
    ).optional().map_err(db_error)
}

fn active_revision(db: &Connection, id: &str, cfg: &Value) -> ApiResult<bool> {
    Ok(store::get(db, KIND, id).map_err(db_error)?
        .is_some_and(|current| current["enabled"] == true && current["revision"] == cfg["revision"]))
}
fn require_settings_revision(payload: &Value, current: &Value) -> ApiResult<()> {
    if let Some(expected) = payload.get("expected_revision") {
        if !expected.is_null() && !expected.as_u64().is_some_and(|revision| revision > 0) {
            return Err((400, "Invalid channel settings revision".into()));
        }
        if expected != &current["revision"] {
            return Err((409, "Channel settings changed. Review the saved settings and try again.".into()));
        }
    }
    Ok(())
}
fn status(db: &Database, id: &str) -> ApiResult<Value> {
    let (mut row, state) = {
        let conn = db.lock().map_err(db_error)?;
        (config_from_connection(&conn, id)?, channel_observation(&conn, id)?)
    };
    row.as_object_mut().unwrap().remove("bot_username");
    if native_telegram(&row) && row["enabled"] == true && row["secret"].as_str().is_some_and(|s| !s.is_empty()) {
        if let Some(username) = state.as_ref().and_then(|state| state.telegram_bot_username.as_deref()) {
            row["bot_username"] = json!(username);
        }
        row["private_handoff"] = json!(match telegram_owner(&row) {
            None => "needs_single_sender",
            Some(owner) if telegram_pair_matches(state.as_ref(), &telegram_binding(&row, owner)) => "linked",
            Some(_) => "awaiting_message",
        });
    }
    let secret = row
        .as_object_mut()
        .unwrap()
        .remove("secret")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    row.as_object_mut().unwrap().remove(TELEGRAM_ROUTE);
    row["configured"] = json!(!secret.is_empty() && row["enabled"] == true);
    row["bot_token_configured"] = json!(!secret.is_empty());
    row["runtime_available"] =
        json!(id == "telegram" || row["base_url"].as_str().is_some_and(|s| !s.is_empty()));
    row["listener_running"] = row["configured"].clone();
    let observed = state.as_ref().filter(|state| state.time > store::now() - 90.0);
    row["connected"] = json!(row["configured"] == true && observed.is_some_and(|state| state.connected));
    row["live_status"] = json!(if row["configured"] != true {
        "off"
    } else if row["connected"] == true {
        "connected"
    } else if observed.is_some_and(|state| !state.error.is_empty()) {
        "error"
    } else {
        "connecting"
    });
    row["error"] = json!(observed.map(|state| state.error.as_str()).unwrap_or_default());

    Ok(row)
}
fn call(cfg: &Value, action: &str, payload: &Value, cancel: &AtomicBool) -> ApiResult<Value> {
    let telegram = native_telegram(cfg);
    let url = if telegram {
        format!(
            "{}/bot{}/{}",
            cfg["base_url"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("https://api.telegram.org")
                .trim_end_matches('/'),
            cfg["secret"].as_str().unwrap_or(""),
            action
        )
    } else {
        format!(
            "{}/{}",
            store::text(cfg, "base_url", 2048)?.trim_end_matches('/'),
            action
        )
    };
    let secret = cfg["secret"].as_str().unwrap_or("");
    if secret.is_empty(){return Err((403,"Channel credential is revoked or unavailable".into()));}
    if !secret.is_empty() && !url.starts_with("https://") {
        return Err((400, "Channel credentials require HTTPS".into()));
    }
    let headers = if telegram {
        vec![]
    } else {
        vec![("Authorization".into(), format!("Bearer {secret}"))]
    };
    let result = native_io::json(&url, "POST", &headers, payload, cancel).map_err(|error| {
        let status = error.get_ref().and_then(|cause| cause.downcast_ref::<native_io::HttpStatusError>())
            .map(|status| status.0);
        let (code, detail) = match (telegram, action, status) {
            (true, "sendMessage", Some(400)) => (400, "Telegram rejected message formatting"),
            (true, "getUpdates", Some(409)) => (502, TELEGRAM_INBOX_CONFLICT),
            (true, "getMe" | "getUpdates", Some(401 | 404)) => (502, "Telegram could not verify this bot token."),
            (true, "getMe", _) => (502, "Kageha could not verify the Telegram bot. Try again."),
            (true, "getUpdates", _) => (502, "Kageha could not read the Telegram inbox. Try again."),
            (false, "updates" | "health" | "getMe", Some(401 | 403)) => (502, "The channel gateway rejected the saved access token."),
            (false, "updates", _) => (502, "Kageha could not read the channel gateway’s inbox."),
            (false, "health" | "getMe", _) => (502, "Kageha could not reach the channel gateway."),
            _ => (502, "Channel request failed; a dispatched send may have an uncertain outcome"),
        };
        (code, detail.into())
    })?;
    if result["ok"] == false {
        return Err((502, "Channel rejected the request".into()));
    }
    Ok(result)
}

fn check_telegram(db: &Database, cfg: &Value) -> ApiResult<Value> {
    let result = call(cfg, "getMe", &json!({}), &AtomicBool::new(false))?;
    let bot = &result["result"];
    let expected_bot_id = cfg["secret"].as_str()
        .and_then(|token| token.split_once(':'))
        .and_then(|(id, _)| id.parse::<u64>().ok());
    if result["ok"] != true
        || expected_bot_id.is_some_and(|id| bot["id"].as_u64() != Some(id) || bot["is_bot"] != true)
    {
        return Err((502, "Telegram did not confirm the identity of the configured bot.".into()));
    }
    let username = bot["username"].as_str().filter(|name| {
        bot["is_bot"] == true
            && expected_bot_id.is_some_and(|id| bot["id"].as_u64() == Some(id))
            && (5..=32).contains(&name.len())
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    });
    {
        let conn = db.lock().map_err(db_error)?;
        if !active_revision(&conn, "telegram", cfg)? {
            return Err((409, "Telegram settings changed. Test the saved connection again.".into()));
        }
        conn.execute(
            "INSERT INTO ui_channel_state(id,connected,error,observed,telegram_bot_username)
             VALUES ('telegram',0,'',0,?1)
             ON CONFLICT(id) DO UPDATE SET telegram_bot_username=excluded.telegram_bot_username",
            [username],
        ).map_err(db_error)?;
    }
    let state = status(db, "telegram")?;
    if state["revision"] != cfg["revision"] {
        return Err((409, "Telegram settings changed. Test the saved connection again.".into()));
    }
    let (ok, detail) = if state["live_status"] == "error" {
        (false, state["error"].as_str().unwrap_or("Kageha could not read the Telegram inbox."))
    } else if state["connected"] != true {
        (true, "Bot token verified. Waiting for the Telegram inbox check.")
    } else if state["private_handoff"] == "awaiting_message" {
        (true, "Bot connected. Open it in Telegram and tap Start from the allowed account.")
    } else if state["private_handoff"] == "linked" {
        (true, "Bot connected and private chat linked.")
    } else {
        (true, "Telegram bot connected.")
    };
    Ok(json!({"ok":ok,"detail":detail,"bot_username":username,"revision":cfg["revision"],"result":result,"status":state}))
}
fn allowed(cfg: &Value, sender: &str) -> bool {
    cfg["allow_all_users"] == true || explicitly_allowed(cfg, sender)
}
fn explicitly_allowed(cfg: &Value, sender: &str) -> bool {
    cfg["allowed_users"]
        .as_str()
        .unwrap_or("")
        .split([',', ';'])
        .any(|v| !v.trim().is_empty() && v.trim() == sender)
}
// Telegram's private user chat establishes the route for a single explicitly
// configured owner. Group and multi-user bot access keep their ordinary behavior.
fn telegram_owner(cfg: &Value) -> Option<&str> {
    if cfg["enabled"] != true
        || !native_telegram(cfg)
        || cfg["secret"].as_str().unwrap_or("").is_empty()
    {
        return None;
    }
    telegram_allowed_owner(cfg)
}

fn telegram_allowed_owner(cfg: &Value) -> Option<&str> {
    if cfg["allow_all_users"] == true {
        return None;
    }
    let mut users = cfg["allowed_users"]
        .as_str()?
        .split([',', ';'])
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let owner = users.next()?;
    (users.next().is_none() && owner.parse::<u64>().ok().is_some_and(|id| id > 0)).then_some(owner)
}

fn telegram_scope(cfg: &Value, owner: &str) -> Option<String> {
    let bot = telegram_bot(cfg)?;
    Some(format!("{:x}", Sha256::digest(json!([bot, owner]).to_string())))
}

fn telegram_binding(cfg: &Value, owner: &str) -> String {
    let route = &cfg[TELEGRAM_ROUTE];
    if let Some(binding) = route["binding"].as_str() {
        if telegram_scope(cfg, owner).is_some_and(|scope| route["scope"] == scope) {
            return binding.to_owned();
        }
    }
    // Connections saved before the route was persisted keep their receipt IDs.
    format!(
        "{:x}",
        Sha256::digest(json!([cfg["revision"], cfg["base_url"], cfg["secret"], owner]).to_string())
    )
}

fn telegram_private(message: &Value, owner: &str) -> bool {
    message["chat"]["type"] == "private"
        && message["from"]["id"]
            .as_u64()
            .is_some_and(|id| id.to_string() == owner)
        && message["chat"]["id"]
            .as_u64()
            .is_some_and(|id| id.to_string() == owner)
}

fn telegram_pair(db: &Database) -> ApiResult<Option<(Value, String, String)>> {
    let c = db.lock().map_err(db_error)?;
    let cfg = config_from_connection(&c, "telegram")?;
    let Some(owner) = telegram_owner(&cfg).map(str::to_owned) else {
        return Ok(None);
    };
    let binding = telegram_binding(&cfg, &owner);
    let state = channel_observation(&c, "telegram")?;
    Ok(telegram_pair_matches(state.as_ref(), &binding).then_some((cfg, owner, binding)))
}

fn telegram_pair_matches(state: Option<&ChannelObservation>, binding: &str) -> bool {
    state.and_then(|row| row.telegram_private_binding.as_deref()) == Some(binding)
}

fn remember_telegram_pair(db: &Connection, binding: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO ui_channel_state(id,connected,error,observed,telegram_private_binding)
         VALUES ('telegram',0,'',0,?1)
         ON CONFLICT(id) DO UPDATE SET telegram_private_binding=excluded.telegram_private_binding
         WHERE ui_channel_state.telegram_private_binding IS NOT excluded.telegram_private_binding",
        [binding],
    )?;
    Ok(())
}

fn telegram_destination(owner: &str, binding: String) -> handoff::Destination {
    let end = owner.len().saturating_sub(4);
    handoff::Destination {
        channel: "telegram".into(),
        binding,
        label: "Telegram".into(),
        detail: format!("Private bot chat · •••• {}", &owner[end..]),
    }
}

pub(crate) fn handoff_destinations(db: &Database) -> ApiResult<Vec<handoff::Destination>> {
    Ok(telegram_pair(db)?
        .into_iter()
        .map(|(_, owner, binding)| telegram_destination(&owner, binding))
        .collect())
}

pub(crate) fn scheduled_telegram_binding(db: &Database) -> ApiResult<String> {
    let (_, _, binding) = telegram_pair(db)?.ok_or((
        409,
        "Pair a private Telegram chat in Settings → Channels to use Telegram delivery".into(),
    ))?;
    Ok(format!("native-telegram:{binding}"))
}

pub(crate) fn telegram_delivery_ready(db: &Database) -> bool {
    telegram_pair(db).ok().flatten().is_some()
}

pub(crate) fn send_scheduled_telegram(
    db: &Database,
    turn: &str,
    binding: &str,
    text: &str,
) -> ApiResult<()> {
    let expected = binding
        .strip_prefix("native-telegram:")
        .ok_or((409, "Invalid Telegram schedule binding.".into()))?;
    let (cfg, chat, current) = telegram_pair(db)?
        .filter(|(_, _, b)| b == expected)
        .ok_or((409, "The paired Telegram chat changed.".into()))?;
    let mut trimmed = text.trim();
    if trimmed.is_empty() {
        trimmed = "Your scheduled Kageha update is ready.";
    }
    let descriptor = json!({"id": format!("scheduled-tg-{turn}"), "name": "channel_reply", "arguments": {"chat_id": &chat, "text": trimmed}});
    crate::ui_effects::run(
        db,
        turn,
        &descriptor,
        &json!({"channel": "telegram", "binding": current}),
        || send_telegram_chunks(&cfg, &chat, trimmed, None, &AtomicBool::new(false)).map_err(|(_, e)| io::Error::other(e)),
    )
    .map_err(|e| (503, e.to_string()))?;
    Ok(())
}

fn telegram_waiting_question(db: &Database, cfg: &Value, inbox: &TelegramInbox) -> ApiResult<()> {
    let Some(owner) = telegram_owner(cfg) else {
        return Ok(());
    };
    let binding = telegram_binding(cfg, owner);
    let chat = inbox.chat(owner);
    let target = {
        let c = db.lock().map_err(db_error)?;
        let Some(question) = crate::ui_questions::pending(&c, &chat).map_err(db_error)? else {
            return Ok(());
        };
        let Some(turn) = question["turn_id"].as_str() else {
            return Ok(());
        };
        let Some(item) = question["approval_id"].as_str() else {
            return Ok(());
        };
        let target = handoff::Target {
            turn: turn.into(),
            kind: handoff::TargetKind::Question,
            item: item.into(),
        };
        let from_private_telegram = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_telegram_private_origins WHERE turn=? AND binding=? AND chat=?)",
            params![turn,binding,chat], |r|r.get::<_,bool>(0),
        ).map_err(db_error)?;
        if !from_private_telegram {
            return Ok(());
        }
        target
    };
    let link = handoff::configured_origin()
        .map(|base| handoff::public_link(&base, &chat, &target))
        .unwrap_or_default();
    handoff::origin_delivery(
        &*db.lock().map_err(db_error)?,
        &chat,
        &target,
        &telegram_destination(owner, binding),
        &link,
    )
}

pub(crate) fn handoff_send(
    db: &Database,
    id: &str,
    binding: &str,
    session: &str,
    target: &handoff::Target,
    link: &str,
    follow_up: bool,
) -> ApiResult<handoff::Receipt> {
    let (cfg, chat, current) = telegram_pair(db)?
        .filter(|(_, _, b)| b == binding)
        .ok_or((409, "The Telegram private chat changed.".into()))?;
    let is_question = target.kind == handoff::TargetKind::Question;
    let text = if is_question {
        // Only questions from this same private Telegram chat can include their
        // text. An explicitly handed-off workspace task still sends a link.
        let details = db
            .lock()
            .map_err(db_error)?
                .query_row(
                "SELECT q.question,q.options FROM ui_questions q
                 WHERE q.id=? AND q.turn=? AND q.chat=? AND q.response IS NULL
                 AND (?4 OR EXISTS (SELECT 1 FROM ui_telegram_private_origins o
                     WHERE o.turn=q.turn AND o.chat=q.chat AND o.binding=?5))",
                params![target.item, target.turn, session, link.is_empty(), binding],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(db_error)?;
        if let Some((question, options)) = details {
            let mut prompt = format!("{question}\n");
            for choice in serde_json::from_str::<Vec<String>>(&options).unwrap_or_default() {
                prompt.push_str(&format!("\n• {choice}"));
            }
            telegram_notice(&prompt, TELEGRAM_ANSWER, TELEGRAM_OPTIONAL_WEB_LINK, link)
        } else {
            format!("You can reply to this message with your answer in Telegram.\n\n{TELEGRAM_WEB_QUESTION}\n{link}")
        }
    } else if link.is_empty() {
        if target.kind == handoff::TargetKind::Result {
            let c = db.lock().map_err(db_error)?;
            crate::ui_task_review::exact_saved_turn(&c,session,&target.turn)
                .map_err(db_error)?.and_then(|(_,_,answer,status)| (status == "completed").then_some(answer).flatten())
                .filter(|answer| !answer.trim().is_empty())
                .unwrap_or_else(|| "The result is ready in Kageha.".into())
        } else {
            "This task needs your attention in Kageha.".into()
        }
    } else {
        handoff::notice_body(target, link, follow_up)
            .replacen(handoff::PRIVATE_LINK, TELEGRAM_WEB_LINK, 1)
    };
    let reply_markup = is_question.then(|| json!({
        "force_reply": true,
        "input_field_placeholder": "Reply to Kageha in Telegram"
    }));
    let descriptor = json!({"id":"telegram-handoff","name":"channel_reply","arguments":{"chat_id":&chat,"text":&text}});
    let dispatched = crate::ui_effects::run(
        db,
        id,
        &descriptor,
        &json!({"channel":"telegram","binding":current}),
        || send_telegram_chunks(&cfg, &chat, &text, reply_markup.as_ref(), &AtomicBool::new(false))
            .map_err(|(_, e)| io::Error::other(e)),
    );
    let parent = dispatched.ok().and_then(|v| telegram_receipt_parent(&v, &chat))
        .map(|id| id.to_string());
    if let Some(parent) = parent {
        handoff::observe_reply_parent(
            &*db.lock().map_err(db_error)?,
            id,
            "telegram",
            binding,
            &chat,
            &parent,
        )?;
        Ok(handoff::Receipt {
            state: "sent".into(),
            conversation: Some(chat),
            parent: Some(parent),
        })
    } else {
        Ok(handoff::Receipt {
            state: "uncertain".into(),
            conversation: None,
            parent: None,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TelegramReply {
    Ordinary,
    Handled,
    AwaitingReceipt,
}

fn telegram_private_update(
    db: &Database,
    cfg: &Value,
    inbox: &TelegramInbox,
    update: &Value,
) -> ApiResult<TelegramReply> {
    let message = &update["message"];
    let quoted = &message["reply_to_message"];
    let looks_like_handoff = quoted["text"]
        .as_str()
        .is_some_and(|text| text.lines().any(|line| {
            matches!(
                line,
                handoff::PRIVATE_LINK | TELEGRAM_WEB_LINK | TELEGRAM_OPTIONAL_WEB_LINK
                    | TELEGRAM_WEB_QUESTION | TELEGRAM_ANSWER | TELEGRAM_REVISE
            )
        }));
    let unrecognized = if looks_like_handoff { TelegramReply::Handled } else { TelegramReply::Ordinary };
    let Some(owner) = telegram_owner(cfg).filter(|owner| telegram_private(message, owner)) else {
        return Ok(unrecognized);
    };
    let binding = telegram_binding(cfg, owner);
    {
        let c = db.lock().map_err(db_error)?;
        if !active_revision(&c, "telegram", cfg)? {
            return Ok(TelegramReply::Handled);
        }
        remember_telegram_pair(&c, &binding).map_err(db_error)?;
    }
    let message_id = message["message_id"].as_u64();
    if !quoted.is_object()
        && matches!(message["text"].as_str().map(str::trim), Some("/start" | "/start kageha_pair"))
    {
        if let Some(message_id) = message_id {
            let scope = format!("telegram-start-{}", webui::turn_id(&inbox.bot, &format!("{owner}:{message_id}")));
            let text = "Private Telegram chat linked. Send a message to start a task, or reply to a question or result to continue its task.";
            let effect = json!({"id":"start","name":"channel_reply","arguments":{"to":owner,"text":text}});
            let _ = crate::ui_effects::run(db, &scope, &effect, &json!({}), || {
                let active = {
                    let conn = db.lock().map_err(|_| io::Error::other("Telegram settings are unavailable."))?;
                    active_revision(&conn, "telegram", cfg).map_err(|(_, error)| io::Error::other(error))?
                };
                if !active {
                    return Err(io::Error::other("Telegram settings changed."));
                }
                send(cfg, owner, text, &AtomicBool::new(false)).map_err(|(_, error)| io::Error::other(error))
            });
        }
        return Ok(TelegramReply::Handled);
    }
    let (Some(parent), Some(message_id)) = (
        quoted["message_id"].as_u64(),
        message_id,
    ) else {
        return Ok(unrecognized);
    };
    if !quoted["forward_origin"].is_null()
        || !quoted["forward_date"].is_null()
        || message["is_automatic_forward"] == true
    {
        return Ok(unrecognized);
    }
    let reply = handoff::register_reply(
        db,
        &handoff::Reply {
            channel: "telegram".into(),
            binding: binding.clone(),
            conversation: owner.into(),
            parent: parent.to_string(),
            message: message_id.to_string(),
            text: message["text"].as_str().unwrap_or("").into(),
        },
    )?;
    if let Some(reply) = reply {
        let scope = format!(
            "telegram-handoff-reply-{}",
            webui::turn_id(&binding, &message_id.to_string())
        );
        let effect = json!({"id":"reply","name":"channel_reply","arguments":{"to":owner}});
        let _ = crate::ui_effects::run(db, &scope, &effect, &json!({"binding":binding}), || {
            send(cfg, owner, &reply, &AtomicBool::new(false)).map_err(|(_, e)| io::Error::other(e))
        });
        return Ok(TelegramReply::Handled);
    }
    // A user can quote a Telegram message before its send response reaches the
    // workspace. Leave it on the provider queue until the exact receipt exists.
    if looks_like_handoff && quoted["from"]["is_bot"] == true
        && quoted["date"].as_f64().is_some_and(|date| (-5.0..=15.0).contains(&(store::now()-date))) {
        return Ok(TelegramReply::AwaitingReceipt);
    }
    Ok(unrecognized)
}

fn telegram_receipt_parent(receipt: &Value, destination: &str) -> Option<u64> {
    let result = &receipt["result"];
    result["message_id"].as_u64().filter(|_| receipt["ok"] == true
        && result["chat"]["type"] == "private"
        && result["chat"]["id"].as_u64().is_some_and(|id| id.to_string() == destination))
}

fn telegram_base_url(cfg: &Value) -> &str {
    cfg["base_url"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.telegram.org")
        .trim_end_matches('/')
}

fn telegram_payload(to: &str, text: &str, html: bool, reply_markup: Option<&Value>) -> Value {
    let mut payload = json!({
        "chat_id": to,
        "text": text,
        "link_preview_options": {"is_disabled": true},
    });
    if html {
        payload["parse_mode"] = json!("HTML");
    }
    if let Some(markup) = reply_markup {
        payload["reply_markup"] = markup.clone();
    }
    payload
}

fn send_telegram_chunks(
    cfg: &Value,
    to: &str,
    markdown: &str,
    reply_markup: Option<&Value>,
    cancel: &AtomicBool,
) -> ApiResult<Value> {
    let chunks = kageha_channels::telegram_format::render_chunks(
        markdown,
        kageha_channels::telegram_format::TELEGRAM_MAX_CHARS,
    );
    if chunks.is_empty() {
        return call(cfg, "sendMessage", &telegram_payload(to, markdown, false, reply_markup), cancel);
    }
    let last_idx = chunks.len() - 1;
    let mut receipt = Value::Null;
    for (idx, (html, plain)) in chunks.iter().enumerate() {
        let markup = (idx == last_idx).then_some(reply_markup).flatten();
        receipt = match call(cfg, "sendMessage", &telegram_payload(to, html, true, markup), cancel) {
            Ok(v) => v,
            Err((400, _)) => call(cfg, "sendMessage", &telegram_payload(to, plain, false, markup), cancel)?,
            Err(e) => return Err(e),
        };
    }
    Ok(receipt)
}

fn telegram_notice(body: &str, instruction: &str, link_label: &str, link: &str) -> String {
    let mut out = body.trim_end().to_owned();
    if !instruction.is_empty() {
        out.push_str(&format!("\n\n{instruction}"));
    }
    if !link.is_empty() {
        out.push_str(&format!("\n\n{link_label}\n{link}"));
    }
    out
}

fn telegram_artifact_route(filename: &str, mime: &str) -> Option<(&'static str, &'static str)> {
    let lower = filename.to_ascii_lowercase();
    if mime == "image/gif" || lower.ends_with(".gif") {
        Some(("sendAnimation", "animation"))
    } else if mime.starts_with("image/") || [".png", ".jpg", ".jpeg", ".webp"].iter().any(|e| lower.ends_with(e)) {
        Some(("sendPhoto", "photo"))
    } else if mime.starts_with("video/") || [".mp4", ".mov", ".m4v", ".webm"].iter().any(|e| lower.ends_with(e)) {
        Some(("sendVideo", "video"))
    } else if mime.starts_with("audio/") || [".mp3", ".wav", ".ogg", ".m4a"].iter().any(|e| lower.ends_with(e)) {
        Some(("sendAudio", "audio"))
    } else if [".pdf", ".docx", ".xlsx", ".pptx", ".csv", ".zip"].iter().any(|e| lower.ends_with(e)) {
        Some(("sendDocument", "document"))
    } else {
        None
    }
}

fn build_telegram_multipart(
    boundary: &str,
    chat_id: &str,
    field: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> Vec<u8> {
    let safe_name = filename.replace(['"', '\r', '\n', '\\'], "_");
    let content_type = if mime.is_empty() || mime.contains(['\r', '\n']) {
        "application/octet-stream"
    } else {
        mime
    };
    let mut body = Vec::with_capacity(bytes.len() + 256);
    body.extend_from_slice(format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"chat_id\"\r\n\r\n{chat_id}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{safe_name}\"\r\n\
         Content-Type: {content_type}\r\n\r\n"
    ).as_bytes());
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

fn send_telegram_file(
    cfg: &Value,
    to: &str,
    method: &str,
    field: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> ApiResult<Value> {
    let secret = cfg["secret"].as_str().unwrap_or("");
    if secret.is_empty() {
        return Err((403, "Channel credential is revoked or unavailable".into()));
    }
    let url = format!("{}/bot{secret}/{method}", telegram_base_url(cfg));
    if !url.starts_with("https://") {
        return Err((400, "Channel credentials require HTTPS".into()));
    }
    let boundary = format!("kageha-tg-{}", uuid::Uuid::new_v4().simple());
    let body = build_telegram_multipart(&boundary, to, field, filename, mime, bytes);
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| (500, e.to_string()))?;
    let resp = client
        .post(&url)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .body(body)
        .send()
        .map_err(|e| (502, format!("Telegram {method} failed: {e}")))?;
    let status = resp.status();
    let val: Value = resp.json().unwrap_or(Value::Null);
    if !status.is_success() || val["ok"] == false {
        return Err((502, format!("Telegram {method} rejected attachment ({status})")));
    }
    Ok(val)
}

fn deliver_telegram_artifacts(
    db: &Database,
    cfg: &Value,
    run: &kageha_runtime::lifecycle::RunSpec,
    destination: &str,
    revision: &Value,
) {
    const MAX_TELEGRAM_FILE_BYTES: i64 = 45 * 1024 * 1024;
    let artifacts: Vec<(String, String, String)> = {
        let Ok(c) = db.lock() else { return };
        let Ok(mut stmt) = c.prepare(
            "SELECT a.path, u.filename, u.mime FROM ui_turn_artifacts a
             JOIN ui_uploads u ON u.chat_id = a.chat_id AND u.path = a.path
             WHERE a.chat_id = ?1 AND a.turn_id = ?2 AND u.size > 0 AND u.size <= ?3
             ORDER BY a.rowid ASC LIMIT 5",
        ) else {
            return;
        };
        let Ok(rows) = stmt.query_map(params![run.session, run.turn, MAX_TELEGRAM_FILE_BYTES], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        }) else {
            return;
        };
        rows.filter_map(Result::ok).collect()
    };
    for (idx, (path, filename, mime)) in artifacts.into_iter().enumerate() {
        let Some((method, field)) = telegram_artifact_route(&filename, &mime) else {
            continue;
        };
        let Ok((disk_path, _)) = crate::ui_uploads::pinned(db, &run.session, &path) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&disk_path) else {
            continue;
        };
        if bytes.is_empty() || bytes.len() > MAX_TELEGRAM_FILE_BYTES as usize {
            continue;
        }
        let descriptor = json!({
            "id": format!("channel-media-{idx}"),
            "name": "channel_media",
            "arguments": {"to": destination, "path": path, "method": method}
        });
        let _ = crate::ui_effects::run(
            db,
            &run.turn,
            &descriptor,
            &json!({"channel": "telegram", "revision": revision}),
            || {
                send_telegram_file(cfg, destination, method, field, &filename, &mime, &bytes)
                    .map_err(|(_, e)| io::Error::other(e))
            },
        );
    }
}

fn spawn_telegram_typing(db: Database, cfg: Value, destination: String, chat: String, request: String) {
    std::thread::spawn(move || {
        let payload = json!({"chat_id": destination, "action": "typing"});
        let cancel = AtomicBool::new(false);
        for _ in 0..150 {
            if call(&cfg, "sendChatAction", &payload, &cancel).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_secs(4));
            let still_running = db
                .lock()
                .ok()
                .and_then(|c| {
                    c.query_row(
                        "SELECT status='running' FROM native_chat_turns WHERE chat_id=? AND request_id=?",
                        params![chat, request],
                        |r| r.get::<_, bool>(0),
                    )
                    .ok()
                })
                .unwrap_or(false);
            if !still_running {
                break;
            }
        }
    });
}

fn download_telegram_inbound_media(db: &Database, cfg: &Value, chat: &str, message: &Value) -> Vec<String> {
    let mut specs: Vec<(&str, String)> = Vec::new();
    if let Some(fid) = message["photo"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|p| p["file_id"].as_str())
    {
        specs.push((fid, "telegram-photo.jpg".into()));
    }
    for (key, fallback) in [
        ("document", "telegram-file"),
        ("video", "telegram-video.mp4"),
        ("audio", "telegram-audio.mp3"),
        ("voice", "telegram-voice.ogg"),
    ] {
        if let Some(fid) = message[key]["file_id"].as_str() {
            let name = message[key]["file_name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(fallback)
                .to_owned();
            specs.push((fid, name));
        }
    }
    if specs.is_empty() {
        return Vec::new();
    }
    let secret = cfg["secret"].as_str().unwrap_or("");
    let base = telegram_base_url(cfg);
    if secret.is_empty() || !base.starts_with("https://") {
        return Vec::new();
    }
    let Ok(client) = reqwest::blocking::Client::builder().timeout(Duration::from_secs(20)).build() else {
        return Vec::new();
    };
    let cancel = AtomicBool::new(false);
    let mut saved = Vec::new();
    for (file_id, fallback_name) in specs.into_iter().take(4) {
        let Ok(info) = call(cfg, "getFile", &json!({"file_id": file_id}), &cancel) else {
            continue;
        };
        let Some(remote_path) = info["result"]["file_path"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let filename = if fallback_name.starts_with("telegram-") {
            remote_path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(&fallback_name).to_owned()
        } else {
            fallback_name
        };
        let file_url = format!("{base}/file/bot{secret}/{remote_path}");
        let Ok(resp) = client.get(&file_url).send() else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let mut bytes = Vec::new();
        use std::io::Read as _;
        if resp.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes).is_err()
            || bytes.is_empty()
            || bytes.len() > 16 * 1024 * 1024
        {
            continue;
        }
        if let Ok(path) = crate::ui_uploads::email_input(db, chat, &filename, &bytes) {
            saved.push(path);
        }
    }
    saved
}

fn send(cfg: &Value, to: &str, text: &str, cancel: &AtomicBool) -> ApiResult<Value> {
    if to.is_empty() || to.len() > 256 || text.len() > 65536 {
        return Err((400, "Invalid channel destination or message".into()));
    }
    if native_telegram(cfg) {
        send_telegram_chunks(cfg, to, text, None, cancel)
    } else {
        call(cfg, "send", &json!({"to":to,"text":text}), cancel)
    }
}

pub(crate) fn handle(mut request: Request, db: &Database) -> io::Result<()> {
    let url = request.url().to_owned();
    let path = url.split('?').next().unwrap_or("");
    let method = request.method().clone();
    let payload = if matches!(method, Method::Put | Method::Post | Method::Delete) {
        webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))
    } else {
        Ok(json!({}))
    };
    let result = payload.and_then(|p| operation(db, path, &url, &method, p));
    handoff::respond(request, result)
}
fn operation(
    db: &Database,
    path: &str,
    url: &str,
    method: &Method,
    payload: Value,
) -> ApiResult<Value> {
    if path == "/api/channels" && method == &Method::Get {
        let mut out = Vec::new();
        let personal_configured = crate::ui_tools::personal_gateway().is_some();
        let personal = if personal_configured {
            handoff::personal_channels().ok()
        } else {
            None
        };
        for (id, name) in CHANNELS {
            let fields = if id == "telegram" {
                vec![
                    field("bot_token", "Bot token", true, false),
                    field("allowed_users", "Allowed sender IDs", false, false),
                ]
            } else {
                vec![
                    field("base_url", "Native channel gateway URL", false, true),
                    field("token", "Gateway access token", true, false),
                    field("allowed_users", "Allowed sender IDs", false, false),
                ]
            };
            let tagline = if id == "telegram" {
                "Native Bot API transport"
            } else {
                "HTTP gateway transport; configure a gateway to connect this service"
            };
            let personal_linked = if id == "imessage" {
                personal.as_ref().map(|channels| {
                    channels.destinations.iter().any(|destination| destination.channel == id)
                })
            } else {
                Some(false)
            };
            let mut ch = json!({
                "id": id,
                "name": name,
                "tagline": tagline,
                "fields": fields,
                "supports_qr": false,
                "personal_linked": personal_linked,
                "supports_check": true,
                "status": status(db, id)?
            });
            if !personal_configured {
                ch.as_object_mut().unwrap().remove("personal_linked");
            }
            out.push(ch);
        }
        return Ok(json!({"channels": out}));
    }
    let rest = path
        .strip_prefix("/api/channels/")
        .ok_or((404, "Channel not found".into()))?;
    let (id, action) = rest.split_once('/').unwrap_or((rest, ""));
    if !matches!(id, "telegram" | "imessage" | "phone") {
        return Err((404, "Channel not found".into()));
    }
    if method == &Method::Get && action.is_empty() {
        return status(db, id);
    }
    if method == &Method::Delete && action.is_empty() {
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        let prior = config_from_connection(&tx, id)?;
        require_settings_revision(&payload, &prior)?;
        if id == "telegram" {
            reset_telegram_link(&tx, &prior)?;
        }
        gateway_inbox::forget(&tx, id).map_err(db_error)?;
        crate::ui_credentials::delete(&tx,&format!("channel:{id}"))?;
        tx.execute(
            "DELETE FROM ui_documents WHERE kind=? AND id=?",
            params![KIND, id],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        drop(c);
        return status(db, id);
    }
    if method == &Method::Put && action.is_empty() {
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        let prior = config_from_connection(&tx, id)?;
        require_settings_revision(&payload, &prior)?;
        let mut cfg = prior.clone();
        cfg.as_object_mut().unwrap().remove("secret");
        let token = payload["bot_token"]
            .as_str()
            .or_else(|| payload["token"].as_str())
            .unwrap_or("");
        for (key, value) in payload
            .as_object()
            .ok_or((400, "Invalid channel settings".into()))?
        {
            if !matches!(
                key.as_str(),
                "bot_token" | "token" | "secret" | "configured" | "connected" | "listener_running" | "expected_revision" | "revision" | "bot_username" | TELEGRAM_ROUTE
            ) {
                cfg[key] = value.clone();
            }
        }
        if id != "telegram" {
            native_io::valid_url(store::text(&cfg, "base_url", 2048)?)
                .map_err(|_| (400, "A valid channel gateway URL is required".into()))?;
            cfg["protocol"] = json!("gateway");
        }
        if cfg["allow_all_users"] != true
            && cfg["allowed_users"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err((
                400,
                "Specify allowed sender IDs; channels deny unknown senders by default".into(),
            ));
        }
        cfg["id"] = json!(id);
        cfg["enabled"] = payload.get("enabled").cloned().unwrap_or(json!(true));
        if id == "telegram" {
            let mut saved = prior.clone();
            saved.as_object_mut().unwrap().remove("secret");
            if cfg == saved && prior["secret"].as_str().is_some_and(|secret| !secret.is_empty() && (token.is_empty() || secret == token)) {
                tx.commit().map_err(db_error)?;
                drop(c);
                return status(db, id);
            }
            save_telegram_route(&tx, &prior, &mut cfg, token)?;
        }
        gateway_inbox::update_settings(&tx, id, &prior, &cfg, token).map_err(db_error)?;
        if !token.is_empty() {
            ui_settings::save_secret(&tx, &format!("channel:{id}"), token)?;
        }
        if ui_settings::secret(&tx, &format!("channel:{id}")).unwrap_or_default().is_empty() {
            return Err((400, "A channel credential is required".into()));
        }
        store::put(&tx, KIND, id, cfg).map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        drop(c);
        return status(db, id);
    }
    let cfg = config(db, id)?;
    if cfg["enabled"] != true {
        return Err((409, "Configure and enable this channel first".into()));
    }
    match (action, method) {
        ("check", &Method::Post) => {
            if native_telegram(&cfg) {
                return check_telegram(db, &cfg);
            }
            let result = call(
                &cfg,
                if id == "telegram" { "getMe" } else { "health" },
                &json!({}),
                &AtomicBool::new(false),
            );
            let state = status(db, id)?;
            if state["revision"] != cfg["revision"] {
                return Err((409, "Channel settings changed. Test the saved connection again.".into()));
            }
            let detail = match state["live_status"].as_str() {
                Some("connected") => "Gateway reached and inbox connected.",
                Some("error") => "Gateway reached. The inbox check is failing.",
                _ => "Gateway reached. Waiting for the inbox check.",
            };
            Ok(json!({"ok":true,"detail":detail,"result":result?,"status":state}))
        }
        ("calls", &Method::Get) => call(&cfg, "calls", &json!({}), &AtomicBool::new(false)),
        ("calls", &Method::Post) => call(&cfg, "calls", &payload, &AtomicBool::new(false)),
        ("stream", &Method::Post) => call(&cfg, "stream", &payload, &AtomicBool::new(false)),
        ("interrupt", &Method::Post) => call(&cfg, "interrupt", &payload, &AtomicBool::new(false)),
        ("hold", &Method::Post) => call(&cfg, "hold", &payload, &AtomicBool::new(false)),
        ("bridge", &Method::Post) => call(&cfg, "bridge", &payload, &AtomicBool::new(false)),
        ("status", &Method::Get) => call(
            &cfg,
            "status",
            &json!({"call_ref":webui::query(url,"call_ref")}),
            &AtomicBool::new(false),
        ),
        ("terminate", &Method::Post) => call(&cfg, "terminate", &payload, &AtomicBool::new(false)),
        ("transcript", &Method::Get) => call(
            &cfg,
            "transcript",
            &json!({"call_ref":webui::query(url,"call_ref")}),
            &AtomicBool::new(false),
        ),
        _ => Err((404, "Channel operation not supported".into())),
    }
}
pub(crate) fn start(db: Database, workspace: &Path) {
    for (id, _) in CHANNELS {
        let (db, workspace) = (db.clone(), workspace.to_owned());
        std::thread::spawn(move || loop {
            if let Ok(cfg) = config(&db, id) {
                if cfg["enabled"] == true {
                    let result = poll(&db, &workspace, id, &cfg);
                    if let Ok(c) = db.lock() {
                        let _ = c.execute(
                            "INSERT INTO ui_channel_state(id,connected,error,observed)
                             SELECT ?1,?2,?3,?4 WHERE EXISTS(
                               SELECT 1 FROM ui_documents WHERE kind='channel' AND id=?1 AND revision=?5
                             )
                             ON CONFLICT(id) DO UPDATE SET connected=excluded.connected,error=excluded.error,observed=excluded.observed",
                            params![id, result.is_ok(), result.err().map(|(_,e)|e).unwrap_or_default(), store::now(), cfg["revision"].as_i64()],
                        );
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
    }
}
fn poll(db: &Database, workspace: &Path, id: &str, cfg: &Value) -> ApiResult<()> {
    let (inbox, gateway) = {
        let mut c = db.lock().map_err(db_error)?;
        if !active_revision(&c, id, cfg)? {
            return Ok(());
        }
        if native_telegram(cfg) {
            let tx = c.transaction().map_err(db_error)?;
            let inbox = TelegramInbox::open(&tx, cfg)?;
            tx.commit().map_err(db_error)?;
            (Some(inbox), None)
        } else {
            let gateway = GatewayInbox::open(&c, id).map_err(db_error)?;
            (None, Some(gateway))
        }
    };
    let telegram = inbox.is_some();
    if let Some(inbox) = &inbox { telegram_waiting_question(db, cfg, inbox)?; }
    let batch_size = if telegram { 100 } else { 24 };
    // Use when the poll started so time spent processing its updates does not
    // extend the lifetime of an old cursor.
    let polled_at = store::now();
    let offset = inbox.as_ref().map(|inbox| json!(inbox.offset))
        .or_else(|| gateway.as_ref().map(|gateway| json!(gateway.offset)))
        .unwrap_or(json!(0));
    let response = call(
        cfg,
        if telegram { "getUpdates" } else { "updates" },
        &json!({"offset":offset,"timeout":0,"limit":if telegram {100} else {20}}),
        &AtomicBool::new(false),
    )?;
    let rows = response.get(if telegram { "result" } else { "updates" })
        .and_then(Value::as_array).cloned().ok_or((502, "Invalid channel updates".into()))?;
    // A queued chat message may be waiting for the very answer that comes
    // after it. Record exact replies first and keep the provider offset in
    // order so an earlier ordinary message stays available for admission.
    let mut handled_quotes = HashSet::new();
    let mut wait_for_receipt = None;
    if let Some(inbox) = &inbox {
        for (index, update) in rows.iter().take(batch_size).enumerate() {
            if update["message"]["reply_to_message"].is_object() {
                match telegram_private_update(db, cfg, inbox, update)? {
                    TelegramReply::Handled => { handled_quotes.insert(index); }
                    TelegramReply::AwaitingReceipt => { wait_for_receipt.get_or_insert(index); }
                    TelegramReply::Ordinary => {}
                }
            }
        }
    }
    for (index, update) in rows.iter().take(batch_size).enumerate() {
        if wait_for_receipt == Some(index) { break; }
        let number = update["update_id"]
            .as_u64()
            .ok_or((502, "Channel update needs a numeric update_id".into()))?;
        let sender = if telegram {
            update["message"]["from"]["id"].to_string()
        } else {
            update["sender"].as_str().unwrap_or("").into()
        };
        let destination = if telegram {
            update["message"]["chat"]["id"].to_string()
        } else {
            update["destination"].as_str().unwrap_or(&sender).into()
        };
        let raw_text = if telegram {
            update["message"]["text"]
                .as_str()
                .or_else(|| update["message"]["caption"].as_str())
                .unwrap_or("")
        } else {
            update["text"].as_str().unwrap_or("")
        };
        if let Some(inbox) = &inbox {
            if handled_quotes.contains(&index)
                || (!update["message"]["reply_to_message"].is_object()
                    && telegram_private_update(db, cfg, inbox, update)? == TelegramReply::Handled)
            {
                let c = db.lock().map_err(db_error)?;
                if !active_revision(&c, id, cfg)? {
                    return Ok(());
                }
                inbox.advance(&c, number, polled_at)?;
                continue;
            }
        }
        let (request, chat) = if let Some(inbox) = &inbox {
            (inbox.request(number), inbox.chat(&destination))
        } else {
            let gateway = gateway.as_ref().ok_or((500, "Gateway inbox is unavailable".into()))?;
            (format!("channel-{id}-{number}"), gateway.chat(id, &destination))
        };
        let allowed_update = allowed(cfg, &sender);
        let inbound_uploads = if telegram && allowed_update {
            download_telegram_inbound_media(db, cfg, &chat, &update["message"])
        } else {
            Vec::new()
        };
        let text = if !raw_text.trim().is_empty() {
            raw_text.to_owned()
        } else if !inbound_uploads.is_empty() {
            "Attached file(s) from Telegram.".to_owned()
        } else {
            String::new()
        };
        let text = text.as_str();
        let turn = webui::turn_id(&chat, &request);
        let mut admitted = false;
        let mut messages = Vec::new();
        {
            let mut c = db.lock().map_err(db_error)?;
            let tx = c.transaction().map_err(db_error)?;
            if !active_revision(&tx, id, cfg)? {
                return Ok(());
            }
            let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=? AND request_id=?)",params![chat,request],|r|r.get(0)).map_err(db_error)?;
            let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=? AND status='running')",[&chat],|r|r.get(0)).map_err(db_error)?;
            if allowed_update && !text.trim().is_empty() && text.len() <= 65536 && !exists {
                let count: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM native_chat_turns WHERE status='running'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(db_error)?;
                if busy || count >= 32 || crate::ui_questions::pending(&tx, &chat).map_err(db_error)?.is_some() {
                    return Ok(());
                }
                let persona = db.profiles.get(cfg["agent_id"].as_str().unwrap_or("main"))
                    .map_err(db_error)?.map(|p|p.body().clone())
                    .ok_or((409, "Channel agent not found".into()))?;
                tx.execute("INSERT OR IGNORE INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,?,?)",params![chat,format!("{id}: {destination}"),store::now(),store::now()]).map_err(db_error)?;
                let rows = handoff::query_rows(&tx,
                    "SELECT message,COALESCE(answer,'The earlier run was interrupted; inspect current state before repeating it.') FROM (SELECT sequence,message,answer FROM native_chat_turns WHERE chat_id=? ORDER BY sequence DESC LIMIT 16) ORDER BY sequence",
                    [&chat], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )?;
                for (prompt, answer) in rows {
                    messages.push(json!({"role":"user","content":prompt}));
                    messages.push(json!({"role":"assistant","content":answer}));
                }
                messages.push(json!({"role":"user","content":text}));
                tx.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'running')",params![chat,request,text]).map_err(db_error)?;
                let knowledge_scope=crate::ui_knowledge::resolve_connection(&tx,workspace,&persona,&Value::Null).map_err(db_error)?;
                let mut configuration = json!({"agent_id":persona["id"],"persona":persona,"knowledge_scope":knowledge_scope,"agent_mode":"normal","depth":0});
                crate::ui_persistence::admit(&tx, &turn, &mut configuration).map_err(db_error)?;
                tx.execute("INSERT INTO ui_run_specs VALUES (?,?,?)",params![chat,request,configuration.to_string()]).map_err(db_error)?;
                tx.execute(
                    "INSERT INTO ui_turn_uploads VALUES (?,?,?)",
                    params![chat, request, json!(inbound_uploads).to_string()],
                )
                .map_err(db_error)?;
                let mut run = crate::runtime_host::spec(
                    workspace,
                    &chat,
                    &request,
                    &turn,
                    persona["id"].as_str().unwrap_or("main"),
                    text,
                    0,
                    None,
                    None,
                    messages.clone(),
                    configuration,
                    128,
                );
                run.input["delivery"] =
                    json!({"id":cfg["id"],"revision":cfg["revision"],"destination":destination});
                if let Some(owner) = telegram_owner(cfg).filter(|owner| telegram && telegram_private(&update["message"],owner)) {
                    tx.execute("INSERT OR IGNORE INTO ui_telegram_private_origins VALUES (?,?,?)",
                        params![turn,telegram_binding(cfg,owner),chat]).map_err(db_error)?;
                }
                crate::runtime_host::prepare(&tx, &run).map_err(db_error)?;
                admitted = true;
            }
            if let Some(inbox) = &inbox {
                inbox.advance(&tx, number, polled_at)?;
            } else if let Some(gateway) = &gateway {
                gateway.advance(&tx, id, number)?;
            }
            tx.commit().map_err(db_error)?;
        }
        if admitted {
            if telegram {
                spawn_telegram_typing(db.clone(), cfg.clone(), destination.clone(), chat.clone(), request.clone());
            }
            let runtime = crate::runtime_host::get(db)?;
            runtime.submit(&turn)?;
            runtime.start()?;
        }
    }
    Ok(())
}

pub(crate) fn inherit_telegram_origin(
    db: &Connection,
    chat: &str,
    source: &str,
    successor: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO ui_telegram_private_origins(turn,binding,chat)
         SELECT ?,binding,chat FROM ui_telegram_private_origins WHERE turn=? AND chat=?",
        params![successor, source, chat],
    )?;
    Ok(())
}

pub(crate) fn deliver_run(
    db: &Database,
    run: &kageha_runtime::lifecycle::RunSpec,
    cancel: &AtomicBool,
) -> ApiResult<()> {
    let delivery = &run.input["delivery"];
    if delivery.is_null() {
        return Ok(());
    }
    let id = delivery["id"].as_str().unwrap_or("");
    let destination = delivery["destination"].as_str().unwrap_or("");
    let (cfg, private_telegram) = {
        let c = db.lock().map_err(db_error)?;
        let cfg = config_from_connection(&c, id)?;
        let origin: Option<String> = if id == "telegram" {
            c.query_row(
                "SELECT binding FROM ui_telegram_private_origins WHERE turn=? AND chat=?",
                params![run.turn, run.session], |row| row.get(0),
            ).optional().map_err(db_error)?
        } else {
            None
        };
        let current = if let Some(binding) = &origin {
            let state = channel_observation(&c, id)?;
            telegram_owner(&cfg).is_some_and(|owner| owner == destination && telegram_binding(&cfg, owner) == *binding)
                && telegram_pair_matches(state.as_ref(), binding)
        } else {
            cfg["enabled"] == true && cfg["revision"] == delivery["revision"]
        };
        if !current {
            return Err((409, "Channel changed before reply delivery".into()));
        }
        (cfg, origin.is_some())
    };
    let row: Option<(String, String)> = {
        let c = db.lock().map_err(db_error)?;
        c.query_row(
            "SELECT status,result FROM ui_runtime_results WHERE turn=?",
            [&run.turn],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?
    };
    let Some((status, result)) = row else {
        return Err((409, "Model reply receipt missing".into()));
    };
    if status != "completed" {
        return Ok(());
    }
    let result: Value = serde_json::from_str(&result).map_err(db_error)?;
    let answer = result["message"].as_str().unwrap_or("");
    let mut answer = answer.to_owned();
    if private_telegram {
        let target = handoff::Target {turn:run.turn.clone(),kind:handoff::TargetKind::Result,item:String::new()};
        let link = handoff::configured_origin().map(|base| handoff::public_link(&base,&run.session,&target)).unwrap_or_default();
        if answer.trim().is_empty() { answer = "The result is ready in Kageha.".into(); }
        if !link.is_empty() {
            answer = telegram_notice(&answer, "", TELEGRAM_WEB_LINK, &link);
        }
    }
    let call = json!({"id":"channel-reply","name":"channel_reply","arguments":{"to":destination,"text":answer}});
    crate::ui_effects::run(
        db,
        &run.turn,
        &call,
        &json!({"channel":cfg["id"],"revision":delivery["revision"]}),
        || {
            send(&cfg, destination, &answer, cancel).map_err(|(_, e)| io::Error::other(e))
        },
    )
    .map_err(|e| (500, e.to_string()))?;
    if native_telegram(&cfg) {
        deliver_telegram_artifacts(db, &cfg, run, destination, &delivery["revision"]);
    }
    Ok(())
}

pub(crate) fn publish_telegram_reply(
    c: &rusqlite::Connection,
    run: &kageha_runtime::lifecycle::RunSpec,
    receipt: &Value,
) -> ApiResult<()> {
    let destination = run.input["delivery"]["destination"].as_str().unwrap_or("");
    let result = &receipt["result"];
    let Some(parent) = telegram_receipt_parent(receipt, destination) else { return Ok(()) };
    let binding: Option<String> = c.query_row(
        "SELECT binding FROM ui_telegram_private_origins WHERE turn=? AND chat=?",
        params![run.turn,run.session], |row|row.get(0),
    ).optional().map_err(db_error)?;
    let Some(binding) = binding else { return Ok(()) };
    let target = handoff::Target {turn:run.turn.clone(),kind:handoff::TargetKind::Result,item:String::new()};
    let link = handoff::configured_origin().map(|base| handoff::public_link(&base,&run.session,&target))
        .filter(|link| result["text"].as_str().is_some_and(|text| text.ends_with(link))).unwrap_or_default();
    let id = format!("telegram-origin-{}",run.turn);
    let dest = telegram_destination(destination,binding);
    handoff::record_origin_output(c,&id,&run.session,&target,&dest,&link)?;
    handoff::observe_reply_parent(c,&id,"telegram",&dest.binding,destination,&parent.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_saved_telegram_route_keeps_existing_receipts_within_its_scope() {
        let db = Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        initialize(&db).unwrap();
        let old = json!({"id":"telegram","enabled":true,"secret":"90001:original","allowed_users":"123","revision":8});
        let original = telegram_binding(&old, "123");
        remember_telegram_pair(&db, &original).unwrap();
        let mut saved = json!({"id":"telegram","enabled":true,"base_url":"https://api.telegram.org/","allowed_users":" 123 ; ","revision":9});
        save_telegram_route(&db, &old, &mut saved, "90001:renewed").unwrap();
        saved["secret"] = json!("90001:renewed");
        assert_eq!(telegram_binding(&saved, "123"), original);
        assert!(telegram_pair_matches(channel_observation(&db, "telegram").unwrap().as_ref(), &original));

        let mut replaced = saved.clone();
        replaced.as_object_mut().unwrap().remove("secret");
        save_telegram_route(&db, &saved, &mut replaced, "90002:new").unwrap();
        replaced["secret"] = json!("90002:new");
        assert_ne!(telegram_binding(&replaced, "123"), original);
        assert!(!telegram_pair_matches(channel_observation(&db, "telegram").unwrap().as_ref(), &original));
    }

    #[test]
    fn an_existing_telegram_bot_keeps_its_cursor_and_original_chats() {
        let db = Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        initialize(&db).unwrap();
        store::put(&db, "channel-offset", "telegram", json!({"offset":42})).unwrap();
        let old = json!({"id":"telegram","enabled":true,"secret":"90001:original"});
        reset_telegram_link(&db, &old).unwrap();
        assert!(store::get(&db, "channel-offset", "telegram").unwrap().is_none());
        db.execute_batch("ALTER TABLE ui_telegram_inboxes ADD COLUMN legacy_chats INTEGER NOT NULL DEFAULT 0;
            UPDATE ui_telegram_inboxes SET legacy_chats=namespace IS NULL;
            ALTER TABLE ui_telegram_inboxes DROP COLUMN namespace;").unwrap();
        initialize(&db).unwrap();

        let renewed = TelegramInbox::open(&db, &json!({"secret":"90001:renewed"})).unwrap();
        assert_eq!(renewed.offset, 0);
        let saved: u64 = db.query_row(
            "SELECT offset FROM ui_telegram_inboxes WHERE bot=?",
            [&renewed.bot],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(saved, 42);
        assert_eq!(renewed.chat("123"), format!("ch-{}", &webui::turn_id("telegram", "123")[..24]));

        let replacement = TelegramInbox::open(&db, &json!({"secret":"90002:original"})).unwrap();
        assert_eq!(replacement.offset, 0);
        assert_ne!(replacement.chat("123"), renewed.chat("123"));
        replacement.advance(&db, 3, store::now()).unwrap();
        replacement.advance(&db, 2, store::now()).unwrap();
        assert_eq!(TelegramInbox::open(&db, &json!({"secret":"90002:renewed"})).unwrap().offset, 4);
        assert_eq!(TelegramInbox::open(&db, &old).unwrap().offset, 0);
    }

    #[test]
    fn sender_allowlist_is_not_a_substring_match() {
        let cfg = json!({"allowed_users":"123, 456"});
        assert!(allowed(&cfg, "123"));
        assert!(!allowed(&cfg, "23"));
        assert!(!allowed(&cfg, ""));
        assert!(!allowed(&json!({}), "123"));
    }

    #[test]
    fn telegram_media_routing_and_multipart_encoding() {
        assert_eq!(telegram_artifact_route("clip.mp4", "video/mp4"), Some(("sendVideo", "video")));
        assert_eq!(telegram_artifact_route("art.png", "image/png"), Some(("sendPhoto", "photo")));
        assert_eq!(telegram_artifact_route("loop.gif", "image/gif"), Some(("sendAnimation", "animation")));
        assert_eq!(telegram_artifact_route("voice.wav", "audio/wav"), Some(("sendAudio", "audio")));
        assert_eq!(telegram_artifact_route("brief.pdf", "application/pdf"), Some(("sendDocument", "document")));
        assert_eq!(telegram_artifact_route("script.py", "text/x-python"), None);

        let body = build_telegram_multipart("b1", "12345", "video", "clip.mp4", "video/mp4", b"MP4DATA");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"chat_id\"\r\n\r\n12345"));
        assert!(text.contains("name=\"video\"; filename=\"clip.mp4\""));
        assert!(text.contains("Content-Type: video/mp4\r\n\r\nMP4DATA"));
    }
}
#[cfg(test)]mod credential_tests {use super::*;#[test]fn missing_channel_keys_are_blocked_before_network_dispatch(){let error=call(&json!({"id":"telegram","base_url":"https://example.test","secret":""}),"sendMessage",&json!({"text":"must not dispatch"}),&AtomicBool::new(false)).unwrap_err();assert_eq!(error.0,403);}}
