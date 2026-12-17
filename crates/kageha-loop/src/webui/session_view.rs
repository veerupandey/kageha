use super::*;

pub(super) fn scoped_session(db: &Connection, chat: &str, turn: &str) -> rusqlite::Result<Option<Value>> {
    let Some(mut value) = session(db, chat)? else {
        return Ok(None);
    };
    if !turn.is_empty() {
        let requested = value["turns"]
            .as_array()
            .and_then(|turns| turns.iter().find(|item| item["turn_id"] == turn))
            .cloned()
            .unwrap_or(Value::Null);
        value["requested_turn"] = requested;
        value["task_plan"] = crate::ui_task_plan::current(db, chat, Some(turn))?;
        if value["active_turn"]["turn_id"] != turn {
            value["live_message"] = value["messages"]
                .as_array()
                .and_then(|messages| {
                    messages.iter().rev().find(|message| {
                        message["turn_id"] == turn && message["role"] == "assistant"
                    })
                })
                .map(|message| message["text"].clone())
                .unwrap_or(json!(""));
        }
    }
    Ok(Some(value))
}

pub(crate) fn session(db: &Connection, chat: &str) -> rusqlite::Result<Option<Value>> {
    project_session(db, chat, true)
}

pub(crate) fn session_for_transfer(db: &Connection, chat: &str) -> crate::ui_store::ApiResult<Value> {
    use crate::ui_store::db_error;
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_sessions WHERE id=?1 AND
            NOT EXISTS(SELECT 1 FROM ui_internal_sessions WHERE id=?1))",
        [chat], |row| row.get(0),
    ).map_err(db_error)?;
    if !exists {
        return Err((404, "Session not found".into()));
    }
    let active: bool = db.query_row(&format!(
        "SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=?1 AND status IN {}
            UNION ALL SELECT 1 FROM ui_jobs WHERE parent_chat=?1 AND state IN ('queued','running'))",
        crate::runtime_host::LIVE_STATUSES,
    ), [chat], |row| row.get(0)).map_err(db_error)?;
    if active {
        return Err((409, "Wait for active work to finish before copying this session".into()));
    }
    // Transfers keep the whole conversation. The interactive snapshot keeps
    // its existing window of recent native turns.
    let mut statement = db.prepare(
        "SELECT request_id,message,answer,status FROM native_chat_turns WHERE chat_id=? ORDER BY sequence",
    ).map_err(db_error)?;
    let rows = statement.query_map([chat], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .map_err(db_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)?;
    project_session_rows(db, chat, true, None, Some(rows)).map_err(db_error)?
        .ok_or((404, "Session not found".into()))
}

/// Show delivery receipts on the initial snapshot, including those emitted before
/// the runtime has published its terminal steering history.
pub(super) fn steering_messages(db: &Connection, chat: &str, turn: &str) -> rusqlite::Result<Vec<Value>> {
    let push = |out: &mut Vec<Value>, id: Option<String>, text: String, raw_att: Option<String>, state: &str| {
        let mut msg = json!({"role":"user","text":text,"turn_id":turn,"steering":state,"message_id":id});
        let atts: Vec<String> = raw_att.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        if !atts.is_empty() { msg["attachments"] = json!(atts); }
        out.push(msg);
    };
    let mut receipts = db.prepare(
        "SELECT json_extract(payload,'$.payload.message_id'),json_extract(payload,'$.payload.message'),json_extract(payload,'$.payload.attachments')
         FROM ui_events WHERE chat_id=? AND turn_id=? AND event='event'
         AND json_extract(payload,'$.kind')='user_inject' ORDER BY sequence")?;
    let mut messages = Vec::new();
    let mut applied = std::collections::HashSet::new();
    for receipt in receipts.query_map(params![chat,turn], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)))? {
        let (id, text, atts) = receipt?;
        if let Some(text) = text {
            if id.as_ref().is_some_and(|id| !applied.insert(id.clone())) { continue; }
            push(&mut messages, id, text, atts, "applied");
        }
    }
    let mut queued = db.prepare("SELECT id,body,attachments FROM ui_runtime_steering WHERE turn=? ORDER BY rowid")?;
    for row in queued.query_map([turn], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))? {
        let (id, text, atts) = row?;
        if !applied.contains(&id) { push(&mut messages, Some(id), text, atts, "pending"); }
    }
    Ok(messages)
}

pub(super) type SessionHeader = (Option<String>, f64, bool, bool);
pub(super) type SessionTurnRow = (String, String, Option<String>, String);

pub(super) fn project_session(db: &Connection, chat: &str, include_history: bool) -> rusqlite::Result<Option<Value>> {
    project_session_rows(db, chat, include_history, None, None)
}

pub(super) fn project_session_rows(db: &Connection, chat: &str, include_history: bool,
    header: Option<SessionHeader>, rows: Option<Vec<SessionTurnRow>>,
) -> rusqlite::Result<Option<Value>> {
    let has_legacy = has_legacy_messages(db)?;
    project_session_rows_with_legacy(db, chat, include_history, header, rows, has_legacy)
}

fn has_legacy_messages(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ui_legacy_messages')", [], |row| row.get(0))
}

fn project_session_rows_with_legacy(db: &Connection, chat: &str, include_history: bool,
    header: Option<SessionHeader>, rows: Option<Vec<SessionTurnRow>>, has_legacy: bool,
) -> rusqlite::Result<Option<Value>> {
    let prefiltered = header.is_some();
    let header = match header {
        Some(header) => Some(header),
        None => db.query_row(
            "SELECT s.title,s.updated_at,COALESCE(f.pinned,0),COALESCE(f.archived,0)
             FROM ui_sessions s LEFT JOIN ui_session_flags f ON f.chat_id=s.id WHERE s.id=?",
            [chat], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        ).optional()?,
    };
    let Some((title, updated, pinned, archived)) = header else { return Ok(None); };
    if !prefiltered {
        let journal = crate::ui_approvals::owned(db)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        if journal
            .session_erased(chat)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?
        {
            return Ok(None);
        }
    }
    let first_user_message: Option<String> = db.query_row(
        if has_legacy { "SELECT COALESCE(
            (SELECT substr(json_extract(record,'$.text'),1,120) FROM ui_legacy_messages
             WHERE chat_id=?1 AND json_extract(record,'$.role')='user' ORDER BY ordinal LIMIT 1),
            (SELECT substr(message,1,120) FROM native_chat_turns WHERE chat_id=?1 ORDER BY sequence LIMIT 1))" }
        else { "SELECT (SELECT substr(message,1,120) FROM native_chat_turns WHERE chat_id=?1 ORDER BY sequence LIMIT 1)" },
        [chat], |row| row.get(0),
    )?;
    let lifecycle=crate::ui_session_lifecycle::status(db,chat)?;
    let pending = if lifecycle["status"]=="closing" {crate::ui_approvals::pending_for_turn(db,chat,lifecycle["turn_id"].as_str().unwrap_or(""))?} else {crate::ui_approvals::pending(db,chat)?};
    let mut messages = if include_history { crate::ui_legacy::records(db, chat)? } else { Vec::new() };
    let mut turns = Vec::new();
    let mut active = Value::Null;
    let mut live_user = String::new();
    let mut live_message = String::new();
    let rows = match rows {
        Some(rows) => rows,
        None => {
            // Status reads only need the latest turn, never its saved answer/history.
            let mut query = db.prepare(if include_history {
                "SELECT request_id,message,answer,status FROM (
                     SELECT * FROM native_chat_turns WHERE chat_id=? ORDER BY sequence DESC LIMIT 100) ORDER BY sequence"
            } else {
                "SELECT request_id,message,NULL,status FROM native_chat_turns WHERE chat_id=? ORDER BY sequence DESC LIMIT 1"
            })?;
            let rows = query.query_map([chat], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)))?
                .collect::<rusqlite::Result<Vec<SessionTurnRow>>>()?;
            rows
        }
    };
    let inline_widgets = if include_history {
        crate::ui_canvas::stored_inline_for_chat(db, chat)?
    } else {
        std::collections::HashMap::new()
    };
    let answered_questions = if include_history {
        crate::ui_questions::structured_history_for_chat(db, chat)?
    } else {
        std::collections::HashMap::new()
    };
    for (request, message, answer, native) in rows {
        let turn = turn_id(chat, &request);
        let waiting = super::is_waiting_input(db, &turn, &native)?;
        let phase = if native == "running" {
            "executing"
        } else if waiting {
            "waiting_input"
        } else {
            native.as_str()
        };
        let personal_delivery = if request.starts_with(crate::ui_email::REQUEST_PREFIX) {
            crate::ui_email::delivery_status(db, &turn)?
        } else { None };
        let mut turn_summary = json!({"id":turn,"turn_id":turn,"objective":message,
            "status":if waiting {"waiting_input"} else {status(&native)},"phase":phase});
        if let Some(delivery) = &personal_delivery {
            crate::ui_email::project_delivery(&mut turn_summary, delivery);
        }
        turns.push(turn_summary);
        if native == "running" || native == crate::runtime_host::WAITING_FOR_UNLOCK {
            active = if native == crate::runtime_host::WAITING_FOR_UNLOCK {
                // Held after a restart until the credential vault is unlocked.
                json!({"turn_id":turn,"status":native,"phase":native})
            } else if pending.as_ref().is_some_and(|item| item["turn_id"] == turn && item["nonblocking"] != true) {
                json!({"turn_id":turn,"status":"waiting_approval","phase":"waiting_approval"})
            } else {
                json!({"turn_id":turn,"status":"running","phase":"executing"})
            };
            live_user.clone_from(&message);
            live_message.clear();
        } else if let Some(answer) = &answer {
            live_message.clone_from(answer);
        }
        if include_history {
            let attachments: Value = db
                .query_row(
                    "SELECT paths FROM ui_turn_uploads WHERE chat_id=? AND request_id=?",
                    params![chat, request],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .and_then(|value| serde_json::from_str(&value).ok())
                .unwrap_or(json!([]));
            if !request.starts_with("recover-")
                && (!message.is_empty() || !request.starts_with("live-") || attachments.as_array().is_some_and(|a| !a.is_empty()))
            {
                messages.push(json!({"role":"user","text":message,"turn_id":turn,"attachments":attachments}));
            }
            messages.extend(steering_messages(db, chat, &turn)?);
            if native == "running" || native == crate::runtime_host::WAITING_FOR_UNLOCK {
                continue;
            }
            if let Some(answer) = answer.or_else(|| matches!(native.as_str(), "failed" | "cancelled" | "interrupted" | "unverified").then(String::new)) {
                let persona: Option<String> = db.query_row(
                    "SELECT CASE WHEN json_valid(spec) THEN json_extract(spec,'$.persona') END FROM ui_run_specs WHERE chat_id=? AND request_id=?",
                    params![chat, request], |row| row.get(0),
                ).optional()?.flatten();
                let persona: Value = persona.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or(Value::Null);
                let resume = if !waiting && matches!(native.as_str(), "failed" | "interrupted" | "cancelled" | "unverified") {
                    crate::ui_job_controls::chat_resume_state(db, &turn, &native)?
                } else { Value::Null };
                let mut message = json!({"role":"assistant","text":answer,"turn_id":turn,
                    "result_status":if waiting {"waiting_input"} else {status(&native)},"resume":resume,
                    "speaker":{"id":persona["id"],"name":persona["name"],"avatar":persona["avatar"]},
                    "attachments":crate::native_media::curated_chat_artifacts(db,chat,&turn,&answer,native == "completed")?});
                let failure: Option<String> = db.query_row(
                    "SELECT payload FROM ui_events WHERE chat_id=? AND turn_id=? AND event IN ('done','error') ORDER BY sequence DESC LIMIT 1",
                    params![chat, turn], |row| row.get(0),
                ).optional()?;
                if let Some(failure) = failure.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) {
                    for key in ["failure_code", "failure_detail"] { message[key] = failure[key].clone(); }
                }
                if let Some(board) = inline_widgets.get(&turn) {
                    if board["blocks"].as_array().is_some_and(|b| !b.is_empty()) {
                        message["widgets"] = board.clone();
                    }
                }
                if let Some(questions) = answered_questions.get(&turn) {
                    if !questions.is_empty() {
                        message["answered_questions"] = json!(questions);
                    }
                }
                if let Some(parsed) = db.query_row(
                    "SELECT json_extract(payload, '$.payload.preview') FROM ui_events
                     WHERE chat_id=? AND turn_id=? AND event='event'
                       AND json_extract(payload, '$.kind')='ui_command'
                       AND json_extract(payload, '$.payload.surface')='preview'
                       AND json_extract(payload, '$.payload.preview') IS NOT NULL
                     ORDER BY sequence DESC LIMIT 1",
                    params![chat, turn],
                    |r| r.get::<_, Option<String>>(0),
                ).optional().ok().flatten().flatten().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
                    message["preview"] = parsed;
                }
                if let Some(delivery) = &personal_delivery {
                    crate::ui_email::project_delivery(&mut message, delivery);
                }
                messages.push(message);
            }
        }
    }
    if include_history {
        let mut worker_query = db.prepare(
            "SELECT j.result,
                    CASE WHEN json_valid(s.spec) THEN json_extract(s.spec,'$.parent_request_id') END
             FROM ui_jobs j
             LEFT JOIN ui_run_specs s ON s.chat_id = j.child_chat AND s.request_id = 'job'
             WHERE j.parent_chat=? AND j.result IS NOT NULL
             ORDER BY j.created, j.id",
        )?;
        let rows = worker_query
            .query_map([chat], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut by_parent: std::collections::HashMap<String, Vec<Value>> = std::collections::HashMap::new();
        let mut trailing: Vec<Value> = Vec::new();
        for (raw, parent_turn) in rows {
            if let Ok(result) = serde_json::from_str::<Value>(&raw) {
                if result["message"].as_str().is_some_and(|s| !s.is_empty())
                    && result["job_reply_id"].is_string()
                {
                    let msg = json!({"role":"assistant","text":result["message"],"speaker":result["speaker"],"job_reply_id":result["job_reply_id"],"attachments":[]});
                    if let Some(pt) = parent_turn.filter(|s| !s.is_empty()) {
                        by_parent.entry(pt).or_default().push(msg);
                    } else {
                        trailing.push(msg);
                    }
                }
            }
        }
        if !by_parent.is_empty() {
            let mut placed: Vec<Value> = Vec::with_capacity(messages.len() + trailing.len());
            let mut idx = 0;
            while idx < messages.len() {
                let turn_id = messages[idx]["turn_id"].as_str().map(str::to_owned);
                placed.push(messages[idx].clone());
                let is_last_of_turn = turn_id.as_deref().is_some_and(|tid| {
                    messages.get(idx + 1).and_then(|next| next["turn_id"].as_str()) != Some(tid)
                });
                if is_last_of_turn {
                    if let Some(tid) = turn_id {
                        if let Some(workers) = by_parent.remove(&tid) {
                            placed.extend(workers);
                        }
                    }
                }
                idx += 1;
            }
            for (_, workers) in by_parent {
                placed.extend(workers);
            }
            placed.extend(trailing);
            messages = placed;
        } else {
            messages.extend(trailing);
        }
    }
    let last_status = turns
        .last()
        .map(|turn| turn["status"].clone())
        .unwrap_or(json!("idle"));
    let project = crate::ui_projects::projection(db, chat)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let model_override = crate::ui_store::get(db, "session-model", chat)?;
    let remote_session = crate::ui_store::get(db, "remote-session", chat)?;
    Ok(Some(json!({
        "session_id":chat,"thread_id":format!("web-{chat}"),"title":title,"first_user_message":first_user_message,
        "updated_at":updated,"pinned":pinned,"archived":archived,"messages":messages,"turns":turns,"active_turn":active,
        "status":last_status,"active":!active.is_null(),"pending_approval":pending,"lifecycle_status":lifecycle["status"],"lifecycle":lifecycle,
        "live_user_message":live_user,"live_message":live_message,"persona_id":crate::ui_store::get(db,"session-persona",chat)?.map(|v|v["id"].clone()).unwrap_or(json!("main")),
        "task_plan":crate::ui_task_plan::current(db, chat, active["turn_id"].as_str().or_else(|| turns.last().and_then(|turn| turn["turn_id"].as_str())))?,
        "canvas_cards":if include_history { crate::ui_canvas::stored(db,chat)? } else { Value::Null },
        "inline_widgets":inline_widgets,
        "answered_questions":answered_questions,
        "remote_active":remote_session.as_ref().is_some_and(|v|v["active"]==true),
        "remote_host_id":remote_session.map(|v|v["host_id"].clone()),
        "model_override_set":model_override.is_some(),
        "model_override":model_override.as_ref().map(|v|v["model"].clone()).unwrap_or(Value::Null),
        "reasoning_effort":model_override.as_ref().map(|v|v["reasoning_effort"].clone()).unwrap_or(Value::Null),
        "project_id":project["project_id"],"project":project["project"],"tagged_turns":project["tagged_turns"]
    })))
}

pub(super) fn sessions_page(
    db: &Connection,
    limit: usize,
    offset: usize,
) -> Result<Value, Box<dyn std::error::Error>> {
    let erased = crate::ui_approvals::owned(db)?.erased_sessions()?;
    let erased = serde_json::to_string(&erased)?;
    // The policy journal may commit an erasure before the chat database removes its row.
    let mut statement = db.prepare(
        "SELECT s.id,s.title,s.updated_at,COALESCE(f.pinned,0),COALESCE(f.archived,0),
                t.request_id,t.message,t.status
         FROM ui_sessions s LEFT JOIN ui_session_flags f ON f.chat_id=s.id
         LEFT JOIN native_chat_turns t ON t.sequence=(
             SELECT sequence FROM native_chat_turns WHERE chat_id=s.id ORDER BY sequence DESC LIMIT 1)
         WHERE NOT EXISTS(SELECT 1 FROM ui_internal_sessions i WHERE i.id=s.id)
           AND s.id NOT IN (SELECT value FROM json_each(?))
         ORDER BY s.updated_at DESC,s.id LIMIT ? OFFSET ?",
    )?;
    let rows = statement
        .query_map(params![erased, limit + 1, offset], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?),
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > limit;
    let mut sessions = Vec::new();
    let has_legacy = has_legacy_messages(db)?;
    for (id, header, request, message, native) in rows.into_iter().take(limit) {
        let turns = request
            .map(|request| vec![(request, message.unwrap_or_default(), None, native.unwrap_or_default())])
            .unwrap_or_default();
        if let Some(mut value) = project_session_rows_with_legacy(db, &id, false, Some(header), Some(turns), has_legacy)? {
            let fields = value.as_object_mut().expect("session projection is an object");
            fields.remove("messages");
            fields.remove("turns");
            fields.remove("answered_questions");
            sessions.push(value);
        }
    }
    Ok(json!({"sessions": sessions, "next_offset": more.then(|| offset + limit)}))
}

pub(super) fn classify_browser_card(card: &mut Value) {
    if !matches!(card["status"].as_str(), Some("failed" | "error" | "denied"))
        || !card["name"].as_str().is_some_and(|name| name.starts_with("browser_") || name == "browser" || name == "browser_secret")
    {
        return;
    }
    // Older cards can have clipped previews. Recognize only an error-envelope
    // prefix so that examples or browser content do not change a card's status.
    static LEGACY_PREFIX: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"^\s*\{\s*"status"\s*:\s*"error"\s*,\s*"error_code"\s*:\s*"([a-z_]+)"\s*[,}]"#)
            .expect("valid browser error envelope pattern")
    });
    for field in ["result_preview", "error_preview", "output_preview"] {
        let Some(text) = card[field].as_str() else { continue };
        let text = text.trim_start();
        let text = text.strip_prefix("Tool failed:").unwrap_or(text).trim_start();
        let result = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
        let code = result["error_code"].as_str().or(result["detail"]["code"].as_str())
            .or_else(|| LEGACY_PREFIX.captures(text).and_then(|m| m.get(1)).map(|m| m.as_str()));
        let status = match code {
            Some("action_outcome_uncertain" | "script_upload_unconfirmed" | "script_download_input_unconfirmed") => "unconfirmed",
            _ if result["execution_phase"] == "uncertain" => "unconfirmed",
            _ if matches!(result["manual_handoff"]["state"].as_str(), Some("waiting" | "taken"))
                || (result["status"] == "blocked" && result["selection_sent"] == false) => "blocked",
            Some("action_receipt_pending" | "input_postcondition_changed" | "stale_observation" | "observation_stale" |
                "browser_binding_changed" | "browser_tab_changed" | "element_identity_changed" | "locator_changed" |
                "focused_element_changed" | "focus_blocked_by_modal" |
                "form_refresh_required" | "decision_batch_stopped" | "browser_receipt_pending" |
                "browser_action_blocked" | "browser_selection_conflict" | "browser_control_changed" | "browser_access_paused" |
                "browser_sign_in_pending" | "browser_handoff_pending" | "browser_user_control") => "blocked",
            _ => continue,
        };
        card["status"] = json!(status);
        break;
    }
}

pub(super) fn recorded_storefront_limit(db: &Connection, chat: &str, turn: &str) -> rusqlite::Result<Option<Value>> {
    let notice: Option<String> = db.query_row(
        "SELECT json_extract(payload,'$.storefront_limit') FROM ui_events
         WHERE chat_id=? AND turn_id=? AND event='tool_card'
           AND json_type(payload,'$.storefront_limit')='object' ORDER BY sequence DESC LIMIT 1",
        params![chat, turn], |row| row.get(0),
    ).optional()?;
    Ok(notice.and_then(|notice| serde_json::from_str(&notice).ok()))
}

pub(super) fn native_tool_card(sequence: i64, payload: &Value) -> Value {
    let mut card = payload.clone();
    classify_browser_card(&mut card);
    // A successful spawn only confirms admission. Preserve its durable job ID
    // separately from the potentially very large, clipped tool output so the
    // transcript can follow the worker's actual lifecycle during live/replay.
    if card["name"] == "agent_spawn" && card["status"] == "done" {
        if let Some(job) = card["result_preview"].as_str().and_then(|text| serde_json::from_str::<Value>(text).ok()) {
            if let (Some(id), Some(objective)) = (
                job["id"].as_str().filter(|s| !s.is_empty()),
                job["objective"].as_str().or_else(|| job["label"].as_str()),
            ) {
                card["subagent_graph"] = json!([{"id":id,"job_id":id,
                    "name":job["title"].as_str().or_else(||job["spec"]["persona_id"].as_str()).unwrap_or("Worker"),
                    "task":objective.chars().take(4000).collect::<String>(),
                    "status":job["state"].as_str().unwrap_or("queued")}]);
            }
        }
    }
    if card["name"] == "web_fetch" && card["status"] == "done" {
        if let Some(data) = card["result_preview"].as_str().and_then(|text| serde_json::from_str::<Value>(text).ok()) {
            if data["recovery"]["recovered"] == true {
                card["researchRecovery"] = json!({"recovered":true,
                    "reason":data["recovery"]["reason"],"attemptedBackends":data["recovery"]["attempted_backends"]});
            }
        }
    }
    if card["attempt_id"].is_null()
        && card["result_preview"].is_string()
        && matches!(card["status"].as_str(), Some("done" | "failed" | "blocked" | "unconfirmed"))
    {
        card["attempt_id"] = json!(format!("native-{sequence}"));
    }
    card
}

fn clip_preview(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

fn safe_url_preview(raw: &str, include_path: bool) -> Option<String> {
    let parsed = reqwest::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    let path = parsed.path();
    let suffix = if include_path && !path.is_empty() && path != "/" {
        clip_preview(path, 48)
    } else {
        String::new()
    };
    Some(format!("{}://{}{}", parsed.scheme(), host, suffix))
}

fn safe_command_preview(raw: &str) -> Option<String> {
    static BEARER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\bBearer\s+\S+").expect("valid bearer regex")
    });
    static SECRET_ENV: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)\b([A-Z0-9_]*(?:TOKEN|SECRET|KEY|PASSWORD|PASSWD|AUTH|COOKIE)[A-Z0-9_]*)=("[^"]*"|'[^']*'|\S+)"#,
        ).expect("valid secret env regex")
    });
    let line = raw.lines().find(|l| !l.trim().is_empty())?.trim();
    let redacted = BEARER.replace_all(line, "Bearer [REDACTED]");
    let redacted = SECRET_ENV.replace_all(&redacted, "$1=[REDACTED]");
    let clipped = clip_preview(&redacted, 96);
    (!clipped.is_empty()).then_some(clipped)
}

/// Non-secret summary arguments for tool cards so the UI can render readable,
/// action-aware captions without ever exposing credentials, query tokens, or
/// typed form values.
pub(super) fn safe_tool_args_preview(name: &str, args: &Value) -> Option<String> {
    if name == "browser_secret" {
        let op = args.get("operation").and_then(Value::as_str).unwrap_or("");
        return Some(json!({ "operation": op }).to_string());
    }
    let obj = args.as_object()?;
    let mut safe = serde_json::Map::new();
    let copy_str = |safe: &mut serde_json::Map<String, Value>, dest: &str, keys: &[&str], max: usize| {
        if let Some(val) = keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_str).filter(|s| !s.trim().is_empty())) {
            safe.insert(dest.into(), json!(clip_preview(val, max)));
        }
    };
    let copy_u64 = |safe: &mut serde_json::Map<String, Value>, dest: &str, key: &str| {
        if let Some(n) = obj.get(key).and_then(Value::as_u64) {
            safe.insert(dest.into(), json!(n));
        }
    };

    match name {
        "browser" => {
            for key in ["action", "mode", "tab_op"] {
                if let Some(val) = obj.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    safe.insert(key.into(), json!(val));
                }
            }
            if let Some(preview) = obj.get("url").and_then(Value::as_str).and_then(|u| safe_url_preview(u, false)) {
                safe.insert("url".into(), json!(preview));
            }
            if let Some(input) = obj.get("input").and_then(Value::as_object) {
                let mut safe_input = serde_json::Map::new();
                for (key, max) in [("click", 48), ("press", 24)] {
                    if let Some(val) = input.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                        safe_input.insert(key.into(), json!(val.chars().take(max).collect::<String>()));
                    }
                }
                for flag in ["fill", "upload", "select", "check"] {
                    if input.get(flag).is_some_and(|v| !v.is_null()) {
                        safe_input.insert(flag.into(), json!(true));
                    }
                }
                if !safe_input.is_empty() {
                    safe.insert("input".into(), Value::Object(safe_input));
                }
            }
            if obj.get("script").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()) {
                safe.insert("script".into(), json!("…"));
            }
        }
        "read_file" | "edit_file" | "write_file" | "create_file" | "patch_file"
        | "list_workspace_files" | "find_past_files" | "view_image" | "view_video" => {
            copy_str(&mut safe, "path", &["path", "file", "directory"], 96);
        }
        "grep" | "search_files" | "web_search" | "news_search" | "knowledge_search"
        | "search_past_chats" | "memory_search" => {
            copy_str(&mut safe, "query", &["query", "pattern"], 96);
            copy_str(&mut safe, "path", &["path", "directory"], 64);
        }
        "web_fetch" => {
            if let Some(preview) = obj.get("url").and_then(Value::as_str).and_then(|u| safe_url_preview(u, true)) {
                safe.insert("url".into(), json!(preview));
            }
        }
        "shell" | "remote_exec" | "remote_job" => {
            copy_str(&mut safe, "action", &["action"], 24);
            copy_str(&mut safe, "summary", &["summary"], 80);
            if let Some(cmd) = obj.get("command").and_then(Value::as_str).and_then(safe_command_preview) {
                safe.insert("command".into(), json!(cmd));
            }
        }
        "shell_job" => {
            copy_str(&mut safe, "action", &["action"], 24);
            copy_str(&mut safe, "job_id", &["job_id"], 48);
            copy_u64(&mut safe, "port", "port");
            copy_str(&mut safe, "pattern", &["pattern"], 64);
        }
        "ui" => {
            copy_str(&mut safe, "action", &["action"], 24);
            copy_str(&mut safe, "surface", &["surface"], 24);
            copy_str(&mut safe, "path", &["path", "preview_dir"], 96);
            copy_u64(&mut safe, "preview_port", "preview_port");
            copy_str(&mut safe, "title", &["preview_title"], 64);
        }
        "agent_spawn" => {
            copy_str(&mut safe, "title", &["title"], 72);
            copy_str(&mut safe, "agent_id", &["agent_id"], 48);
            copy_str(&mut safe, "objective", &["objective"], 160);
        }
        "agent_wait" | "agent_wait_any" | "agent_wait_all" | "agent_status" | "agent_cancel" => {
            copy_str(&mut safe, "job_id", &["job_id"], 48);
            if !safe.contains_key("job_id") {
                if let Some(ids) = obj.get("job_ids").and_then(Value::as_array) {
                    safe.insert("count".into(), json!(ids.len()));
                }
            }
        }
        "skill_read" | "load_skill" => copy_str(&mut safe, "skill", &["name", "skill", "id"], 64),
        "remote_file" => {
            copy_str(&mut safe, "action", &["action"], 24);
            copy_str(&mut safe, "path", &["path", "destination"], 80);
        }
        _ if matches!(name, "computer" | "machine")
            || name.starts_with("computer_")
            || name.starts_with("machine_") =>
        {
            for key in ["action", "op", "operation"] {
                copy_str(&mut safe, key, &[key], 32);
            }
        }
        _ => {}
    }

    (!safe.is_empty()).then(|| Value::Object(safe).to_string())
}

/// Calls at this point have passed the runtime's admission checks, but may
/// still require approval or hit a cache. Do not claim an input was performed.
pub(super) fn scheduled_tool_card(call: &Value) -> Value {
    let name = call["name"].as_str().unwrap_or("");
    let mut card = json!({"id":call["id"],"name":call["name"],"status":"pending","started_at":now()});
    if let Some(preview) = safe_tool_args_preview(name, &call["arguments"]) {
        card["args_preview"] = json!(preview);
    }
    if name == "agent_spawn" {
        if let Some(objective) = call["arguments"]["objective"].as_str() {
            card["subagent_graph"] = json!([{"id":call["id"],
                "name":call["arguments"]["title"].as_str().or_else(||call["arguments"]["agent_id"].as_str()).unwrap_or("Worker"),
                "task":objective.chars().take(4000).collect::<String>(),"status":"pending"}]);
        }
    }
    card
}


pub(super) fn scheduled_activity_label(calls: &[Value]) -> &'static str {
    if calls.len() != 1 { return "Preparing tool actions…"; }
    match calls[0]["name"].as_str().unwrap_or("") {
        "browser_read_script" => "Reading browser report…",
        "browser" | "browser_secret" => "Preparing browser action…",
        name if name.starts_with("browser_") => "Preparing browser action…",
        name if name.starts_with("computer_") => "Preparing desktop action…",
        "web_search" | "news_search" | "web_fetch" => "Preparing to check sources…",
        "read_file" | "list_workspace_files" | "find_past_files" => "Preparing to check files…",
        "view_video" => "Checking video frames…",
        "agent_spawn" | "agent_wait" | "agent_wait_any" | "agent_wait_all" => "Preparing delegated work…",
        _ => "Preparing tool action…",
    }
}

pub(super) fn native_tool_details(db: &Connection, chat: &str, attempt: &str) -> rusqlite::Result<Option<Value>> {
    let Some(sequence) = attempt.strip_prefix("native-").and_then(|id| id.parse::<i64>().ok()).filter(|id| *id > 0) else {
        return Ok(None);
    };
    let payload: Option<String> = db.query_row(
        "SELECT payload FROM ui_events WHERE sequence=? AND chat_id=? AND event='tool_card'",
        params![sequence, chat], |row| row.get(0),
    ).optional()?;
    Ok(payload.and_then(|raw| {
        let card: Value = serde_json::from_str(&raw).ok()?;
        let status = card["status"].as_str()?;
        if !matches!(status, "done" | "failed" | "blocked" | "unconfirmed") { return None; }
        let output = card["result_preview"].as_str()?;
        let text: String = output.chars().take(32_768).collect();
        let truncated = text.len() < output.len();
        let (result, error) = if status != "done" { (String::new(), text) } else { (text, String::new()) };
        Some(json!({"arguments":{},"result":result,"error":error,"truncated":truncated}))
    }))
}


#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn summaries_use_first_user_text_and_details_keep_failure_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(dir.path().join("db.sqlite")).unwrap();
        conn.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        crate::webui::initialize(&conn).unwrap();
        conn.execute_batch("INSERT INTO ui_sessions VALUES ('summary',NULL,0,0);").unwrap();
        let first = "日".repeat(130);
        conn.execute("INSERT INTO native_chat_turns VALUES (1,'summary','first',?,NULL,'failed')", [&first]).unwrap();
        conn.execute_batch("INSERT INTO native_chat_turns VALUES (2,'summary','latest','latest message','answer','completed')").unwrap();
        let turn = turn_id("summary", "first");
        conn.execute("INSERT INTO ui_events(chat_id,turn_id,event,payload) VALUES ('summary',?,'done',?)",
            params![turn, json!({"failure_code":"provider_throttled","failure_detail":"rate limit"}).to_string()]).unwrap();
        for value in [session(&conn, "summary").unwrap().unwrap(), sessions_page(&conn, 10, 0).unwrap()["sessions"][0].clone()] {
            assert_eq!(value["first_user_message"], "日".repeat(120));
        }
        crate::ui_canvas::initialize(&conn).unwrap();
        let board = json!({"blocks":[{"id":"card","text":"Saved canvas"}]});
        conn.execute("INSERT INTO ui_canvas_boards VALUES ('summary',?,1,'now')", [board.to_string()]).unwrap();
        let plan = json!({"turn_id":turn_id("summary", "latest"),"steps":[{"label":"Keep the plan"}]});
        crate::ui_store::put(&conn, "task-plan", "summary", plan).unwrap();
        let plan = crate::ui_store::get(&conn, "task-plan", "summary").unwrap().unwrap();
        let summary = project_session(&conn, "summary", false).unwrap().unwrap();
        assert!(summary["canvas_cards"].is_null());
        assert_eq!(summary["task_plan"], plan);
        let page = sessions_page(&conn, 10, 0).unwrap();
        assert!(page["sessions"][0]["canvas_cards"].is_null());
        assert_eq!(page["sessions"][0]["task_plan"], plan);
        let detail = session(&conn, "summary").unwrap().unwrap();
        assert_eq!(detail["canvas_cards"], board);
        assert_eq!(detail["messages"][1]["failure_code"], "provider_throttled");
        assert_eq!(detail["messages"][1]["failure_detail"], "rate limit");
        conn.execute("INSERT INTO ui_legacy_messages VALUES ('summary',0,?)", [json!({"role":"user","text":"Imported first message"}).to_string()]).unwrap();
        assert_eq!(sessions_page(&conn, 10, 0).unwrap()["sessions"][0]["first_user_message"], "Imported first message");
        // Summary reads must not even query the canvas schema.
        conn.execute_batch("DROP TABLE ui_canvas_boards; CREATE TABLE ui_canvas_boards(unexpected TEXT); DROP TABLE ui_legacy_messages;").unwrap();
        let page = sessions_page(&conn, 10, 0).unwrap();
        assert_eq!(page["sessions"][0]["first_user_message"], "日".repeat(120));
        assert!(page["sessions"][0]["canvas_cards"].is_null());
    }
}
