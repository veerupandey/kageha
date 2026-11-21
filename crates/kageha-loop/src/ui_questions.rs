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
const SECRET_PHRASES: &[&str] = &[
    "password", "passcode", "passphrase", "api key", "api token", "access token", "auth token",
    "bearer token", "refresh token", "session token", "oauth token", "personal token",
    "private key", "secret key", "seed phrase", "bank pin", "atm pin", "card pin", "pin code",
    "verification code", "security code", "sign in code", "login code", "2fa code", "one time",
    "recovery code", "code sent", "enter the code", "read me the code",
];

type WaitSlot = Arc<(Mutex<Option<String>>, Condvar)>;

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

fn register_waiter(id: &str) -> (WaitSlot, WaitGuard) {
    let slot: WaitSlot = Arc::new((Mutex::new(None), Condvar::new()));
    if let Ok(mut map) = waiters().lock() {
        map.insert(id.to_owned(), Arc::clone(&slot));
    }
    (slot, WaitGuard(id.to_owned()))
}

pub(crate) fn has_live_waiter(id: &str) -> bool {
    waiters().lock().is_ok_and(|map| map.contains_key(id))
}

fn notify_waiter(id: &str, encoded: String) -> bool {
    let Some(slot) = waiters().lock().ok().and_then(|map| map.get(id).cloned()) else {
        return false;
    };
    let Ok(mut guard) = slot.0.lock() else { return false };
    *guard = Some(encoded);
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
fn payload(
    id: &str,
    chat: &str,
    turn: &str,
    question: &str,
    options: Value,
    fields: Value,
    nonblocking: bool,
    allow_custom: bool,
) -> Value {
    let mut out = json!({"approval_id":id,"action":"ask_human","risk_class":"hitl",
        "session_id":chat,"turn_id":turn,"question":question,"detail":question,"options":options,
        "nonblocking":nonblocking,"allow_custom":allow_custom});
    if fields.as_array().is_some_and(|a| !a.is_empty()) {
        out["fields"] = fields;
    }
    out
}

pub(crate) fn pending(db: &Connection, chat: &str) -> rusqlite::Result<Option<Value>> {
    let mut query = db.prepare_cached(
        "SELECT id,turn,question,options,fields,blocking FROM ui_questions
         WHERE chat=? AND response IS NULL ORDER BY rowid",
    )?;
    let rows = query.query_map([chat], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, i64>(5).unwrap_or(0) != 0,
        ))
    })?;
    for row in rows {
        let (id, turn, question, options, fields, blocking) = row?;
        if let Some(nonblocking) = question_state(db, chat, &turn, &id, blocking)? {
            let parsed_fields = fields
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .unwrap_or(Value::Null);
            return Ok(Some(payload(
                &id, chat, &turn, &question,
                serde_json::from_str(&options).unwrap_or(json!([])),
                parsed_fields, nonblocking, true,
            )));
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
            "text" | "textarea" => {
                let text = val.and_then(Value::as_str).map(str::trim).unwrap_or("");
                if text.is_empty() {
                    if required { return Err((400, format!("Field '{label}' is required"))); }
                    continue;
                }
                if text.len() > 4096 {
                    return Err((400, format!("Field '{label}' exceeds 4096 bytes")));
                }
                cleaned.insert(id.into(), json!(text));
            }
            "radio" | "select" => {
                let text = val.and_then(Value::as_str).map(str::trim).unwrap_or("");
                if text.is_empty() {
                    if required { return Err((400, format!("Select an option for '{label}'"))); }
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
        let handle = (wait && reply.1.is_none()).then(|| register_waiter(&reply.0));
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
        let deadline = Instant::now() + Duration::from_secs(wait_timeout_s);
        let outcome = kageha_core::contracts::request_budget::waiting(|| {
            let mut guard = slot.0.lock().map_err(|_| io::Error::other("Question wait lock poisoned"))?;
            loop {
                if let Some(encoded) = guard.take() {
                    return Ok(Some(encoded));
                }
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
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

fn match_field_option_label(field: Option<&Value>, raw: &str) -> Option<String> {
    field
        .and_then(|f| f["options"].as_array())
        .and_then(|opts| {
            opts.iter().find_map(|o| {
                if let Some(s) = o.as_str() {
                    (s == raw).then(|| s.to_owned())
                } else {
                    (o["value"].as_str() == Some(raw) || o["label"].as_str() == Some(raw))
                        .then(|| o["label"].as_str().or(o["value"].as_str()).unwrap_or(raw).to_owned())
                }
            })
        })
}

pub(crate) fn format_summary(
    id: &str,
    turn: &str,
    question: &str,
    options_json: &str,
    fields_json: Option<&str>,
    response_json: &str,
) -> Option<Value> {
    let parsed: Value = serde_json::from_str(response_json).ok()?;
    let question_trimmed = question.trim();
    match parsed["status"].as_str()? {
        "skipped" => {
            if question_trimmed.is_empty() {
                return None;
            }
            Some(json!({
                "id": id,
                "turn_id": turn,
                "title": question_trimmed,
                "skipped": true,
                "items": [{
                    "question": question_trimmed,
                    "answer": Value::Null,
                    "write_in": false,
                    "skipped": true,
                }]
            }))
        }
        "answered" => {
            let fields = fields_json
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            let options = serde_json::from_str::<Value>(options_json)
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();

            let mut items = Vec::new();
            if let Some(answers) = parsed.get("answers").and_then(Value::as_object) {
                let format_field_item = |field_id: &str, val: &Value| -> Value {
                    let field = fields.iter().find(|f| f["id"].as_str() == Some(field_id));
                    let label = field
                        .and_then(|f| f["label"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(field_id);
                    let kind = field.and_then(|f| f["type"].as_str()).unwrap_or("");
                    let (display, write_in) = match val {
                        Value::String(s) => {
                            if matches!(kind, "radio" | "select") {
                                match match_field_option_label(field, s) {
                                    Some(lbl) => (lbl, false),
                                    None => (s.clone(), true),
                                }
                            } else {
                                (s.clone(), false)
                            }
                        }
                        Value::Bool(b) => (if *b { "Yes".into() } else { "No".into() }, false),
                        Value::Array(arr) => {
                            let resolved: Vec<(String, bool)> = arr
                                .iter()
                                .map(|item| match item.as_str() {
                                    Some(s) => match match_field_option_label(field, s) {
                                        Some(lbl) => (lbl, false),
                                        None => (s.to_owned(), true),
                                    },
                                    None => (item.to_string(), false),
                                })
                                .collect();
                            let all_custom = !resolved.is_empty() && resolved.iter().all(|(_, custom)| *custom);
                            if all_custom {
                                (
                                    resolved.into_iter().map(|(text, _)| text).collect::<Vec<_>>().join(", "),
                                    true,
                                )
                            } else {
                                (
                                    resolved
                                        .into_iter()
                                        .map(|(text, custom)| if custom { format!("{text} (write-in)") } else { text })
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                    false,
                                )
                            }
                        }
                        other => (other.to_string(), false),
                    };
                    json!({
                        "question": label,
                        "answer": display,
                        "write_in": write_in,
                        "skipped": false,
                    })
                };

                for field in &fields {
                    if let Some(field_id) = field["id"].as_str() {
                        if let Some(val) = answers.get(field_id) {
                            items.push(format_field_item(field_id, val));
                        }
                    }
                }
                for (field_id, val) in answers {
                    if !fields.iter().any(|f| f["id"].as_str() == Some(field_id.as_str())) {
                        items.push(format_field_item(field_id, val));
                    }
                }
            }

            if items.is_empty() {
                let ans = parsed["answer"].as_str().map(str::trim).filter(|s| !s.is_empty())?;
                if question_trimmed.is_empty() {
                    return None;
                }
                let is_custom = parsed["custom"] == true
                    || (!options.is_empty() && !options.iter().any(|o| o.as_str() == Some(ans)));
                items.push(json!({
                    "question": question_trimmed,
                    "answer": ans,
                    "write_in": is_custom,
                    "skipped": false,
                }));
            }

            Some(json!({
                "id": id,
                "turn_id": turn,
                "title": question_trimmed,
                "skipped": false,
                "items": items,
            }))
        }
        _ => None,
    }
}

pub(crate) fn structured_history_for_chat(
    db: &Connection,
    chat: &str,
) -> rusqlite::Result<HashMap<String, Vec<Value>>> {
    let mut query = db.prepare(
        "SELECT id,turn,question,options,fields,response FROM ui_questions
         WHERE chat=? AND response IS NOT NULL
         ORDER BY rowid",
    )?;
    let rows = query.query_map([chat], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, String>(5)?,
        ))
    })?;
    let mut by_turn: HashMap<String, Vec<Value>> = HashMap::new();
    for row in rows {
        let (id, turn, question, options, fields, response) = row?;
        if let Some(summary) = format_summary(&id, &turn, &question, &options, fields.as_deref(), &response) {
            by_turn.entry(turn).or_default().push(summary);
        }
    }
    Ok(by_turn)
}

#[cfg(test)]
fn format_display_answer(response_json: &str, fields_json: Option<&str>) -> String {
    let parsed: Value = serde_json::from_str(response_json).unwrap_or(Value::Null);
    if let Some(answers) = parsed.get("answers").and_then(Value::as_object) {
        let fields = fields_json
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let format_entry = |id: &str, val: &Value| -> String {
            let field = fields.iter().find(|f| f["id"].as_str() == Some(id));
            let label = field
                .and_then(|f| f["label"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            let opt_label = |raw: &str| -> String {
                match_field_option_label(field, raw).unwrap_or_else(|| raw.to_owned())
            };
            let display = match val {
                Value::String(s) => opt_label(s),
                Value::Bool(b) => if *b { "Yes".into() } else { "No".into() },
                Value::Array(items) => items
                    .iter()
                    .map(|item| item.as_str().map(opt_label).unwrap_or_else(|| item.to_string()))
                    .collect::<Vec<_>>()
                    .join(", "),
                other => other.to_string(),
            };
            format!("{label}: {display}")
        };
        let mut lines = Vec::new();
        for field in &fields {
            if let Some(id) = field["id"].as_str() {
                if let Some(val) = answers.get(id) {
                    lines.push(format_entry(id, val));
                }
            }
        }
        for (id, val) in answers {
            if !fields.iter().any(|f| f["id"].as_str() == Some(id.as_str())) {
                lines.push(format_entry(id, val));
            }
        }
        if !lines.is_empty() {
            return lines.join("\n");
        }
    }
    parsed["answer"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_answer_maps_field_and_option_labels() {
        let fields = r#"[{"id":"app_meaning","label":"What should \"design an app\" be?","options":[{"label":"A music-learning app","value":"music_app"}]},{"id":"level","label":"Your music background","options":[{"label":"Zero — start from scratch","value":"zero"}]}]"#;
        let response = r#"{"status":"answered","answer":"{\"app_meaning\":\"music_app\",\"level\":\"zero\"}","answers":{"app_meaning":"music_app","level":"zero"}}"#;
        let formatted = format_display_answer(response, Some(fields));
        assert_eq!(
            formatted,
            "What should \"design an app\" be?: A music-learning app\nYour music background: Zero — start from scratch"
        );
    }

    #[test]
    fn questions_may_request_missing_address_but_not_secrets() {
        assert!(non_secret("What are your home address and postal code?"));
        assert!(!non_secret("What is your password?"));
        assert!(!non_secret("What is your verification code?"));
    }

    fn fixture() -> (Database, String) {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        webui::initialize(&connection).unwrap();
        connection.execute("INSERT INTO native_chat_turns(chat_id,request_id,status) VALUES ('chat','request','running')", []).unwrap();
        (
            crate::agent_host::DatabaseState::open(connection).unwrap(),
            webui::turn_id("chat", "request"),
        )
    }

    #[test]
    fn a_question_returns_immediately_and_reuses_the_exact_call() {
        let (db, turn) = fixture();
        let input = json!({"question":"Which city should I use?","outcome_id":"address"});
        let ask_once = || {
            serde_json::from_str::<Value>(
                &ask(
                    &db,
                    "chat",
                    &turn,
                    Some("question-call"),
                    &input,
                    &AtomicBool::new(false),
                )
                .unwrap(),
            )
            .unwrap()
        };
        let offered = ask_once();
        let id = offered["question_id"].as_str().unwrap();
        assert_eq!(offered["status"], "waiting_for_input");
        assert_eq!(offered["outcome_id"], "address");
        assert_eq!(ask_once(), offered);
        let question = pending(&db.lock().unwrap(), "chat").unwrap().unwrap();
        assert_eq!(question["approval_id"], id);
        assert_eq!(question["nonblocking"], true);
        let reply = json!({"answer":"Vancouver"});
        answer(&db, "chat", id, &reply).unwrap();
        answer(&db, "chat", id, &reply).unwrap();
        assert_eq!(
            ask_once(),
            json!({"status":"answered","answer":"Vancouver"})
        );
        let connection = db.lock().unwrap();
        assert!(pending(&connection, "chat").unwrap().is_none());
        assert!(
            resolution(&connection, "chat", &turn, id)
                .unwrap()
                .unwrap()
                .ends_with("Vancouver")
        );
        assert!(
            resolution(&connection, "another-chat", &turn, id)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_legacy_pending_question_keeps_its_reply_slot_without_sharing_it_with_another_call() {
        let (db, turn) = fixture();
        let question = "Which preview should I keep?";
        db.lock()
            .unwrap()
            .execute(
                "INSERT INTO ui_questions(id,chat,turn,question,options,response) VALUES ('legacy','chat',?,?,'[]',NULL)",
                params![turn, question],
            )
            .unwrap();
        let args = json!({"question":question});
        let ask_once = |id| {
            serde_json::from_str::<Value>(
                &ask(&db, "chat", &turn, Some(id), &args, &AtomicBool::new(false)).unwrap(),
            )
            .unwrap()
        };
        let first = ask_once("first");
        let second = ask_once("second");
        assert_eq!(first["question_id"], "legacy");
        assert_ne!(second["question_id"], first["question_id"]);
        let connection = db.lock().unwrap();
        connection
            .execute("DELETE FROM ui_questions WHERE chat='chat'", [])
            .unwrap();
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM ui_question_calls", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn a_parked_question_stays_visible_until_it_is_cancelled_or_superseded() {
        let (db, turn) = fixture();
        let call = ask(
            &db,
            "chat",
            &turn,
            Some("call"),
            &json!({"question":"Which city should I use?"}),
            &AtomicBool::new(false),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&call).unwrap();
        let id = value["question_id"].as_str().unwrap();
        let connection = db.lock().unwrap();
        connection
            .execute("UPDATE native_chat_turns SET status='unverified'", [])
            .unwrap();
        connection.execute("INSERT INTO ui_runtime_results VALUES (?,'unverified',?)", params![
            turn, json!({"task_completion_status":"waiting_input","waiting_inputs":[format!("question:{id}")]}).to_string()
        ]).unwrap();
        let question = pending(&connection, "chat").unwrap().unwrap();
        assert_eq!(question["approval_id"], id);
        assert_eq!(question["nonblocking"], false);
        connection
            .execute(
                "UPDATE ui_runtime_results SET result=json_set(result,'$.input_wait_cancelled',1)",
                [],
            )
            .unwrap();
        assert!(pending(&connection, "chat").unwrap().is_none());
        connection
            .execute(
                "UPDATE ui_runtime_results SET result=json_remove(result,'$.input_wait_cancelled')",
                [],
            )
            .unwrap();
        connection.execute("INSERT INTO native_chat_turns(chat_id,request_id,status) VALUES ('chat','new-task','running')", []).unwrap();
        assert!(pending(&connection, "chat").unwrap().is_none());
    }

    #[test]
    fn invalid_secret_options_explain_the_fix_without_showing_a_question() {
        let db =
            crate::agent_host::DatabaseState::open(Connection::open_in_memory().unwrap()).unwrap();
        let error = ask(
            &db,
            "chat",
            "turn",
            Some("question-call"),
            &json!({"question":"How should I proceed?",
            "options":["Sign in in the browser", "Use my account credentials"]}),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        let body: Value = serde_json::from_str(&error.to_string()).unwrap();
        assert_eq!(body["error_code"], "invalid_arguments");
        let summary = body["summary"].as_str().unwrap();
        assert!(
            summary.contains("option 2") && summary.contains("remove credential-handling options")
        );
    }
    #[test]
    fn follow_up_history_includes_only_answers_from_its_chat_and_turn() {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        for (id, chat, turn, response) in [
            (
                "1",
                "chat",
                "turn",
                Some(json!({"status":"answered","answer":"Canada, remote"})),
            ),
            ("2", "chat", "turn", Some(json!({"status":"skipped"}))),
            ("3", "chat", "turn", None),
            (
                "4",
                "other",
                "turn",
                Some(json!({"status":"answered","answer":"Private answer"})),
            ),
            (
                "5",
                "chat",
                "other",
                Some(json!({"status":"answered","answer":"Different turn"})),
            ),
        ] {
            db.execute(
                "INSERT INTO ui_questions(id,chat,turn,question,options,response) VALUES (?,?,?,'Where?','[]',?)",
                params![id, chat, turn, response.map(|value| value.to_string())],
            )
            .unwrap();
        }
        assert_eq!(
            history(&db, "chat", "turn").unwrap(),
            vec![("Where?".into(), "Canada, remote".into())]
        );
    }

    #[test]
    fn structured_fields_validate_and_format_resolution() {
        let (db, turn) = fixture();
        let raw = ask(
            &db,
            "chat",
            &turn,
            Some("form-call"),
            &json!({
                "question": "Configure the export",
                "fields": [
                    {"id": "format", "type": "radio", "label": "Format", "required": true, "options": ["pdf", "zip"]},
                    {"id": "extras", "type": "checkbox", "label": "Extras", "options": ["charts", "raw_csv"]},
                    {"id": "title", "type": "text", "label": "Title", "required": true},
                    {"id": "email", "type": "confirm", "label": "Email when done"}
                ]
            }),
            &AtomicBool::new(false),
        )
        .unwrap();
        let call: Value = serde_json::from_str(&raw).unwrap();
        let qid = call["question_id"].as_str().unwrap();

        for malformed in [
            json!({"answer":"pdf"}),
            json!({"answer":"pdf","answers":[]}),
            json!({"answers":{"format":"pdf"}}),
        ] {
            assert_eq!(answer(&db, "chat", qid, &malformed).unwrap_err().0, 400);
        }

        // Reject empty required radio choice and unknown fields
        assert!(answer(&db, "chat", qid, &json!({"answers": {"format": "   ", "title": "Q4"}})).is_err());
        assert!(answer(&db, "chat", qid, &json!({"answers": {"format": "pdf", "title": "Q4", "bogus": "x"}})).is_err());

        // Accept valid structured submission
        let ok = answer(
            &db,
            "chat",
            qid,
            &json!({"answers": {"format": "pdf", "extras": ["charts", "raw_csv"], "title": "Q4 Report", "email": true}}),
        )
        .unwrap();
        assert_eq!(ok["ok"], true);

        let conn = db.lock().unwrap();
        let resolved = resolution(&conn, "chat", &turn, qid).unwrap().unwrap();
        assert!(resolved.contains(r#""format":"pdf""#), "{resolved}");
        assert!(resolved.contains(r#""extras":["charts","raw_csv"]"#), "{resolved}");
        assert!(resolved.contains(r#""title":"Q4 Report""#), "{resolved}");
        assert!(resolved.contains(r#""email":true"#), "{resolved}");
        let hist = history(&conn, "chat", &turn).unwrap();
        assert_eq!(hist.len(), 1);
        let parsed: Value = serde_json::from_str(&hist[0].1).unwrap();
        assert_eq!(parsed["format"], "pdf");
        assert_eq!(parsed["extras"], json!(["charts", "raw_csv"]));
        assert_eq!(parsed["title"], "Q4 Report");
        assert_eq!(parsed["email"], true);
    }

    #[test]
    fn non_secret_allows_product_words_like_token_and_pin_while_blocking_real_secrets() {
        assert!(non_secret("Which default token phrase should the transformer visualize?"));
        assert!(non_secret("Should I pin this card to the top of the board?"));
        assert!(!non_secret("Paste your GitHub access token here"));
        assert!(!non_secret("What is your API token?"));
        assert!(!non_secret("Enter your bank PIN code"));
        assert!(!non_secret("What is your 2FA code?"));
    }

    #[test]
    fn blocking_wait_wakes_immediately_on_answer_and_returns_result() {
        let (db, turn) = fixture();
        let db_bg = db.clone();
        let turn_bg = turn.clone();
        let handle = std::thread::spawn(move || {
            ask_with_wait(
                &db_bg,
                "chat",
                &turn_bg,
                Some("blocking-call"),
                &json!({
                    "question": "Which style should the 3D transformer use?",
                    "options": ["Clean dark studio", "Vibrant neon"],
                    "wait": true,
                    "wait_timeout_s": 5
                }),
                &AtomicBool::new(false),
                true,
            )
        });
        // Wait briefly for the blocking question to register
        let mut qid = None;
        for _ in 0..50 {
            if let Some(p) = pending(&db.lock().unwrap(), "chat").unwrap() {
                assert_eq!(p["nonblocking"], false);
                assert_eq!(p["allow_custom"], true);
                qid = p["approval_id"].as_str().map(str::to_owned);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let qid = qid.expect("blocking question should appear in pending()");
        let ack = answer(&db, "chat", &qid, &json!({"answer": "Clean dark studio"})).unwrap();
        assert_eq!(ack["ok"], true);
        assert_eq!(ack["resumed_live"], true);

        let result_raw = handle.join().unwrap().unwrap();
        let result: Value = serde_json::from_str(&result_raw).unwrap();
        assert_eq!(result["status"], "answered");
        assert_eq!(result["answer"], "Clean dark studio");
        assert_eq!(result["question_id"], qid);
    }

    #[test]
    fn blocking_wait_parks_cleanly_after_timeout() {
        let (db, turn) = fixture();
        let raw = ask_with_wait(
            &db,
            "chat",
            &turn,
            Some("park-call"),
            &json!({
                "question": "Pick a deployment target",
                "options": ["Local", "Docker"],
                "wait": true,
                "wait_timeout_s": 1
            }),
            &AtomicBool::new(false),
            true,
        )
        .unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["status"], "waiting_for_input");
        assert_eq!(val["parked"], true);
        assert!(!has_live_waiter(val["question_id"].as_str().unwrap()));
    }

    #[test]
    fn structured_fields_accept_custom_free_text_answer() {
        let (db, turn) = fixture();
        let raw = ask(
            &db,
            "chat",
            &turn,
            Some("custom-form"),
            &json!({
                "question": "Pick export format",
                "fields": [
                    {"id": "format", "type": "radio", "label": "Format", "required": true, "options": ["pdf", "zip"]}
                ]
            }),
            &AtomicBool::new(false),
        )
        .unwrap();
        let qid = serde_json::from_str::<Value>(&raw).unwrap()["question_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let ok = answer_from_composer(&db, "chat", &qid, "Actually build an interactive HTML report instead").unwrap();
        assert_eq!(ok["ok"], true);
        let conn = db.lock().unwrap();
        let res = resolution(&conn, "chat", &turn, &qid).unwrap().unwrap();
        assert!(res.contains("interactive HTML report"), "{res}");
    }

    #[test]
    fn structured_choices_accept_inline_other_values() {
        let fields = vec![
            json!({"id": "style", "type": "radio", "label": "Style", "required": true, "options": [{"value": "minimal", "label": "Minimal"}]}),
            json!({"id": "region", "type": "select", "label": "Region", "options": [{"value": "us", "label": "US"}]}),
            json!({"id": "formats", "type": "checkbox", "label": "Formats", "required": true, "options": [{"value": "pdf", "label": "PDF"}]}),
        ];
        let cleaned = validate_structured_answers(&fields, &json!({
            "style": "Editorial serif",
            "region": "ca-west-1",
            "formats": ["pdf", "markdown"],
        })).unwrap();
        assert_eq!(cleaned, json!({"style": "Editorial serif", "region": "ca-west-1", "formats": ["pdf", "markdown"]}));
        assert!(validate_structured_answers(&fields, &json!({"style": "   ", "formats": ["pdf"]})).is_err());
        assert!(validate_structured_answers(&fields, &json!({"style": "x".repeat(4097), "formats": ["pdf"]})).is_err());
    }
}
