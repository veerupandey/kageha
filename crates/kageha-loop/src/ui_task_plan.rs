//! Lightweight live task list and focus status per chat.
//! Advisory UI state only: never grants authority or overrides completion checks.
use crate::{
    ui_store,
    webui::{self, Database},
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
};

const KIND: &str = "task-plan";
const MAX_STEPS: usize = 12;
const MAX_LABEL_CHARS: usize = 140;
const MAX_FOCUS_CHARS: usize = 200;

pub(crate) fn current(db: &Connection, chat: &str, turn: Option<&str>) -> rusqlite::Result<Value> {
    let Some(turn) = turn else { return Ok(Value::Null) };
    Ok(ui_store::get(db, KIND, chat)?
        .filter(|plan| plan["turn_id"] == turn)
        .unwrap_or(Value::Null))
}

pub(crate) fn erase_chat(db: &Connection, chat: &str) -> rusqlite::Result<()> {
    for table in ["ui_documents", "ui_document_history"] {
        db.execute(
            &format!("DELETE FROM {table} WHERE kind=? AND id=?"),
            rusqlite::params![KIND, chat],
        )?;
    }
    Ok(())
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

fn parse_steps(raw_steps: &[Value]) -> io::Result<(Vec<Value>, u64)> {
    if raw_steps.is_empty() || raw_steps.len() > MAX_STEPS {
        return Err(invalid("task_plan requires 1 to 12 steps"));
    }
    let (mut steps, mut seen_ids, mut in_progress, mut done) =
        (Vec::with_capacity(raw_steps.len()), std::collections::HashSet::new(), 0usize, 0u64);
    for (idx, item) in raw_steps.iter().enumerate() {
        let label = item["label"].as_str().or_else(|| item["title"].as_str()).map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= MAX_LABEL_CHARS && !s.chars().any(char::is_control))
            .ok_or_else(|| invalid(format!("Step {} requires a short non-empty label (<= {MAX_LABEL_CHARS} chars)", idx + 1)))?;
        let id = item["id"].as_str().map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control))
            .map(str::to_owned).unwrap_or_else(|| format!("step-{}", idx + 1));
        if !seen_ids.insert(id.clone()) {
            return Err(invalid(format!("Duplicate step id: {id}")));
        }
        let status = match item["status"].as_str() {
            Some(s @ ("pending" | "in_progress" | "done" | "failed" | "skipped")) => s,
            _ => return Err(invalid(format!("Step {} status must be pending, in_progress, done, skipped, or failed", idx + 1))),
        };
        in_progress += usize::from(status == "in_progress");
        done += u64::from(status == "done");
        steps.push(json!({"id": id, "label": label, "status": status}));
    }
    if in_progress > 4 {
        return Err(invalid("At most 4 steps may be in_progress simultaneously"));
    }
    Ok((steps, done))
}

pub(crate) fn update(db: &Database, chat: &str, turn: &str, args: &Value, cancel: &AtomicBool) -> io::Result<String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
    }
    let parsed_steps = match &args["steps"] {
        Value::Null => None,
        Value::Array(raw) => Some(parse_steps(raw)?),
        _ => return Err(invalid("task_plan steps must be an array")),
    };
    let focus = match &args["focus"] {
        Value::Null => None,
        Value::String(s) => match s.trim() {
            "" => None,
            t if t.chars().count() > MAX_FOCUS_CHARS || t.chars().any(char::is_control) => {
                return Err(invalid(format!("focus must be <= {MAX_FOCUS_CHARS} chars with no control characters")));
            }
            t => Some(t.to_owned()),
        },
        _ => return Err(invalid("focus must be a string")),
    };
    if parsed_steps.is_none() && focus.is_none() {
        return Err(invalid("task_plan requires steps and/or focus"));
    }

    let now_ms = (webui::now() * 1000.0) as u64;
    let snapshot = {
        let mut conn = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
        let tx = conn.transaction().map_err(io::Error::other)?;
        let prev = ui_store::get(&tx, KIND, chat).map_err(io::Error::other)?;
        let same_turn = prev.as_ref().filter(|v| v["turn_id"].as_str() == Some(turn));
        let prev_rev = prev.as_ref().and_then(|v| v["revision"].as_u64()).unwrap_or(0);
        let started_ms = same_turn.and_then(|v| v["started_ms"].as_u64()).unwrap_or(now_ms);
        let (steps, done_count) = match parsed_steps {
            Some(pair) => pair,
            None => (
                same_turn.and_then(|v| v["steps"].as_array()).cloned().unwrap_or_default(),
                same_turn.and_then(|v| v["done"].as_u64()).unwrap_or(0),
            ),
        };
        let all_done = !steps.is_empty()
            && steps.iter().all(|s| matches!(s["status"].as_str(), Some("done" | "skipped")));
        let snapshot = json!({
            "turn_id": turn, "revision": prev_rev + 1, "steps": steps,
            "done": done_count, "total": steps.len(), "focus": focus,
            "started_ms": started_ms, "updated_ms": now_ms,
            "finished_ms": if all_done { json!(now_ms) } else { Value::Null },
        });
        ui_store::put(&tx, KIND, chat, snapshot.clone()).map_err(io::Error::other)?;
        webui::insert_event(&tx, chat, turn, "event", json!({
            "kind": "task_plan_updated",
            "label": focus.as_deref().unwrap_or("Updated task plan"),
            "payload": snapshot,
        })).map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
        snapshot
    };
    crate::ui_session_events::notify();
    Ok(json!({"ok": true, "revision": snapshot["revision"], "done": snapshot["done"], "total": snapshot["total"]}).to_string())
}

pub(crate) fn next_step_hint(plan: &Value) -> Option<(usize, String)> {
    let steps = plan["steps"].as_array()?;
    let (idx, step) = steps.iter().enumerate().find(|(_, s)| s["status"] == "in_progress")
        .or_else(|| steps.iter().enumerate().find(|(_, s)| matches!(s["status"].as_str(), Some("failed" | "pending"))))?;
    let label = step["label"].as_str()?.trim();
    (!label.is_empty()).then(|| (idx + 1, label.to_owned()))
}

pub(crate) fn resume_summary(plan: &Value) -> Option<String> {
    let steps = plan["steps"].as_array().filter(|s| !s.is_empty())?;
    let (next_idx, next_label) = next_step_hint(plan)?;
    let done: Vec<&str> = steps.iter()
        .filter(|s| matches!(s["status"].as_str(), Some("done" | "skipped")))
        .filter_map(|s| s["label"].as_str()).collect();
    Some(if done.is_empty() {
        format!("Saved task list (0/{} done): continue from step {next_idx} ({next_label}) and keep task_plan updated.", steps.len())
    } else {
        format!("Saved task list ({}/{} done; already finished: {}). Continue directly from step {next_idx} ({next_label}) without repeating finished steps, and keep task_plan updated.", done.len(), steps.len(), done.join("; "))
    })
}

pub(crate) fn carry_over(db: &Connection, chat: &str, source_turn: &str, next_turn: &str) -> io::Result<Option<Value>> {
    let Some(prev) = ui_store::get(db, KIND, chat).map_err(io::Error::other)?.filter(|p| p["turn_id"] == source_turn) else { return Ok(None) };
    let Some(mut steps) = prev["steps"].as_array().filter(|s| !s.is_empty()).cloned() else { return Ok(None) };
    for step in &mut steps { if step["status"] == "failed" { step["status"] = json!("in_progress"); } }
    if !steps.iter().any(|s| s["status"] == "in_progress") {
        let Some(p) = steps.iter_mut().find(|s| s["status"] == "pending") else { return Ok(None) };
        p["status"] = json!("in_progress");
    }
    let now_ms = (webui::now() * 1000.0) as u64;
    let mut snapshot = json!({
        "turn_id": next_turn, "revision": prev["revision"].as_u64().unwrap_or(0) + 1,
        "done": steps.iter().filter(|s| s["status"] == "done").count() as u64,
        "total": steps.len(), "steps": steps, "focus": prev["focus"],
        "started_ms": prev["started_ms"].as_u64().unwrap_or(now_ms), "updated_ms": now_ms, "finished_ms": Value::Null,
    });
    if let Some((_, label)) = next_step_hint(&snapshot) {
        snapshot["focus"] = json!(format!("Resuming: {label}").chars().take(MAX_FOCUS_CHARS).collect::<String>());
    }
    ui_store::put(db, KIND, chat, snapshot.clone()).map_err(io::Error::other)?;
    webui::insert_event(db, chat, next_turn, "event", json!({
        "kind": "task_plan_updated", "label": snapshot["focus"].as_str().unwrap_or("Resumed task plan"), "payload": snapshot,
    })).map_err(io::Error::other)?;
    Ok(Some(snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_plan_persists_steps_focus_and_preserves_timer_across_same_focus() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        webui::initialize(&conn).unwrap();
        let db = crate::agent_host::DatabaseState::open(conn).unwrap();
        let cancel = AtomicBool::new(false);
        let first = update(
            &db,
            "chat-1",
            "turn-1",
            &json!({
                "steps": [
                    {"id": "audit", "label": "Audit backend APIs", "status": "done"},
                    {"id": "wire", "label": "Wire task list UI", "status": "in_progress"},
                    {"id": "verify", "label": "Run tests", "status": "pending"}
                ],
                "focus": "Wiring live state"
            }),
            &cancel,
        )
        .unwrap();
        let first_res: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(first_res["ok"], true);
        assert_eq!(first_res["done"], 1);
        assert_eq!(first_res["total"], 3);

        let snap = current(&db.lock().unwrap(), "chat-1", Some("turn-1")).unwrap();
        assert_eq!(snap["revision"], 1);
        assert!(current(&db.lock().unwrap(), "chat-1", Some("turn-2")).unwrap().is_null());
        assert_eq!(snap["focus"], "Wiring live state");
        assert!(snap["finished_ms"].is_null());

        // Focus-only update preserves steps on the same turn
        update(&db, "chat-1", "turn-1", &json!({"focus": "Checking final results"}), &cancel).unwrap();
        let focused = current(&db.lock().unwrap(), "chat-1", Some("turn-1")).unwrap();
        assert_eq!(focused["revision"], 2);
        assert_eq!(focused["steps"].as_array().unwrap().len(), 3);
        assert_eq!(focused["focus"], "Checking final results");

        // Mark all done -> finished_ms populated
        update(
            &db,
            "chat-1",
            "turn-1",
            &json!({
                "steps": [
                    {"id": "audit", "label": "Audit backend APIs", "status": "done"},
                    {"id": "wire", "label": "Wire task list UI", "status": "done"},
                    {"id": "verify", "label": "Run tests", "status": "done"}
                ],
                "focus": "Completed"
            }),
            &cancel,
        )
        .unwrap();
        let done_snap = current(&db.lock().unwrap(), "chat-1", Some("turn-1")).unwrap();
        assert_eq!(done_snap["revision"], 3);
        assert!(done_snap["finished_ms"].is_u64());

        // Focus-only on a fresh turn stores empty steps + focus; empty args rejected
        update(&db, "chat-1", "turn-2", &json!({"focus": "Exploring options"}), &cancel).unwrap();
        let solo = current(&db.lock().unwrap(), "chat-1", Some("turn-2")).unwrap();
        assert_eq!(solo["steps"], json!([]));
        assert_eq!(solo["focus"], "Exploring options");
        assert!(update(&db, "chat-1", "turn-2", &json!({}), &cancel).is_err());
    }

    #[test]
    fn carry_over_preserves_completed_steps_and_activates_next_step_on_resumed_turn() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        webui::initialize(&conn).unwrap();
        let db = crate::agent_host::DatabaseState::open(conn).unwrap();
        let cancel = AtomicBool::new(false);
        let steps: Vec<Value> = (1..=7).map(|i| json!({
            "id": format!("s{i}"),
            "label": format!("Task {i}"),
            "status": if i <= 5 { "done" } else { "pending" },
        })).collect();
        update(&db, "chat-r", "turn-1", &json!({"steps": steps, "focus": "Finished task 5"}), &cancel).unwrap();

        let carried = {
            let conn = db.lock().unwrap();
            carry_over(&conn, "chat-r", "turn-1", "turn-2").unwrap().expect("carried plan")
        };
        assert_eq!(carried["turn_id"], "turn-2");
        assert_eq!(carried["done"], 5);
        assert_eq!(carried["total"], 7);
        assert_eq!(carried["steps"][4]["status"], "done");
        assert_eq!(carried["steps"][5]["status"], "in_progress");
        assert_eq!(carried["steps"][6]["status"], "pending");
        assert_eq!(carried["focus"], "Resuming: Task 6");
        let summary = resume_summary(&carried).expect("summary");
        assert!(summary.contains("5/7 done"), "{summary}");
        assert!(summary.contains("step 6 (Task 6)"), "{summary}");
        let conn = db.lock().unwrap();
        assert_eq!(current(&conn, "chat-r", Some("turn-2")).unwrap()["revision"], carried["revision"]);
        let emitted: i64 = conn.query_row(
            "SELECT COUNT(*) FROM ui_events WHERE chat_id='chat-r' AND turn_id='turn-2' AND json_extract(payload,'$.kind')='task_plan_updated'",
            [], |r| r.get(0),
        ).unwrap();
        assert_eq!(emitted, 1);
    }
}
