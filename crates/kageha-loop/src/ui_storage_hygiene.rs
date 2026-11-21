//! Lean automatic storage hygiene for Kageha's local SQLite state and idle session caches.
//!
//! - Ephemeral per-token `stream_item` (`state = 'delta'`) frames in `ui_events` are only needed
//!   while a turn is actively streaming; completed reasoning (`state = 'completed'`), `tool_card`,
//!   `done`, `message`, `usage`, and `native_chat_turns.answer` remain intact forever.
//! - Completed turns no longer need `ui_turn_checkpoints` or orphaned `ui_checkpoint_images`.
//! - Regenerable caches inside `workspace/.kageha/home/` for idle sessions (>7 days) are pruned
//!   without touching `outputs/`, `inputs/`, `.kageha/memory.md`, or `.kageha/context*.jsonl`.

use crate::{ui_uploads, webui::Database};
use rusqlite::{params, Connection};
use std::{
    fs, io,
    path::Path,
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static HYGIENE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

const REGENERABLE_HOME_CACHES: &[&str] = &[
    ".cache",
    ".npm",
    ".pnpm-store",
    ".cargo/registry",
    ".cargo/git",
    "Library/Caches",
];

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PruneStats {
    pub delta_events: usize,
    pub completed_checkpoints: usize,
    pub orphan_images: usize,
    pub idle_cache_dirs: usize,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [name],
        |r| r.get::<_, i64>(0),
    )
    .ok()
    .is_some_and(|v| v > 0)
}

/// Immediately prune ephemeral `stream_item` delta frames (direct + worker_activity),
/// superseded `worker` snapshots, and completed checkpoints for one finished turn.
pub(crate) fn prune_finished_turn(db: &Database, chat: &str, turn: &str, completed: bool) {
    let Ok(conn) = db.lock() else { return };
    let _ = crate::ui_event_buffer::flush(&conn);
    let _ = conn.execute(
        "DELETE FROM ui_events
         WHERE chat_id=?1 AND turn_id=?2
           AND (
               (event='event'
                AND json_extract(payload,'$.kind')='stream_item'
                AND json_extract(payload,'$.payload.state')='delta')
               OR (event='worker_activity'
                   AND json_extract(payload,'$.activity.kind')='stream_item'
                   AND json_extract(payload,'$.activity.payload.state')='delta')
           )",
        params![chat, turn],
    );
    let _ = conn.execute(
        "DELETE FROM ui_events
         WHERE chat_id=?1 AND event='worker'
           AND sequence NOT IN (
               SELECT MAX(sequence) FROM ui_events
               WHERE chat_id=?1 AND event='worker'
               GROUP BY json_extract(payload,'$.job_id')
           )",
        [chat],
    );
    if completed && table_exists(&conn, "ui_turn_checkpoints") {
        let _ = conn.execute("DELETE FROM ui_turn_checkpoints WHERE turn_id=?", [turn]);
    }
}

/// Prune one bounded, lock-friendly batch of historical ephemeral rows from non-active turns.
pub(crate) fn prune_batch(db: &Database, max_rows: usize) -> io::Result<PruneStats> {
    let lock = HYGIENE_LOCK.get_or_init(|| Mutex::new(()));
    let Ok(_guard) = lock.try_lock() else {
        return Ok(PruneStats::default());
    };
    let limit = max_rows.clamp(1, 50_000) as i64;
    let conn = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let _ = crate::ui_event_buffer::flush(&conn);

    // 1. Delete ephemeral stream_item delta rows (direct + worker_activity) and superseded worker
    //    snapshots for chats with no currently active turn.
    let delta_events = if table_exists(&conn, "ui_events") && table_exists(&conn, "native_chat_turns") {
        let deltas = conn
            .execute(
                "DELETE FROM ui_events WHERE sequence IN (
                     SELECT e.sequence FROM ui_events e
                     WHERE (
                         (e.event='event'
                          AND json_extract(e.payload,'$.kind')='stream_item'
                          AND json_extract(e.payload,'$.payload.state')='delta')
                         OR (e.event='worker_activity'
                             AND json_extract(e.payload,'$.activity.kind')='stream_item'
                             AND json_extract(e.payload,'$.activity.payload.state')='delta')
                     )
                       AND NOT EXISTS (
                           SELECT 1 FROM native_chat_turns t
                           WHERE t.chat_id = e.chat_id
                             AND t.status IN ('running','waiting_for_unlock')
                       )
                     LIMIT ?1
                 )",
                [limit],
            )
            .map_err(io::Error::other)?;
        let dup_workers = conn
            .execute(
                "DELETE FROM ui_events WHERE sequence IN (
                     SELECT e.sequence FROM ui_events e
                     WHERE e.event='worker'
                       AND e.sequence NOT IN (
                           SELECT MAX(w.sequence) FROM ui_events w
                           WHERE w.event='worker'
                           GROUP BY w.chat_id, json_extract(w.payload,'$.job_id')
                       )
                       AND NOT EXISTS (
                           SELECT 1 FROM native_chat_turns t
                           WHERE t.chat_id = e.chat_id
                             AND t.status IN ('running','waiting_for_unlock')
                       )
                     LIMIT ?1
                 )",
                [limit],
            )
            .map_err(io::Error::other)?;
        deltas + dup_workers
    } else {
        0
    };

    // 2. Delete checkpoints for turns whose chat is idle and whose checkpoint is older than 24h,
    //    or for any completed turn.
    let completed_checkpoints =
        if table_exists(&conn, "ui_turn_checkpoints") && table_exists(&conn, "native_chat_turns") {
            let cutoff = now_secs() - 86_400.0;
            conn.execute(
                "DELETE FROM ui_turn_checkpoints WHERE turn_id IN (
                     SELECT c.turn_id FROM ui_turn_checkpoints c
                     WHERE c.updated < ?1
                       AND NOT EXISTS (
                           SELECT 1 FROM native_chat_turns t
                           WHERE t.status IN ('running','waiting_for_unlock')
                             AND c.turn_id = (t.chat_id || ':' || t.request_id)
                       )
                     LIMIT 500
                 )",
                [cutoff],
            )
            .map_err(io::Error::other)?
        } else {
            0
        };

    // 3. Delete orphaned checkpoint images when a chat has no remaining checkpoints.
    let orphan_images =
        if table_exists(&conn, "ui_checkpoint_images") && table_exists(&conn, "ui_turn_checkpoints") {
            conn.execute(
                "DELETE FROM ui_checkpoint_images
                 WHERE NOT EXISTS (
                     SELECT 1 FROM ui_turn_checkpoints c
                     WHERE instr(c.messages, ui_checkpoint_images.digest) > 0
                 )",
                [],
            )
            .map_err(io::Error::other)?
        } else {
            0
        };

    if delta_events > 0 || completed_checkpoints > 0 || orphan_images > 0 {
        let _ = conn.execute_batch("PRAGMA incremental_vacuum(2000); PRAGMA wal_checkpoint(PASSIVE);");
    }

    Ok(PruneStats {
        delta_events,
        completed_checkpoints,
        orphan_images,
        idle_cache_dirs: 0,
    })
}

/// Remove regenerable cache directories under `workspace/.kageha/home/` for sessions idle > `idle_days`.
pub(crate) fn prune_idle_session_caches(db: &Database, idle_days: u64) -> usize {
    let cutoff = now_secs() - (idle_days as f64) * 86_400.0;
    let candidates: Vec<String> = {
        let Ok(conn) = db.lock() else { return 0 };
        if !table_exists(&conn, "ui_sessions") {
            return 0;
        }
        let Ok(mut stmt) = conn.prepare(
            "SELECT s.id FROM ui_sessions s
             WHERE s.updated_at < ?1
               AND NOT EXISTS (
                   SELECT 1 FROM native_chat_turns t
                   WHERE t.chat_id = s.id AND t.status IN ('running','waiting_for_unlock')
               )
             ORDER BY s.updated_at ASC
             LIMIT 128",
        ) else {
            return 0;
        };
        stmt.query_map([cutoff], |r| r.get::<_, String>(0))
            .ok()
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    };
    let mut removed = 0;
    for chat in candidates {
        let Ok(root) = ui_uploads::root_path(db, &chat) else { continue };
        let home = root.join("workspace").join(".kageha").join("home");
        if !home.is_dir() {
            continue;
        }
        for rel in REGENERABLE_HOME_CACHES {
            let target = home.join(rel);
            if target.exists() && is_safe_child(&home, &target) && fs::remove_dir_all(&target).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

fn is_safe_child(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent) && !fs::symlink_metadata(child).is_ok_and(|m| m.file_type().is_symlink())
}

/// Start the quiet background storage hygiene loop.
pub(crate) fn start_background_hygiene(db: Database) {
    let poll_s = std::env::var("KAGEHA_HYGIENE_POLL_S")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(900)
        .clamp(30, 86_400);
    let _ = thread::Builder::new()
        .name("kageha-hygiene".into())
        .spawn(move || {
            // Initial delay so startup stays snappy.
            thread::sleep(Duration::from_secs(45));
            loop {
                let disabled = std::env::var("KAGEHA_STORAGE_HYGIENE")
                    .ok()
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                    .is_some_and(|v| matches!(v, "0" | "false" | "off" | "no"));
                if !disabled {
                    let _ = prune_batch(&db, 20_000);
                    let _ = prune_idle_session_caches(&db, 7);
                }
                thread::sleep(Duration::from_secs(poll_s));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prune_finished_turn_removes_deltas_but_keeps_completed_reasoning_and_tool_cards() {
        let fixture = crate::audited_session_tests::Fixture::new();
        {
            let conn = fixture.db.lock().unwrap();
            crate::webui::insert_event(
                &conn,
                "chat1",
                "turn1",
                "event",
                json!({"kind":"stream_item","payload":{"channel":"text","state":"delta","text":"hi"}}),
            )
            .unwrap();
            crate::webui::insert_event(
                &conn,
                "chat1",
                "turn1",
                "event",
                json!({"kind":"stream_item","payload":{"channel":"reasoning","state":"completed","text":"full thought"}}),
            )
            .unwrap();
            crate::webui::insert_event(&conn, "chat1", "turn1", "tool_card", json!({"name":"shell","status":"done"}))
                .unwrap();
            crate::webui::insert_event(
                &conn,
                "chat1",
                "turn1",
                "worker_activity",
                json!({"job_id":"j1","activity":{"kind":"stream_item","payload":{"state":"delta","text":"w"}}}),
            )
            .unwrap();
            crate::webui::insert_event(
                &conn,
                "chat1",
                "turn1",
                "worker_activity",
                json!({"job_id":"j1","activity":{"kind":"tool_card","payload":{"name":"shell"}}}),
            )
            .unwrap();
            crate::webui::insert_event(&conn, "chat1", "turn1", "worker", json!({"job_id":"j1","job":{"status":"running"}}))
                .unwrap();
            crate::webui::insert_event(&conn, "chat1", "turn1", "worker", json!({"job_id":"j1","job":{"status":"completed"}}))
                .unwrap();
            crate::webui::insert_event(&conn, "chat1", "turn1", "done", json!({"ok":true})).unwrap();
            conn.execute(
                "INSERT INTO ui_turn_checkpoints(turn_id,messages,calls,phase,updated) VALUES('turn1','[]','[]','ready',1.0)",
                [],
            )
            .unwrap();
        }
        prune_finished_turn(&fixture.db, "chat1", "turn1", true);
        let conn = fixture.db.lock().unwrap();
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM ui_events WHERE chat_id='chat1'", [], |r| r.get(0))
            .unwrap();
        // Kept: completed reasoning + tool_card + worker_activity(tool_card) + latest worker + done
        assert_eq!(remaining, 5);
        let worker_status: String = conn
            .query_row(
                "SELECT json_extract(payload,'$.job.status') FROM ui_events WHERE chat_id='chat1' AND event='worker'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(worker_status, "completed");
        let cp: i64 = conn
            .query_row("SELECT COUNT(*) FROM ui_turn_checkpoints WHERE turn_id='turn1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cp, 0);
    }

    #[test]
    fn prune_batch_skips_active_turns_and_cleans_orphan_checkpoint_images() {
        let fixture = crate::audited_session_tests::Fixture::new();
        {
            let conn = fixture.db.lock().unwrap();
            conn.execute(
                "INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES('active','r1','hi',NULL,'running')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES('done','r2','hi','ok','completed')",
                [],
            )
            .unwrap();
            for chat in ["active", "done"] {
                crate::webui::insert_event(
                    &conn,
                    chat,
                    "t",
                    "event",
                    json!({"kind":"stream_item","payload":{"channel":"text","state":"delta","text":"tok"}}),
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO ui_checkpoint_images(chat_id,digest,data) VALUES('done','deadbeef','base64data')",
                [],
            )
            .unwrap();
        }
        let stats = prune_batch(&fixture.db, 100).unwrap();
        assert_eq!(stats.delta_events, 1);
        assert_eq!(stats.orphan_images, 1);
        let conn = fixture.db.lock().unwrap();
        let active_left: i64 = conn
            .query_row("SELECT COUNT(*) FROM ui_events WHERE chat_id='active'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(active_left, 1);
    }

    #[test]
    fn prune_idle_session_caches_cleans_only_regenerable_caches_on_old_sessions() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let old_ts = now_secs() - 10.0 * 86_400.0;
        {
            let conn = fixture.db.lock().unwrap();
            conn.execute(
                "INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES('oldchat1','Old',?1,?1)",
                [old_ts],
            )
            .unwrap();
        }
        let root = ui_uploads::root(&fixture.db, "oldchat1").unwrap();
        let cache_dir = root.join("workspace/.kageha/home/.cache/uv");
        let output_file = root.join("workspace/outputs/keep.txt");
        let memory_file = root.join("workspace/.kageha/memory.md");
        fs::create_dir_all(&cache_dir).unwrap();
        fs::create_dir_all(output_file.parent().unwrap()).unwrap();
        fs::write(cache_dir.join("blob"), b"1234").unwrap();
        fs::write(&output_file, b"important").unwrap();
        fs::write(&memory_file, b"remember me").unwrap();

        let removed = prune_idle_session_caches(&fixture.db, 7);
        assert_eq!(removed, 1);
        assert!(!root.join("workspace/.kageha/home/.cache").exists());
        assert!(output_file.is_file());
        assert!(memory_file.is_file());
    }
}
