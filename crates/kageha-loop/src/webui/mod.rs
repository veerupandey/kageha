//! Existing React WebUI contract backed by the native Rust turn.
use crate::{native_chat, server};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use crate::http::{Header, Method, Request, Response};

pub(crate) type Database = Arc<crate::agent_host::DatabaseState>;
pub(crate) type Controls = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

struct PendingAdmission {
    db: Database,
    chat: String,
    request: String,
}

impl Drop for PendingAdmission {
    fn drop(&mut self) {
        if let Ok(db) = self.db.lock() {
            let _ = db.execute(
                "UPDATE ui_pending_admissions SET interrupted=1
                 WHERE chat_id=? AND request_id=? AND interrupted=0 AND effect_state IS NOT NULL",
                params![self.chat, self.request],
            );
            let _ = db.execute(
                "DELETE FROM ui_pending_admissions
                 WHERE chat_id=? AND request_id=? AND interrupted=0 AND effect_state IS NULL",
                params![self.chat, self.request],
            );
        }
    }
}

pub(crate) fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    crate::ui_store::initialize(db)?;
    crate::docker_desktop::initialize(db)?;
    crate::ui_credentials::initialize(db).map_err(|(_,message)|rusqlite::Error::InvalidParameterName(message))?;
    crate::runtime_host::initialize(db)?;
    crate::ui_legacy::initialize(db)?;
    crate::ui_settings::initialize(db)?;
    crate::native_media::initialize(db)?;
    crate::native_channels::initialize(db)?;
    crate::ui_channel_handoff::initialize(db)?;
    crate::ui_schedules::initialize(db)?;
    crate::ui_usage_allowance::initialize(db)?;
    crate::ui_email::initialize(db)?;
    crate::ui_agents::initialize(db)?;
    crate::ui_team_log::initialize(db)?;
    crate::ui_persistence::initialize(db)?;
    crate::ui_jobs::initialize(db)?;
    crate::ui_handoff::initialize(db)?;
    crate::ui_uploads::initialize(db)?;
    crate::ui_workspace::initialize(db)?;
    crate::ui_shell::initialize(db)?;
    crate::ui_read_cache::initialize(db)?;
    crate::web_browser::initialize(db)?;
    crate::ui_approvals::initialize(db)?;
    crate::ui_questions::initialize(db)?;
    crate::ui_preview::initialize(db)?;
    crate::ui_canvas::initialize(db)?;
    crate::ui_surfaces::initialize(db)?;
    crate::ui_triggers::initialize(db)?;
    crate::browser_user_session::initialize(db)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_run_specs(chat_id TEXT NOT NULL,request_id TEXT NOT NULL,spec TEXT NOT NULL,PRIMARY KEY(chat_id,request_id));
         CREATE TABLE IF NOT EXISTS ui_request_admissions(chat_id TEXT NOT NULL,request_id TEXT NOT NULL,fingerprint TEXT NOT NULL,admission_cursor INTEGER NOT NULL DEFAULT 0,pre_effect_state TEXT,created_at REAL NOT NULL,PRIMARY KEY(chat_id,request_id));
         CREATE TABLE IF NOT EXISTS ui_pending_admissions(chat_id TEXT NOT NULL,request_id TEXT NOT NULL,interrupted INTEGER NOT NULL DEFAULT 0,effect_state TEXT,PRIMARY KEY(chat_id,request_id));
         UPDATE ui_pending_admissions SET interrupted=1 WHERE interrupted=0;
         CREATE TABLE IF NOT EXISTS ui_sessions(id TEXT PRIMARY KEY,title TEXT,
             created_at REAL NOT NULL,updated_at REAL NOT NULL);
         CREATE TABLE IF NOT EXISTS ui_session_flags(chat_id TEXT PRIMARY KEY,pinned INTEGER NOT NULL DEFAULT 0,
             archived INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS ui_events(sequence INTEGER PRIMARY KEY AUTOINCREMENT,
             chat_id TEXT NOT NULL,turn_id TEXT NOT NULL,event TEXT NOT NULL,payload TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS ui_turn_events ON ui_events(chat_id,turn_id,sequence);
         CREATE INDEX IF NOT EXISTS ui_sessions_updated ON ui_sessions(updated_at DESC,id);
         CREATE INDEX IF NOT EXISTS gmail_pending ON ui_documents(kind,id)
             WHERE kind='gmail-reviewed-send' AND CASE WHEN json_valid(body)
             THEN json_extract(body,'$.status') IN ('pending_review','unverified','dispatching') ELSE 1 END;
         CREATE INDEX IF NOT EXISTS native_chat_session_sequence ON native_chat_turns(chat_id,sequence);
         CREATE INDEX IF NOT EXISTS ui_jobs_parent_created ON ui_jobs(parent_chat,created,id);
         CREATE INDEX IF NOT EXISTS ui_jobs_child ON ui_jobs(child_chat);
         CREATE INDEX IF NOT EXISTS ui_chat_events_seq ON ui_events(chat_id,sequence);
         CREATE INDEX IF NOT EXISTS ui_steering_receipts ON ui_events(chat_id,turn_id,sequence)
             WHERE event='event' AND json_extract(payload,'$.kind')='user_inject';
         INSERT OR IGNORE INTO ui_sessions SELECT DISTINCT chat_id,NULL,unixepoch(),unixepoch() FROM native_chat_turns;",
    )?;
    crate::ui_channel_handoff::ensure_column(db, "ui_pending_admissions", "effect_state", "TEXT")?;
    if std::env::var_os("KAGEHA_BENCHMARK_TIMING").is_some() {
        // Separate from ui_events: benchmark-only measurements must not alter
        // conversation streams, replay, or durable user-visible history.
        db.execute_batch("CREATE TABLE IF NOT EXISTS ui_benchmark_timing(sequence INTEGER PRIMARY KEY AUTOINCREMENT,chat_id TEXT NOT NULL,turn_id TEXT NOT NULL,event TEXT NOT NULL,payload TEXT NOT NULL);")?;
    }
    let chats = db.prepare("SELECT id FROM ui_sessions")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for chat in chats {
        let persona = crate::ui_store::get(db, "session-persona", &chat)?.unwrap_or(json!({"id":"main"}));
        crate::ui_approvals::main_default(db, &chat, persona["id"].as_str().unwrap_or("main"))?;
    }
    let mut statement = db.prepare(
        &format!("SELECT sequence,chat_id,request_id,status FROM native_chat_turns WHERE status NOT IN {}", crate::runtime_host::LIVE_STATUSES),
    )?;
    let rows: Vec<(i64, String, String, String)> = statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    // Finished turns normally have their done event near the end of the stream.
    // Walk the existing turn index backwards to avoid reading earlier tool output.
    let mut done = db.prepare(
        "SELECT 1 FROM ui_events WHERE chat_id=? AND turn_id=? AND event='done'
         ORDER BY sequence DESC LIMIT 1",
    )?;
    let mut saved_answer = db.prepare("SELECT answer FROM native_chat_turns WHERE sequence=?")?;
    for (sequence, chat, request, native) in rows {
        let turn = turn_id(&chat, &request);
        if done.exists(params![chat, turn])? {
            continue;
        }
        let answer = saved_answer.query_row([sequence], |row| row.get::<_, Option<String>>(0))?.unwrap_or_default();
        let failure_code = match native.as_str() {
            "interrupted" => Some("runtime_disconnected"),
            "cancelled" => Some("cancelled"),
            _ => None,
        };
        let turn_paths = crate::native_media::turn_artifact_paths(db, &chat, &turn)?;
        let waiting = is_waiting_input(db, &turn, &native)?;
        let artifacts = crate::native_media::curate_chat_artifacts(&chat, &turn_paths, &answer, native == "completed");
        let payload = json!({"session_id":chat,"run_id":chat,"thread_id":format!("web-{chat}"),
            "turn_id":turn,"status":if waiting { "waiting_input" } else { status(&native) },"message":answer,"failure_code":failure_code,
            "artifacts":artifacts,"turn_artifacts":turn_paths,
            "turn_artifact_hashes":crate::native_media::turn_artifact_hashes(db,&chat,&turn)?,"sources":[]});
        db.execute(
            "INSERT INTO ui_events(chat_id,turn_id,event,payload) VALUES (?,?,'done',?)",
            params![chat, turn, payload.to_string()],
        )?;
    }
    Ok(())
}

pub(crate) fn session_exists(db: &Connection, chat: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM ui_sessions WHERE id=?)", [chat], |row| row.get(0))
}

pub(crate) fn turn_id(chat: &str, request: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{chat}:{request}")))[..32].to_owned()
}

#[cfg(all(feature = "computer", unix))]
pub(crate) fn live_message(db: &Database, chat: &str, request: &str, persona: &Value, role: &str, text: &str) -> io::Result<()> {
    let turn = turn_id(chat, request);
    let user = role == "user";
    let speaker = json!({"id":persona["id"],"name":persona["name"],"avatar":persona["avatar"]});
    let mut conn = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
    (|| -> rusqlite::Result<()> {
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES (?,?,?,?,'completed')
            ON CONFLICT(chat_id,request_id) DO UPDATE SET message=CASE WHEN excluded.message='' THEN message ELSE excluded.message END,
            answer=COALESCE(excluded.answer,answer)", params![chat, request, if user { text } else { "" }, (!user).then_some(text)])?;
        tx.execute("INSERT OR IGNORE INTO ui_run_specs VALUES (?,?,?)", params![chat, request, json!({"persona":speaker}).to_string()])?;
        tx.execute("UPDATE ui_sessions SET title=COALESCE(title,?),updated_at=? WHERE id=?",
            params![user.then(|| routes::derive_default_session_title(text, None)).flatten(), now(), chat])?;
        if !user {
            insert_event(&tx, chat, &turn, "message", json!({"text":text,"speaker":speaker}))?;
            crate::runtime_host::publish_done(&tx, chat, &turn, "completed", &json!({"message":text,"speaker":speaker}))?;
        }
        tx.commit()
    })().map_err(io::Error::other)?;
    drop(conn);
    crate::ui_session_events::notify();
    publish_global_event(chat, &turn, "done");
    Ok(())
}

fn status(native: &str) -> &str {
    match native {
        "completed" => "success",
        "failed" => "error",
        other => other,
    }
}

pub(crate) fn is_waiting_input(db: &Connection, turn: &str, native: &str) -> rusqlite::Result<bool> {
    Ok(native == "unverified" && input_wait(db, turn)?.is_some_and(|wait| wait["state"] == "waiting"))
}

pub(crate) fn input_wait(db: &Connection, turn: &str) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        "SELECT json_extract(result,'$.continued_turn'),
                COALESCE(json_extract(result,'$.input_wait_cancelled'),0),
                json_extract(result,'$.input_wait_blocker')
         FROM ui_runtime_results WHERE turn=? AND json_valid(result)
         AND json_extract(result,'$.task_completion_status')='waiting_input'",
        [turn],
        |row| {
            let successor: Option<String> = row.get(0)?;
            let cancelled: bool = row.get(1)?;
            let blocker: Option<String> = row.get(2)?;
            Ok(if let Some(turn) = successor {
                json!({"state":"continued","turn_id":turn})
            } else if cancelled {
                json!({"state":"cancelled"})
            } else if let Some(reason) = blocker {
                json!({"state":"blocked","reason":reason})
            } else {
                json!({"state":"waiting"})
            })
        },
    ).optional()
}

/// A supervisor-recovered interruption continues in Kageha's own successor turn.
pub(crate) fn recovered_wait(db: &Connection, chat: &str, turn: &str) -> rusqlite::Result<Option<Value>> {
    let tip = crate::ui_job_controls::recovery_tip(db, chat, turn)?;
    Ok((tip != turn).then(|| json!({"state":"continued","turn_id":tip})))
}

pub(crate) fn body(request: &mut Request) -> io::Result<Value> {
    let mut bytes = Vec::new();
    request.as_reader().take(262_145).read_to_end(&mut bytes)?;
    if bytes.len() > 262_144 {
        return Err(io::Error::other("request exceeds 256 KiB"));
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub(crate) fn query(url: &str, name: &str) -> String {
    url.split_once('?')
        .map(|(_, query)| query)
        .unwrap_or("")
        .split('&')
        .find_map(|item| {
            item.split_once('=')
                .filter(|(key, _)| *key == name)
                .map(|(_, value)| value.to_owned())
        })
        .unwrap_or_default()
}

pub(crate) fn insert_event(
    db: &Connection,
    chat: &str,
    turn: &str,
    event: &str,
    mut payload: Value,
) -> rusqlite::Result<()> {
    if !crate::ui_event_buffer::is_chunk(event, &payload) {
        crate::ui_event_buffer::flush(db)?;
    }
    if event == "event" {
        normalize_event(&mut payload);
    }
    if event == "done" {
        payload["turn_artifact_hashes"] = crate::native_media::turn_artifact_hashes(db, chat, turn)?;
    }
    payload["session_id"] = json!(chat);
    payload["thread_id"] = json!(format!("web-{chat}"));
    payload["turn_id"] = json!(turn);
    db.execute(
        "INSERT INTO ui_events(chat_id,turn_id,event,payload) VALUES (?,?,?,?)",
        params![chat, turn, event, payload.to_string()],
    )?;
    crate::ui_session_events::project_child_event(db, chat, turn, event, &payload)?;
    Ok(())
}

pub(crate) fn emit(
    db: &Database,
    chat: &str,
    turn: &str,
    event: &str,
    mut payload: Value,
) -> io::Result<()> {
    if crate::ui_event_buffer::is_chunk(event, &payload) {
        match crate::ui_event_buffer::push(db, chat, turn, payload) {
            Ok(()) => return Ok(()),
            Err(unbatched) => payload = unbatched,
        }
    }
    let mut connection = db
        .lock()
        .map_err(|_| io::Error::other("database unavailable"))?;
    let tx=connection.transaction().map_err(io::Error::other)?;
    let kind = if event == "event" { payload["kind"].as_str().unwrap_or(event) } else { event };
    let global = global_topic(kind).map(|topic| (topic, kind.to_owned()));
    insert_event(&tx, chat, turn, event, payload).map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)?;
    drop(connection);
    crate::ui_session_events::notify();
    if let Some((topic, event)) = global {
        crate::ui_global_events::publish(topic, Some(chat), json!({"event":event,"turn_id":turn}));
    }
    Ok(())
}

fn global_topic(event: &str) -> Option<&'static str> {
    match event {
        "done" | "error" | "stopped" | "turn_started" | "turn_start" => Some("session_updated"),
        "approval_required" | "approval_resolved" | "approval_request" | "question" | "browser_handoff" => Some("approval_changed"),
        "canvas_card" | "artifact" | "file_created" => Some("artifact_changed"),
        "worker" => Some("job_changed"),
        _ => None,
    }
}

pub(crate) fn publish_global_event(chat: &str, turn: &str, event: &str) {
    if let Some(topic) = global_topic(event) {
        crate::ui_global_events::publish(topic, Some(chat), json!({"event":event,"turn_id":turn}));
    }
}

/// Agent-loop event kinds shown in the activity stream, with their short labels
/// (design section 16). Runtime frames of these kinds are forwarded to `ui_events`;
/// Host events of these kinds get the label and `interesting` when stored.
pub(crate) const VISIBLE_EVENTS: &[(&str, &str)] = &[
    ("completion_check", "Checked the result"),
    ("budget_wrap_up", "Wrapping up within the budget"),
    ("recovery", "Recovered"),
    ("continuation", "Continued"),
    ("component_restarted", "Component restarted"),
    ("component_degraded", "Component unavailable"),
    ("browser_manual_handoff", "Your turn in the browser"),
    ("model_fallback", "Switched model"),
    ("disk_low", "Disk space low"),
];

/// The short label of a visible event kind, or `None` for kinds not in [`VISIBLE_EVENTS`].
pub(crate) fn event_label(kind: &str) -> Option<&'static str> {
    VISIBLE_EVENTS.iter().find(|(name, _)| *name == kind).map(|(_, label)| *label)
}

/// Gives a visible `event` its label and `interesting` flag, and a `recovery` event
/// its `cause`, `action` and `result` (design section 16), when the emitter left them
/// out. Fields that are present are kept.
fn normalize_event(payload: &mut Value) {
    let Some(label) = payload["kind"].as_str().and_then(event_label) else { return };
    let Some(event) = payload.as_object_mut() else { return };
    event.entry("label").or_insert_with(|| json!(label));
    event.entry("interesting").or_insert(json!(true));
    if payload["kind"] == "recovery" && payload["payload"].is_object() {
        let detail = &mut payload["payload"];
        let first = |keys: &[&str], detail: &Value| keys.iter().find_map(|key| detail[*key].as_str().map(str::to_owned));
        let cause = first(&["cause", "category", "phase"], detail).unwrap_or_else(|| "recovery".into());
        let action = first(&["action", "status"], detail).unwrap_or_else(|| "retry".into());
        let result = detail.get("result").filter(|value| !value.is_null()).cloned()
            .unwrap_or_else(|| json!(first(&["status"], detail).unwrap_or_else(|| "unknown".into())));
        let fields = detail.as_object_mut().expect("checked above");
        fields.entry("cause").or_insert(json!(cause));
        fields.entry("action").or_insert(json!(action));
        fields.entry("result").or_insert(result);
    }
}

/// Records the runtime's `completion_check` frame of one Completion_Gate decision as
/// the decision's event: `{status, unmet, blocked, fingerprint, stop_reason, ladder,
/// required, evidence, instruction}` (Requirement 18.1). The payload has no `kind`, so
/// the Run_Journal records it as the `gate` entry.
pub(crate) fn record_gate_decision(db: &Database, chat: &str, turn: &str, frame: &Value) -> io::Result<()> {
    let mut detail = frame.clone();
    if let Some(fields) = detail.as_object_mut() {
        fields.remove("kind");
        fields.entry("fingerprint").or_insert(Value::Null);
        fields.entry("stop_reason").or_insert(Value::Null);
        fields.entry("unmet").or_insert(json!([]));
    }
    emit(db, chat, turn, "event", json!({"kind":"completion_check","interesting":true,"payload":detail}))
}


pub(crate) fn event_frame(sequence: i64, turn: &str, event: &str, payload: &Value) -> Value {
    match event {
        "event" => {
            let mut frame = payload.clone();
            // Keep the journal cursor for retired model-generated progress.
            if frame["kind"] == "assistant_progress" && frame["payload"]["acknowledgment_id"].is_string() {
                frame["payload"] = Value::Null;
            }
            frame["sequence"] = json!(sequence);
            frame["turn_id"] = json!(turn);
            frame
        }
        "worker" | "worker_activity" => {
            let mut frame=payload.clone();frame["sequence"]=json!(sequence);frame["turn_id"]=json!(turn);frame["kind"]=json!(event);frame
        }
        "tool_card" => {
            json!({"sequence":sequence,"turn_id":turn,"kind":"tool_card","tool_card":native_tool_card(sequence,payload)})
        }
        "message" => json!({"sequence":sequence,"turn_id":turn,"kind":"assistant_narrative",
            "payload":{"source_kind":"assistant_narrative","text":payload["text"],"offset":0}}),
        _ => {
            json!({"sequence":sequence,"turn_id":turn,"kind":event,"label":payload["label"],"payload":payload})
        }
    }
}

#[cfg(test)]
pub(crate) fn event_frames(
    db: &Connection,
    chat: &str,
    turn: &str,
    after: i64,
) -> rusqlite::Result<Vec<Value>> {
    let mut statement=db.prepare(
        "SELECT sequence,turn_id,event,payload FROM ui_events WHERE chat_id=? AND (?='' OR turn_id=?) AND sequence>?
         ORDER BY sequence LIMIT 1000")?;
    let frames = statement
        .query_map(params![chat, turn, turn, after], |row| {
            let payload: String = row.get(3)?;
            Ok(event_frame(
                row.get(0)?,
                &row.get::<_, String>(1)?,
                &row.get::<_, String>(2)?,
                &serde_json::from_str(&payload).unwrap_or(json!({})),
            ))
        })?
        .collect();
    frames
}

/// Events returned by one replay page when the request gives no `limit`.
pub(crate) const REPLAY_DEFAULT_LIMIT: usize = 500;
/// Largest replay page.
pub(crate) const REPLAY_MAX_LIMIT: usize = 2000;

/// One page of `GET /api/sessions/<id>/events?after=<seq>&limit=<n>` (design section 16):
/// the chat's events with a sequence above `after`, in order, at most `limit`, scoped to
/// `turn` when it is not empty. `next_after` is the cursor for the next page (the last
/// returned sequence, else `after`). `turn` is the requested turn, or the chat's latest
/// one, with its status from `native_chat_turns`; `running` is true while that status is
/// `running` or `waiting_for_unlock`. Reading never changes a turn.
pub(crate) fn replay(db: &Connection, chat: &str, turn: &str, after: i64, limit: usize) -> rusqlite::Result<Value> {
    let limit = limit.clamp(1, REPLAY_MAX_LIMIT);
    let sql = if turn.is_empty() {
        "SELECT sequence,turn_id,event,payload FROM ui_events WHERE chat_id=?1 AND sequence>?3 ORDER BY sequence LIMIT ?4"
    } else {
        "SELECT sequence,turn_id,event,payload FROM ui_events WHERE chat_id=?1 AND turn_id=?2 AND sequence>?3 ORDER BY sequence LIMIT ?4"
    };
    let mut statement = db.prepare(sql)?;
    let mut events = statement
        .query_map(params![chat, turn, after, limit as i64 + 1], |row| {
            let payload: String = row.get(3)?;
            Ok(event_frame(row.get(0)?, &row.get::<_, String>(1)?, &row.get::<_, String>(2)?,
                &serde_json::from_str(&payload).unwrap_or(json!({}))))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_more = events.len() > limit;
    events.truncate(limit);
    let next_after = events.last().and_then(|frame| frame["sequence"].as_i64()).unwrap_or(after);
    let mut statuses = db.prepare(
        "SELECT request_id,status FROM native_chat_turns WHERE chat_id=? ORDER BY sequence DESC")?;
    let mut current = Value::Null;
    for row in statuses.query_map([chat], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
        let (request, native) = row?;
        let id = turn_id(chat, &request);
        if turn.is_empty() || id == turn {
            let running = native == "running" || native == crate::runtime_host::WAITING_FOR_UNLOCK;
            current = json!({"turn_id":id,"request_id":request,"status":status(&native),"native_status":native,"running":running});
            if request.starts_with("input-") {
                let configuration = crate::ui_persistence::turn_configuration(db, &id)
                    .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
                if let Some(configuration) = configuration.filter(|config| config["input_continuation"] == true) {
                    current["input_origin_request"] = configuration["input_origin_request"].clone();
                }
            }
            if native == "unverified" {
                if let Some(wait) = input_wait(db, &id)? {
                    current["input_wait"] = wait;
                }
            } else if native == "interrupted" {
                if let Some(wait) = recovered_wait(db, chat, &id)? {
                    current["input_wait"] = wait;
                }
            }
            if request.starts_with(crate::ui_email::REQUEST_PREFIX) {
                if let Some(delivery) = crate::ui_email::delivery_status(db, &id)? {
                    crate::ui_email::project_delivery(&mut current, &delivery);
                }
            }
            break;
        }
    }
    Ok(json!({"events":events,"next_after":next_after,"has_more":has_more,"turn":current}))
}

/// The replay cursor of a request: `after`, else `after_sequence` (the older name), else 0.
/// A `Last-Event-ID` header (an SSE reconnect) is used when neither is given.
fn event_cursor(request: &Request, url: &str) -> Option<i64> {
    let given = [query(url, "after"), query(url, "after_sequence")].into_iter().find(|value| !value.is_empty())
        .or_else(|| request.headers().iter().find(|h| h.field.equiv("Last-Event-ID")).map(|h| h.value.as_str().trim().to_owned()));
    match given {
        None => Some(0),
        Some(value) => value.parse::<i64>().ok().filter(|cursor| *cursor >= 0),
    }
}


struct Events {
    db: Database,
    chat: String,
    turn: String,
    cursor: i64,
    bytes: std::io::Cursor<Vec<u8>>,
    finished: bool,
    reattach: bool,
    /// When the last keep-alive went out; wake-ups for other chats send none.
    heartbeat: std::time::Instant,
    /// This stream's own read connection, opened on first use.
    reader: Option<Connection>,
}

impl Read for Events {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        loop {
            let count = self.bytes.read(output)?;
            if count != 0 || self.finished {
                return Ok(count);
            }
            let observed = crate::ui_session_events::version();
            let db = crate::ui_event_buffer::reading_chat(&self.db, &self.chat, &mut self.reader)?;
            let mut statement = db.prepare(
                "SELECT sequence,event,payload FROM ui_events WHERE chat_id=? AND turn_id=? AND sequence>? ORDER BY sequence LIMIT 100",
            ).map_err(io::Error::other)?;
            let rows = statement
                .query_map(params![self.chat, self.turn, self.cursor], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(io::Error::other)?;
            let mut bytes = Vec::new();
            let mut frames = Vec::new();
            for row in rows {
                let (sequence, event, payload) = row.map_err(io::Error::other)?;
                self.cursor = sequence;
                self.finished |= event == "done";
                let mut payload: Value = serde_json::from_str(&payload)?;
                if event == "tool_card" { payload = native_tool_card(sequence, &payload); }
                payload["sequence"] = json!(sequence);
                let frame = event_frame(sequence, &self.turn, &event, &payload);
                if self.reattach {
                    frames.push(frame);
                } else {
                    let wire = if event == "event" { &frame } else { &payload };
                    bytes.extend_from_slice(format!("event: {event}\ndata: {wire}\n\n").as_bytes());
                }
            }
            drop(statement);
            self.finished = self.finished || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM ui_events WHERE chat_id=? AND turn_id=? AND event='done' AND sequence<=?)",
                params![self.chat,self.turn,self.cursor],|row|row.get::<_,bool>(0)).map_err(io::Error::other)?;
            // A reattached idle stream sends heartbeats, never the whole session.
            if self.reattach && (self.finished || !frames.is_empty()) {
                let needs_live = self.finished
                    || frames.iter().any(|frame| {
                        !matches!(
                            frame["kind"].as_str(),
                            Some("stream_item" | "status" | "request_budget")
                        )
                    });
                let packet = if needs_live {
                    session(&db, &self.chat).map_err(io::Error::other)?.map(|mut live| {
                        let requested = live["turns"].as_array()
                            .and_then(|turns| turns.iter().find(|turn| turn["turn_id"] == self.turn))
                            .cloned().unwrap_or(Value::Null);
                        live["requested_turn"] = requested;
                        json!({"events":frames,"live":live})
                    })
                } else {
                    Some(json!({"events":frames}))
                };
                if let Some(packet) = packet {
                    bytes.extend_from_slice(format!("event: update\ndata: {packet}\n\n").as_bytes());
                }
                if self.finished {
                    bytes.extend_from_slice(b"event: done\ndata: {}\n\n");
                }
            }
            drop(db);
            if bytes.is_empty() {
                crate::ui_session_events::wait_for_change(observed)?;
                if self.heartbeat.elapsed() < Duration::from_millis(1000) {
                    continue;
                }
                self.heartbeat = std::time::Instant::now();
                bytes.extend_from_slice(b": heartbeat\n\n");
            }
            self.bytes = std::io::Cursor::new(bytes);
        }
    }
}

fn stream(request: Request, db: Database, chat: String, turn: String, after: i64, reattach: bool) {
    let mut reader = Events {
        db,
        chat,
        turn,
        cursor: after,
        bytes: std::io::Cursor::new(Vec::new()),
        finished: false,
        reattach,
        heartbeat: std::time::Instant::now(),
        reader: None,
    };
    let _ = crate::ui_session_events::serve_sse(request, &mut reader);
}


pub(super) fn personal_stream_bearer(request: &Request) -> bool {
    // All native routes are authenticated first. This owner metadata additionally
    // requires the server's backend bearer rather than a browser session cookie.
    let Ok(token) = std::env::var("KAGEHA_SERVER_TOKEN") else { return false };
    request.headers().iter().find(|header| header.field.equiv("Authorization"))
        .and_then(|header| header.value.as_str().strip_prefix("Bearer "))
        .is_some_and(|supplied| !token.is_empty() && supplied.len() == token.len()
            && supplied.bytes().zip(token.bytes()).fold(0, |difference, (left, right)| difference | (left ^ right)) == 0)
}

mod execute;
mod routes;
mod session_view;
use session_view::*;
#[cfg(test)]
use routes::*;
#[cfg(test)]
mod tests;

pub(crate) use execute::execute;
pub(crate) use routes::{form_decode, handle, public};
pub(crate) use session_view::{session, session_for_transfer};

#[cfg(test)]
pub(crate) fn init_test_db(conn: &Connection) {
    conn.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
    initialize(conn).unwrap();
}

#[cfg(test)]
pub(crate) fn test_mem_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    init_test_db(&conn);
    conn
}
