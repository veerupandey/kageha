//! Unified hybrid recall across Knowledge Bases, Pinned LivingDesk Apps, Canvas Boards, and Threads.
use crate::{
    ui_store::{db_error, ApiResult},
    webui::Database,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

fn table_exists(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)", [name], |r| r.get::<_, bool>(0))
        .unwrap_or(false)
}

fn score_text(haystack: &str, terms: &[String]) -> f64 {
    if haystack.is_empty() || terms.is_empty() { return 0.0; }
    let lower = haystack.to_ascii_lowercase();
    let matched = terms.iter().filter(|t| lower.contains(t.as_str())).count();
    if matched == 0 { return 0.0; }
    let coverage = matched as f64 / terms.len() as f64;
    let exact_bonus = if terms.len() > 1 && lower.contains(&terms.join(" ")) { 0.35 } else { 0.0 };
    coverage + exact_bonus
}

fn snippet_around(text: &str, terms: &[String], max_chars: usize) -> String {
    let lower = text.to_ascii_lowercase();
    let pos = terms.iter().filter_map(|t| lower.find(t.as_str())).min().unwrap_or(0);
    let chars: Vec<char> = text.chars().collect();
    let char_pos = text[..pos].chars().count();
    let start = char_pos.saturating_sub(40);
    let end = (start + max_chars).min(chars.len());
    let mut s: String = chars[start..end].iter().collect();
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 { s.insert_str(0, "…"); }
    if end < chars.len() { s.push('…'); }
    s
}

/// Search across Knowledge Bases (hybrid BM25 + semantic RRF), Pinned Apps, Canvas Boards, and Threads.
pub(crate) fn search(db: &Database, workspace: &Path, raw_query: &str, limit: usize) -> ApiResult<Value> {
    let query = raw_query.trim();
    if query.is_empty() || query.len() > 512 {
        return Err((400, "Query must be 1–512 characters".into()));
    }
    let limit = limit.clamp(1, 20);
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() > 1)
        .map(str::to_ascii_lowercase)
        .take(16)
        .collect();
    let mut items: Vec<(f64, Value)> = Vec::new();

    // 1. Living Knowledge Base (hybrid BM25 + semantic RRF across all workspace bases).
    if let (Ok(owner), Ok(store)) = (crate::ui_knowledge::workspace_id(workspace), crate::ui_knowledge::store(db)) {
        if let Ok(bases) = store.list(&owner) {
            if !bases.is_empty() {
                let scope = kageha_workspace::knowledge::scope::Scope {
                    workspace: owner,
                    agent: "recall".into(),
                    shared: bases.into_iter().map(|b| kageha_workspace::knowledge::scope::Binding { id: b.id, generation: b.generation }).collect(),
                };
                let cancel = AtomicBool::new(false);
                let control = kageha_core::contracts::execution::Control {
                    cancelled: &cancel,
                    deadline: Some(Instant::now() + Duration::from_secs(2)),
                };
                let emb = kageha_workspace::embedder::EmbeddingConfig::from_env_or_models_yaml().ok().flatten();
                if let Ok(res) = store.search_hybrid(&scope, query, limit.min(8), "auto", emb.as_ref(), &control) {
                    for h in res.hits {
                        let kb_id = h.source.strip_prefix("knowledge-bases/").and_then(|s| s.split('/').next()).unwrap_or("");
                        let filename = h.source.rsplit('/').next().unwrap_or(&h.source);
                        items.push((
                            1.2 + h.score.min(1.0),
                            json!({
                                "kind": "knowledge",
                                "id": format!("kb:{kb_id}:{filename}:{}", h.chunk_id),
                                "title": if h.heading.is_empty() { filename.to_owned() } else { format!("{filename} · {}", h.heading) },
                                "snippet": snippet_around(&h.text, &terms, 140),
                                "meta": format!("{kb_id} · {}", res.retrieval_mode),
                                "kb_id": kb_id,
                                "source": filename,
                            }),
                        ));
                    }
                }
            }
        }
    }

    // 2. Pinned LivingDesk Apps, Canvas Boards, and Past Threads/Messages (single DB lock).
    if !terms.is_empty() {
        let conn = db.lock().map_err(db_error)?;
        // 2a. Pinned Apps (`ui_surfaces`).
        if table_exists(&conn, "ui_surfaces") {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT id, title, subtitle, origin_session, board_json FROM ui_surfaces WHERE state='pinned_app' ORDER BY updated_at DESC LIMIT 64",
            ) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
                }) {
                    for (id, title, sub, origin, board_raw) in rows.flatten() {
                        let sub_text = sub.unwrap_or_default();
                        let block_titles: String = serde_json::from_str::<Value>(&board_raw).ok()
                            .and_then(|b| b["blocks"].as_array().cloned())
                            .map(|bs| bs.iter().filter_map(|b| b["title"].as_str().or(b["id"].as_str())).collect::<Vec<_>>().join(" "))
                            .unwrap_or_default();
                        let s = score_text(&format!("{title} {sub_text} {block_titles}"), &terms);
                        if s > 0.0 {
                            items.push((
                                1.15 + s,
                                json!({
                                    "kind": "app",
                                    "id": format!("app:{id}"),
                                    "title": title,
                                    "snippet": if sub_text.is_empty() { block_titles } else { sub_text },
                                    "meta": "Personal App",
                                    "surface_id": id,
                                    "session_id": origin,
                                }),
                            ));
                        }
                    }
                }
            }
        }
        // 2b. Session Canvas Boards (`ui_canvas_boards`).
        if table_exists(&conn, "ui_canvas_boards") {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT b.chat, COALESCE(s.title, b.chat), b.board FROM ui_canvas_boards b LEFT JOIN ui_sessions s ON s.id=b.chat ORDER BY b.updated_at DESC LIMIT 64",
            ) {
                if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
                    for (chat, sess_title, board_raw) in rows.flatten() {
                        let parsed = serde_json::from_str::<Value>(&board_raw).unwrap_or(Value::Null);
                        let board_title = parsed["title"].as_str().unwrap_or("");
                        let blocks_text: String = parsed["blocks"].as_array()
                            .map(|bs| bs.iter().filter_map(|b| b["title"].as_str().or(b["id"].as_str())).collect::<Vec<_>>().join(" · "))
                            .unwrap_or_default();
                        let s = score_text(&format!("{board_title} {blocks_text} {sess_title}"), &terms);
                        if s > 0.0 && !blocks_text.is_empty() {
                            items.push((
                                1.0 + s,
                                json!({
                                    "kind": "canvas",
                                    "id": format!("canvas:{chat}"),
                                    "title": if board_title.is_empty() { format!("Canvas · {sess_title}") } else { board_title.to_owned() },
                                    "snippet": snippet_around(&blocks_text, &terms, 120),
                                    "meta": format!("Canvas · {sess_title}"),
                                    "session_id": chat,
                                }),
                            ));
                        }
                    }
                }
            }
        }
        // 2c. Past Threads & Messages (`native_chat_turns` + `ui_sessions`).
        if table_exists(&conn, "native_chat_turns") {
            let like = format!("%{}%", terms[0].replace('%', ""));
            if let Ok(mut stmt) = conn.prepare(
                "SELECT n.chat_id, COALESCE(s.title, n.chat_id), COALESCE(n.message,''), COALESCE(n.answer,'')
                 FROM native_chat_turns n LEFT JOIN ui_sessions s ON s.id=n.chat_id
                 WHERE lower(COALESCE(s.title,'')) LIKE ?1 OR lower(COALESCE(n.message,'')) LIKE ?1 OR lower(COALESCE(n.answer,'')) LIKE ?1
                 ORDER BY n.sequence DESC LIMIT 60",
            ) {
                let mut seen_chats = std::collections::HashSet::new();
                if let Ok(rows) = stmt.query_map([like], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))) {
                    for (chat, title, msg, ans) in rows.flatten() {
                        if !seen_chats.insert(chat.clone()) { continue; }
                        let combined = format!("{title}\n{msg}\n{ans}");
                        let s = score_text(&combined, &terms);
                        if s > 0.0 {
                            let source_snip = if score_text(&ans, &terms) > 0.0 { &ans } else { &msg };
                            items.push((
                                0.8 + s,
                                json!({
                                    "kind": "session",
                                    "id": format!("session:{chat}"),
                                    "title": title,
                                    "snippet": snippet_around(source_snip, &terms, 140),
                                    "meta": "Thread",
                                    "session_id": chat,
                                }),
                            ));
                        }
                    }
                }
            }
        }
    }

    items.sort_by(|a, b| b.0.total_cmp(&a.0));
    items.truncate(limit);
    let results: Vec<Value> = items.into_iter().map(|(_, v)| v).collect();
    Ok(json!({"ok": true, "query": query, "items": results}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audited_session_tests::{Fixture, CHAT};

    #[test]
    fn unified_recall_searches_apps_canvas_and_threads() {
        let f = Fixture::new();
        let ws = tempfile::tempdir().unwrap();
        crate::ui_canvas::apply(&f.db, CHAT, &f.turn, &json!({
            "action": "set",
            "title": "Q4 Runway Simulator",
            "blocks": [{"id": "runway", "type": "html", "title": "Burn Rate Chart", "data": {"html": "<p>Chart</p>"}}]
        })).unwrap();
        crate::ui_surfaces::pin_canvas_as_app(&f.db, &json!({"session_id": CHAT, "title": "Runway Personal App"})).unwrap();
        {
            let conn = f.db.lock().unwrap();
            conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES (?1,'r-rec','Calculate runway','Your runway is 18 months','completed')", [CHAT]).unwrap();
        }
        let res = search(&f.db, ws.path(), "runway", 10).unwrap();
        let items = res["items"].as_array().unwrap();
        let kinds: std::collections::HashSet<&str> = items.iter().filter_map(|i| i["kind"].as_str()).collect();
        assert!(kinds.contains("app"), "missing app in {items:?}");
        assert!(kinds.contains("canvas"), "missing canvas in {items:?}");
        assert!(kinds.contains("session"), "missing session in {items:?}");
    }
}
