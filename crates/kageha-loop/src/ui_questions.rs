//! Durable chat questions. Answers supply context within the original task.
use crate::{
    ui_canvas::valid_id,
    ui_store::{ApiResult, db_error},
    webui::{self, Database},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{Arc, Condvar, Mutex, OnceLock, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};

const DEFAULT_LIVE_WAIT_SECS: u64 = 900;
const MAX_LIVE_WAIT_SECS: u64 = 1800;
const HOLD_EXTEND_SECS: u64 = 30;
const MAX_HOLD_BONUS_SECS: u64 = 900;
const SECRET_PHRASES: &[&str] = &[
    "password", "passcode", "passphrase", "api key", "api token", "access token", "auth token",
    "bearer token", "refresh token", "session token", "oauth token", "personal token",
    "private key", "secret key", "seed phrase", "bank pin", "atm pin", "card pin", "pin code",
    "verification code", "security code", "sign in code", "login code", "2fa code", "one time",
    "recovery code", "code sent", "enter the code", "read me the code",
];

struct LiveWaitState {
    deadline: Instant,
    max_deadline: Instant,
    response: Option<String>,
    parked: bool,
}

type WaitSlot = Arc<(Mutex<LiveWaitState>, Condvar)>;

fn waiters() -> &'static Mutex<HashMap<String, WaitSlot>> {
    static WAITERS: OnceLock<Mutex<HashMap<String, WaitSlot>>> = OnceLock::new();
    WAITERS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct WaitGuard(String);
impl Drop for WaitGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = waiters().lock() {
            map.remove(&self.0);
        }
    }
}

fn register_waiter(id: &str, initial_timeout: Duration) -> (WaitSlot, WaitGuard) {
    let now = Instant::now();
    let deadline = now + initial_timeout;
    let max_deadline = deadline + Duration::from_secs(MAX_HOLD_BONUS_SECS);
    let slot: WaitSlot = Arc::new((
        Mutex::new(LiveWaitState {
            deadline,
            max_deadline,
            response: None,
            parked: false,
        }),
        Condvar::new(),
    ));
    if let Ok(mut map) = waiters().lock() {
        map.insert(id.to_owned(), Arc::clone(&slot));
    }
    (slot, WaitGuard(id.to_owned()))
}

pub(crate) fn has_live_waiter(id: &str) -> bool {
    waiters()
        .lock()
        .ok()
        .and_then(|map| map.get(id).cloned())
        .is_some_and(|slot| {
            slot.0
                .lock()
                .is_ok_and(|st| !st.parked && st.response.is_none())
        })
}

/// Extends an active live question wait deadline while the user is actively interacting.
/// Never extends an already parked or answered waiter and never writes to SQLite.
pub(crate) fn extend_waiter(id: &str) -> bool {
    let Some(slot) = waiters().lock().ok().and_then(|map| map.get(id).cloned()) else {
        return false;
    };
    let Ok(mut st) = slot.0.lock() else { return false };
    if st.parked || st.response.is_some() {
        return false;
    }
    let proposed = Instant::now() + Duration::from_secs(HOLD_EXTEND_SECS);
    if proposed > st.deadline {
        st.deadline = proposed.min(st.max_deadline);
    }
    slot.1.notify_all();
    true
}

fn notify_waiter(id: &str, encoded: String) -> bool {
    let Some(slot) = waiters().lock().ok().and_then(|map| map.get(id).cloned()) else {
        return false;
    };
    let Ok(mut st) = slot.0.lock() else { return false };
    if st.parked || st.response.is_some() {
        return false;
    }
    st.response = Some(encoded);
    slot.1.notify_all();
    true
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_questions(
        id TEXT PRIMARY KEY, chat TEXT NOT NULL, turn TEXT NOT NULL,
        question TEXT NOT NULL, options TEXT NOT NULL, response TEXT, fields TEXT,
        blocking INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS ui_questions_pending ON ui_questions(chat) WHERE response IS NULL;
    CREATE TABLE IF NOT EXISTS ui_question_calls(
        chat TEXT NOT NULL, turn TEXT NOT NULL, call_id TEXT NOT NULL,
        question_id TEXT NOT NULL UNIQUE, PRIMARY KEY(chat,turn,call_id)
    );
    CREATE TRIGGER IF NOT EXISTS ui_question_call_removed AFTER DELETE ON ui_questions
    BEGIN DELETE FROM ui_question_calls WHERE question_id=OLD.id; END;",
    )?;
    // Safe migrations for existing databases.
    let _ = db.execute("ALTER TABLE ui_questions ADD COLUMN fields TEXT", []);
    let _ = db.execute("ALTER TABLE ui_questions ADD COLUMN blocking INTEGER NOT NULL DEFAULT 0", []);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn payload(id: &str, chat: &str, turn: &str, question: &str, options: Value, fields: Value, nonblocking: bool, allow_custom: bool) -> Value {
    let mut out = json!({"approval_id":id,"action":"ask_human","risk_class":"hitl","session_id":chat,"turn_id":turn,
        "question":question,"detail":question,"options":options,"nonblocking":nonblocking,"allow_custom":allow_custom});
    if fields.as_array().is_some_and(|a| !a.is_empty()) { out["fields"] = fields; }
    out
}

pub(crate) fn pending(db: &Connection, chat: &str) -> rusqlite::Result<Option<Value>> {
    let mut query = db.prepare_cached("SELECT id,turn,question,options,fields,blocking FROM ui_questions WHERE chat=? AND response IS NULL ORDER BY rowid")?;
    let rows = query.query_map([chat], |r| Ok((
        r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
        r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, i64>(5).unwrap_or(0) != 0,
    )))?;
    for row in rows {
        let (id, turn, question, options, fields, blocking) = row?;
        if let Some(nonblocking) = question_state(db, chat, &turn, &id, blocking)? {
            let parsed_fields = fields.as_deref().and_then(|raw| serde_json::from_str::<Value>(raw).ok()).unwrap_or(Value::Null);
            return Ok(Some(payload(&id, chat, &turn, &question, serde_json::from_str(&options).unwrap_or(json!([])), parsed_fields, nonblocking, true)));
        }
    }
    Ok(None)
}

pub(crate) fn active(db: &Connection, chat: &str, turn: &str) -> rusqlite::Result<bool> {
    let mut query = db.prepare("SELECT request_id FROM native_chat_turns WHERE chat_id=? AND status='running'")?;
    let ids = query.query_map([chat], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(ids.iter().any(|id| webui::turn_id(chat, id) == turn))
}

pub(crate) fn accepts_answer(db: &Connection, chat: &str, source: &str, id: &str) -> rusqlite::Result<bool> {
    Ok(question_state(db, chat, source, id, false)?.is_some())
}

fn question_state(db: &Connection, chat: &str, source: &str, id: &str, blocking: bool) -> rusqlite::Result<Option<bool>> {
    let latest: Option<(String, String)> = db
        .query_row(
            "SELECT request_id,status FROM native_chat_turns WHERE chat_id=? ORDER BY sequence DESC LIMIT 1",
            [chat],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((request, status)) = latest else { return Ok(None) };
    if !matches!(status.as_str(), "running" | "waiting_for_unlock" | "unverified") {
        return Ok(None);
    }
    let archived: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_session_flags WHERE chat_id=? AND archived=1)",
        [chat],
        |row| row.get(0),
    )?;
    if archived || crate::ui_session_lifecycle::status(db, chat)?["status"] != "open" {
        return Ok(None);
    }
    let turn = webui::turn_id(chat, &request);
    if !same_task(db, source, &turn).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))? {
        return Ok(None);
    }
    if status != "unverified" {
        return Ok(Some(!(blocking && has_live_waiter(id))));
    }
    let parked: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_runtime_results r,json_each(r.result,'$.waiting_inputs') input
         WHERE r.turn=? AND json_extract(r.result,'$.task_completion_status')='waiting_input'
         AND json_extract(r.result,'$.input_wait_cancelled') IS NOT 1
         AND input.value=?)",
        params![turn, format!("question:{id}")], |row| row.get(0),
    )?;
    Ok(parked.then_some(false))
}

fn same_task(db: &Connection, source: &str, turn: &str) -> io::Result<bool> {
    Ok(source == turn
        || crate::ui_persistence::task_scope(db, source)? == crate::ui_persistence::task_scope(db, turn)?)
}

pub(crate) fn resolution(db: &Connection, chat: &str, turn: &str, id: &str) -> io::Result<Option<String>> {
    let row: Option<(String, String, String)> = db.query_row(
        "SELECT turn,question,response FROM ui_questions WHERE chat=? AND id=? AND response IS NOT NULL",
        params![chat, id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional().map_err(io::Error::other)?;
    let Some((source, question, response)) = row else { return Ok(None) };
    if !same_task(db, &source, turn)? {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(&response)?;
    Ok(match value["status"].as_str() {
        Some("answered") => value.get("answers").filter(|v| v.is_object())
            .map(|answers| format!("My response to your form {id} ({question:?}) is: {answers}"))
            .or_else(|| value["answer"].as_str().map(|answer| format!("My answer to your question {id} ({question:?}) is: {answer}"))),
        Some("skipped") => Some(format!(
            "I skipped your question {id} ({question:?}). Continue any work that can proceed without the answer."
        )),
        _ => None,
    })
}

fn non_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase().replace(['-', '_'], " ");
    let sensitive_word = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| matches!(word, "secret" | "credential" | "credentials" | "otp" | "cvv"));
    !sensitive_word && !SECRET_PHRASES.iter().any(|phrase| lower.contains(phrase))
}

fn clean_non_secret(val: &Value, max: usize) -> Option<&str> {
    val.as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= max && non_secret(s))
}

fn opt_bool(args: &Value, key: &str, default: bool) -> io::Result<bool> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(io::Error::other(format!("{key} must be a boolean"))),
    }
}

fn normalize_fields(raw: &Value) -> io::Result<Option<Vec<Value>>> {
    if raw.is_null() {
        return Ok(None);
    }
    let items = raw.as_array().filter(|a| !a.is_empty() && a.len() <= 12)
        .ok_or_else(|| io::Error::other("Provide 1 to 12 form fields"))?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (idx, field) in items.iter().enumerate() {
        let id = field["id"].as_str().map(str::trim).filter(|s| valid_id(s))
            .ok_or_else(|| io::Error::other(format!("Field {} requires an alphanumeric id", idx + 1)))?;
        if !seen.insert(id.to_owned()) {
            return Err(io::Error::other(format!("Duplicate field id: {id}")));
        }
        let kind = match field["type"].as_str() {
            Some(k @ ("text" | "textarea" | "radio" | "checkbox" | "select" | "confirm")) => k,
            _ => return Err(io::Error::other(format!("Field {id} type must be text, textarea, radio, checkbox, select, or confirm"))),
        };
        let label = clean_non_secret(&field["label"], 256)
            .ok_or_else(|| io::Error::other(format!("Field {id} requires a non-empty, non-secret label (<= 256 bytes)")))?;
        let mut normalized = json!({ "id": id, "type": kind, "label": label, "required": field["required"] == true });
        if let Some(placeholder) = clean_non_secret(&field["placeholder"], 256) {
            normalized["placeholder"] = json!(placeholder);
        }
        if matches!(kind, "radio" | "checkbox" | "select") {
            let raw_opts = field["options"].as_array().filter(|opts| !opts.is_empty() && opts.len() <= 16)
                .ok_or_else(|| io::Error::other(format!("Field {id} ({kind}) requires 1 to 16 options")))?;
            let mut opt_values = HashSet::new();
            let mut norm_opts = Vec::with_capacity(raw_opts.len());
            for (o_idx, opt) in raw_opts.iter().enumerate() {
                let (val, lbl) = if let Some(s) = opt.as_str().map(str::trim) {
                    (s, s)
                } else {
                    let v = opt["value"].as_str().map(str::trim).unwrap_or("");
                    (v, opt["label"].as_str().map(str::trim).unwrap_or(v))
                };
                if val.is_empty() || val.len() > 128 || lbl.is_empty() || lbl.len() > 256 || !non_secret(lbl) || !non_secret(val) {
                    return Err(io::Error::other(format!("Field {id} option {} must be non-empty and non-secret", o_idx + 1)));
                }
                if !opt_values.insert(val.to_owned()) {
                    return Err(io::Error::other(format!("Field {id} has duplicate option value: {val}")));
                }
                norm_opts.push(json!({"value": val, "label": lbl}));
            }
            normalized["options"] = json!(norm_opts);
        }
        out.push(normalized);
    }
    Ok(Some(out))
}

fn validate_structured_answers(fields: &[Value], raw: &Value) -> ApiResult<Value> {
    let map = raw.as_object().ok_or((400, "Structured form response requires an `answers` object".into()))?;
    let mut allowed_ids = HashSet::new();
    let mut cleaned = serde_json::Map::new();
    for field in fields {
        let id = field["id"].as_str().unwrap_or("");
        let label = field["label"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(id);
        let required = field["required"] == true;
        allowed_ids.insert(id);
        let val = map.get(id);
        match field["type"].as_str().unwrap_or("") {
            kind @ ("text" | "textarea" | "radio" | "select") => {
                let text = val.and_then(Value::as_str).map(str::trim).unwrap_or("");
                if text.is_empty() {
                    if required {
                        let msg = if matches!(kind, "radio" | "select") {
                            format!("Select an option for '{label}'")
                        } else {
                            format!("Field '{label}' is required")
                        };
                        return Err((400, msg));
                    }
                    continue;
                }
                if text.len() > 4096 {
                    return Err((400, format!("Field '{label}' exceeds 4096 bytes")));
                }
                cleaned.insert(id.into(), json!(text));
            }
            "checkbox" => {
                let arr = match val {
                    None | Some(Value::Null) if !required => continue,
                    None | Some(Value::Null) => return Err((400, format!("Choose at least one option for '{label}'"))),
                    Some(Value::Array(items)) => items,
                    _ => return Err((400, format!("Field '{label}' must be an array of selected values"))),
                };
                let (mut picked, mut seen) = (Vec::new(), HashSet::new());
                for item in arr {
                    let s = item.as_str().map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or((400, format!("Field '{label}' entries must be non-empty strings")))?;
                    if s.len() > 4096 {
                        return Err((400, format!("Field '{label}' exceeds 4096 bytes")));
                    }
                    if seen.insert(s.to_owned()) {
                        picked.push(json!(s));
                    }
                }
                if picked.is_empty() && required {
                    return Err((400, format!("Choose at least one option for '{label}'")));
                }
                cleaned.insert(id.into(), Value::Array(picked));
            }
            "confirm" => match val {
                Some(Value::Bool(b)) => { cleaned.insert(id.into(), json!(*b)); }
                None | Some(Value::Null) if !required => {}
                None | Some(Value::Null) => return Err((400, format!("Field '{label}' requires a yes/no choice"))),
                _ => return Err((400, format!("Field '{label}' must be a boolean"))),
            },
            _ => {}
        }
    }
    if let Some(key) = map.keys().find(|k| !allowed_ids.contains(k.as_str())) {
        return Err((400, format!("Unknown form field: {key}")));
    }
    Ok(Value::Object(cleaned))
}

fn waiting_for_input_json(id: &str, question: &str, outcome_id: Option<&str>, parked: bool) -> String {
    let mut out = json!({
        "status": "waiting_for_input",
        "question_id": id,
        "question": question,
        "outcome_id": outcome_id,
        "summary": if parked { format!("Paused waiting for your answer: {question}") } else { format!("Waiting for your answer: {question}") },
        "next_step": if parked {
            "No answer arrived within the live wait window. Conclude briefly so Kageha parks cleanly and resumes automatically when the user replies."
        } else {
            "Continue independent work. The answer will be delivered automatically. Use this question's ID if a skipped answer prevents completion."
        }
    });
    if parked {
        out["parked"] = json!(true);
    }
    out.to_string()
}

#[cfg(test)]
pub(crate) fn ask(
    db: &Database, chat: &str, turn: &str, call_id: Option<&str>, args: &Value, cancel: &AtomicBool,
) -> io::Result<String> {
    ask_with_wait(db, chat, turn, call_id, args, cancel, false)
}

pub(crate) fn ask_with_wait(
    db: &Database,
    chat: &str,
    turn: &str,
    call_id: Option<&str>,
    args: &Value,
    cancel: &AtomicBool,
    default_wait: bool,
) -> io::Result<String> {
    let fields = normalize_fields(&args["fields"])?;
    let question_owned: String = match args.get("question").and_then(Value::as_str).map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            if raw.len() > 1024 || !non_secret(raw) {
                return Err(io::Error::other("Ask a short question about preferences or scope. Credentials and verification codes belong in the browser."));
            }
            raw.to_owned()
        }
        _ => match fields.as_ref().and_then(|f| f.first()).and_then(|f| f["label"].as_str()) {
            Some(first_label) => first_label.to_owned(),
            None => return Err(io::Error::other("Ask a short question about preferences or scope. Credentials and verification codes belong in the browser.")),
        },
    };
    let question = question_owned.as_str();
    let wait = opt_bool(args, "wait", default_wait)?;
    let allow_custom = opt_bool(args, "allow_custom", true)?;
    let wait_timeout_s = match args.get("wait_timeout_s") {
        None | Some(Value::Null) => DEFAULT_LIVE_WAIT_SECS,
        Some(v) => v.as_u64().filter(|s| (1..=MAX_LIVE_WAIT_SECS).contains(s))
            .ok_or_else(|| io::Error::other("wait_timeout_s must be between 1 and 1800 seconds"))?,
    };
    let options = if args["options"].is_null() {
        vec![]
    } else {
        args["options"].as_array().filter(|rows| rows.len() <= 8)
            .ok_or_else(|| io::Error::other("Provide up to eight answer options"))?
            .iter().enumerate()
            .map(|(index, v)| {
                clean_non_secret(v, 256).ok_or_else(|| io::Error::other(json!({
                    "error_code":"invalid_arguments", "retryable":false,
                    "summary":format!("Answer option {} must be non-empty, at most 256 bytes, and must not mention credentials, secrets or verification codes. Ask the user to sign in directly in the browser; remove credential-handling options. No question was shown.", index + 1)
                }).to_string()))
            })
            .collect::<io::Result<Vec<_>>>()?
    };
    if !options.is_empty() && fields.is_some() {
        return Err(io::Error::other("Provide either `options` or structured `fields`, not both."));
    }
    let choices = json!(options);
    let encoded_choices = choices.to_string();
    let fields_value = fields.map(Value::Array).unwrap_or(Value::Null);
    let encoded_fields: Option<String> = (!fields_value.is_null()).then(|| fields_value.to_string());
    let call_id = call_id.filter(|id| !id.is_empty());
    let (id, response, created, wait_handle) = {
        let mut created = false;
        let mut c = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
        let tx = c.transaction().map_err(io::Error::other)?;
        if cancel.load(Ordering::Relaxed) || !active(&tx, chat, turn).map_err(io::Error::other)? {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn no longer active"));
        }
        let bound: Option<(String, String, String, Option<String>, Option<String>)> = match call_id {
            Some(call_id) => tx.query_row(
                "SELECT q.id,q.question,q.options,q.response,q.fields FROM ui_question_calls c JOIN ui_questions q ON q.id=c.question_id
                 AND q.chat=c.chat AND q.turn=c.turn WHERE c.chat=? AND c.turn=? AND c.call_id=?",
                params![chat, turn, call_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            ).optional().map_err(io::Error::other)?,
            None => None,
        };
        let reply = if let Some((id, stored_question, stored_choices, response, stored_fields)) = bound {
            if stored_question != question || stored_choices != encoded_choices || stored_fields != encoded_fields {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Saved question does not match this tool call"));
            }
            (id, response)
        } else {
            let pending: Option<String> = tx.query_row(
                "SELECT q.id FROM ui_questions q WHERE q.chat=? AND q.turn=? AND q.question=? AND q.options=?
                 AND COALESCE(q.fields,'')=COALESCE(?,'') AND q.response IS NULL
                 AND NOT EXISTS (SELECT 1 FROM ui_question_calls c WHERE c.question_id=q.id)
                 ORDER BY q.rowid DESC LIMIT 1",
                params![chat, turn, question, encoded_choices, encoded_fields],
                |row| row.get(0),
            ).optional().map_err(io::Error::other)?;
            let id = if let Some(id) = pending {
                if wait {
                    let _ = tx.execute("UPDATE ui_questions SET blocking=1 WHERE id=?", [&id]);
                }
                id
            } else {
                created = true;
                let id = format!("question-{}", uuid::Uuid::new_v4().simple());
                tx.execute(
                    "INSERT INTO ui_questions(id,chat,turn,question,options,response,fields,blocking) VALUES (?,?,?,?,?,NULL,?,?)",
                    params![id, chat, turn, question, encoded_choices, encoded_fields, i64::from(wait)],
                ).map_err(io::Error::other)?;
                webui::insert_event(
                    &tx, chat, turn, "event",
                    json!({
                        "kind": "approval_required",
                        "label": if wait { "Waiting for your input" } else { "Question for you" },
                        "payload": payload(&id, chat, turn, question, choices, fields_value, !wait, allow_custom)
                    }),
                ).map_err(io::Error::other)?;
                id
            };
            if let Some(call_id) = call_id {
                tx.execute("INSERT INTO ui_question_calls VALUES (?,?,?,?)", params![chat, turn, call_id, id])
                    .map_err(io::Error::other)?;
            }
            (id, None)
        };
        let handle = (wait && reply.1.is_none())
            .then(|| register_waiter(&reply.0, Duration::from_secs(wait_timeout_s)));
        tx.commit().map_err(io::Error::other)?;
        (reply.0, reply.1, created, handle)
    };
    crate::ui_session_events::notify();
    if created {
        webui::publish_global_event(chat, turn, "approval_required");
    }
    if let Some(existing_response) = response {
        return Ok(existing_response);
    }
    if let Some((slot, _guard)) = wait_handle {
        let outcome = kageha_core::contracts::request_budget::waiting(|| {
            let mut guard = slot.0.lock().map_err(|_| io::Error::other("Question wait lock poisoned"))?;
            loop {
                if let Some(encoded) = guard.response.take() {
                    return Ok(Some(encoded));
                }
                if cancel.load(Ordering::Relaxed) {
                    guard.parked = true;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
                }
                let remaining = guard.deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    // Atomically mark parked under the slot lock so concurrent answers reconcile durably.
                    guard.parked = true;
                    return Ok(None);
                }
                (guard, _) = slot.1
                    .wait_timeout(guard, remaining.min(Duration::from_millis(200)))
                    .map_err(|_| io::Error::other("Question wait failed"))?;
            }
        })?;
        return Ok(match outcome {
            Some(encoded) => {
                // Ensure the response carries question_id for clear tool-result attribution.
                let mut val: Value = serde_json::from_str(&encoded).unwrap_or_else(|_| json!({"status":"answered","answer":encoded}));
                if val.is_object() {
                    val["question_id"] = json!(id);
                }
                val.to_string()
            }
            None => waiting_for_input_json(&id, question, args["outcome_id"].as_str(), true),
        });
    }
    Ok(waiting_for_input_json(&id, question, args["outcome_id"].as_str(), false))
}

pub(crate) fn answer(db: &Database, chat: &str, id: &str, args: &Value) -> ApiResult<Value> {
    if args["hold"] == true {
        let conn = db.lock().map_err(db_error)?;
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM ui_questions WHERE chat=? AND id=? AND response IS NULL)",
                params![chat, id],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        drop(conn);
        if !exists {
            return Err((404, "Pending question not found".into()));
        }
        let held = extend_waiter(id);
        return Ok(json!({"ok": true, "held": held, "question_id": id}));
    }
    answer_with_mode(db, chat, id, args, false)
}

pub(crate) fn answer_from_channel(db: &Database, chat: &str, id: &str, text: &str) -> ApiResult<Value> {
    answer_with_mode(db, chat, id, &json!({"answer":text}), true)
}

pub(crate) fn answer_from_composer(db: &Database, chat: &str, id: &str, text: &str) -> ApiResult<Value> {
    answer_with_mode(db, chat, id, &json!({"custom_answer":text}), true)
}

fn answer_with_mode(db: &Database, chat: &str, id: &str, args: &Value, channel_text: bool) -> ApiResult<Value> {
    let skipped = args["skip"] == true;
    let bounded_text = |key: &str| {
        args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty() && s.len() <= 4096)
    };
    let custom_answer = bounded_text("custom_answer").or_else(|| (args["custom"] == true).then(|| bounded_text("answer")).flatten());
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let (turn, question_text, raw_options, previous, raw_fields): (String, String, String, Option<String>, Option<String>) = tx
        .query_row("SELECT turn,question,options,response,fields FROM ui_questions WHERE chat=? AND id=?", params![chat, id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()
        .map_err(db_error)?
        .ok_or((404, "Question not found".into()))?;
    let stored_fields = raw_fields
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_array().cloned());

    let (response, event_answer) = if skipped {
        (json!({"status": "skipped", "answer": Value::Null}), Value::Null)
    } else if let Some(text) = custom_answer {
        (json!({"status": "answered", "answer": text, "custom": true}), json!(text))
    } else if let Some(fields) = stored_fields.as_deref().filter(|f| !f.is_empty()) {
        if let Some(raw_answers) = args.get("answers").filter(|v| v.is_object()) {
            let validated = validate_structured_answers(fields, raw_answers)?;
            (json!({"status": "answered", "answer": validated.to_string(), "answers": validated}), validated)
        } else if let Some(text) = channel_text.then(|| bounded_text("answer")).flatten() {
            (json!({"status": "answered", "answer": text}), json!(text))
        } else {
            return Err((400, "Complete the required fields or skip the question".into()));
        }
    } else {
        let text = bounded_text("answer").ok_or((400, "Enter an answer or skip the question".into()))?;
        (json!({"status": "answered", "answer": text}), json!(text))
    };
    let encoded = response.to_string();
    let summary = format_summary(id, &turn, &question_text, &raw_options, raw_fields.as_deref(), &encoded);
    if previous.as_deref() == Some(&encoded) {
        return Ok(json!({"ok":true,"resumed_live":false,"turn_id":turn,"summary":summary}));
    }
    if previous.is_some() || !accepts_answer(&tx, chat, &turn, id).map_err(db_error)? {
        return Err((409, "This question is no longer waiting for a response".into()));
    }
    let live_waiting = has_live_waiter(id);
    tx.execute("UPDATE ui_questions SET response=? WHERE id=?", params![encoded, id]).map_err(db_error)?;
    webui::insert_event(&tx, chat, &turn, "event", json!({"kind":"approval_resolved","label":"Continuing…",
        "payload":{"approval_id":id,"action":"ask_human","answer":event_answer,"deferred":skipped,"resumed_live":live_waiting,"summary":summary}})).map_err(db_error)?;
    if !live_waiting {
        crate::ui_job_controls::prepare_input_resume(&tx, chat).map_err(|e| (500, e.to_string()))?;
    }
    tx.commit().map_err(db_error)?;
    drop(c);
    let woke_live = live_waiting && notify_waiter(id, encoded);
    // Reconcile the live-vs-parked timeout race: if the waiter timed out & marked `parked = true`
    // between `has_live_waiter()` and `notify_waiter()`, prepare parked input resume durably now.
    if live_waiting && !woke_live {
        if let Ok(mut conn) = db.lock() {
            if let Ok(tx) = conn.transaction() {
                let _ = crate::ui_job_controls::prepare_input_resume(&tx, chat);
                let _ = tx.commit();
            }
        }
    }
    crate::ui_session_events::notify();
    webui::publish_global_event(chat, &turn, "approval_resolved");
    Ok(json!({"ok":true,"resumed_live":woke_live,"turn_id":turn,"summary":summary}))
}

pub(crate) fn history(
    db: &Connection,
    chat: &str,
    turn: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    let mut query = db.prepare(
        "SELECT question,json_extract(response,'$.answer') FROM ui_questions
         WHERE chat=? AND turn=? AND json_extract(response,'$.status')='answered'
         ORDER BY rowid",
    )?;
    let rows = query.query_map(params![chat, turn], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

fn match_option_label(field: Option<&Value>, raw: &str) -> Option<String> {
    field?.get("options")?.as_array()?.iter().find_map(|o| match o.as_str() {
        Some(s) => (s == raw).then(|| s.to_owned()),
        None => (o["value"].as_str() == Some(raw) || o["label"].as_str() == Some(raw))
            .then(|| o["label"].as_str().or(o["value"].as_str()).unwrap_or(raw).to_owned()),
    })
}

pub(crate) fn format_summary(
    id: &str, turn: &str, question: &str, options_json: &str, fields_json: Option<&str>, response_json: &str,
) -> Option<Value> {
    let parsed: Value = serde_json::from_str(response_json).ok()?;
    let title = question.trim();
    match parsed["status"].as_str()? {
        "skipped" => (!title.is_empty()).then(|| json!({
            "id": id, "turn_id": turn,
            "items": [{"question": title, "answer": Value::Null, "skipped": true}]
        })),
        "answered" => {
            let fields = fields_json
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            let mut items = Vec::new();
            if let Some(answers) = parsed.get("answers").and_then(Value::as_object) {
                let to_item = |fid: &str, val: &Value| {
                    let field = fields.iter().find(|f| f["id"].as_str() == Some(fid));
                    let label = field.and_then(|f| f["label"].as_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(fid);
                    let kind = field.and_then(|f| f["type"].as_str()).unwrap_or("");
                    let (answer, write_in) = match val {
                        Value::String(s) if matches!(kind, "radio" | "select") =>
                            match_option_label(field, s).map_or_else(|| (s.clone(), true), |l| (l, false)),
                        Value::String(s) => (s.clone(), false),
                        Value::Bool(b) => (if *b { "Yes" } else { "No" }.into(), false),
                        Value::Array(arr) => {
                            let resolved: Vec<_> = arr.iter().map(|v| match v.as_str() {
                                Some(s) => match_option_label(field, s).map_or_else(|| (s.to_owned(), true), |l| (l, false)),
                                None => (v.to_string(), false),
                            }).collect();
                            let all_custom = !resolved.is_empty() && resolved.iter().all(|(_, c)| *c);
                            let text = resolved.into_iter()
                                .map(|(t, c)| if !all_custom && c { format!("{t} (write-in)") } else { t })
                                .collect::<Vec<_>>().join(", ");
                            (text, all_custom)
                        }
                        other => (other.to_string(), false),
                    };
                    json!({"question": label, "answer": answer, "write_in": write_in})
                };
                for f in &fields {
                    if let Some((fid, val)) = f["id"].as_str().and_then(|fid| answers.get(fid).map(|v| (fid, v))) {
                        items.push(to_item(fid, val));
                    }
                }
                for (fid, val) in answers {
                    if !fields.iter().any(|f| f["id"].as_str() == Some(fid.as_str())) {
                        items.push(to_item(fid, val));
                    }
                }
            }
            if items.is_empty() {
                let ans = parsed["answer"].as_str().map(str::trim).filter(|s| !s.is_empty())?;
                if title.is_empty() { return None; }
                let options = serde_json::from_str::<Value>(options_json).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
                let write_in = parsed["custom"] == true || (!options.is_empty() && !options.iter().any(|o| o.as_str() == Some(ans)));
                items.push(json!({"question": title, "answer": ans, "write_in": write_in}));
            }
            Some(json!({"id": id, "turn_id": turn, "items": items}))
        }
        _ => None,
    }
}

pub(crate) fn structured_history_for_chat(db: &Connection, chat: &str) -> rusqlite::Result<HashMap<String, Vec<Value>>> {
    let mut query = db.prepare("SELECT id,turn,question,options,fields,response FROM ui_questions WHERE chat=? AND response IS NOT NULL ORDER BY rowid")?;
    let mut by_turn: HashMap<String, Vec<Value>> = HashMap::new();
    for row in query.query_map([chat], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?)))? {
        let (id, turn, q, opts, fields, resp) = row?;
        if let Some(summary) = format_summary(&id, &turn, &q, &opts, fields.as_deref(), &resp) {
            by_turn.entry(turn).or_default().push(summary);
        }
    }
    Ok(by_turn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Database, String) {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        webui::initialize(&conn).unwrap();
        conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,status) VALUES ('chat','request','running')", []).unwrap();
        (crate::agent_host::DatabaseState::open(conn).unwrap(), webui::turn_id("chat", "request"))
    }

    fn ask_json(db: &Database, turn: &str, call: &str, args: &Value) -> Value {
        serde_json::from_str(&ask(db, "chat", turn, Some(call), args, &AtomicBool::new(false)).unwrap()).unwrap()
    }

    #[test]
    fn secret_filter_blocks_credentials_and_allows_ordinary_product_words() {
        for ok in ["What are your home address and postal code?", "Which default token phrase should the transformer visualize?", "Should I pin this card to the top of the board?"] {
            assert!(non_secret(ok), "{ok}");
        }
        for bad in ["What is your password?", "What is your verification code?", "Paste your GitHub access token here", "What is your API token?", "Enter your bank PIN code", "What is your 2FA code?"] {
            assert!(!non_secret(bad), "{bad}");
        }
        let db = crate::agent_host::DatabaseState::open(Connection::open_in_memory().unwrap()).unwrap();
        let err = ask(&db, "chat", "turn", Some("q"), &json!({"question":"Proceed?","options":["Sign in in browser","Use my account credentials"]}), &AtomicBool::new(false)).unwrap_err();
        let body: Value = serde_json::from_str(&err.to_string()).unwrap();
        assert_eq!(body["error_code"], "invalid_arguments");
        assert!(body["summary"].as_str().unwrap().contains("option 2"));
    }

    #[test]
    fn nonblocking_question_lifecycle_legacy_slot_and_parked_visibility() {
        let (db, turn) = fixture();
        let input = json!({"question":"Which city should I use?","outcome_id":"address"});
        let offered = ask_json(&db, &turn, "question-call", &input);
        let id = offered["question_id"].as_str().unwrap().to_owned();
        assert_eq!(offered["status"], "waiting_for_input");
        assert_eq!(ask_json(&db, &turn, "question-call", &input), offered);
        assert_eq!(pending(&db.lock().unwrap(), "chat").unwrap().unwrap()["nonblocking"], true);

        let reply = json!({"answer":"Vancouver"});
        answer(&db, "chat", &id, &reply).unwrap();
        answer(&db, "chat", &id, &reply).unwrap();
        assert_eq!(ask_json(&db, &turn, "question-call", &input), json!({"status":"answered","answer":"Vancouver"}));
        let conn = db.lock().unwrap();
        assert!(pending(&conn, "chat").unwrap().is_none());
        assert!(resolution(&conn, "chat", &turn, &id).unwrap().unwrap().ends_with("Vancouver"));
        assert!(resolution(&conn, "another-chat", &turn, &id).unwrap().is_none());

        // Legacy pending row keeps its slot for one call only.
        conn.execute("INSERT INTO ui_questions(id,chat,turn,question,options,response) VALUES ('legacy','chat',?,'Keep?','[]',NULL)", params![turn]).unwrap();
        drop(conn);
        let first = ask_json(&db, &turn, "first", &json!({"question":"Keep?"}));
        let second = ask_json(&db, &turn, "second", &json!({"question":"Keep?"}));
        assert_eq!(first["question_id"], "legacy");
        assert_ne!(second["question_id"], "legacy");

        // Parked question stays visible until cancelled or superseded.
        let parked_id = second["question_id"].as_str().unwrap();
        let conn = db.lock().unwrap();
        conn.execute("UPDATE native_chat_turns SET status='unverified'", []).unwrap();
        conn.execute("INSERT INTO ui_runtime_results VALUES (?,'unverified',?)", params![turn, json!({"task_completion_status":"waiting_input","waiting_inputs":[format!("question:{parked_id}")]}).to_string()]).unwrap();
        assert_eq!(pending(&conn, "chat").unwrap().unwrap()["approval_id"], parked_id);
        conn.execute("UPDATE ui_runtime_results SET result=json_set(result,'$.input_wait_cancelled',1)", []).unwrap();
        assert!(pending(&conn, "chat").unwrap().is_none());
        conn.execute("UPDATE ui_runtime_results SET result=json_remove(result,'$.input_wait_cancelled')", []).unwrap();
        conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,status) VALUES ('chat','new-task','running')", []).unwrap();
        assert!(pending(&conn, "chat").unwrap().is_none());
    }

    #[test]
    fn follow_up_history_filters_by_chat_turn_and_answered_status() {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        for (id, chat, turn, resp) in [
            ("1", "chat", "turn", Some(json!({"status":"answered","answer":"Canada, remote"}))),
            ("2", "chat", "turn", Some(json!({"status":"skipped"}))),
            ("3", "chat", "turn", None),
            ("4", "other", "turn", Some(json!({"status":"answered","answer":"Private"}))),
            ("5", "chat", "other", Some(json!({"status":"answered","answer":"Other turn"}))),
        ] {
            db.execute("INSERT INTO ui_questions(id,chat,turn,question,options,response) VALUES (?,?,?,'Where?','[]',?)", params![id, chat, turn, resp.map(|v| v.to_string())]).unwrap();
        }
        assert_eq!(history(&db, "chat", "turn").unwrap(), vec![("Where?".into(), "Canada, remote".into())]);
    }

    #[test]
    fn structured_fields_validate_accept_inline_other_and_composer_free_text() {
        let (db, turn) = fixture();
        let qid = ask_json(&db, &turn, "form", &json!({
            "question": "Configure export",
            "fields": [
                {"id": "format", "type": "radio", "label": "Format", "required": true, "options": ["pdf", "zip"]},
                {"id": "extras", "type": "checkbox", "label": "Extras", "options": ["charts", "raw_csv"]},
                {"id": "title", "type": "text", "label": "Title", "required": true},
                {"id": "email", "type": "confirm", "label": "Email when done"}
            ]
        }))["question_id"].as_str().unwrap().to_owned();

        for bad in [
            json!({"answer":"pdf"}),
            json!({"answers":{"format":"pdf"}}),
            json!({"answers":{"format":"   ","title":"Q4"}}),
            json!({"answers":{"format":"pdf","title":"Q4","bogus":"x"}}),
            json!({"answers":{"format":"x".repeat(4097),"title":"Q4"}}),
        ] {
            assert_eq!(answer(&db, "chat", &qid, &bad).unwrap_err().0, 400);
        }
        // Accepts valid structured submission including inline Other custom value.
        assert_eq!(answer(&db, "chat", &qid, &json!({"answers":{"format":"Editorial HTML","extras":["charts","markdown"],"title":"Q4","email":true}})).unwrap()["ok"], true);
        let parsed: Value = serde_json::from_str(&history(&db.lock().unwrap(), "chat", &turn).unwrap()[0].1).unwrap();
        assert_eq!(parsed, json!({"format":"Editorial HTML","extras":["charts","markdown"],"title":"Q4","email":true}));

        // Composer custom text overrides structured form cleanly.
        let q2 = ask_json(&db, &turn, "custom", &json!({"fields":[{"id":"f","type":"radio","label":"Format","required":true,"options":["pdf"]}]}))["question_id"].as_str().unwrap().to_owned();
        assert_eq!(answer_from_composer(&db, "chat", &q2, "Build interactive HTML instead").unwrap()["ok"], true);
        assert!(resolution(&db.lock().unwrap(), "chat", &turn, &q2).unwrap().unwrap().contains("interactive HTML"));
    }

    #[test]
    fn blocking_wait_wakes_on_answer_and_parks_on_timeout() {
        let (db, turn) = fixture();
        let (db_bg, turn_bg) = (db.clone(), turn.clone());
        let handle = std::thread::spawn(move || {
            ask_with_wait(&db_bg, "chat", &turn_bg, Some("block"), &json!({"question":"Style?","options":["Dark","Neon"],"wait":true,"wait_timeout_s":5}), &AtomicBool::new(false), true)
        });
        let qid = (0..50).find_map(|_| {
            std::thread::sleep(Duration::from_millis(20));
            pending(&db.lock().unwrap(), "chat").unwrap().and_then(|p| p["approval_id"].as_str().map(str::to_owned))
        }).expect("blocking question registered");
        assert_eq!(answer(&db, "chat", &qid, &json!({"answer":"Dark"})).unwrap()["resumed_live"], true);
        let res: Value = serde_json::from_str(&handle.join().unwrap().unwrap()).unwrap();
        assert_eq!((&res["status"], &res["answer"], &res["question_id"]), (&json!("answered"), &json!("Dark"), &json!(qid)));

        let parked: Value = serde_json::from_str(&ask_with_wait(&db, "chat", &turn, Some("park"), &json!({"question":"Target?","options":["Local"],"wait":true,"wait_timeout_s":1}), &AtomicBool::new(false), true).unwrap()).unwrap();
        assert_eq!((&parked["status"], &parked["parked"]), (&json!("waiting_for_input"), &json!(true)));
        assert!(!has_live_waiter(parked["question_id"].as_str().unwrap()));
        // Holding an already-parked question returns held=false and does not mutate response.
        let hold_parked = answer(&db, "chat", parked["question_id"].as_str().unwrap(), &json!({"hold": true})).unwrap();
        assert_eq!(hold_parked["held"], false);
    }

    #[test]
    fn engagement_hold_extends_live_wait_past_initial_timeout() {
        let (db, turn) = fixture();
        let (db_bg, turn_bg) = (db.clone(), turn.clone());
        let handle = std::thread::spawn(move || {
            ask_with_wait(&db_bg, "chat", &turn_bg, Some("hold-test"), &json!({"question":"Pick?","options":["A","B"],"wait":true,"wait_timeout_s":1}), &AtomicBool::new(false), true)
        });
        let qid = (0..50).find_map(|_| {
            std::thread::sleep(Duration::from_millis(20));
            pending(&db.lock().unwrap(), "chat").unwrap().and_then(|p| p["approval_id"].as_str().map(str::to_owned))
        }).expect("blocking question registered");
        // Send hold heartbeat while live; sleep past the original 1s timeout; verify waiter is still live!
        let hold_ack = answer(&db, "chat", &qid, &json!({"hold": true})).unwrap();
        assert_eq!(hold_ack["held"], true);
        std::thread::sleep(Duration::from_millis(1200));
        assert!(has_live_waiter(&qid));
        assert_eq!(answer(&db, "chat", &qid, &json!({"answer":"B"})).unwrap()["resumed_live"], true);
        let res: Value = serde_json::from_str(&handle.join().unwrap().unwrap()).unwrap();
        assert_eq!(res["answer"], "B");
    }

    #[test]
    fn structured_summary_maps_options_detects_write_ins_and_skips() {
        let (db, turn) = fixture();
        let qid = ask_json(&db, &turn, "multi", &json!({"fields":[
            {"id":"when","type":"radio","label":"When to squash?","required":true,"options":[{"value":"plan","label":"(Recommended) After plan"}]},
            {"id":"push","type":"radio","label":"Force-push?","required":true,"options":[{"value":"yes","label":"Yes"}]},
            {"id":"extras","type":"checkbox","label":"Cleanup","options":[{"value":"tags","label":"Prune tags"}]}
        ]}))["question_id"].as_str().unwrap().to_owned();
        let ack = answer(&db, "chat", &qid, &json!({"answers":{"when":"plan","push":"#1 and delete","extras":["tags","prune stashes"]}})).unwrap();
        assert_eq!(ack["summary"]["items"], json!([
            {"question":"When to squash?","answer":"(Recommended) After plan","write_in":false},
            {"question":"Force-push?","answer":"#1 and delete","write_in":true},
            {"question":"Cleanup","answer":"Prune tags, prune stashes (write-in)","write_in":false}
        ]));
        let skip_id = ask_json(&db, &turn, "skip", &json!({"question":"Run benchmarks?","options":["Yes","No"]}))["question_id"].as_str().unwrap().to_owned();
        assert_eq!(answer(&db, "chat", &skip_id, &json!({"skip":true})).unwrap()["summary"]["items"][0]["skipped"], true);
        let opt_id = ask_json(&db, &turn, "opt", &json!({"question":"Date?","options":["Today"]}))["question_id"].as_str().unwrap().to_owned();
        assert_eq!(answer_from_composer(&db, "chat", &opt_id, "2026-11-21").unwrap()["summary"]["items"][0]["write_in"], true);
        assert_eq!(structured_history_for_chat(&db.lock().unwrap(), "chat").unwrap()[&turn].len(), 3);
    }
}
