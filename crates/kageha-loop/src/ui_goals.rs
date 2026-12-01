//! Durable objectives and bounded continuation for WebUI Goal mode.
use crate::{runtime_host, webui};
use kageha_runtime::lifecycle::{RunRecord, RunState};
use kageha_workflow::completion::{Contract, OutcomeKind};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{collections::{BTreeSet, HashSet}, io, path::Path};

const LEGACY_MAX_TURNS: u32 = 8;
const MAX_PROGRESS_EVIDENCE: usize = 12;
const MAX_CONSECUTIVE_RESTARTS: u64 = 2;
const MAX_CONTINUATION_TOKENS: u64 = 48_000;
const MAX_CONTINUATION_RECEIPT_BYTES: usize = 2 * 1024 * 1024;
const CONTINUATION_NOTE: &str = "Continue the active goal from the verified checkpoint. Preserve the original scope and do not repeat completed actions.";
const CHECKPOINT_SUMMARY_PREFIX: &str = "Checkpoint summary for context.";
const ROLLOVER_SUMMARY_PREFIX: &str = "Checkpoint summary for context. Older execution detail remains in the task journal.";

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_goals(
            chat TEXT PRIMARY KEY, id TEXT NOT NULL, objective TEXT NOT NULL,
            turn TEXT NOT NULL, state TEXT NOT NULL, reason TEXT NOT NULL,
            turns INTEGER NOT NULL, decision TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS ui_goal_evidence(
            chat TEXT NOT NULL, goal TEXT NOT NULL, digest TEXT NOT NULL,
            PRIMARY KEY(chat,goal,digest));
         CREATE TABLE IF NOT EXISTS ui_goal_extensions(
            chat TEXT NOT NULL, goal TEXT NOT NULL, turns INTEGER NOT NULL,
            PRIMARY KEY(chat,goal));",
    )
}

pub(crate) fn begin(
    db: &Connection,
    chat: &str,
    turn: &str,
    objective: &str,
) -> rusqlite::Result<()> {
    let prior = state(db, chat)?.filter(|goal| goal["state"] != "completed");
    let continued = prior.as_ref().filter(|goal| goal["objective"] == objective
        || crate::ui_task_completion::is_continuation_directive(objective));
    if let Some(previous_turn) = continued.and_then(|goal| goal["turn"].as_str()) {
        let root = crate::ui_task_completion::task_scope(db, previous_turn).map_err(sql_error)?;
        crate::ui_store::put(db, "task-scope", turn, json!({"chat":chat,"root":root}))?;
    }
    db.execute(
        "INSERT INTO ui_goals VALUES (?1,?2,?3,?2,'active','',1,'')
         ON CONFLICT(chat) DO UPDATE SET
            id=CASE WHEN ?4 THEN id ELSE excluded.id END,
            objective=CASE WHEN ?4 THEN objective ELSE excluded.objective END,
            turns=CASE WHEN ?4 THEN turns+1 ELSE 1 END,
            turn=excluded.turn,state='active',reason='',decision=''",
        params![chat, turn, objective, continued.is_some()],
    )?;
    Ok(())
}

pub(crate) fn pause(db: &Connection, chat: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE ui_runtime_runs SET state='cancelled' WHERE state='prepared'
         AND id IN (SELECT turn FROM ui_goals WHERE chat=? AND state='active')",
        [chat],
    )?;
    db.execute(
        "UPDATE ui_goals SET state='paused',reason='Paused by user' WHERE chat=? AND state='active'",
        [chat],
    )?;
    Ok(())
}

pub(crate) fn state(db: &Connection, chat: &str) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        "SELECT id,objective,turn,state,reason,turns,decision FROM ui_goals WHERE chat=?",
        [chat],
        |row| {
            Ok(json!({
                "id":row.get::<_,String>(0)?, "objective":row.get::<_,String>(1)?,
                "turn":row.get::<_,String>(2)?, "state":row.get::<_,String>(3)?,
                "reason":row.get::<_,String>(4)?, "turns":row.get::<_,u32>(5)?,
                "decision":row.get::<_,String>(6)?
            }))
        },
    )
    .optional()
}

pub(crate) fn update(
    db: &webui::Database,
    chat: &str,
    turn: &str,
    args: &Value,
) -> io::Result<Value> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_owned());
    let decision = args["status"]
        .as_str()
        .filter(|value| matches!(*value, "progress" | "blocked" | "completed"))
        .ok_or_else(|| invalid("Choose progress, blocked, or completed."))?;
    let reason = args["reason"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 1500)
        .ok_or_else(|| invalid("Give a short reason and the next step."))?;
    let checked = if matches!(decision, "completed" | "blocked") {
        let root = crate::ui_task_completion::scope(db, turn)?;
        let contract = {
            let connection = db.lock().map_err(|_| io::Error::other("Goal state unavailable"))?;
            crate::ui_task_completion::load(&connection, chat, &root)?
        };
        if contract.outcomes.is_empty() {
            return Err(invalid("Record the goal’s required outcomes before closing it."));
        }
        let verified = crate::ui_task_completion::verified_outcomes(db, chat, &contract)?;
        if decision == "completed" {
            let missing: Vec<_> = contract.outcomes.iter()
                .filter(|outcome| outcome.kind != OutcomeKind::Answer && !verified.contains_key(&outcome.id))
                .map(|outcome| outcome.id.as_str())
                .collect();
            if !missing.is_empty() {
                return Err(invalid(&format!(
                    "Continue working. Attach verified proof for these goal outcomes first: {}.",
                    missing.join(", ")
                )));
            }
        } else if !contract.blockers.iter().any(|item| !verified.contains_key(&item.outcome_id)) {
            return Err(invalid("Continue independent work or record a concrete unresolved blocker with report_blocker before closing."));
        }
        Some((root, contract))
    } else {
        None
    };
    let mut connection = db
        .lock()
        .map_err(|_| io::Error::other("Goal state unavailable"))?;
    let tx = connection.transaction().map_err(io::Error::other)?;
    let goal = state(&tx, chat)
        .map_err(io::Error::other)?
        .filter(|goal| goal["state"] == "active" && goal["turn"] == turn)
        .ok_or_else(|| invalid("This turn has no active goal."))?;
    if goal["decision"] != "" {
        return Err(invalid(
            "This turn already recorded its goal outcome. Conclude the turn.",
        ));
    }
    if let Some((root, checked)) = checked {
        let current = crate::ui_task_completion::load(&tx, chat, &root)?;
        if current.outcomes != checked.outcomes || current.evidence != checked.evidence
            || current.blockers != checked.blockers
        {
            return Err(invalid("Goal requirements or evidence changed. Check the saved task again."));
        }
    }
    let mut accepted = Vec::new();
    if decision == "progress" {
        for reference in args["evidence"].as_array().into_iter().flatten()
            .take(MAX_PROGRESS_EVIDENCE).filter_map(Value::as_str)
        {
            let id = crate::ui_planning::confirmed_call(&tx, chat, turn, reference)
                .map_err(io::Error::other)?;
            let digest = match evidence_digest(&tx, chat, turn, id.as_deref().unwrap_or(reference)) {
                Ok(digest) => digest,
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => continue,
                Err(error) => return Err(error),
            };
            if tx
                .execute(
                    "INSERT OR IGNORE INTO ui_goal_evidence VALUES (?,?,?)",
                    params![chat, goal["id"].as_str(), digest],
                )
                .map_err(io::Error::other)? == 1
            {
                accepted.push(reference.to_owned());
            }
        }
        if accepted.is_empty() {
            accepted = record_turn_progress(&tx, chat, turn, &goal).map_err(io::Error::other)?;
        }
        if accepted.is_empty() {
            return Err(invalid(
                "This turn has no new verified task result. Continue working or report the blocker.",
            ));
        }
    }
    tx.execute(
        "UPDATE ui_goals SET decision=?,reason=? WHERE chat=?",
        params![decision, reason, chat],
    )
    .map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)?;
    Ok(json!({
        "status":decision,
        "evidence": if decision == "completed" { args["evidence"].clone() } else { json!(accepted) },
        "instruction":if decision == "progress" {
            "The checkpoint is saved. Kageha will start the next turn automatically."
        } else { "Conclude this turn with the current result." }
    }))
}

pub(crate) fn evidence_digest(
    db: &Connection,
    chat: &str,
    turn: &str,
    id: &str,
) -> io::Result<String> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_owned());
    let result: Option<(String, String)> = db
        .query_row(
            "SELECT json_extract(payload,'$.name'),json_extract(payload,'$.result_preview')
                 FROM ui_events WHERE chat_id=?1 AND turn_id=?2 AND event='tool_card'
                 AND json_extract(payload,'$.id')=?3 AND json_extract(payload,'$.status')='done'
                 AND json_type(payload,'$.result_preview')='text' ORDER BY sequence DESC LIMIT 1",
            params![chat, turn, id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(io::Error::other)?;
    let Some((name, result)) = result else {
        return Err(invalid(
            "A cited tool call has no successful result in this turn.",
        ));
    };
    progress_digest(&name, &result).ok_or_else(|| invalid(
        "Cite a new successful task result from this turn, such as a read, artifact, or verification.",
    ))
}

// A successful tool card can still be a cached result, a navigation-only update
// or a control call. Those do not justify another autonomous goal turn.
fn progress_digest(name: &str, result: &str) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(result).ok();
    let status = parsed.as_ref().and_then(|data| data["status"].as_str());
    if matches!(name,
        "goal_update"
            | "propose_run_change"
            | "task_plan_update"
            | "task_plan_revise"
            | "record_required_outcomes"
            | "amend_required_outcome"
            | "report_blocker"
            | "ask_human"
            | "discover_capabilities"
            | "agent_status"
            | "browser_tabs"
            | "browser_url"
            | "browser_preview_status"
    ) || result.trim().is_empty() || result.starts_with(kageha_runtime::recovery::CACHED_NOTE_PREFIX)
        || (name == "integration_read" && status.is_some_and(|value| value != "ok"))
        || parsed.as_ref().is_some_and(|data| data["cached"] == true || data["source_cached"] == true
            || matches!(data["browser_access"]["kind"].as_str(), Some("sign_in" | "security_check")))
    {
        return None;
    }
    let evidence = match name {
        "browser_script" => parsed
            .filter(|data| !data["result"].is_null())
            .map(|mut data| data["result"].take())?,
        "browser_read_script" => {
            let data = parsed?;
            let evidence: Vec<_> = data["results"].as_array()?.iter().filter_map(|step| {
                match step["operation"].as_str()? {
                    "query" => step["items"].as_array().filter(|items| !items.is_empty())
                        .map(|items| json!(["query", items])),
                    "observe" => {
                        let text: Vec<_> = step["text"].as_array()?.iter().filter_map(Value::as_str)
                            .map(str::trim).filter(|text| !text.is_empty()).collect();
                        (!text.is_empty()).then(|| json!(["observe", text]))
                    }
                    _ => None,
                }
            }).collect();
            if evidence.is_empty() { return None; }
            json!([data["url"], evidence])
        }
        "browser_snapshot" | "browser_open" => parsed
            .filter(|data| data["text"].as_str().is_some_and(|text| !text.trim().is_empty()))
            .map(|data| json!([data["url"], data["text"]]))?,
        _ => parsed.unwrap_or_else(|| json!(result.trim())),
    };
    Some(kageha_runtime::recovery::semantic_revision(&json!([name, evidence])))
}

fn record_turn_progress(db: &Connection, chat: &str, turn: &str, goal: &Value) -> rusqlite::Result<Vec<String>> {
    let mut query = db.prepare(
        "SELECT json_extract(payload,'$.id'),json_extract(payload,'$.name'),json_extract(payload,'$.result_preview')
         FROM ui_events WHERE chat_id=?1 AND turn_id=?2 AND event='tool_card'
         AND json_extract(payload,'$.status')='done'
         AND json_type(payload,'$.id')='text'
         AND json_type(payload,'$.name')='text' AND json_type(payload,'$.result_preview')='text'",
    )?;
    let rows = query.query_map(params![chat, turn], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
    })?;
    let mut accepted = Vec::new();
    for row in rows {
        let (id, name, result) = row?;
        if let Some(digest) = progress_digest(&name, &result) {
            let added = db.execute("INSERT OR IGNORE INTO ui_goal_evidence VALUES (?,?,?)",
                params![chat, goal["id"].as_str(), digest])?;
            if added == 1 && accepted.len() < MAX_PROGRESS_EVIDENCE {
                accepted.push(id);
            }
        }
    }
    Ok(accepted)
}

pub(crate) fn extend(
    db: &Connection,
    chat: &str,
    turn: &str,
    successor: &str,
) -> rusqlite::Result<()> {
    let changed = db.execute(
        "UPDATE ui_goals SET turn=?1,turns=turns+1,state='active',decision='',reason=''
        WHERE chat=?2 AND turn=?3 AND state='paused'",
        params![successor, chat, turn],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    db.execute(
        "INSERT INTO ui_goal_extensions SELECT chat,id,1 FROM ui_goals WHERE chat=?
        ON CONFLICT(chat,goal) DO UPDATE SET turns=turns+1",
        [chat],
    )?;
    Ok(())
}

/// Called inside terminal publication. Persist the next turn with the current
/// result so restart can submit it through the existing prepared-run journal.
pub(crate) fn settle(db: &Connection, run: &RunRecord) -> rusqlite::Result<()> {
    let chat = &run.spec.session;
    let turn = &run.spec.turn;
    let Some(goal) =
        state(db, chat)?.filter(|goal| goal["state"] == "active" && goal["turn"] == *turn)
    else {
        return Ok(());
    };
    let checkpoint: Option<String> = db
        .query_row(
            "SELECT messages FROM ui_turn_checkpoints WHERE turn_id=? AND phase='ready'",
            [turn],
            |row| row.get(0),
        )
        .optional()?;
    let decision = goal["decision"].as_str().unwrap_or("");
    let reason = goal["reason"].as_str().unwrap_or("");
    let receipt = run.completion.as_ref().map(|completion| &completion.result).unwrap_or(&Value::Null);
    let incomplete = receipt["native_status"] == "unverified"
        && matches!(receipt["task_completion_status"].as_str(),
            Some("blocked" | "partial" | "budget_limited" | "goal_progress"));
    let checkpoint_ready = checkpoint.is_some()
        && run.completion.is_some() && receipt["uncertain"] != true;
    let configuration = &run.spec.input["configuration"];
    let restart_checkpoint = checkpoint_ready && !run.cancel_requested
        && run.state == RunState::Interrupted && configuration["agent_mode"] == "goal"
        && receipt["goal_restart_checkpoint"] == true;
    let restart_attempts = configuration["goal_restart_attempts"].as_u64().unwrap_or(0);
    let safe = checkpoint_ready && (run.state == RunState::Succeeded
        || (run.state == RunState::Failed && incomplete) || restart_checkpoint);
    let scope = crate::ui_task_completion::task_scope(db, turn).map_err(sql_error)?;
    let contract = crate::ui_task_completion::load(db, chat, &scope).map_err(sql_error)?;
    let verified = !contract.outcomes.is_empty() && run.state == RunState::Succeeded
        && !matches!(decision, "progress" | "blocked")
        && (receipt["task_completion_status"] == "verified"
            || (decision == "completed" && receipt["task_completion_status"] == "not_required"
                && contract.outcomes.iter().all(|outcome| outcome.kind == OutcomeKind::Answer)));
    let recovery = crate::ui_persistence::recovery(db, configuration, chat).map_err(sql_error)?;
    let blocker = recovery["input_blockers"].as_object().and_then(|items| items.values().find_map(Value::as_str))
        .or_else(|| contract.blockers.iter().find(|item| !contract.evidence.iter()
            .any(|evidence| evidence.outcome_id == item.outcome_id)).map(|item| item.reason.as_str()));
    // A goal can continue when the model forgets to explicitly report progress.
    // Persist normalized evidence once per goal so retries cannot extend it forever.
    let new_evidence = safe && !record_turn_progress(db, chat, turn, &goal)?.is_empty();
    let budget_available = if let Some(id) = configuration["request_budget_id"].as_str() {
        let budget = crate::ui_persistence::snapshot(db, id).map_err(sql_error)?;
        budget["remaining_model_calls"].as_u64().is_some_and(|calls| calls > 0)
            && budget["remaining_duration_ms"].as_i64().is_some_and(|ms| ms > 0)
    } else {
        let extra: u64 = db.query_row(
            "SELECT turns FROM ui_goal_extensions WHERE chat=? AND goal=?",
            params![chat, goal["id"].as_str()],
            |row| row.get(0),
        ).optional()?.unwrap_or(0);
        goal["turns"].as_u64().unwrap_or(0) < u64::from(LEGACY_MAX_TURNS) + extra
    };
    let (state, detail) = if !checkpoint_ready
        || (!safe && !(run.state == RunState::Failed && blocker.is_some()))
    {
        (
            "paused",
            "The turn ended without a confirmed checkpoint. Review activity before resuming.",
        )
    } else if verified {
        ("completed", reason)
    } else if let Some(blocker) = blocker {
        ("blocked", blocker)
    } else if !budget_available {
        (
            "budget_limited",
            "The goal reached its execution budget.",
        )
    } else if !run.spec.input["configuration"]["workflow"].is_null() {
        ("paused", "Review the workflow before continuing the goal.")
    } else if restart_checkpoint && restart_attempts >= MAX_CONSECUTIVE_RESTARTS {
        ("paused", "The runtime connection keeps failing. Review its activity before resuming the goal.")
    } else if restart_checkpoint {
        ("active", "The runtime connection was interrupted. Continue from the last confirmed checkpoint.")
    } else if decision == "progress" {
        ("active", reason)
    } else if new_evidence {
        ("active", "New task evidence was saved. Continue the remaining work from this checkpoint.")
    } else {
        ("blocked", "The turn ended without new verified progress.")
    };
    db.execute(
        "UPDATE ui_goals SET state=?,reason=? WHERE chat=?",
        params![state, detail, chat],
    )?;
    if state != "active" {
        return webui::insert_event(
            db,
            chat,
            turn,
            "status",
            json!({"label":format!("Goal {state}"),"detail":detail}),
        );
    }
    let busy: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=?1 AND status='running'
             UNION ALL SELECT 1 FROM ui_pending_admissions WHERE chat_id=?1
             UNION ALL SELECT 1 FROM ui_session_flags WHERE chat_id=?1 AND archived=1)",
        [chat],
        |row| row.get(0),
    )?;
    if busy {
        db.execute("UPDATE ui_goals SET state='paused',reason='Another chat action is pending.' WHERE chat=?", [chat])?;
        return Ok(());
    }
    let request = format!("goal-{}", uuid::Uuid::new_v4().simple());
    let next_turn = webui::turn_id(chat, &request);
    let mut configuration = configuration.clone();
    configuration["goal_continuation"] = json!(true);
    if restart_checkpoint {
        configuration["goal_restart_attempts"] = json!(restart_attempts + 1);
    } else if let Some(configuration) = configuration.as_object_mut() {
        configuration.remove("goal_restart_attempts");
    }
    let objective = goal["objective"].as_str().unwrap_or("");
    let workspace = Path::new(run.spec.input["workspace"].as_str().unwrap_or("."));
    let (messages, receipts) = match continuation_context(
        checkpoint.as_deref().unwrap_or_default(),
        configuration["resume_receipts"].as_array().map(Vec::as_slice),
        objective,
        &contract,
        detail,
    ) {
        Ok(context) => context,
        Err(reason) => {
            db.execute("UPDATE ui_goals SET state='paused',reason=? WHERE chat=?", params![reason, chat])?;
            return webui::insert_event(db, chat, turn, "status", json!({"label":"Goal paused","detail":reason}));
        }
    };
    configuration["resume_checkpoint"] = json!(true);
    configuration["resumed_from_turn"] = json!(turn);
    configuration["resume_receipts"] = json!(receipts);
    let next = runtime_host::spec(
        workspace,
        chat,
        &request,
        &next_turn,
        &run.spec.agent,
        objective,
        run.spec.depth,
        None,
        None,
        messages,
        configuration.clone(),
        run.spec.input["max_model_calls"].as_u64().unwrap_or(128) as u32,
    );
    db.execute(
        "INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'running')",
        params![chat, request, "Continue active goal"],
    )?;
    db.execute(
        "INSERT INTO ui_run_specs VALUES (?,?,?)",
        params![chat, request, configuration.to_string()],
    )?;
    db.execute("INSERT INTO ui_turn_uploads SELECT chat_id,?1,paths FROM ui_turn_uploads WHERE chat_id=?2 AND request_id=?3",
        params![request,chat,run.spec.request])?;
    crate::ui_store::put(db,"task-scope",&next_turn,json!({"chat":chat,"root":scope}))?;
    runtime_host::prepare(db, &next)?;
    db.execute(
        "UPDATE ui_goals SET turn=?,turns=turns+1,decision='' WHERE chat=?",
        params![next_turn, chat],
    )?;
    webui::insert_event(
        db,
        chat,
        &next_turn,
        "status",
        json!({"label":"Continuing goal…","detail":detail}),
    )
}

fn continuation_context(
    checkpoint: &str, previous_receipts: Option<&[Value]>, objective: &str,
    contract: &Contract, detail: &str,
) -> Result<(Vec<Value>, Vec<Value>), &'static str> {
    let mut messages: Vec<Value> = serde_json::from_str(checkpoint)
        .map_err(|_| "The saved goal checkpoint could not be read safely.")?;
    let mut receipts = Vec::new();
    let mut seen_calls = HashSet::new();
    let mut receipt_bytes = 0;
    for receipt in previous_receipts.into_iter().flatten().cloned()
        .chain(crate::ui_job_controls::completed_receipts(&messages))
    {
        let call = &receipt["call"];
        let key = (call["name"].as_str().unwrap_or_default().to_owned(), kageha_policy::input_digest(&call["arguments"]));
        if seen_calls.contains(&key) || crate::ui_job_controls::completed_receipt(std::slice::from_ref(&receipt), call).is_none() {
            continue;
        }
        receipt_bytes += receipt.to_string().len();
        if receipt_bytes > MAX_CONTINUATION_RECEIPT_BYTES {
            return Err("The goal reached the size limit for saved action receipts.");
        }
        seen_calls.insert(key);
        receipts.push(receipt);
    }

    // Full checkpoint messages already include the host prompt and image references.
    // Keep tool call/result pairs intact while removing repeated continuation context.
    let had_rollover = messages.iter().any(|message| message["role"] == "system"
        && message["content"].as_str().is_some_and(|text| text.starts_with(ROLLOVER_SUMMARY_PREFIX)));
    let mut seen_system = HashSet::new();
    messages.retain(|message| match (message["role"].as_str(), message["content"].as_str()) {
        (Some("system"), Some(content)) => !content.starts_with(CHECKPOINT_SUMMARY_PREFIX)
            && !content.starts_with("Saved working plan for this Goal.")
            && seen_system.insert(content.to_owned()),
        (Some("user"), Some(content)) => content != CONTINUATION_NOTE,
        _ => true,
    });
    messages.push(json!({"role":"system","content":format!(
        "{CHECKPOINT_SUMMARY_PREFIX} Preserve the user’s objective and approval boundaries. Saved observations document previous results; reobserve before taking further action. {detail}"
    )}));
    messages.push(json!({"role":"user","content":CONTINUATION_NOTE}));
    kageha_runtime::turn::compact_oldest(&mut messages, &mut BTreeSet::new(), 0, MAX_CONTINUATION_TOKENS);
    if had_rollover || kageha_runtime::turn::estimate_tokens(&messages) > MAX_CONTINUATION_TOKENS {
        roll_over_context(&mut messages, objective, contract)?;
    }
    Ok((messages, receipts))
}

fn roll_over_context(
    messages: &mut Vec<Value>, objective: &str, contract: &Contract,
) -> Result<(), &'static str> {
    use kageha_runtime::turn::{estimate_tokens, PLAN_MESSAGE_PREFIX};

    let user_objective = messages.iter().position(|message| {
        message["role"] == "user" && (message["content"] == objective
            || message["content"].as_array().is_some_and(|parts| {
                parts.iter().any(|part| part["type"] == "text" && part["text"] == objective)
            }))
    });
    if user_objective.is_none() && !objective.is_empty() {
        let first_non_system = messages.iter().position(|message| message["role"] != "system").unwrap_or(0);
        messages.insert(first_non_system, json!({"role":"user","content":objective}));
    }
    let current_plan = messages.iter().rposition(|message| {
        message["role"] == "user" && message["content"].as_str().is_some_and(|text| text.starts_with(PLAN_MESSAGE_PREFIX))
    });
    let current_strategy = messages.iter().rposition(|message| {
        message["role"] == "assistant" && !message["tool_calls"].as_array().is_some_and(|calls| !calls.is_empty())
    });
    let newest_batch = messages.iter().rposition(|message|
        message["role"] == "assistant" && message["tool_calls"].as_array().is_some_and(|calls| !calls.is_empty())
    ).unwrap_or(messages.len());

    let outcomes: Vec<_> = contract.outcomes.iter().map(|outcome| {
        let evidence = contract.evidence.iter().rev().find(|proof| proof.outcome_id == outcome.id);
        let description: String = outcome.description.chars().take(240).collect();
        json!({"id":outcome.id,"kind":outcome.kind,"description":description,"latest_evidence":evidence})
    }).collect();
    let summary = json!({"role":"system","content":format!(
        "{ROLLOVER_SUMMARY_PREFIX} Keep the original objective and approval boundaries. Use these saved required outcomes and evidence references for orientation and verify against the current state before claiming completion. {}",
        json!(outcomes)
    )});
    let summary_bytes = summary.to_string().len();
    let mut bytes: usize = messages.iter().map(|message| message.to_string().len()).sum::<usize>() + summary_bytes;
    let max_bytes = MAX_CONTINUATION_TOKENS as usize * 4;
    let mut kept = vec![true; messages.len()];
    let mut index = 0;
    while index < messages.len() && bytes > max_bytes {
        let message = &messages[index];
        let old_user_history = index < newest_batch && user_objective.is_some_and(|original| index < original);
        let old_plan = current_plan.is_some_and(|latest| index < latest)
            && message["content"].as_str().is_some_and(|text| text.starts_with(PLAN_MESSAGE_PREFIX));
        let drop_until = match message["role"].as_str() {
            Some("assistant") if index < newest_batch => match message["tool_calls"].as_array() {
                Some(calls) if !calls.is_empty() => {
                    let end = index + calls.len() + 1;
                    messages.get(index + 1..end).filter(|results| {
                        end <= newest_batch && calls.iter().zip(results.iter()).all(|(call, result)| {
                            call["id"].is_string() && result["role"] == "tool" && result["tool_call_id"] == call["id"]
                        })
                    }).map(|_| end)
                }
                _ if current_strategy != Some(index) => Some(index + 1),
                _ => None,
            },
            Some("user") if old_user_history || old_plan => Some(index + 1),
            _ => None,
        };
        if let Some(end) = drop_until {
            for item in index..end {
                bytes -= messages[item].to_string().len();
                kept[item] = false;
            }
            index = end;
        } else {
            index += 1;
        }
    }
    if bytes > max_bytes {
        return Err("The saved goal context is too large to resume automatically.");
    }
    let mut kept = kept.into_iter();
    messages.retain(|_| kept.next().unwrap_or(false));
    messages.insert(messages.len() - 1, summary);
    debug_assert!(estimate_tokens(messages) <= MAX_CONTINUATION_TOKENS);
    Ok(())
}

fn sql_error(error: io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
}

#[cfg(test)]
#[path = "ui_goals_continuation_tests.rs"]
mod continuation_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_new_task_results_count_as_goal_progress() {
        let first = json!({"result":{"row":"one","observation_id":"first"},"batch_ids":["old"]});
        let repeated = json!({"result":{"row":"one","observation_id":"second"},"batch_ids":["new"]});
        let changed = json!({"result":{"row":"two"},"batch_ids":["new"]});
        let digest = |value: Value| progress_digest("browser_script", &value.to_string()).unwrap();
        assert_eq!(digest(first.clone()), digest(repeated));
        assert_ne!(digest(first), digest(changed));
        let read_report = |campaign, offset| progress_digest("browser_read_script", &json!({
            "url":format!("https://ads.example.test/{campaign}/targets"),
            "results":[{"operation":"query","offset":offset,"items":[{"text":"CA$10.00"}]}]
        }).to_string()).unwrap();
        assert_eq!(read_report("first", 0), read_report("first", 12));
        assert_ne!(read_report("first", 0), read_report("second", 0));
        for (tool, result) in [
            ("goal_update", "{}"),
            ("browser_tabs", r#"{"tab_count":1}"#),
            ("browser_snapshot", r#"{"text":"Sign in","browser_access":{"kind":"sign_in"}}"#),
            ("web_fetch", r#"{"source_cached":true}"#),
        ] {
            assert!(progress_digest(tool, result).is_none());
        }
    }

    #[test]
    fn a_goal_follow_up_stays_on_the_original_objective() {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        crate::ui_store::initialize(&db).unwrap();
        crate::runtime_host::initialize(&db).unwrap();
        begin(&db, "chat", "first", "Verify both campaigns").unwrap();
        begin(&db, "chat", "follow-up", "CONTINUE BABES").unwrap();
        let goal = state(&db, "chat").unwrap().unwrap();
        assert_eq!(goal["objective"], "Verify both campaigns");
        assert_eq!(goal["id"], "first");
        assert_eq!(crate::ui_task_completion::task_scope(&db, "follow-up").unwrap(), "first");
        begin(&db, "chat", "new", "Write the launch announcement").unwrap();
        let goal = state(&db, "chat").unwrap().unwrap();
        assert_eq!(goal["objective"], "Write the launch announcement");
        assert_eq!(goal["id"], "new");
        assert_eq!(goal["turns"], 1);
    }
}
