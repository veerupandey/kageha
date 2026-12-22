//! Worker attempts keep logical identity while continuation starts only at a saved safe boundary.
use crate::{
    ui_store::{self as store, db_error, ApiResult},
    webui::{self, Controls, Database},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{io, path::Path};

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS ui_job_current(job_id TEXT PRIMARY KEY,run_id TEXT NOT NULL,request_id TEXT NOT NULL,turn_id TEXT NOT NULL); CREATE TABLE IF NOT EXISTS ui_job_resumes(job_id TEXT NOT NULL,command_id TEXT NOT NULL,run_id TEXT NOT NULL,turn_id TEXT NOT NULL,PRIMARY KEY(job_id,command_id)); CREATE TABLE IF NOT EXISTS ui_turn_checkpoints(turn_id TEXT PRIMARY KEY,messages TEXT NOT NULL,calls TEXT NOT NULL,phase TEXT NOT NULL,updated REAL NOT NULL); CREATE TABLE IF NOT EXISTS ui_job_times(job_id TEXT PRIMARY KEY,started REAL,ended REAL);")?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS ui_checkpoint_images(
        chat_id TEXT NOT NULL,digest TEXT NOT NULL,data TEXT NOT NULL,PRIMARY KEY(chat_id,digest)) WITHOUT ROWID;")?;
    // `phase` is the resume-safety state (`ready`, `dispatching`, `blocked_dispatching`,
    // `unverified`). `step` is the turn step of the last write (`model`,
    // `tools_dispatched`, `tools_done`, `gate`; design section 12) and `state` its data.
    let columns: Vec<String> = db
        .prepare("PRAGMA table_info(ui_turn_checkpoints)")?
        .query_map([], |r| r.get(1))?
        .collect::<Result<_, _>>()?;
    if !columns.iter().any(|name| name == "step") {
        db.execute_batch("ALTER TABLE ui_turn_checkpoints ADD COLUMN step TEXT NOT NULL DEFAULT '';
            ALTER TABLE ui_turn_checkpoints ADD COLUMN state TEXT NOT NULL DEFAULT '{}';")?;
    }
    Ok(())
}
pub(crate) fn attempt(
    db: &Connection,
    id: &str,
    child: &str,
) -> rusqlite::Result<(String, String, String)> {
    db.query_row(
        "SELECT run_id,request_id,turn_id FROM ui_job_current WHERE job_id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map(|r| r.unwrap_or_else(|| (id.into(), "job".into(), webui::turn_id(child, "job"))))
}
/// [`record`] without annotations. The turn observer calls [`record`]; tests use this.
#[cfg(test)]
pub(crate) fn checkpoint(db: &Database, turn: &str, frame: &Value) -> io::Result<()> {
    record(db, "test-chat", turn, frame, &Value::Null)
}
/// The previous checkpoint row of a turn.
struct Previous {
    messages: String,
    calls: String,
    phase: String,
}
/// Writes the turn checkpoint for one runtime frame, one upsert per step (Requirement
/// 13.1, design section 12). `annotations` is Host data the frame does not carry:
/// `effects` (call id to Capability effect) for `tools_dispatched`. The `tools` frame, which precedes
/// admission, marks the batch `dispatching` and keeps the previous step.
pub(crate) fn record(db: &Database, chat: &str, turn: &str, frame: &Value, annotations: &Value) -> io::Result<()> {
    let kind = frame["kind"].as_str().unwrap_or("");
    if !matches!(kind, "model" | "tools" | "tools_dispatched" | "tool_results" | "gate") {
        return Ok(());
    }
    let mut connection = db.lock().map_err(|_| io::Error::other("Checkpoint store unavailable"))?;
    let db = connection.transaction().map_err(io::Error::other)?;
    if matches!(kind, "tools" | "tools_dispatched" | "gate") {
        let meta: Option<(String, String, String, String)> = db
            .query_row(
                "SELECT calls,phase,step,state FROM ui_turn_checkpoints WHERE turn_id=?",
                [turn],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(io::Error::other)?;
        match kind {
            "tools" => {
                let Some((_, prev_phase, _, _)) = meta else {
                    return Err(io::Error::other("Missing pre-dispatch checkpoint"));
                };
                let phase = if prev_phase == "unverified" {
                    "blocked_dispatching"
                } else {
                    "dispatching"
                };
                db.execute(
                    "UPDATE ui_turn_checkpoints SET calls=?,phase=?,updated=? WHERE turn_id=?",
                    params![frame["calls"].to_string(), phase, store::now(), turn],
                )
                .map_err(io::Error::other)?;
            }
            "tools_dispatched" => {
                let Some((_, prev_phase, prev_step, prev_state)) = meta else {
                    return Err(io::Error::other("Missing tool checkpoint"));
                };
                if !matches!(prev_phase.as_str(), "dispatching" | "blocked_dispatching") {
                    return Err(io::Error::other("Invalid checkpoint transition"));
                }
                let mut dispatched = if prev_step == "tools_dispatched" {
                    serde_json::from_str::<Value>(&prev_state)?["dispatched"]
                        .as_array()
                        .cloned()
                        .ok_or_else(|| io::Error::other("Invalid prior tool checkpoint"))?
                } else {
                    Vec::new()
                };
                dispatched.extend(
                    frame["calls"]
                        .as_array()
                        .ok_or_else(|| io::Error::other("Invalid tool checkpoint"))?
                        .iter()
                        .map(|call| {
                            json!({"id":call["id"],"name":call["name"],
                                "effect":annotations["effects"][call["id"].as_str().unwrap_or("")]})
                        }),
                );
                let phase = if prev_phase == "blocked_dispatching" {
                    "blocked_dispatching"
                } else {
                    "dispatching"
                };
                db.execute(
                    "UPDATE ui_turn_checkpoints SET phase=?,updated=?,step='tools_dispatched',state=? WHERE turn_id=?",
                    params![phase, store::now(), json!({"dispatched":dispatched}).to_string(), turn],
                )
                .map_err(io::Error::other)?;
            }
            _ => {
                let Some((_, prev_phase, _, _)) = meta else {
                    return Err(io::Error::other("Missing pre-gate checkpoint"));
                };
                let phase = match prev_phase.as_str() {
                    "ready" => "ready",
                    "unverified" => "unverified",
                    _ => return Err(io::Error::other("Invalid checkpoint transition")),
                };
                db.execute(
                    "UPDATE ui_turn_checkpoints SET phase=?,updated=?,step='gate',state=? WHERE turn_id=?",
                    params![phase, store::now(), json!({"gate":{"status":frame["status"],"rejections":frame["rejections"]}}).to_string(), turn],
                )
                .map_err(io::Error::other)?;
            }
        }
        return db.commit().map_err(io::Error::other);
    }
    let previous: Option<Previous> = db
        .query_row(
            "SELECT messages,calls,phase FROM ui_turn_checkpoints WHERE turn_id=?",
            [turn],
            |r| Ok(Previous { messages: r.get(0)?, calls: r.get(1)?, phase: r.get(2)? }),
        )
        .optional()
        .map_err(io::Error::other)?;
    let (messages, calls, phase, step, state): (String, String, &str, String, String) = match kind {
        "model" => (
            {
                let mut messages: Vec<Value> = serde_json::from_value(frame["messages"].clone())?;
                crate::ui_turn_checkpoints::store_images(&db, chat, &mut messages)?;
                serde_json::to_string(&messages)?
            },
            "[]".into(),
            if previous
                .as_ref()
                .is_some_and(|p| p.phase == "unverified" || p.phase == "blocked_dispatching")
            {
                "unverified"
            } else {
                "ready"
            },
            "model".into(),
            "{}".into(),
        ),
        _ => {
            let Some(Previous { messages, calls, phase, .. }) = previous else {
                return Err(io::Error::other("Missing tool checkpoint"));
            };
            if !matches!(phase.as_str(), "dispatching" | "blocked_dispatching") {
                return Err(io::Error::other("Invalid checkpoint transition"));
            }
            let mut messages: Vec<Value> = serde_json::from_str(&messages)?;
            let calls: Value = serde_json::from_str(&calls)?;
            let results = kageha_runtime::turn::append_checkpoint_results(&mut messages, &calls, frame)?;
            crate::ui_turn_checkpoints::store_images(&db, chat, &mut messages)?;
            let uncertain = results.iter().any(|r| {
                r["is_error"] == true
                    && [
                        "receipt_pending",
                        "uncertain",
                        "not_confirmed",
                        "outcome_unknown",
                    ]
                    .iter()
                    .any(|needle| r["content"].as_str().unwrap_or("").contains(needle))
            });
            kageha_runtime::turn::compact_tool_output(&mut messages);
            let ids: Vec<&Value> = results.iter().map(|result| &result["tool_call_id"]).collect();
            (
                json!(messages).to_string(),
                "[]".into(),
                if uncertain || phase == "blocked_dispatching" {
                    "unverified"
                } else {
                    "ready"
                },
                "tools_done".into(),
                json!({"tool_call_ids":ids}).to_string(),
            )
        }
    };
    if messages.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other("Checkpoint exceeds limit"));
    }
    db.execute("INSERT INTO ui_turn_checkpoints(turn_id,messages,calls,phase,updated,step,state) VALUES (?,?,?,?,?,?,?) ON CONFLICT(turn_id) DO UPDATE SET messages=excluded.messages,calls=excluded.calls,phase=excluded.phase,updated=excluded.updated,step=excluded.step,state=excluded.state",params![turn,messages,calls,phase,store::now(),step,state]).map_err(io::Error::other)?;
    db.commit().map_err(io::Error::other)
}
pub(crate) fn resume_state(db: &Connection, turn: &str, state: &str) -> rusqlite::Result<Value> {
    let phase: Option<String> = db
        .query_row(
            "SELECT phase FROM ui_turn_checkpoints WHERE turn_id=?",
            [turn],
            |r| r.get(0),
        )
        .optional()?;
    let reason = if !matches!(state, "failed" | "cancelled" | "interrupted" | "unverified") {
        Some("Only a stopped agent can continue.")
    } else {
        match phase.as_deref() {
            Some("ready") => None,
            Some("dispatching" | "blocked_dispatching" | "unverified") => {
                Some("An earlier step couldn't be confirmed, so Kageha won't repeat it. Check the site to see whether it went through, or ask Kageha to check.")
            }
            _ => Some("This older run can't be resumed. Its history is kept; start a new task instead."),
        }
    };
    Ok(json!({"allowed":reason.is_none(),"reason":reason,"requires_confirmation":true}))
}

/// Whether the "Resume task" button can continue the chat turn `turn` that ended with
/// `status` (Requirement 13.5). Unlike a worker's [`resume_state`], a chat turn can also
/// continue from a batch that was in flight when it stopped: [`chat_resume`] hands the
/// batch to the resumed turn, which resolves it by effect. The request budget must also
/// allow another model call.
pub(crate) fn chat_resume_state(db: &Connection, turn: &str, status: &str) -> rusqlite::Result<Value> {
    let reason = match chat_resume_blocker(db, turn, status)? {
        Some(reason) => Some(reason),
        None => exhausted_budget(db, turn)?,
    };
    Ok(json!({"allowed":reason.is_none(),"reason":reason,"requires_confirmation":true}))
}

/// The checkpoint reason a stopped chat turn cannot continue, if any. A `ready`
/// checkpoint continues from its messages; a `dispatching` one written by the turn
/// observer (non-empty `step`) continues after its batch is resolved. A checkpoint after
/// an unconfirmed action (`unverified`, `blocked_dispatching`) does not continue.
fn chat_resume_blocker(db: &Connection, turn: &str, status: &str) -> rusqlite::Result<Option<String>> {
    if !matches!(status, "failed" | "cancelled" | "interrupted" | "unverified") {
        return Ok(Some("Only a stopped agent can continue.".into()));
    }
    // A turn that stopped as uncertain (for example an in-flight action without a
    // receipt after a restart) would stop again at once; its receipt decides.
    let result: Option<String> = db
        .query_row("SELECT result FROM ui_runtime_results WHERE turn=?", [turn], |r| r.get(0))
        .optional()?;
    if result
        .and_then(|result| serde_json::from_str::<Value>(&result).ok())
        .is_some_and(|result| result["uncertain"] == true || result["delivery_status"] == "uncertain")
    {
        return Ok(Some("An earlier step couldn't be confirmed, so Kageha won't repeat it. Check the site to see whether it went through, or ask Kageha to check.".into()));
    }
    let checkpoint: Option<(String, String)> = db
        .query_row("SELECT phase,step FROM ui_turn_checkpoints WHERE turn_id=?", [turn], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(match checkpoint {
        Some((phase, _)) if phase == "ready" => None,
        Some((phase, step)) if phase == "dispatching" && !step.is_empty() => None,
        Some((phase, _)) if matches!(phase.as_str(), "dispatching" | "blocked_dispatching" | "unverified") => {
            Some("An earlier step couldn't be confirmed, so Kageha won't repeat it. Check the site to see whether it went through, or ask Kageha to check.".into())
        }
        _ => Some("This older run can't be resumed. Its history is kept; start a new task instead.".into()),
    })
}

/// The reason the request of chat turn `turn` cannot make another model call, if its
/// pinned request budget (`ui_persistence`) has no model calls or active time left. A
/// request without a budget (persistence disabled) has only its per-turn limit.
pub(crate) fn exhausted_budget(db: &Connection, turn: &str) -> rusqlite::Result<Option<String>> {
    let budget: Option<String> = db
        .query_row(
            "SELECT json_extract(spec,'$.input.configuration.request_budget_id') FROM ui_runtime_runs WHERE id=?",
            [turn],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(budget) = budget else { return Ok(None) };
    let row: Option<(i64, i64, i64, i64, Option<i64>)> = db
        .query_row(
            "SELECT used_model_calls,max_model_calls,active_ms,max_duration_ms,stop_at_ms FROM ui_request_budgets WHERE id=?",
            [&budget],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    Ok(match row {
        None => Some("The budget of this request is missing, so it cannot continue. Start a new request instead.".into()),
        Some((_, _, _, _, Some(stop))) if stop <= crate::ui_persistence::now_ms() =>
            Some("The explicit stop time for this request has passed.".into()),
        Some((used, max, _, _, _)) if used >= max => Some(format!(
            "This request has used all {max} of its model calls, so it cannot continue. Start a new request instead."
        )),
        Some((_, _, active, max_ms, _)) if active >= max_ms => Some(format!(
            "This request has used all {} minutes of its active time, so it cannot continue. Start a new request instead.",
            (max_ms + 59_999) / 60_000
        )),
        _ => None,
    })
}

/// The chat turn the submission `payload` continues, or `None` for a new request
/// (Requirement 13.5, design section 12). Only explicit fields resume: `resume: true`
/// (sent by the UI "Resume task" button) continues the latest turn of `chat` before
/// `request`, and `resume_turn_id` names that turn. The message text is never
/// classified, so a typed "Resume task" starts a new request. A `resume: true` without a
/// saved turn is refused rather than started as a new request.
pub(crate) fn resume_source(db: &Connection, chat: &str, request: &str, payload: &Value) -> ApiResult<Option<String>> {
    let resume = match &payload["resume"] {
        Value::Null => false,
        Value::Bool(resume) => *resume,
        _ => return Err((400, "resume must be true or false".into())),
    };
    if let Some(source) = payload.get("resume_turn_id").filter(|value| !value.is_null()) {
        let source = source.as_str().filter(|source| !source.is_empty())
            .ok_or_else(|| (400, "resume_turn_id must be a turn id".to_owned()))?;
        return Ok(Some(source.to_owned()));
    }
    if !resume {
        return Ok(None);
    }
    let latest: Option<String> = db
        .query_row(
            "SELECT request_id FROM native_chat_turns WHERE chat_id=? AND request_id!=? ORDER BY sequence DESC LIMIT 1",
            params![chat, request],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    latest
        .map(|latest| Some(webui::turn_id(chat, &latest)))
        .ok_or_else(|| (409, "This chat has no saved task to resume. Start a new request instead.".into()))
}

/// The saved transcript of the chat's latest turn without its system prompts, ending
/// with that turn's answer, so a new message continues the same thread. `None` when
/// the turn has no `ready` checkpoint, for example after an unconfirmed action.
pub(crate) fn thread_trace(db: &Connection, chat: &str) -> io::Result<Option<Vec<Value>>> {
    let latest: Option<(String, Option<String>)> = db.query_row(
        "SELECT request_id,answer FROM native_chat_turns WHERE chat_id=? AND status NOT IN ('running','waiting_for_unlock') ORDER BY sequence DESC LIMIT 1",
        [chat], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(io::Error::other)?;
    let Some((request, answer)) = latest else { return Ok(None) };
    let saved: Option<String> = db.query_row(
        "SELECT messages FROM ui_turn_checkpoints WHERE turn_id=? AND phase='ready'",
        [webui::turn_id(chat, &request)], |row| row.get(0),
    ).optional().map_err(io::Error::other)?;
    let Some(mut messages) = saved.map(|text| serde_json::from_str::<Vec<Value>>(&text)).transpose()? else { return Ok(None) };
    messages.retain(|message| message["role"] != "system");
    // Old screenshots are stale: the agent re-observes rather than carrying them.
    for message in &mut messages {
        if let Some(parts) = message["content"].as_array_mut() {
            parts.retain(|part| !part["type"].as_str().is_some_and(|kind| kind.starts_with("image")));
        }
    }
    crate::ui_turn_checkpoints::restore_images(db, chat, &mut messages)?;
    if let Some(answer) = answer.filter(|answer| !answer.trim().is_empty()) {
        messages.push(json!({"role":"assistant","content":answer}));
    }
    Ok(Some(messages))
}

/// Appended to the checkpoint messages of a chat turn continued from a `ready` checkpoint.
pub(crate) const CHAT_RESUME_NOTE: &str = "Continue from the saved checkpoint.";

/// Continues the stopped chat turn `source` as the new turn `next` of the same logical
/// request (Requirement 13.5): `next` inherits the pinned configuration, so the request
/// budget (`request_budget_id`) and receipts carry over, and its
/// messages are the checkpoint's. A batch in flight in the checkpoint is handed to
/// the resumed turn, which resolves it by effect before the first model call.
pub(crate) fn chat_resume(
    db: &Connection,
    next: &mut kageha_runtime::lifecycle::RunSpec,
    source: &str,
    recovery: &Value,
) -> ApiResult<()> {
    resume_checkpoint(db, next, source, recovery, false).map(|_| ())
}

fn resume_checkpoint(
    db: &Connection,
    next: &mut kageha_runtime::lifecycle::RunSpec,
    source: &str,
    recovery: &Value,
    automatic: bool,
) -> ApiResult<Option<Value>> {
    let conflict = |message: &str| (409, message.to_owned());
    let chat = &next.session;
    let (request, status): (String, String) = db.query_row(
        "SELECT request_id,status FROM native_chat_turns WHERE chat_id=? AND request_id!=? ORDER BY sequence DESC LIMIT 1",
        params![chat,next.request], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional().map_err(db_error)?.ok_or_else(|| conflict("No saved turn to resume."))?;
    if webui::turn_id(chat, &request) != source {
        return Err(conflict("This chat has a newer turn. Refresh before resuming."));
    }
    // Every continuation calls the model again, so a used-up budget refuses it.
    if let Some(reason) = exhausted_budget(db, source).map_err(db_error)? {
        return Err(conflict(&reason));
    }
    let blocker = chat_resume_blocker(db, source, &status).map_err(db_error)?;
    let review = matches!(recovery["recovery_mode"].as_str(), Some("recheck" | "continue"));
    if let Some(reason) = blocker.filter(|_| !(status == "completed" && review)) {
        return Err(conflict(&reason));
    }
    let checkpoint: Option<(String, String)> = db.query_row(
        "SELECT messages,phase FROM ui_turn_checkpoints WHERE turn_id=? AND (phase='ready' OR (phase='dispatching' AND step!=''))",
        [source], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(db_error)?;
    let (messages, phase) = checkpoint.ok_or_else(||
        conflict("There is no confirmed checkpoint. Inspect the original action receipt before continuing.")
    )?;
    // A batch in flight is resolved by the new turn before its first model call; its
    // results and the continuation note follow the checkpoint messages.
    let in_flight = phase != "ready";
    let mut messages: Vec<Value> = serde_json::from_str(&messages).map_err(db_error)?;
    crate::ui_turn_checkpoints::store_images(db, chat, &mut messages).map_err(db_error)?;
    let spec: String = db.query_row("SELECT spec FROM ui_runtime_runs WHERE id=?", [source], |row| row.get(0))
        .optional().map_err(db_error)?.ok_or_else(|| conflict("Original runtime record unavailable."))?;
    let prior: kageha_runtime::lifecycle::RunSpec = serde_json::from_str(&spec).map_err(db_error)?;
    let current = &next.input["configuration"];
    let mut config = prior.input["configuration"].clone();
    for key in CONTINUATION_KEYS {
        if let Some(config) = config.as_object_mut() { config.remove(key); }
    }
    if prior.session != *chat || prior.agent != next.agent || prior.depth != 0
        || config["remote"] != current["remote"] || config["machine"] != current["machine"]
        || prior.input["workspace"] != next.input["workspace"]
        || !config["workflow"].is_null()
    {
        return Err(conflict("The original workspace, agent, or execution target cannot be resumed here."));
    }
    let scope = crate::ui_persistence::task_scope(db, source).map_err(db_error)?;
    if store::get(db, "task-scope", source).map_err(db_error)?.is_some_and(|task| task["chat"] != *chat) {
        return Err(conflict("The saved task belongs to another chat."));
    }
    config["browser_decisions"] = current["browser_decisions"].clone();
    if !automatic {
        let model_override = recovery.get("model").is_some()
            || recovery.get("model_roles").is_some()
            || current["model"].as_str().is_some_and(|m| !m.is_empty())
            || current["model_chains"]["executor"].as_array().is_some_and(|a| !a.is_empty());
        if model_override {
            config["model"] = current["model"].clone();
            config["model_chains"] = current["model_chains"].clone();
            config["planner_model"] = current["planner_model"].clone();
            config["reasoning_effort"] = current["reasoning_effort"].clone();
        } else if recovery.get("reasoning_effort").is_some() || current["reasoning_effort"].is_string() {
            config["reasoning_effort"] = current["reasoning_effort"].clone();
        }
        if recovery.get("harness_mode").is_some() {
            config["harness_mode"] = current["harness_mode"].clone();
        }
    }
    config["resume_checkpoint"] = json!(true);
    config["resumed_from_turn"] = json!(source);
    config["plan_transition"] = json!(false);
    config["resume_receipts"] = json!(completed_receipts(&messages));
    let carried_plan = crate::ui_task_plan::carry_over(db, chat, source, &next.turn).map_err(db_error)?;
    let plan_summary = carried_plan.as_ref().and_then(crate::ui_task_plan::resume_summary);
    if !in_flight {
        if !automatic {
            let note = match &plan_summary {
                Some(summary) => format!("{CHAT_RESUME_NOTE}\n{summary}"),
                None => CHAT_RESUME_NOTE.to_owned(),
            };
            messages.push(json!({"role":"user","content":note}));
        }
        if !automatic && config["request_budget_id"].is_null() {
            // Without persistence, the runtime has no recovery keys to resolve at
            // its next checkpoint. A manual resume can still include saved replies.
            let mut statement = db.prepare(
                "SELECT substr(i.value,length('question:')+1) FROM ui_runtime_results r,
                 json_each(r.result,'$.waiting_inputs') i WHERE r.turn=? AND i.value LIKE 'question:%'",
            ).map_err(db_error)?;
            for id in statement.query_map([source], |row| row.get::<_, String>(0)).map_err(db_error)? {
                if let Some(reply) = crate::ui_questions::resolution(db, chat, source, &id.map_err(db_error)?).map_err(db_error)? {
                    messages.push(json!({"role":"user","content":reply}));
                }
            }
        }
    }
    next.objective = prior.objective;
    next.input["messages"] = json!(messages);
    next.input["max_model_calls"] = prior.input["max_model_calls"].clone();
    next.input["configuration"] = config;
    store::put(db, "task-scope", &next.turn, json!({"chat":chat,"root":scope})).map_err(db_error)?;
    db.execute(
        "INSERT OR REPLACE INTO ui_turn_uploads SELECT chat_id,?1,paths FROM ui_turn_uploads WHERE chat_id=?2 AND request_id=?3",
        params![next.request,chat,request],
    ).map_err(db_error)?;
    if status != "completed" || recovery["recovery_mode"] == "continue" {
        crate::ui_schedules::continue_email_result(db, chat, &request, &next.request)?;
        crate::ui_schedules::continue_reflex_result(db, chat, &request, &next.request)?;
    }
    Ok(carried_plan)
}

// Reset the retry chain when resuming a checkpoint. Older journals can
// still carry throttle-only metadata, so strip those fields on read.
const CONTINUATION_KEYS: [&str; 5] = [
    "throttle_continuation", "throttle_resumes", "resume_not_before",
    "auto_recovery_continuation", "auto_recovery_resumes",
];
const MAX_AUTO_RECOVERY_RESUMES: u64 = 2;
const MAX_PERSISTENT_RESUMES: u64 = 64;

// Absolute due times survive process exit and sleep. A late wake dispatches
// only the single staged successor, never a backlog of missed attempts.
fn recovery_due(cfg: &Value, attempts: u64, status: &str, detail: &Value, now: f64) -> Option<f64> {
    let restart = status == "interrupted" || detail["failure_code"] == "runtime_disconnected";
    let extended = cfg["execution_policy"]["mode"] == "persistent"
        && cfg["request_budget_id"].is_string()
        && (restart || detail["retryable_provider"] == true);
    let limit = if extended { MAX_PERSISTENT_RESUMES } else { MAX_AUTO_RECOVERY_RESUMES };
    if attempts >= limit { return None; }
    let base = if restart { 1.5 } else { 4.0 };
    let backoff = if extended { (base * (1u64 << attempts.min(10)) as f64).min(900.0) } else { base };
    let retry_after = detail["retry_after_ms"].as_u64().unwrap_or_default() as f64 / 1000.0;
    let due = now + backoff.max(retry_after);
    // At the cutoff the budget guard finalizes the request without another call.
    Some(cfg["stop_at_ms"].as_i64().map_or(due, |stop| due.min(stop as f64 / 1000.0)))
}

/// Follow only supervisor-created successors in this chat. A later manual
/// continuation or unrelated message never belongs to the original request.
pub(crate) fn recovery_tip(db: &Connection, chat: &str, turn: &str) -> rusqlite::Result<String> {
    let mut current = turn.to_owned();
    let mut linked = db.prepare(
        "SELECT 1 FROM ui_runtime_runs WHERE id=?
         AND json_extract(spec,'$.session')=?
         AND json_extract(spec,'$.input.configuration.chat_resume_source')=?
         AND json_extract(spec,'$.input.configuration.auto_recovery_continuation')=1",
    )?;
    for _ in 0..MAX_PERSISTENT_RESUMES {
        let next = webui::turn_id(chat, &format!("recover-{current}"));
        if !linked.exists(params![next, chat, current])? { break; }
        current = next;
    }
    Ok(current)
}

pub(crate) fn recovery_blocker(db: &Connection, run: &kageha_runtime::lifecycle::RunSpec) -> io::Result<Option<String>> {
    if let Some(reason) = exhausted_budget(db, &run.turn).map_err(io::Error::other)? {
        return Ok(Some(reason));
    }
    if !chat_open_for_continuation(db, &run.session)?
        || !remote_target_matches(db, &run.session, &run.input["configuration"])?
        || !latest_turn(db, &run.session)?.is_some_and(|(id, state)| id == run.request && state == "running")
    {
        return Ok(Some("The session or execution target changed while waiting for recovery.".into()));
    }
    Ok(None)
}

fn latest_turn(db: &Connection, chat: &str) -> io::Result<Option<(String, String)>> {
    db.query_row(
        "SELECT request_id,status FROM native_chat_turns WHERE chat_id=? ORDER BY sequence DESC LIMIT 1",
        [chat], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional().map_err(io::Error::other)
}

fn chat_open_for_continuation(db: &Connection, chat: &str) -> io::Result<bool> {
    let busy: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_pending_admissions WHERE chat_id=?1 AND interrupted=0
                      UNION ALL SELECT 1 FROM ui_session_flags WHERE chat_id=?1 AND archived=1)",
        [chat], |r| r.get(0),
    ).map_err(io::Error::other)?;
    Ok(!busy && crate::ui_session_lifecycle::status(db, chat).map_err(io::Error::other)?["status"] == "open")
}

fn remote_target_matches(db: &Connection, chat: &str, cfg: &Value) -> io::Result<bool> {
    let binding = store::get(db, "remote-session", chat).map_err(io::Error::other)?
        .filter(|v| v["active"] == true);
    let matched = match binding {
        Some(b) => crate::ui_remote::saved_host(db, b["host_id"].as_str().unwrap_or_default())
            .map_err(io::Error::other)?.as_ref() == Some(&cfg["remote"]),
        None => cfg["remote"].is_null(),
    };
    Ok(matched && !cfg["machine"].is_string())
}

fn stage_continuation(
    db: &Connection, chat: &str, source: &str, next: &kageha_runtime::lifecycle::RunSpec,
    user_msg: &str, status_label: &str,
) -> io::Result<()> {
    db.execute(
        "INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'running')",
        params![chat, next.request, user_msg],
    ).map_err(io::Error::other)?;
    db.execute("INSERT INTO ui_run_specs VALUES (?,?,?)", params![chat, next.request, next.input["configuration"].to_string()])
        .map_err(io::Error::other)?;
    crate::runtime_host::prepare(db, next).map_err(io::Error::other)?;
    crate::native_channels::inherit_telegram_origin(db, chat, source, &next.turn).map_err(io::Error::other)?;
    webui::insert_event(db, chat, &next.turn, "status", json!({"label": status_label})).map_err(io::Error::other)
}

fn recoverable_failure(native_status: &str, detail: &Value) -> bool {
    if detail["uncertain"] == true || detail["not_dispatched"] == true || !detail["delivery_status"].is_null()
        || detail["retryable_provider"] == false {
        return false;
    }
    native_status == "interrupted" || (native_status == "failed" && match detail["failure_code"].as_str() {
        Some("runtime_disconnected" | "provider_throttled" | "provider_timeout") => true,
        Some("execution_failed") => {
            let lower = detail["failure_detail"].as_str().unwrap_or("").to_ascii_lowercase();
            !["401", "403", "unauthorized", "invalid_api_key", "permission denied", "quota", "billing"].iter().any(|n| lower.contains(n))
        }
        _ => false,
    })
}

pub(crate) fn prepare_failure_resume(db: &Connection, chat: &str, source: &str, native_status: &str, detail: &Value) -> io::Result<bool> {
    if !recoverable_failure(native_status, detail) { return Ok(false); }
    let Some((request, status)) = latest_turn(db, chat)? else { return Ok(false) };
    if webui::turn_id(chat, &request) != source || !matches!(status.as_str(), "interrupted" | "failed") || !chat_open_for_continuation(db, chat)? {
        return Ok(false);
    }
    let Some((spec, phase)): Option<(String, Option<String>)> = db.query_row(
        "SELECT r.spec,c.phase FROM ui_runtime_runs r LEFT JOIN ui_turn_checkpoints c ON c.turn_id=r.id WHERE r.id=?",
        [source], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional().map_err(io::Error::other)? else { return Ok(false) };
    if phase.as_deref() != Some("ready") { return Ok(false); }
    let mut next: kageha_runtime::lifecycle::RunSpec = serde_json::from_str(&spec)?;
    let cfg = &next.input["configuration"];
    let attempts = cfg["auto_recovery_resumes"].as_u64().unwrap_or(0);
    let Some(due) = recovery_due(cfg, attempts, native_status, detail, store::now()) else { return Ok(false) };
    if next.session != chat || next.turn != source || next.depth != 0 || !cfg["workflow"].is_null()
        || chat_resume_blocker(db, source, &status).map_err(io::Error::other)?.is_some()
        || exhausted_budget(db, source).map_err(io::Error::other)?.is_some()
        || !remote_target_matches(db, chat, cfg)?
    {
        return Ok(false);
    }
    let next_request = format!("recover-{source}");
    if db.query_row("SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=? AND request_id=?)", params![chat, &next_request], |r| r.get::<_, bool>(0)).map_err(io::Error::other)? {
        return Ok(false);
    }
    next.request = next_request;
    next.turn = webui::turn_id(chat, &next.request);
    next.id = next.turn.clone();
    let carried = resume_checkpoint(db, &mut next, source, &Value::Null, true).map_err(|(_, e)| io::Error::other(e))?;
    let cause = if native_status == "interrupted" { "Kageha restarted while working" } else { detail["failure_code"].as_str().unwrap_or("a transient interruption") };
    let mut note = format!("The previous turn stopped unexpectedly ({cause}). Continue seamlessly from the saved checkpoint without repeating completed work.");
    if let Some(s) = carried.as_ref().and_then(crate::ui_task_plan::resume_summary) { note.push('\n'); note.push_str(&s); }
    next.input["messages"].as_array_mut().ok_or_else(|| io::Error::other("Resumed checkpoint messages are missing"))?.push(json!({"role":"system","content":note}));
    let cfg = &mut next.input["configuration"];
    cfg["auto_recovery_continuation"] = json!(true);
    cfg["auto_recovery_resumes"] = json!(attempts + 1);
    cfg["resume_not_before"] = json!(due);
    cfg["chat_resume_source"] = json!(source);
    let label = carried.as_ref().and_then(crate::ui_task_plan::next_step_hint)
        .map(|(i, l)| format!("Resuming step {i}: {l}…"))
        .unwrap_or_else(|| "Resuming from saved checkpoint…".into());
    stage_continuation(db, chat, source, &next, "", &label)?;
    Ok(true)
}

/// Called with the resolution or terminal projection transaction open. The
/// latest native turn is the eligibility fence, so concurrent resolutions
/// share its one deterministic successor and cannot revive a superseded task.
pub(crate) fn prepare_input_resume(db: &Connection, chat: &str) -> io::Result<()> {
    let Some((request, status)) = latest_turn(db, chat)?.filter(|(_, s)| s == "unverified") else { return Ok(()) };
    let source = webui::turn_id(chat, &request);
    let Some((spec, result, phase)): Option<(String, String, Option<String>)> = db.query_row(
        "SELECT r.spec,x.result,c.phase FROM ui_runtime_runs r JOIN ui_runtime_results x ON x.turn=r.id
         LEFT JOIN ui_turn_checkpoints c ON c.turn_id=r.id
         WHERE r.id=? AND x.status='unverified' AND json_extract(x.result,'$.task_completion_status')='waiting_input'
         AND COALESCE(json_extract(x.result,'$.input_wait_cancelled'),0)=0",
        [&source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional().map_err(io::Error::other)? else { return Ok(()) };
    if !chat_open_for_continuation(db, chat)? { return Ok(()); }
    let mut next: kageha_runtime::lifecycle::RunSpec = serde_json::from_str(&spec)?;
    let configuration = &next.input["configuration"];
    if next.session != chat || next.turn != source || next.depth != 0 || !configuration["workflow"].is_null() { return Ok(()); }
    let result: Value = serde_json::from_str(&result)?;
    let root = crate::ui_persistence::task_scope(db, &source)?;
    let mut consumed = configuration["input_resume_resolutions"].as_object().cloned().unwrap_or_default();
    let mut resolved = Vec::new();
    for key in result["waiting_inputs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if let Some(id) = key.strip_prefix("browser-handoff:") {
            let returned: Option<(String, String)> = db.query_row(
                "SELECT json_extract(target,'$.identity.tab'),generation FROM ui_browser_handoffs
                 WHERE chat=? AND turn=? AND id=? AND state='returned' AND generation IS NOT NULL",
                params![chat, root, id], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional().map_err(io::Error::other)?;
            if let Some((tab, generation)) = returned.filter(|(_, rev)| consumed.get(key).and_then(Value::as_str) != Some(rev.as_str())) {
                consumed.insert(key.to_owned(), json!(generation));
                resolved.push(json!({"handoff_id":id,"tab_handle":tab}));
            }
        } else if let Some(id) = key.strip_prefix("question:") {
            if !consumed.contains_key(key) && crate::ui_questions::resolution(db, chat, &source, id)?.is_some() {
                consumed.insert(key.to_owned(), Value::Bool(true));
                resolved.push(json!({"question_id":id}));
            }
        }
    }
    if resolved.is_empty() { return Ok(()); }

    let stop = if let Some(reason) = chat_resume_blocker(db, &source, &status).map_err(io::Error::other)? { Some(reason) }
        else if phase.as_deref() != Some("ready") { Some("The last step needs review before automatic continuation. Resume the task to check its saved results.".into()) }
        else if configuration["request_budget_id"].as_str().is_none() { Some("Automatic continuation was disabled for this request. Resume the task to continue.".into()) }
        else if let Some(reason) = exhausted_budget(db, &source).map_err(io::Error::other)? { Some(reason) }
        else if !remote_target_matches(db, chat, configuration)? { Some("The execution target changed. Restore the original target and resume the task.".into()) }
        else { None };
    if let Some(reason) = stop {
        db.execute("UPDATE ui_runtime_results SET result=json_set(result,'$.input_wait_blocker',?) WHERE turn=?", params![reason, source]).map_err(io::Error::other)?;
        return Ok(());
    }

    next.request = format!("input-{source}");
    next.turn = webui::turn_id(chat, &next.request);
    next.id = next.turn.clone();
    let carried = resume_checkpoint(db, &mut next, &source, &Value::Null, true).map_err(|(_, e)| io::Error::other(e))?;
    let mut notes = format!("The owner resolved these waiting items. For a browser return, inspect the original tab and verify the current field before any input. The tab may still need work. {}", json!(resolved));
    if let Some(s) = carried.as_ref().and_then(crate::ui_task_plan::resume_summary) { notes.push('\n'); notes.push_str(&s); }
    next.input["messages"].as_array_mut().ok_or_else(|| io::Error::other("Resumed checkpoint messages are missing"))?.push(json!({"role":"system","content":notes}));
    let cfg = &mut next.input["configuration"];
    cfg["input_continuation"] = json!(true);
    cfg["input_resume_resolutions"] = Value::Object(consumed);
    if cfg["input_origin_request"].is_null() { cfg["input_origin_request"] = json!(request); }
    cfg["chat_resume_source"] = json!(source);
    stage_continuation(db, chat, &source, &next, "Continuing after your input", "Continuing after your input…")?;
    db.execute("UPDATE ui_runtime_results SET result=json_set(json_remove(result,'$.input_wait_blocker'),'$.continued_turn',?) WHERE turn=?", params![next.turn, source]).map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn cancel_input_wait(db: &Connection, chat: &str, requested: &str) -> io::Result<bool> {
    let latest: Option<String> = db.query_row(
        "SELECT request_id FROM native_chat_turns WHERE chat_id=? ORDER BY sequence DESC LIMIT 1",
        [chat], |row| row.get(0),
    ).optional().map_err(io::Error::other)?;
    if requested.is_empty() || !latest.is_some_and(|request| webui::turn_id(chat, &request) == requested) {
        return Ok(false);
    }
    let cancelled = db.execute(
        "UPDATE ui_runtime_results SET result=json_set(result,'$.input_wait_cancelled',json('true'))
         WHERE turn=? AND status='unverified' AND json_extract(result,'$.task_completion_status')='waiting_input'
         AND COALESCE(json_extract(result,'$.input_wait_cancelled'),0)=0",
        [requested],
    ).map_err(io::Error::other)? != 0;
    if cancelled {
        db.execute(
            "UPDATE ui_browser_handoffs SET state='deferred' WHERE chat=? AND state='waiting' AND id IN (
             SELECT substr(j.value,length('browser-handoff:')+1) FROM ui_runtime_results r,
                 json_each(r.result,'$.waiting_inputs') j WHERE r.turn=? AND j.value LIKE 'browser-handoff:%')",
            params![chat, requested],
        ).map_err(io::Error::other)?;
        webui::insert_event(db, chat, requested, "status", json!({"label":"Stopped waiting for input"})).map_err(io::Error::other)?;
    }
    Ok(cancelled)
}
pub(crate) fn expected(payload: &Value, row: &Value) -> ApiResult<()> {
    if let Some(turn) = payload["expected_turn_id"].as_str() {
        if row["progress"]["turn_id"] != turn {
            return Err((
                409,
                "Agent turn changed. Refresh before sending this command.".into(),
            ));
        }
    }
    if let Some(revision) = payload["expected_revision"].as_i64() {
        if row["revision"] != revision {
            return Err((
                409,
                "Agent state changed. Refresh before sending this command.".into(),
            ));
        }
    }
    Ok(())
}
pub(crate) fn resume(
    db: &Database,
    controls: &Controls,
    workspace: &Path,
    id: &str,
    payload: &Value,
) -> ApiResult<Value> {
    let command = store::text(payload, "client_request_id", 64)?;
    if !crate::server::identifier(command) || payload["confirmed"] != true {
        return Err((
            400,
            "Continuation requires a stable client_request_id and confirmed: true".into(),
        ));
    }
    let runtime = crate::runtime_host::get(db)?;
    let (run_id, already) = {
        let mut connection = db.lock().map_err(db_error)?;
        let tx = connection.transaction().map_err(db_error)?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT run_id FROM ui_job_resumes WHERE job_id=? AND command_id=?",
                params![id, command],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?;
        if let Some(previous) = previous {
            (previous, true)
        } else {
            let row = crate::ui_jobs::job(&tx, id)
                .map_err(db_error)?
                .ok_or((404, "Worker not found".into()))?;
            expected(payload, &row)?;
            if row["resume"]["allowed"] != true {
                return Err((
                    409,
                    row["resume"]["reason"]
                        .as_str()
                        .unwrap_or("Agent cannot continue safely")
                        .into(),
                ));
            }
            let child = row["session_id"].as_str().unwrap();
            let (previous_run, _, previous_turn) = attempt(&tx, id, child).map_err(db_error)?;
            let record = runtime
                .supervisor
                .store
                .get(&previous_run)
                .map_err(|e| (409, e.message))?
                .ok_or((409, "Original runtime record unavailable".into()))?;
            if !record.state.terminal() {
                return Err((409, "Original execution is still active".into()));
            }
            if record.completion.as_ref().is_some_and(|c| {
                c.result["uncertain"] == true || c.result["delivery_status"] == "uncertain"
            }) {
                return Err((
                    409,
                    "Original execution outcome is uncertain; inspect its receipt".into(),
                ));
            }
            let messages: String = tx
                .query_row(
                    "SELECT messages FROM ui_turn_checkpoints WHERE turn_id=? AND phase='ready'",
                    [&previous_turn],
                    |r| r.get(0),
                )
                .map_err(db_error)?;
            let mut messages: Vec<Value> = serde_json::from_str(&messages).map_err(db_error)?;
            crate::ui_turn_checkpoints::store_images(&tx, child, &mut messages).map_err(db_error)?;
            let receipts = completed_receipts(&messages);
            messages.push(json!({"role":"user","content":"Continue the existing assignment from this saved checkpoint."}));
            let run_id = webui::turn_id(id, &format!("resume:{command}"));
            let request = format!("resume-{run_id}");
            let turn = webui::turn_id(child, &request);
            let mut configuration = record.spec.input["configuration"].clone();
            configuration["resume_receipts"] = json!(receipts);
            configuration["job_id"] = json!(id);
            configuration["resume_checkpoint"] = json!(true);
            configuration["resumed_from_turn"] = json!(previous_turn);
            let mut spec = record.spec.clone();
            spec.id = run_id.clone();
            spec.turn = turn.clone();
            spec.request = request.clone();
            spec.parent_run = None;
            spec.input["messages"] = json!(messages);
            spec.input["configuration"] = configuration.clone();
            tx.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'running')",params![child,request,"Continue from saved checkpoint"]).map_err(db_error)?;
            tx.execute(
                "INSERT INTO ui_run_specs VALUES (?,?,?)",
                params![child, request, configuration.to_string()],
            )
            .map_err(db_error)?;
            tx.execute(
                "INSERT INTO ui_turn_uploads VALUES (?,?,'[]')",
                params![child, request],
            )
            .map_err(db_error)?;
            crate::runtime_host::prepare(&tx, &spec).map_err(db_error)?;
            tx.execute("INSERT INTO ui_turn_checkpoints(turn_id,messages,calls,phase,updated) VALUES (?,?,'[]','ready',?)",params![turn,spec.input["messages"].to_string(),store::now()]).map_err(db_error)?;
            tx.execute("INSERT INTO ui_job_current VALUES (?,?,?,?) ON CONFLICT(job_id) DO UPDATE SET run_id=excluded.run_id,request_id=excluded.request_id,turn_id=excluded.turn_id",params![id,run_id,request,turn]).map_err(db_error)?;
            tx.execute(
                "INSERT INTO ui_job_resumes VALUES (?,?,?,?)",
                params![id, command, run_id, turn],
            )
            .map_err(db_error)?;
            tx.execute(
                "UPDATE ui_jobs SET state='queued',revision=revision+1,result=NULL WHERE id=?",
                [id],
            )
            .map_err(db_error)?;
            tx.execute("UPDATE ui_job_times SET ended=NULL WHERE job_id=?", [id])
                .map_err(db_error)?;
            crate::ui_session_events::publish_worker(&tx, id, &turn).map_err(db_error)?;
            tx.commit().map_err(db_error)?;
            (run_id, false)
        }
    };
    // Activation is idempotent and repairs a crash after the atomic admission transaction.
    runtime.submit(&run_id)?;
    runtime.start()?;
    let _ = (controls, workspace, already);
    Ok(json!({"job":crate::ui_jobs::get(db,id)?,"continued":true,"run_id":run_id}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn db() -> Database {
        let c = Connection::open_in_memory().unwrap();
        initialize(&c).unwrap();
        crate::agent_host::DatabaseState::open(c).unwrap()
    }
    #[test]
    fn new_message_continues_the_stopped_turn_transcript() {
        let db = db();
        let turn = webui::turn_id("test-chat", "req");
        db.lock().unwrap().execute_batch("CREATE TABLE IF NOT EXISTS native_chat_turns(sequence INTEGER PRIMARY KEY AUTOINCREMENT,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);
            INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES ('test-chat','req','apply','Rate limited.','failed');").unwrap();
        assert!(thread_trace(&db.lock().unwrap(), "test-chat").unwrap().is_none());
        checkpoint(&db, &turn, &json!({"kind":"model","messages":[{"role":"system","content":"rules"},
            {"role":"user","content":[{"type":"text","text":"apply"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}]}]})).unwrap();
        checkpoint(&db, &turn, &json!({"kind":"tools","calls":[{"id":"fill","name":"browser_fill","arguments":{}}]})).unwrap();
        let assistant = json!({"role":"assistant","content":null,"tool_calls":[{"id":"fill","name":"browser_fill","arguments":{}}]});
        checkpoint(&db, &turn, &json!({"kind":"tool_results","assistant":assistant,
            "results":[{"role":"tool","tool_call_id":"fill","content":"filled","is_error":false}]})).unwrap();
        let trace = thread_trace(&db.lock().unwrap(), "test-chat").unwrap().unwrap();
        let roles: Vec<_> = trace.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
        assert_eq!(trace[0]["content"], json!([{"type":"text","text":"apply"}]));
        assert_eq!(trace[2]["content"], "filled");
        assert_eq!(trace[3]["content"], "Rate limited.");
    }
    #[test]
    fn checkpoint_continues_confirmed_tools_but_blocks_unknown_dispatch() {
        let db = db();
        let turn = "turn";
        checkpoint(
            &db,
            turn,
            &json!({"kind":"model","messages":[{"role":"user","content":"review"}]}),
        )
        .unwrap();
        checkpoint(&db,turn,&json!({"kind":"tools","calls":[{"id":"read","name":"read_file","arguments":{"path":"file"}}]})).unwrap();
        assert_eq!(
            resume_state(&db.lock().unwrap(), turn, "interrupted").unwrap()["allowed"],
            false
        );
        let assistant = json!({"role":"assistant","content":null,
            "tool_calls":[{"id":"read","name":"read_file","arguments":{"path":"file"}}],
            "continuation":{"route":"a".repeat(64),"tool_signatures":{"read":"opaque"}}});
        checkpoint(&db,turn,&json!({"kind":"tool_results","assistant":assistant,
            "results":[{"role":"tool","tool_call_id":"read","content":"proof","is_error":false}]})).unwrap();
        let c = db.lock().unwrap();
        assert_eq!(
            resume_state(&c, turn, "interrupted").unwrap()["allowed"],
            true
        );
        let raw: String = c
            .query_row(
                "SELECT messages FROM ui_turn_checkpoints WHERE turn_id=?",
                [turn],
                |r| r.get(0),
            )
            .unwrap();
        let messages: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(messages[1], assistant);
        assert_eq!(messages[2]["content"], "proof");
    }
    #[test]
    fn controls_reject_changed_turn_and_revision() {
        let row = json!({"revision":4,"progress":{"turn_id":"current"}});
        assert!(expected(&json!({"expected_turn_id":"old"}), &row).is_err());
        assert!(expected(&json!({"expected_revision":3}), &row).is_err());
        assert!(expected(
            &json!({"expected_turn_id":"current","expected_revision":4}),
            &row
        )
        .is_ok());
    }
    #[test]
    fn current_attempt_preserves_old_job_and_new_turn() {
        let c = Connection::open_in_memory().unwrap();
        initialize(&c).unwrap();
        assert_eq!(attempt(&c, "worker", "child").unwrap().0, "worker");
        c.execute(
            "INSERT INTO ui_job_current VALUES ('worker','new-run','new-request','new-turn')",
            [],
        )
        .unwrap();
        assert_eq!(
            attempt(&c, "worker", "child").unwrap(),
            ("new-run".into(), "new-request".into(), "new-turn".into())
        );
    }
    #[test]
    fn uncertain_reply_is_not_a_resumable_checkpoint() {
        let db = db();
        checkpoint(&db, "t", &json!({"kind":"model","messages":[]})).unwrap();
        checkpoint(&db, "t", &json!({"kind":"tools","calls":[]})).unwrap();
        checkpoint(&db,"t",&json!({"kind":"tool_results","results":[{"is_error":true,"content":"browser_receipt_pending"}]})).unwrap();
        assert_eq!(
            resume_state(&db.lock().unwrap(), "t", "failed").unwrap()["allowed"],
            false
        );
    }

    fn parked_input(db: &Database, chat: &str, turn: &str) {
        let connection = db.lock().unwrap();
        connection.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'unverified')",
            params![chat, crate::audited_session_tests::REQUEST, "Compare the reports"]).unwrap();
        let result = json!({"task_completion_status":"waiting_input", "uncertain":false,
            "waiting_inputs":["browser-handoff:browser-wait","question:question-wait"]});
        connection.execute("INSERT INTO ui_runtime_results VALUES (?,'unverified',?)", params![turn, result.to_string()]).unwrap();
        drop(connection);
        checkpoint(db, turn, &json!({"kind":"model","messages":[{"role":"user","content":"Compare the reports"}]})).unwrap();
    }

    #[test]
    fn parked_input_continues_once_with_its_original_checkpoint() {
        let chat = "input-wakeup";
        let fixture = crate::audited_session_tests::Fixture::for_chat(chat);
        parked_input(&fixture.db, chat, &fixture.turn);
        let connection = fixture.db.lock().unwrap();
        let config = crate::ui_persistence::turn_configuration(&connection, &fixture.turn).unwrap().unwrap();
        let scope = crate::ui_persistence::task_scope(&connection, &fixture.turn).unwrap();
        let target = json!({"kind":"session","identity":{"tab":"original-tab"}});
        connection.execute("INSERT INTO ui_browser_handoffs VALUES (?,?,?,'browser-wait',?,'waiting','7')",
            params![chat, scope, "select", target.to_string()]).unwrap();
        let count = || connection.query_row("SELECT COUNT(*) FROM ui_runtime_runs", [], |row| row.get::<_, usize>(0)).unwrap();
        prepare_input_resume(&connection, chat).unwrap();
        assert_eq!(count(), 1);
        connection.execute("UPDATE ui_browser_handoffs SET state='returned' WHERE id='browser-wait'", []).unwrap();
        connection.execute("INSERT INTO ui_questions(id,chat,turn,question,options,response) VALUES ('question-wait',?,?,'Which report?','[]',?)",
            params![chat, fixture.turn, json!({"status":"answered","answer":"The June report"}).to_string()]).unwrap();
        prepare_input_resume(&connection, chat).unwrap();
        prepare_input_resume(&connection, chat).unwrap();
        assert_eq!(count(), 2);
        let successor = webui::turn_id(chat, &format!("input-{}", fixture.turn));
        let spec: String = connection.query_row("SELECT spec FROM ui_runtime_runs WHERE id=? AND state='prepared'", [&successor], |row| row.get(0)).unwrap();
        let spec: Value = serde_json::from_str(&spec).unwrap();
        let continued = &spec["input"]["configuration"];
        assert_eq!(continued["request_budget_id"], config["request_budget_id"]);
        assert_eq!(continued["resumed_from_turn"], fixture.turn);
        assert_eq!(continued["input_resume_resolutions"], json!({"browser-handoff:browser-wait":"7","question:question-wait":true}));
        assert!(spec["input"]["messages"].to_string().contains("original-tab"));

        connection.execute("UPDATE native_chat_turns SET status='unverified' WHERE chat_id=? AND request_id=?",
            params![chat, spec["request"].as_str()]).unwrap();
        connection.execute("INSERT INTO ui_runtime_results SELECT ?,status,result FROM ui_runtime_results WHERE turn=?",
            params![successor, fixture.turn]).unwrap();
        connection.execute("INSERT INTO ui_turn_checkpoints SELECT ?,messages,calls,phase,updated,step,state FROM ui_turn_checkpoints WHERE turn_id=?",
            params![successor, fixture.turn]).unwrap();
        prepare_input_resume(&connection, chat).unwrap();
        assert_eq!(count(), 2, "the same resolution cannot wake another checkpoint");
    }

    #[test]
    fn cancelled_parked_input_cannot_start_a_successor() {
        let chat = "cancel-input-wakeup";
        let fixture = crate::audited_session_tests::Fixture::for_chat(chat);
        parked_input(&fixture.db, chat, &fixture.turn);
        let connection = fixture.db.lock().unwrap();
        assert!(!cancel_input_wait(&connection, chat, "stale-turn").unwrap());
        assert!(cancel_input_wait(&connection, chat, &fixture.turn).unwrap());
        connection.execute("INSERT INTO ui_questions(id,chat,turn,question,options,response) VALUES ('question-wait',?,?,'Which report?','[]',?)",
            params![chat, fixture.turn, json!({"status":"answered","answer":"The June report"}).to_string()]).unwrap();
        prepare_input_resume(&connection, chat).unwrap();
        assert_eq!(connection.query_row("SELECT COUNT(*) FROM ui_runtime_runs", [], |row| row.get::<_, usize>(0)).unwrap(), 1);
    }

    #[test]
    fn parked_input_with_persistence_disabled_keeps_the_answer_for_manual_resume() {
        let chat = "manual-input-wakeup";
        let fixture = crate::audited_session_tests::Fixture::for_chat(chat);
        parked_input(&fixture.db, chat, &fixture.turn);
        let connection = fixture.db.lock().unwrap();
        connection.execute("UPDATE ui_runtime_runs SET spec=json_set(json_remove(spec,'$.input.configuration.request_budget_id'),
            '$.input.configuration.persistence.enabled',json('false')) WHERE id=?", [&fixture.turn]).unwrap();
        connection.execute("INSERT INTO ui_questions(id,chat,turn,question,options,response) VALUES ('question-wait',?,?,'Which report?','[]',?)",
            params![chat, fixture.turn, json!({"status":"answered","answer":"The June report"}).to_string()]).unwrap();
        prepare_input_resume(&connection, chat).unwrap();
        assert_eq!(connection.query_row("SELECT COUNT(*) FROM ui_runtime_runs", [], |row| row.get::<_, usize>(0)).unwrap(), 1);
        let reason: String = connection.query_row("SELECT json_extract(result,'$.input_wait_blocker') FROM ui_runtime_results WHERE turn=?",
            [&fixture.turn], |row| row.get(0)).unwrap();
        assert!(reason.contains("Automatic continuation was disabled"));

        let spec: String = connection.query_row("SELECT spec FROM ui_runtime_runs WHERE id=?", [&fixture.turn], |row| row.get(0)).unwrap();
        let mut next: kageha_runtime::lifecycle::RunSpec = serde_json::from_str(&spec).unwrap();
        next.request = "manual-resume".into();
        next.turn = webui::turn_id(chat, &next.request);
        next.id = next.turn.clone();
        chat_resume(&connection, &mut next, &fixture.turn, &Value::Null).unwrap();
        assert_eq!(crate::ui_persistence::task_scope(&connection, &next.turn).unwrap(), fixture.turn);
        assert_eq!(next.input["messages"].as_array().unwrap().iter().filter(|message|
            message["content"].as_str().is_some_and(|text| text.contains("The June report"))).count(), 1);
    }

    #[test]
    fn manual_resume_honors_newly_selected_model_effort_and_harness() {
        let chat = "manual-resume-model-switch";
        let fixture = crate::audited_session_tests::Fixture::for_chat(chat);
        checkpoint(
            &fixture.db,
            &fixture.turn,
            &json!({"kind":"model","messages":[{"role":"user","content":"Apply to roles"}]}),
        )
        .unwrap();
        let connection = fixture.db.lock().unwrap();
        connection
            .execute(
                "INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'failed')",
                params![chat, crate::audited_session_tests::REQUEST, "Apply to roles"],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE ui_runtime_runs SET spec=json_set(spec,
                    '$.input.configuration.model','cmd-deepseek-v4-flash',
                    '$.input.configuration.model_chains',json('{\"executor\":[\"cmd-deepseek-v4-flash\"],\"planner\":[],\"reviewer\":[]}'),
                    '$.input.configuration.reasoning_effort','low',
                    '$.input.configuration.harness_mode','lean') WHERE id=?",
                [&fixture.turn],
            )
            .unwrap();
        let spec: String = connection
            .query_row("SELECT spec FROM ui_runtime_runs WHERE id=?", [&fixture.turn], |row| row.get(0))
            .unwrap();
        let mut next: kageha_runtime::lifecycle::RunSpec = serde_json::from_str(&spec).unwrap();
        next.request = "manual-continue-switched".into();
        next.turn = webui::turn_id(chat, &next.request);
        next.id = next.turn.clone();
        next.input["configuration"]["model"] = json!("cql/digby-dart-1");
        next.input["configuration"]["model_chains"] =
            json!({"executor":["cql/digby-dart-1"],"planner":[],"reviewer":[]});
        next.input["configuration"]["reasoning_effort"] = json!("high");
        next.input["configuration"]["harness_mode"] = json!("freehand");
        let payload = json!({
            "resume_turn_id": fixture.turn,
            "model": "cql/digby-dart-1",
            "reasoning_effort": "high",
            "harness_mode": "freehand",
        });
        chat_resume(&connection, &mut next, &fixture.turn, &payload).unwrap();
        let cfg = &next.input["configuration"];
        assert_eq!(cfg["model"], "cql/digby-dart-1");
        assert_eq!(cfg["model_chains"]["executor"], json!(["cql/digby-dart-1"]));
        assert_eq!(cfg["reasoning_effort"], "high");
        assert_eq!(cfg["harness_mode"], "freehand");
        assert_eq!(cfg["resume_checkpoint"], true);
        assert_eq!(cfg["resumed_from_turn"], fixture.turn);
    }
}

pub(crate) fn completed_receipts(messages: &[Value]) -> Vec<Value> {
    let mut calls = std::collections::HashMap::new();
    let mut receipts = Vec::new();
    for message in messages {
        if let Some(batch) = message["tool_calls"].as_array() {
            for call in batch {
                if let Some(id) = call["id"].as_str() {
                    calls.insert(id.to_owned(), call.clone());
                }
            }
        }
        if message["role"] == "tool" && message["is_error"] != true {
            if let Some(call) = message["tool_call_id"]
                .as_str()
                .and_then(|id| calls.get(id))
            {
                receipts.push(json!({"call":call,"content":message["content"]}));
            }
        }
    }
    receipts
}
pub(crate) fn completed_receipt(receipts: &[Value], call: &Value) -> Option<String> {
    let name = call["name"].as_str()?;
    // Reads and checks must observe current state after continuation. Use the
    // registry so new read tools cannot accidentally inherit mutation deduplication.
    if matches!(crate::ui_tools::capability(name).effect,
        crate::ui_tools::Effect::Read | crate::ui_tools::Effect::Validation)
        || matches!(name, "browser" | "computer" | "ask_human")
    {
        return None;
    }
    receipts.iter().find(|saved|saved["call"]["name"]==call["name"]&&saved["call"]["arguments"]==call["arguments"]).map(|saved|json!({"recovered_receipt":true,"original_tool_call_id":saved["call"]["id"],"message":"This action completed before continuation. Input was not repeated.","result":saved["content"]}).to_string())
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    #[test]
    fn continuation_never_substitutes_old_reads_or_validation() {
        for name in ["browser", "computer", "web_fetch", "web_search", "list_workspace_files", "shell_job"] {
            let call = json!({"id":"old","name":name,"arguments":{}});
            let receipts = vec![json!({"call":call,"content":"old result"})];
            assert!(completed_receipt(&receipts, &call).is_none(), "{name}");
        }
    }
    #[test]
    fn continuation_recovers_mutation_receipt_even_if_model_changes_call_id() {
        let call = json!({"id":"original","name":"remote_upload","arguments":{"path":"proof","destination":"data"}});
        let receipts = completed_receipts(&[
            json!({"role":"assistant","tool_calls":[call.clone()]}),
            json!({"role":"tool","tool_call_id":"original","content":"confirmed upload","is_error":false}),
        ]);
        let mut repeated = call;
        repeated["id"] = json!("new-id");
        let result: Value =
            serde_json::from_str(&completed_receipt(&receipts, &repeated).unwrap()).unwrap();
        assert_eq!(result["original_tool_call_id"], "original");
        assert_eq!(result["recovered_receipt"], true);
    }
    #[test]
    fn failed_actions_are_not_recovered_as_success_and_reads_are_fresh() {
        let receipts = completed_receipts(&[
            json!({"role":"assistant","tool_calls":[{"id":"one","name":"read_file","arguments":{"path":"file"}}]}),
            json!({"role":"tool","tool_call_id":"one","content":"old","is_error":false}),
        ]);
        assert!(completed_receipt(
            &receipts,
            &json!({"id":"again","name":"read_file","arguments":{"path":"file"}})
        )
        .is_none());
    }
}

#[cfg(test)]
mod sticky_tests {
    use super::*;
    #[test]
    fn another_model_or_read_does_not_clear_an_unverified_mutation() {
        let c = Connection::open_in_memory().unwrap();
        initialize(&c).unwrap();
        let db = crate::agent_host::DatabaseState::open(c).unwrap();
        checkpoint(&db, "t", &json!({"kind":"model","messages":[]})).unwrap();
        checkpoint(&db, "t", &json!({"kind":"tools","calls":[]})).unwrap();
        checkpoint(&db,"t",&json!({"kind":"tool_results","results":[{"is_error":true,"content":"uncertain outcome"}]})).unwrap();
        checkpoint(&db, "t", &json!({"kind":"model","messages":[]})).unwrap();
        checkpoint(&db, "t", &json!({"kind":"tools","calls":[]})).unwrap();
        checkpoint(&db, "t", &json!({"kind":"tool_results","results":[]})).unwrap();
        assert_eq!(
            resume_state(&db.lock().unwrap(), "t", "failed").unwrap()["allowed"],
            false
        );
    }

    #[test]
    fn overnight_retries_are_bounded_by_policy_and_absolute_stop() {
        let mut cfg = json!({"execution_policy":{"mode":"persistent"},"request_budget_id":"root"});
        let mut detail = json!({"retryable_provider":true,"failure_code":"provider_throttled"});
        let mut now = 0.0;
        for attempt in 0..64 {
            let due = recovery_due(&cfg, attempt, "failed", &detail, now).unwrap();
            assert!((4.0..=900.0).contains(&(due - now)));
            now = due;
        }
        assert!(now > 12.0 * 3600.0);
        assert!(recovery_due(&cfg, 64, "failed", &detail, now).is_none());
        assert!(recovery_due(&cfg, 2, "failed", &json!({}), now).is_none());
        assert!(recovery_due(&json!({}), 2, "failed", &detail, now).is_none());
        detail["retry_after_ms"] = json!(3600000);
        assert_eq!(recovery_due(&cfg, 3, "failed", &detail, now), Some(now + 3600.0));
        cfg["stop_at_ms"] = json!(120000);
        assert_eq!(recovery_due(&cfg, 3, "failed", &detail, 10.0), Some(120.0));
        detail["retryable_provider"] = json!(false);
        assert!(!recoverable_failure("failed", &detail));
        assert!(!recoverable_failure("interrupted", &json!({"delivery_status":"confirmed"})));
    }

    #[test]
    fn interrupted_turn_auto_resumes_from_step_six_and_respects_safety_fences() {
        let chat = "auto-recover-chat";
        let fixture = crate::audited_session_tests::Fixture::for_chat(chat);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let steps: Vec<Value> = (1..=7).map(|i| json!({
            "id": format!("s{i}"),
            "label": format!("Step {i}"),
            "status": if i <= 5 { "done" } else { "pending" },
        })).collect();
        crate::ui_task_plan::update(&fixture.db, chat, &fixture.turn, &json!({"steps": steps, "focus": "Done 5"}), &cancel).unwrap();
        checkpoint(&fixture.db, &fixture.turn, &json!({"kind":"model","messages":[{"role":"user","content":"Draw diagram"}]})).unwrap();
        {
            let conn = fixture.db.lock().unwrap();
            conn.execute(
                "INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'interrupted')",
                params![chat, crate::audited_session_tests::REQUEST, "Draw diagram"],
            ).unwrap();
            // Non-recoverable failure codes (quota/auth/uncertain) must NOT auto-resume.
            assert!(!prepare_failure_resume(&conn, chat, &fixture.turn, "failed", &json!({"failure_code":"quota_exhausted"})).unwrap());
            assert!(!prepare_failure_resume(&conn, chat, &fixture.turn, "failed", &json!({"failure_code":"execution_failed","failure_detail":"401 unauthorized"})).unwrap());
            assert!(!prepare_failure_resume(&conn, chat, &fixture.turn, "interrupted", &json!({"uncertain":true})).unwrap());

            // Recoverable interruption prepares a single deterministic successor turn starting at step 6.
            assert!(prepare_failure_resume(&conn, chat, &fixture.turn, "interrupted", &json!({"interrupted":true})).unwrap());
            assert!(!prepare_failure_resume(&conn, chat, &fixture.turn, "interrupted", &json!({"interrupted":true})).unwrap());

            let next_turn = webui::turn_id(chat, &format!("recover-{}", fixture.turn));
            let spec: String = conn.query_row("SELECT spec FROM ui_runtime_runs WHERE id=? AND state='prepared'", [&next_turn], |r| r.get(0)).unwrap();
            let spec: Value = serde_json::from_str(&spec).unwrap();
            assert_eq!(spec["input"]["configuration"]["auto_recovery_continuation"], true);
            assert_eq!(spec["input"]["configuration"]["auto_recovery_resumes"], 1);
            assert_eq!(spec["input"]["configuration"]["resumed_from_turn"], fixture.turn);
            assert_eq!(webui::recovered_wait(&conn, chat, &fixture.turn).unwrap(), Some(json!({"state":"continued","turn_id":next_turn})));
            let msgs = spec["input"]["messages"].to_string();
            assert!(msgs.contains("5/7 done") && msgs.contains("step 6 (Step 6)"), "{msgs}");

            let carried = crate::ui_task_plan::current(&conn, chat, Some(&next_turn)).unwrap();
            assert_eq!(carried["done"], 5);
            assert_eq!(carried["steps"][4]["status"], "done");
            assert_eq!(carried["steps"][5]["status"], "in_progress");
            assert_eq!(carried["focus"], "Resuming: Step 6");
        }
    }
}
