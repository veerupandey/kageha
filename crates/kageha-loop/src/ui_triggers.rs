//! Lean event-driven triggers (KB changes & confined session file changes) + headless run dispatch.
use crate::{
    ui_store::{db_error, ApiResult},
    webui::{self, Database},
};
use kageha_core::agents::model_roles::RoleChains;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_TRIGGERS: i64 = 32;
const MAX_WATCH_FILE_BYTES: usize = 256 * 1024;

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_event_triggers(
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            kind TEXT NOT NULL,
            target TEXT NOT NULL,
            instruction TEXT NOT NULL,
            origin_session TEXT NOT NULL,
            cooldown_secs INTEGER NOT NULL DEFAULT 60,
            enabled INTEGER NOT NULL DEFAULT 1,
            last_fingerprint TEXT,
            last_fired_at INTEGER,
            fire_count INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_ui_event_triggers_kind ON ui_event_triggers(kind, enabled);",
    )
}

/// Submit a quiet, unattended headless run via `runtime_host` (reused by triggers & pinned app refresh).
pub(crate) fn submit_headless_run(
    db: &Database,
    workspace: &Path,
    session_id: &str,
    session_title: &str,
    instruction: &str,
    persona_id: &str,
) -> ApiResult<Value> {
    let persona = crate::ui_agents::agent(db, persona_id).unwrap_or_else(|_| json!({"id": persona_id, "name": "Kageha"}));
    let mut chains = RoleChains::resolve(&Value::Null, &persona["model_preferences"]).unwrap_or_default();
    let model = {
        let conn = db.lock().map_err(db_error)?;
        chains.executor.first().cloned()
            .or_else(|| crate::ui_settings::selected_id(&conn, "", "default").ok())
            .unwrap_or_default()
    };
    if !model.is_empty() {
        crate::model_router::pin_connection(&mut chains, &model);
    }
    let request_id = format!("auto-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let turn_id = webui::turn_id(session_id, &request_id);
    let now_str = webui::now().to_string();

    {
        let mut conn = db.lock().map_err(db_error)?;
        let tx = conn.transaction().map_err(db_error)?;
        let knowledge = crate::ui_knowledge::resolve_connection(&tx, workspace, &persona, &json!([]))
            .ok()
            .and_then(|s| serde_json::to_value(s).ok())
            .unwrap_or(Value::Null);
        let config = json!({
            "agent_id": persona_id,
            "persona": persona,
            "knowledge_scope": knowledge,
            "agent_mode": "normal",
            "depth": 0,
            "scheduled_occurrence": true,
            "headless_ui": true,
            "model": model,
            "model_chains": chains,
        });
        tx.execute(
            "INSERT OR IGNORE INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,?,?)",
            params![session_id, session_title, now_str, now_str],
        ).map_err(db_error)?;
        tx.execute(
            "UPDATE ui_sessions SET updated_at=? WHERE id=?",
            params![now_str, session_id],
        ).map_err(db_error)?;
        crate::ui_store::put(&tx, "session-persona", session_id, json!({"id": persona_id})).map_err(db_error)?;
        tx.execute(
            "INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'running')",
            params![session_id, request_id, instruction],
        ).map_err(db_error)?;
        tx.execute(
            "INSERT INTO ui_run_specs VALUES (?,?,?)",
            params![session_id, request_id, config.to_string()],
        ).map_err(db_error)?;
        tx.execute(
            "INSERT INTO ui_turn_uploads VALUES (?,?,'[]')",
            params![session_id, request_id],
        ).map_err(db_error)?;
        let spec = crate::runtime_host::spec(
            workspace, session_id, &request_id, &turn_id, persona_id,
            instruction, 0, None, None,
            vec![json!({"role": "user", "content": instruction})],
            config, 96,
        );
        crate::runtime_host::prepare(&tx, &spec).map_err(db_error)?;
        tx.commit().map_err(db_error)?;
    }

    let submitted = crate::runtime_host::get(db).and_then(|rt| rt.submit(&turn_id)).is_ok();
    crate::ui_session_events::notify();
    Ok(json!({
        "ok": true,
        "submitted": submitted,
        "session_id": session_id,
        "request_id": request_id,
        "turn_id": turn_id,
    }))
}

fn row_to_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "name": r.get::<_, String>(1)?,
        "kind": r.get::<_, String>(2)?,
        "target": r.get::<_, String>(3)?,
        "instruction": r.get::<_, String>(4)?,
        "origin_session": r.get::<_, String>(5)?,
        "cooldown_secs": r.get::<_, i64>(6)?,
        "enabled": r.get::<_, i64>(7)? != 0,
        "last_fired_at": r.get::<_, Option<i64>>(8)?,
        "fire_count": r.get::<_, i64>(9)?,
        "last_error": r.get::<_, Option<String>>(10)?,
        "created_at": r.get::<_, i64>(11)?,
    }))
}

pub(crate) fn list(db: &Database) -> ApiResult<Value> {
    let conn = db.lock().map_err(db_error)?;
    initialize(&conn).map_err(db_error)?;
    let mut stmt = conn.prepare(
        "SELECT id,name,kind,target,instruction,origin_session,cooldown_secs,enabled,last_fired_at,fire_count,last_error,created_at
         FROM ui_event_triggers ORDER BY created_at DESC LIMIT 64",
    ).map_err(db_error)?;
    let items: Vec<Value> = stmt.query_map([], row_to_json).map_err(db_error)?
        .collect::<Result<Vec<_>, _>>().map_err(db_error)?;
    Ok(json!({"ok": true, "items": items}))
}

pub(crate) fn create(db: &Database, workspace: &Path, origin_session: &str, body: &Value) -> ApiResult<Value> {
    let name = body["name"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= 120)
        .ok_or((400, "name is required (<= 120 chars)".into()))?;
    let kind = body["kind"].as_str().unwrap_or("");
    let target = body["target"].as_str().map(str::trim).unwrap_or("");
    let instruction = body["instruction"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= 2000)
        .ok_or((400, "instruction is required (<= 2000 chars)".into()))?;
    match kind {
        "kb_change" => {
            if !kageha_workspace::knowledge::scope::valid_id(target) {
                return Err((400, "kb_change target must be a valid workspace knowledge base id".into()));
            }
        }
        "file_change" => {
            if !crate::ui_canvas::is_safe_binding_path(target) {
                return Err((400, "file_change target must be a visible, non-sensitive relative path".into()));
            }
        }
        _ => return Err((400, "kind must be 'kb_change' or 'file_change'".into())),
    }
    let cooldown = body["cooldown_secs"].as_i64().unwrap_or(60).clamp(30, 86_400);
    let session = body["origin_session"].as_str().map(str::trim).filter(|s| crate::server::identifier(s))
        .unwrap_or(origin_session);
    if !crate::server::identifier(session) {
        return Err((400, "Valid origin_session is required".into()));
    }
    let baseline = if kind == "file_change" {
        file_fingerprint(db, session, target)
    } else { None };
    let id = format!("trig-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
    let now = now_secs();
    {
        let conn = db.lock().map_err(db_error)?;
        initialize(&conn).map_err(db_error)?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM ui_event_triggers", [], |r| r.get(0)).map_err(db_error)?;
        if count >= MAX_TRIGGERS {
            return Err((400, format!("Maximum of {MAX_TRIGGERS} event triggers reached")));
        }
        conn.execute(
            "INSERT INTO ui_event_triggers(id,name,kind,target,instruction,origin_session,cooldown_secs,enabled,last_fingerprint,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,1,?8,?9)",
            params![id, name, kind, target, instruction, session, cooldown, baseline, now],
        ).map_err(db_error)?;
    }
    if kind == "file_change" {
        ensure_file_watcher(db, workspace);
    }
    Ok(json!({"ok": true, "id": id, "name": name, "kind": kind, "target": target, "cooldown_secs": cooldown, "enabled": true}))
}

pub(crate) fn delete(db: &Database, id: &str) -> ApiResult<Value> {
    if !crate::server::identifier(id) { return Err((400, "Invalid trigger id".into())); }
    let conn = db.lock().map_err(db_error)?;
    initialize(&conn).map_err(db_error)?;
    let n = conn.execute("DELETE FROM ui_event_triggers WHERE id=?", [id]).map_err(db_error)?;
    if n == 0 { return Err((404, "Event trigger not found".into())); }
    Ok(json!({"ok": true, "deleted": id}))
}

pub(crate) fn toggle(db: &Database, id: &str, enabled: bool) -> ApiResult<Value> {
    if !crate::server::identifier(id) { return Err((400, "Invalid trigger id".into())); }
    let conn = db.lock().map_err(db_error)?;
    initialize(&conn).map_err(db_error)?;
    let n = conn.execute("UPDATE ui_event_triggers SET enabled=?1 WHERE id=?2", params![i64::from(enabled), id]).map_err(db_error)?;
    if n == 0 { return Err((404, "Event trigger not found".into())); }
    Ok(json!({"ok": true, "id": id, "enabled": enabled}))
}

pub(crate) fn execute_tool(db: &Database, workspace: &Path, chat: &str, args: &Value) -> ApiResult<Value> {
    match args["action"].as_str().unwrap_or("") {
        "list" => list(db),
        "create" => create(db, workspace, chat, args),
        "delete" => delete(db, args["id"].as_str().unwrap_or("")),
        "toggle" => toggle(db, args["id"].as_str().unwrap_or(""), args["enabled"].as_bool().unwrap_or(true)),
        _ => Err((400, "action must be list, create, delete, or toggle".into())),
    }
}

/// Fire any enabled `kb_change` triggers bound to `kb_id` (deduped by fingerprint & cooldown).
pub(crate) fn notify_kb_change(db: &Database, workspace: &Path, kb_id: &str, fingerprint: &str) -> usize {
    fire_matching(db, workspace, "kb_change", kb_id, fingerprint, &format!("Knowledge base \"{kb_id}\" updated"))
}

fn file_fingerprint(db: &Database, origin_session: &str, rel_path: &str) -> Option<String> {
    if !crate::ui_canvas::is_safe_binding_path(rel_path) { return None; }
    let root = crate::ui_workspace::existing_root(db, origin_session).ok().flatten()?;
    let bytes = kageha_workspace::ReadWorkspace::new(&root).ok()?
        .read_visible_bytes_confined(rel_path, MAX_WATCH_FILE_BYTES).ok()?;
    Some(format!("{:x}", Sha256::digest(&bytes)))
}

fn fire_matching(db: &Database, workspace: &Path, kind: &str, target: &str, fingerprint: &str, reason: &str) -> usize {
    let now = now_secs();
    let due: Vec<(String, String, String, String)> = {
        let Ok(mut conn) = db.lock() else { return 0 };
        if initialize(&conn).is_err() { return 0; }
        let Ok(tx) = conn.transaction() else { return 0 };
        let rows: Vec<(String, String, String, String, i64, Option<String>, Option<i64>)> = {
            let Ok(mut stmt) = tx.prepare(
                "SELECT id,name,instruction,origin_session,cooldown_secs,last_fingerprint,last_fired_at
                 FROM ui_event_triggers WHERE kind=?1 AND target=?2 AND enabled=1",
            ) else { return 0 };
            stmt.query_map(params![kind, target], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
            }).ok().map(|it| it.flatten().collect()).unwrap_or_default()
        };
        let mut to_fire = Vec::new();
        for (id, name, instr, origin, cooldown, last_fp, last_fired) in rows {
            if last_fp.as_deref() == Some(fingerprint) { continue; }
            if last_fired.is_some_and(|ts| now.saturating_sub(ts) < cooldown) { continue; }
            let _ = tx.execute(
                "UPDATE ui_event_triggers SET last_fingerprint=?1, last_fired_at=?2, fire_count=fire_count+1, last_error=NULL WHERE id=?3",
                params![fingerprint, now, id],
            );
            to_fire.push((id, name, instr, origin));
        }
        if tx.commit().is_err() { return 0; }
        to_fire
    };
    let mut fired = 0usize;
    for (id, name, instr, origin) in due {
        let prompt = format!(
            "[Event trigger \"{name}\" ({kind}:{target}) fired: {reason} (fingerprint {}). Origin session: {origin}.]\n\n{instr}",
            &fingerprint[..fingerprint.len().min(12)]
        );
        let target_session = format!("trigger-{id}");
        match submit_headless_run(db, workspace, &target_session, &format!("Trigger: {name}"), &prompt, "main") {
            Ok(_) => fired += 1,
            Err((_, err)) => {
                if let Ok(conn) = db.lock() {
                    let _ = conn.execute("UPDATE ui_event_triggers SET last_error=?1 WHERE id=?2", params![err.chars().take(300).collect::<String>(), id]);
                }
            }
        }
    }
    fired
}

pub(crate) fn poll_file_triggers_once(db: &Database, workspace: &Path) -> usize {
    let rows: Vec<(String, String, String, Option<String>)> = {
        let Ok(conn) = db.lock() else { return 0 };
        if initialize(&conn).is_err() { return 0; }
        let Ok(mut stmt) = conn.prepare(
            "SELECT id,target,origin_session,last_fingerprint FROM ui_event_triggers WHERE kind='file_change' AND enabled=1 LIMIT 32",
        ) else { return 0 };
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .ok().map(|it| it.flatten().collect()).unwrap_or_default()
    };
    let mut fired = 0usize;
    for (id, target, origin, prev_fp) in rows {
        let Some(fp) = file_fingerprint(db, &origin, &target) else { continue };
        if prev_fp.is_none() {
            if let Ok(conn) = db.lock() {
                let _ = conn.execute("UPDATE ui_event_triggers SET last_fingerprint=?1 WHERE id=?2 AND last_fingerprint IS NULL", params![fp, id]);
            }
            continue;
        }
        if prev_fp.as_deref() != Some(fp.as_str()) {
            fired += fire_matching(db, workspace, "file_change", &target, &fp, &format!("File \"{target}\" changed"));
        }
    }
    fired
}

pub(crate) fn ensure_file_watcher(db: &Database, workspace: &Path) {
    static WATCHERS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let key = db.lock().ok()
        .and_then(|c| c.path().filter(|p| !p.is_empty() && *p != ":memory:").map(PathBuf::from))
        .unwrap_or_else(|| workspace.to_path_buf());
    if !WATCHERS.get_or_init(Default::default).lock().is_ok_and(|mut s| s.insert(key)) {
        return;
    }
    let (db_bg, ws_bg) = (db.clone(), workspace.to_path_buf());
    let _ = std::thread::Builder::new().name("kageha-event-triggers".into()).spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(15));
            let has_active: bool = db_bg.lock().ok().and_then(|c| {
                c.query_row("SELECT EXISTS(SELECT 1 FROM ui_event_triggers WHERE kind='file_change' AND enabled=1)", [], |r| r.get(0)).optional().ok().flatten()
            }).unwrap_or(false);
            if has_active {
                let _ = poll_file_triggers_once(&db_bg, &ws_bg);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audited_session_tests::{Fixture, CHAT};

    #[test]
    fn kb_and_file_triggers_validate_dedup_and_respect_cooldown() {
        let f = Fixture::new();
        let ws = tempfile::tempdir().unwrap();
        // Rejects invalid/sensitive targets.
        assert_eq!(create(&f.db, ws.path(), CHAT, &json!({"name":"bad","kind":"file_change","target":".env","instruction":"x"})).unwrap_err().0, 400);
        assert_eq!(create(&f.db, ws.path(), CHAT, &json!({"name":"bad","kind":"kb_change","target":"agent-priv","instruction":"x"})).unwrap_err().0, 400);

        let created = create(&f.db, ws.path(), CHAT, &json!({
            "name": "Watch research KB", "kind": "kb_change", "target": "research",
            "instruction": "Summarize newly synced docs", "cooldown_secs": 120
        })).unwrap();
        assert_eq!(created["ok"], true);
        let tid = created["id"].as_str().unwrap();

        // First fingerprint fires; identical fingerprint is deduped; different fingerprint inside cooldown is skipped.
        assert_eq!(notify_kb_change(&f.db, ws.path(), "research", "fp-111111111111"), 1);
        assert_eq!(notify_kb_change(&f.db, ws.path(), "research", "fp-111111111111"), 0);
        assert_eq!(notify_kb_change(&f.db, ws.path(), "research", "fp-222222222222"), 0);

        // File trigger captures baseline, fires once on content change.
        let chat_ws = crate::ui_workspace::open_for_chat(&f.db, CHAT).unwrap();
        std::fs::create_dir_all(chat_ws.root().join("outputs")).unwrap();
        std::fs::write(chat_ws.root().join("outputs/tracker.json"), r#"{"v":1}"#).unwrap();
        let ft = create(&f.db, ws.path(), CHAT, &json!({
            "name": "Watch tracker", "kind": "file_change", "target": "outputs/tracker.json",
            "instruction": "Update dashboard"
        })).unwrap();
        assert_eq!(poll_file_triggers_once(&f.db, ws.path()), 0);
        std::fs::write(chat_ws.root().join("outputs/tracker.json"), r#"{"v":2}"#).unwrap();
        assert_eq!(poll_file_triggers_once(&f.db, ws.path()), 1);

        assert_eq!(toggle(&f.db, tid, false).unwrap()["enabled"], false);
        assert_eq!(list(&f.db).unwrap()["items"].as_array().unwrap().len(), 2);
        assert_eq!(delete(&f.db, tid).unwrap()["deleted"], tid);
        assert_eq!(delete(&f.db, ft["id"].as_str().unwrap()).unwrap()["ok"], true);
    }
}
