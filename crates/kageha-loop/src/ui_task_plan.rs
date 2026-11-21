//! Lightweight Antigravity-style live task list and focus status per chat.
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

pub(crate) fn update(
    db: &Database,
    chat: &str,
    turn: &str,
    args: &Value,
    cancel: &AtomicBool,
) -> io::Result<String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
    }
    let raw_steps = args["steps"]
        .as_array()
        .filter(|s| !s.is_empty() && s.len() <= MAX_STEPS)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "task_plan requires 1 to 12 steps",
            )
        })?;
    let mut steps = Vec::with_capacity(raw_steps.len());
    let mut seen_ids = std::collections::HashSet::new();
    let mut in_progress_count = 0usize;
    let mut done_count = 0u64;
    for (idx, item) in raw_steps.iter().enumerate() {
        let label = item["label"]
            .as_str()
            .or_else(|| item["title"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= MAX_LABEL_CHARS && !s.chars().any(char::is_control))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Step {} requires a short non-empty label (<= {MAX_LABEL_CHARS} chars)", idx + 1),
                )
            })?;
        let id = item["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("step-{}", idx + 1));
        if !seen_ids.insert(id.clone()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Duplicate step id: {id}"),
            ));
        }
        let status = match item["status"].as_str() {
            Some(s @ ("pending" | "in_progress" | "done" | "failed" | "skipped")) => s,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Step {} status must be pending, in_progress, done, skipped, or failed", idx + 1),
                ));
            }
        };
        if status == "in_progress" {
            in_progress_count += 1;
        }
        if status == "done" {
            done_count += 1;
        }
        steps.push(json!({"id": id, "label": label, "status": status}));
    }
    if in_progress_count > 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "At most 4 steps may be in_progress simultaneously",
        ));
    }
    let focus = match &args["focus"] {
        Value::Null => None,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().count() > MAX_FOCUS_CHARS || trimmed.chars().any(char::is_control) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("focus must be <= {MAX_FOCUS_CHARS} chars with no control characters"),
                ));
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "focus must be a string",
            ));
        }
    };

    let now_ms = (webui::now() * 1000.0) as u64;
    let snapshot = {
        let mut conn = db
            .lock()
            .map_err(|_| io::Error::other("Database unavailable"))?;
        let tx = conn.transaction().map_err(io::Error::other)?;
        let prev = ui_store::get(&tx, KIND, chat).map_err(io::Error::other)?;
        let prev_rev = prev
            .as_ref()
            .and_then(|v| v["revision"].as_u64())
            .unwrap_or(0);
        let prev_focus = prev.as_ref().and_then(|v| v["focus"].as_str());
        let prev_turn = prev.as_ref().and_then(|v| v["turn_id"].as_str());
        let focus_started_ms = if prev_turn == Some(turn) && prev_focus == focus.as_deref() {
            prev.as_ref()
                .and_then(|v| v["focus_started_ms"].as_u64())
                .unwrap_or(now_ms)
        } else {
            now_ms
        };
        let started_ms = if prev_turn == Some(turn) {
            prev.as_ref()
                .and_then(|v| v["started_ms"].as_u64())
                .unwrap_or(now_ms)
        } else {
            now_ms
        };
        let all_done = !steps.is_empty()
            && steps
                .iter()
                .all(|s| matches!(s["status"].as_str(), Some("done" | "skipped")));
        let snapshot = json!({
            "turn_id": turn,
            "revision": prev_rev + 1,
            "steps": steps,
            "done": done_count,
            "total": steps.len(),
            "focus": focus,
            "started_ms": started_ms,
            "focus_started_ms": focus_started_ms,
            "updated_ms": now_ms,
            "finished_ms": if all_done { json!(now_ms) } else { Value::Null },
        });
        ui_store::put(&tx, KIND, chat, snapshot.clone()).map_err(io::Error::other)?;
        webui::insert_event(
            &tx,
            chat,
            turn,
            "event",
            json!({
                "kind": "task_plan_updated",
                "label": focus.as_deref().unwrap_or("Updated task plan"),
                "payload": snapshot,
            }),
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
        snapshot
    };
    crate::ui_session_events::notify();
    Ok(json!({
        "ok": true,
        "revision": snapshot["revision"],
        "done": snapshot["done"],
        "total": snapshot["total"],
    })
    .to_string())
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
        assert_eq!(done_snap["revision"], 2);
        assert!(done_snap["finished_ms"].is_u64());
    }
}
