//! Bounded global & session continuity memory plus autonomous idle consolidation.
//!
//! - Global memory: `<state_dir>/continuity/memory.md` (cross-session durable notes, ≤4 KB).
//! - Session memory: `<chat_workspace>/.kageha/memory.md` (per-chat working notes, ≤4 KB; editable via file tools).
//! - Idle consolidator: periodically distills completed turns into global/session memory and
//!   proactively archives + condenses bloated `.kageha/context.jsonl` files without touching
//!   active turns or the immutable SQLite UI transcript.

use crate::{ui_context_file, ui_secret_scan, ui_store, ui_workspace, webui::Database};
use kageha_core::contracts::execution::Control;
use kageha_workspace::secrets::{SecretSource, REDACTED};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::AtomicBool,
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const MEMORY_MAX_BYTES: usize = 4096;
pub(crate) const SESSION_MEMORY_REL: &str = ".kageha/memory.md";
const CURSOR_KIND: &str = "continuity-cursor";
const BLOATED_CONTEXT_BYTES: usize = 250_000;

static CONSOLIDATE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn state_dir(db: &Database) -> Option<PathBuf> {
    let conn = db.lock().ok()?;
    let db_path = conn.path()?;
    if db_path.is_empty() || db_path == ":memory:" {
        return None;
    }
    Path::new(db_path).parent().map(Path::to_path_buf)
}

pub(crate) fn global_memory_path(db: &Database) -> Option<PathBuf> {
    state_dir(db).map(|root| root.join("continuity").join("memory.md"))
}

pub(crate) fn session_memory_path(db: &Database, chat: &str) -> Option<PathBuf> {
    ui_workspace::open_for_chat(db, chat)
        .ok()
        .map(|ws| ws.root().join(SESSION_MEMORY_REL))
}

fn redact_with_vault(db: &Database, text: &str) -> String {
    let mut scrubbed = ui_secret_scan::scrub(text);
    if let Ok(values) = ui_secret_scan::VaultSecrets::new(db).values() {
        for secret in values {
            if secret.len() >= 6 && scrubbed.contains(secret.as_str()) {
                scrubbed = scrubbed.replace(secret.as_str(), REDACTED);
            }
        }
    }
    scrubbed
}

pub(crate) fn bound_memory(text: &str, max_bytes: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    // Reserve space for the truncation notice so the returned string strictly fits within `max_bytes`.
    let max_notice = format!("\n\n[truncated: {}B over {max_bytes}B budget]", trimmed.len());
    if max_bytes <= max_notice.len() + 8 {
        let cut = floor_char_boundary(trimmed, max_bytes);
        return trimmed[..cut].to_owned();
    }
    let body_budget = max_bytes - max_notice.len();
    let cut = floor_char_boundary(trimmed, body_budget);
    let cut = trimmed[..cut]
        .rfind('\n')
        .filter(|&pos| pos >= cut / 2)
        .unwrap_or(cut);
    let prefix = trimmed[..cut].trim_end();
    let notice = format!(
        "\n\n[truncated: {}B over {max_bytes}B budget]",
        trimmed.len().saturating_sub(prefix.len())
    );
    format!("{prefix}{notice}")
}

fn load_bounded_file(db: &Database, path: &Path, max_bytes: usize) -> String {
    let Ok(raw) = fs::read_to_string(path) else {
        return String::new();
    };
    if raw.trim().is_empty() {
        return String::new();
    }
    let redacted = redact_with_vault(db, &raw);
    bound_memory(&redacted, max_bytes)
}

fn write_atomic_memory(db: &Database, path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let redacted = redact_with_vault(db, text);
    let bounded = bound_memory(&redacted, MEMORY_MAX_BYTES);
    let tmp = path.with_extension(format!("md.tmp.{}", now_ms()));
    fs::write(&tmp, bounded.as_bytes())?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Frozen per-turn continuity memory block (`<global_memory>` + `<session_memory>`).
/// Returns `None` when both files are empty so fresh installs pay zero prompt overhead.
pub(crate) fn prompt_block(db: &Database, chat: &str) -> Option<String> {
    let global = global_memory_path(db)
        .map(|p| load_bounded_file(db, &p, MEMORY_MAX_BYTES))
        .unwrap_or_default();
    let session = session_memory_path(db, chat)
        .map(|p| load_bounded_file(db, &p, MEMORY_MAX_BYTES))
        .unwrap_or_default();
    let mut parts = Vec::new();
    if !global.is_empty() {
        parts.push(format!("<global_memory>\n{global}\n</global_memory>"));
    }
    if !session.is_empty() {
        parts.push(format!("<session_memory>\n{session}\n</session_memory>"));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

pub(crate) fn memory_overview(db: &Database, chat: Option<&str>) -> Value {
    let global = global_memory_path(db)
        .map(|p| load_bounded_file(db, &p, MEMORY_MAX_BYTES))
        .unwrap_or_default();
    let session = chat
        .and_then(|id| session_memory_path(db, id))
        .map(|p| load_bounded_file(db, &p, MEMORY_MAX_BYTES))
        .unwrap_or_default();
    let archives: Vec<String> = chat
        .and_then(|id| ui_workspace::open_for_chat(db, id).ok())
        .and_then(|ws| fs::read_dir(ws.root().join(".kageha")).ok())
        .map(|rd| {
            let mut names: Vec<String> = rd
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("context.archive.") && n.ends_with(".jsonl"))
                .collect();
            names.sort();
            names
        })
        .unwrap_or_default();
    json!({
        "ok": true,
        "global_memory": global,
        "session_memory": session,
        "archives": archives,
        "max_bytes": MEMORY_MAX_BYTES,
    })
}

pub(crate) fn save_memory(db: &Database, scope: &str, chat: Option<&str>, content: &str) -> io::Result<Value> {
    let target = match scope {
        "global" => global_memory_path(db)
            .ok_or_else(|| io::Error::other("persistent state directory unavailable"))?,
        "session" => {
            let chat_id = chat
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "chat_id is required for session memory"))?;
            session_memory_path(db, chat_id)
                .ok_or_else(|| io::Error::other("chat workspace unavailable"))?
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "scope must be 'global' or 'session'",
            ));
        }
    };
    if content.trim().is_empty() {
        match fs::remove_file(&target) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    } else {
        write_atomic_memory(db, &target, content)?;
    }
    Ok(memory_overview(db, chat))
}

/// Find idle chats with enough newly completed turns since their last consolidation cursor.
pub(crate) fn find_eligible_chats(
    db: &Database,
    idle_s: u64,
    min_turns: u64,
    current_secs: f64,
) -> io::Result<Vec<(String, u64)>> {
    let conn = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let mut stmt = conn
        .prepare(
            "SELECT s.id, s.updated_at,
                    SUM(CASE WHEN t.status IN ('completed','unverified') THEN 1 ELSE 0 END) AS done_turns,
                    SUM(CASE WHEN t.status IN ('running','waiting_for_unlock') THEN 1 ELSE 0 END) AS active_turns
             FROM ui_sessions s
             JOIN native_chat_turns t ON t.chat_id = s.id
             GROUP BY s.id
             ORDER BY s.updated_at DESC
             LIMIT 64",
        )
        .map_err(io::Error::other)?;
    let rows: Vec<(String, f64, u64, u64)> = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, f64>(1)?,
                row.get::<_, i64>(2)?.max(0) as u64,
                row.get::<_, i64>(3)?.max(0) as u64,
            ))
        })
        .map_err(io::Error::other)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let mut eligible = Vec::new();
    for (chat_id, updated_at, done_turns, active_turns) in rows {
        if active_turns > 0 || done_turns == 0 {
            continue;
        }
        if idle_s > 0 && current_secs - updated_at < idle_s as f64 {
            continue;
        }
        let cursor = ui_store::get(&conn, CURSOR_KIND, &chat_id)
            .ok()
            .flatten()
            .and_then(|v| v["turns"].as_u64())
            .unwrap_or(0);
        if done_turns >= cursor.saturating_add(min_turns.max(1)) {
            eligible.push((chat_id, done_turns));
        }
    }
    Ok(eligible)
}

fn load_recent_turns(db: &Database, chat: &str, max_turns: usize, max_chars: usize) -> io::Result<(Vec<(String, String)>, u64)> {
    let conn = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let total_done: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM native_chat_turns WHERE chat_id=? AND status IN ('completed','unverified')",
            [chat],
            |row| row.get::<_, i64>(0),
        )
        .map_err(io::Error::other)?
        .max(0) as u64;
    let mut stmt = conn
        .prepare(
            "SELECT message, COALESCE(answer, '') FROM native_chat_turns
             WHERE chat_id=? AND status IN ('completed','unverified')
             ORDER BY sequence DESC LIMIT ?",
        )
        .map_err(io::Error::other)?;
    let mut rows: Vec<(String, String)> = stmt
        .query_map(rusqlite::params![chat, max_turns as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(io::Error::other)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    rows.reverse();
    let mut budget = max_chars;
    let mut out = Vec::new();
    for (user, assistant) in rows {
        if budget == 0 {
            break;
        }
        let u = bound_memory(&user, budget.min(1500));
        let a = bound_memory(&assistant, budget.min(2000));
        budget = budget.saturating_sub(u.len() + a.len());
        out.push((u, a));
    }
    Ok((out, total_done))
}

/// Proactively archive and condense a bloated `.kageha/context.jsonl` using optimistic hash check.
pub(crate) fn prune_bloated_context(
    context_path: &Path,
    expected_hash: &str,
    summary: &str,
) -> io::Result<Option<String>> {
    let raw = fs::read(context_path)?;
    if sha256_hex(&raw) != expected_hash {
        return Ok(None);
    }
    let msgs = ui_context_file::parse_and_validate(&raw).map_err(io::Error::other)?;
    let sys_end = msgs.iter().take_while(|m| m["role"] == "system").count();
    let non_sys = msgs.len().saturating_sub(sys_end);
    if non_sys <= 6 {
        return Ok(None);
    }
    // Keep the last ~6 non-system messages starting on a non-tool boundary.
    let mut cut = msgs.len().saturating_sub(6);
    while cut > sys_end && msgs[cut]["role"] == "tool" {
        cut -= 1;
    }
    if cut <= sys_end {
        return Ok(None);
    }
    let stamp = now_ms();
    let archive_name = format!("context.archive.{stamp}.jsonl");
    let archive_path = context_path
        .parent()
        .ok_or_else(|| io::Error::other("invalid context path"))?
        .join(&archive_name);
    let tmp_arch = archive_path.with_extension("jsonl.tmp");
    fs::write(&tmp_arch, &raw)?;
    fs::rename(&tmp_arch, &archive_path)?;

    let mut condensed: Vec<Value> = msgs[..sys_end].to_vec();
    condensed.push(json!({
        "role": "user",
        "content": format!(
            "[harness] Earlier {} messages archived to `.kageha/{archive_name}` during idle consolidation. Summary:\n{}",
            cut - sys_end,
            summary.trim()
        )
    }));
    condensed.extend_from_slice(&msgs[cut..]);
    let mut encoded = String::new();
    for msg in &condensed {
        encoded.push_str(&serde_json::to_string(msg).map_err(io::Error::other)?);
        encoded.push('\n');
    }
    ui_context_file::parse_and_validate(encoded.as_bytes()).map_err(io::Error::other)?;
    let tmp = context_path.with_extension("jsonl.tmp");
    fs::write(&tmp, encoded.as_bytes())?;
    fs::rename(&tmp, context_path)?;
    Ok(Some(format!(".kageha/{archive_name}")))
}

fn extract_json_object(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim)
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    serde_json::from_str::<Value>(stripped)
        .ok()
        .filter(Value::is_object)
        .or_else(|| {
            let start = stripped.find('{')?;
            let end = stripped.rfind('}')?;
            (end > start)
                .then(|| serde_json::from_str::<Value>(&stripped[start..=end]).ok())
                .flatten()
                .filter(Value::is_object)
        })
}

fn consolidate_one(db: &Database, chat: &str, trigger: &str) -> io::Result<Value> {
    let (turns, total_done) = load_recent_turns(db, chat, 8, 24_000)?;
    if turns.is_empty() {
        return Ok(json!({"chat_id": chat, "skipped": true}));
    }
    let global_path = global_memory_path(db)
        .ok_or_else(|| io::Error::other("persistent state directory unavailable"))?;
    let session_path = session_memory_path(db, chat)
        .ok_or_else(|| io::Error::other("chat workspace unavailable"))?;
    let current_global = load_bounded_file(db, &global_path, MEMORY_MAX_BYTES);
    let current_session = load_bounded_file(db, &session_path, MEMORY_MAX_BYTES);

    let ctx_path = session_path
        .parent()
        .map(|p| p.join("context.jsonl"))
        .unwrap_or_else(|| PathBuf::from(".kageha/context.jsonl"));
    let bloated_ctx = fs::read(&ctx_path)
        .ok()
        .filter(|bytes| bytes.len() >= BLOATED_CONTEXT_BYTES)
        .map(|bytes| (ctx_path.clone(), sha256_hex(&bytes), bytes.len()));

    let model_override = std::env::var("KAGEHA_MEMORY_MODEL").unwrap_or_default();
    let providers = crate::ui_settings::candidates(db, model_override.trim(), "default")
        .map_err(|(_, msg)| io::Error::other(msg))?;
    let adapter = crate::ui_credentials::model(providers)?;

    let mut transcript = String::new();
    for (i, (u, a)) in turns.iter().enumerate() {
        transcript.push_str(&format!(
            "Turn {}:\nUser: {}\nAssistant: {}\n\n",
            i + 1,
            redact_with_vault(db, u),
            redact_with_vault(db, a)
        ));
    }
    let prune_clause = if bloated_ctx.is_some() {
        " Also set `prune_summary` to a crisp 2-4 line recap of older turns so bloated context can be archived."
    } else {
        " Set `prune_summary` to null."
    };
    let prompt = format!(
        "[Background continuity consolidation ({trigger})]\n\
         Current global_memory (<4KB):\n{}\n\n\
         Current session_memory (<4KB):\n{}\n\n\
         Recent completed turns:\n{}\n\
         Return ONLY a JSON object with keys `global_memory` (string or null), `session_memory` (string or null), and `prune_summary` (string or null). \
         Preserve durable user preferences, projects, accounts, corrections, and ongoing task state; drop transient noise. Never include secrets, tokens, or passwords.{prune_clause}",
        if current_global.is_empty() { "(empty)" } else { &current_global },
        if current_session.is_empty() { "(empty)" } else { &current_session },
        transcript
    );
    let stop = AtomicBool::new(false);
    let control = Control {
        cancelled: &stop,
        deadline: Some(Instant::now() + Duration::from_secs(45)),
    };
    let reply = adapter.decide(
        vec![
            json!({"role":"system","content":"You maintain concise, accurate continuity memory for a personal assistant. Reply with strict JSON only."}),
            json!({"role":"user","content":prompt}),
        ],
        None,
        1500,
        &control,
    )?;
    let raw_text = reply.content.as_str().unwrap_or("");
    let parsed = extract_json_object(raw_text)
        .ok_or_else(|| io::Error::other("consolidator returned non-JSON response"))?;

    let mut updated_global = false;
    let mut updated_session = false;
    if let Some(g) = parsed["global_memory"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        write_atomic_memory(db, &global_path, g)?;
        updated_global = true;
    }
    if let Some(s) = parsed["session_memory"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        write_atomic_memory(db, &session_path, s)?;
        updated_session = true;
    }
    let mut archive_rel = None;
    if let (Some((path, before_hash, _)), Some(summary)) = (
        bloated_ctx,
        parsed["prune_summary"].as_str().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        archive_rel = prune_bloated_context(&path, &before_hash, summary).ok().flatten();
    }
    if let Ok(conn) = db.lock() {
        let _ = ui_store::put(
            &conn,
            CURSOR_KIND,
            chat,
            json!({"turns": total_done, "updated_ms": now_ms(), "trigger": trigger}),
        );
    }
    Ok(json!({
        "chat_id": chat,
        "updated_global": updated_global,
        "updated_session": updated_session,
        "pruned_archive": archive_rel,
        "cursor_turns": total_done,
    }))
}

pub(crate) fn consolidate(db: &Database, requested_chat: Option<&str>, trigger: &str) -> io::Result<Value> {
    let lock = CONSOLIDATE_LOCK.get_or_init(|| Mutex::new(()));
    let Ok(_guard) = lock.try_lock() else {
        return Ok(json!({"ok": true, "busy": true, "consolidated": []}));
    };
    let targets: Vec<String> = if let Some(chat) = requested_chat.map(str::trim).filter(|s| !s.is_empty()) {
        vec![chat.to_owned()]
    } else {
        let idle_s = std::env::var("KAGEHA_CONSOLIDATE_IDLE_S")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(if trigger == "idle" { 1200 } else { 0 });
        let min_turns = std::env::var("KAGEHA_CONSOLIDATE_MIN_TURNS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(if trigger == "idle" { 2 } else { 1 });
        find_eligible_chats(db, idle_s, min_turns, now_secs())?
            .into_iter()
            .take(3)
            .map(|(id, _)| id)
            .collect()
    };
    let mut results = Vec::new();
    for chat in targets {
        match consolidate_one(db, &chat, trigger) {
            Ok(item) => results.push(item),
            Err(err) => results.push(json!({"chat_id": chat, "error": err.to_string()})),
        }
    }
    Ok(json!({"ok": true, "trigger": trigger, "consolidated": results}))
}

/// Start the background idle consolidation loop.
pub(crate) fn start_idle_consolidation(db: Database) {
    let poll_ms = std::env::var("KAGEHA_CONSOLIDATE_POLL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(60_000)
        .clamp(1_000, 300_000);
    let _ = thread::Builder::new()
        .name("kageha-continuity".into())
        .spawn(move || loop {
            thread::sleep(Duration::from_millis(poll_ms));
            if std::env::var("KAGEHA_AUTO_CONSOLIDATE")
                .ok()
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref()
                .is_some_and(|v| matches!(v, "0" | "false" | "off" | "no"))
            {
                continue;
            }
            let _ = consolidate(&db, None, "idle");
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_memory_truncates_on_newline_boundary() {
        let text = "line one\n".repeat(120);
        let bounded = bound_memory(&text, 200);
        assert!(bounded.len() <= 200, "len={} > 200", bounded.len());
        assert!(bounded.contains("[truncated:"));
        assert!(bounded.starts_with("line one\n"));
        assert!(!bounded.contains("line o\n\n[truncated:"));
        let exact = bound_memory(&"a".repeat(MEMORY_MAX_BYTES + 1), MEMORY_MAX_BYTES);
        assert!(exact.len() <= MEMORY_MAX_BYTES, "len={} > {MEMORY_MAX_BYTES}", exact.len());
    }

    #[test]
    fn find_eligible_chats_skips_active_recent_and_low_turn_chats() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let now = 2_000_000.0;
        {
            let conn = fixture.db.lock().unwrap();
            for (id, updated) in [("idle-ready", now - 3600.0), ("too-recent", now - 30.0), ("active-now", now - 3600.0), ("too-few", now - 3600.0)] {
                conn.execute("INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES(?1,?1,?2,?2)", rusqlite::params![id, updated]).unwrap();
            }
            for i in 0..3 {
                conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES('idle-ready',?1,'hi','ok','completed')", [format!("r{i}")]).unwrap();
                conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES('too-recent',?1,'hi','ok','completed')", [format!("tr{i}")]).unwrap();
            }
            conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES('active-now','a1','hi','ok','completed')", []).unwrap();
            conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES('active-now','a2','hi','ok','completed')", []).unwrap();
            conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES('active-now','a3','hi',NULL,'running')", []).unwrap();
            conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES('too-few','f1','hi','ok','completed')", []).unwrap();
        }
        let eligible = find_eligible_chats(&fixture.db, 1200, 2, now).unwrap();
        assert_eq!(eligible, vec![("idle-ready".into(), 3)]);
    }

    #[test]
    fn prune_bloated_context_archives_and_respects_optimistic_hash() {
        let dir = tempfile::tempdir().unwrap();
        let ctx_dir = dir.path().join(".kageha");
        fs::create_dir_all(&ctx_dir).unwrap();
        let ctx_path = ctx_dir.join("context.jsonl");
        let msgs = vec![
            json!({"role":"system","content":"Environment: lean"}),
            json!({"role":"user","content":"turn 1"}),
            json!({"role":"assistant","content":"","tool_calls":[{"id":"c1","name":"shell","arguments":{}}]}),
            json!({"role":"tool","tool_call_id":"c1","content":"big output 1"}),
            json!({"role":"assistant","content":"done 1"}),
            json!({"role":"user","content":"turn 2"}),
            json!({"role":"assistant","content":"done 2"}),
            json!({"role":"user","content":"turn 3"}),
            json!({"role":"assistant","content":"done 3"}),
            json!({"role":"user","content":"turn 4"}),
            json!({"role":"assistant","content":"done 4"}),
        ];
        let mut raw = String::new();
        for m in &msgs {
            raw.push_str(&serde_json::to_string(m).unwrap());
            raw.push('\n');
        }
        fs::write(&ctx_path, &raw).unwrap();
        let hash = sha256_hex(raw.as_bytes());

        // Mismatched hash aborts safely without modifying the file.
        assert_eq!(prune_bloated_context(&ctx_path, "wrong-hash", "recap").unwrap(), None);

        // Matching hash archives and writes valid condensed context.
        let archive = prune_bloated_context(&ctx_path, &hash, "Completed turns 1-2.").unwrap().expect("archive path");
        assert!(archive.starts_with(".kageha/context.archive."));
        assert!(dir.path().join(&archive).is_file());
        let after = fs::read(&ctx_path).unwrap();
        let parsed = ui_context_file::parse_and_validate(&after).unwrap();
        assert_eq!(parsed[0]["role"], "system");
        assert!(parsed[1]["content"].as_str().unwrap().contains("Completed turns 1-2."));
        assert!(parsed.len() < msgs.len());
    }

    #[test]
    fn save_memory_writes_redacts_and_clears_global_and_session() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let chat = "chatmemui123";
        fixture
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES(?1,'Mem',1.0,1.0)",
                [chat],
            )
            .unwrap();
        let res = save_memory(
            &fixture.db,
            "global",
            Some(chat),
            "Prefers concise Rust.\nToken: sk-1234567890abcdefghijklmnop",
        )
        .unwrap();
        assert_eq!(res["max_bytes"], MEMORY_MAX_BYTES);
        let global = res["global_memory"].as_str().unwrap();
        assert!(global.contains("Prefers concise Rust."));
        assert!(!global.contains("sk-1234567890abcdefghijklmnop"));

        let sres = save_memory(&fixture.db, "session", Some(chat), "Working on Memory tab.").unwrap();
        assert_eq!(sres["session_memory"], "Working on Memory tab.");

        let cleared = save_memory(&fixture.db, "global", Some(chat), "   ").unwrap();
        assert_eq!(cleared["global_memory"], "");
        assert_eq!(cleared["session_memory"], "Working on Memory tab.");

        assert!(save_memory(&fixture.db, "invalid", None, "x").is_err());
        assert!(save_memory(&fixture.db, "session", None, "x").is_err());
    }
}
