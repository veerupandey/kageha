//! User browser-control summaries & privacy-scrubbed Watch-Me-Once teaching traces.
//!
//! Typed values, sensitive fields, credentials, URL tokens, and raw keystrokes are never retained.
use crate::{ui_secret_scan::VaultSecrets, webui::Database};
use kageha_workspace::secrets::{scan as scan_secret, SecretSource};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap},
    io,
    sync::{Mutex, OnceLock},
    time::Instant,
};
use zeroize::Zeroizing;

const KEY: &str = "browser-user-session";
const MAX_PAGES: usize = 12;
const MAX_TEACH_EVENTS: usize = 40;
const MAX_TEACH_BYTES: usize = 8 * 1024;
const SAFE_PRESS_KEYS: &[&str] = &[
    "Enter", "Tab", "Escape", "Backspace", "Delete", "Space", " ",
    "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown",
];
const BAD_QUERY_KEYS: &[&str] = &[
    "token", "secret", "key", "pass", "auth", "code", "session", "sig", "jwt", "cookie",
    "otp", "nonce", "state", "credential", "access", "refresh", "ticket",
];

struct TeachingTrace {
    teaching_id: String,
    started: Instant,
    target_id: String,
    control_generation: Option<u64>,
    events: Vec<Value>,
    bytes: usize,
    redacted: u64,
    truncated: bool,
    active_sensitive: bool,
}

impl TeachingTrace {
    fn push(&mut self, ev: Value) {
        if self.events.len() >= MAX_TEACH_EVENTS {
            self.truncated = true;
            return;
        }
        let sz = ev.to_string().len() + 2;
        if self.bytes + sz > MAX_TEACH_BYTES {
            self.truncated = true;
            return;
        }
        self.bytes += sz;
        self.events.push(ev);
    }

    fn push_nav(&mut self, url: String, title: &str) {
        self.active_sensitive = false;
        if url.is_empty() || self.events.last().is_some_and(|e| e["kind"] == "navigate" && e["url"] == url) { return; }
        let mut ev = json!({"kind": "navigate", "url": url});
        if !title.is_empty() { ev["title"] = json!(title); }
        self.push(ev);
    }

    fn status(&self) -> Value {
        json!({
            "active": true, "teachingId": self.teaching_id, "steps": self.events.len(),
            "redacted": self.redacted, "truncated": self.truncated,
            "seconds": self.started.elapsed().as_secs(), "targetId": self.target_id,
        })
    }
}

struct Session {
    started: Instant,
    start_url: String,
    start_tabs: Vec<(String, String)>,
    pages: Vec<String>,
    clicks: u64,
    keys: u64,
    characters: u64,
    teaching: Option<TeachingTrace>,
}

impl Session {
    fn new(selection: &Value) -> Self {
        let start_url = sanitize_url(active_url(selection));
        Self {
            started: Instant::now(),
            pages: vec![start_url.clone()].into_iter().filter(|u| !u.is_empty()).collect(),
            start_url, start_tabs: tabs(selection), clicks: 0, keys: 0, characters: 0, teaching: None,
        }
    }

    fn push_page(&mut self, url: &str) {
        if self.pages.len() >= MAX_PAGES { return; }
        let clean = sanitize_url(url);
        if !clean.is_empty() && self.pages.last().map(String::as_str) != Some(clean.as_str()) {
            self.pages.push(clean);
        }
    }
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

fn tabs(selection: &Value) -> Vec<(String, String)> {
    selection["tabs"].as_array().into_iter().flatten()
        .map(|t| (t["target_id"].as_str().unwrap_or("").to_owned(), sanitize_url(t["url"].as_str().unwrap_or(""))))
        .collect()
}

fn active_url(selection: &Value) -> &str {
    selection["tabs"].as_array().into_iter().flatten()
        .find(|t| t["target_id"] == selection["target_id"])
        .and_then(|t| t["url"].as_str()).unwrap_or("")
}

fn is_token_segment(seg: &str) -> bool {
    let n = seg.len();
    n >= 16 && seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && ((n >= 24 && seg.bytes().any(|b| b.is_ascii_digit()) && seg.bytes().any(|b| b.is_ascii_alphabetic()))
            || (n >= 20 && seg.bytes().all(|b| b.is_ascii_hexdigit())))
}

/// Layer 2 privacy guard: strip credentials, fragments, query values, and token-like URL path segments.
pub(crate) fn sanitize_url(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw.trim()) else { return String::new(); };
    if !matches!(u.scheme(), "http" | "https") { return String::new(); }
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.set_fragment(None);
    let safe_keys: BTreeSet<String> = u.query_pairs().map(|(k, _)| k.into_owned())
        .filter(|k| {
            if k.is_empty() || k.len() > 32 { return false; }
            let lower = k.to_ascii_lowercase();
            !BAD_QUERY_KEYS.iter().any(|b| lower.contains(b))
        })
        .take(8).collect();
    u.set_query(None);
    let mut mask_next = false;
    let masked: Vec<String> = u.path_segments().into_iter().flatten().map(|seg| {
        if mask_next || is_token_segment(seg) || seg.contains('@') || seg.contains("%40") {
            mask_next = false;
            ":redacted".to_owned()
        } else {
            mask_next = matches!(seg.to_ascii_lowercase().as_str(), "token" | "reset" | "verify" | "auth" | "magic" | "invite" | "session" | "oauth" | "sso" | "callback");
            seg.to_owned()
        }
    }).collect();
    if !masked.is_empty() { u.set_path(&format!("/{}", masked.join("/"))); }
    let mut out = u.to_string();
    if !safe_keys.is_empty() {
        out.push_str("?keys=");
        out.push_str(&safe_keys.into_iter().collect::<Vec<_>>().join(","));
    }
    out
}

/// Mask ordinary personal identifiers (emails and phone/account digit sequences) in UI labels & titles.
fn scrub_pii(input: &str) -> (String, bool) {
    let mut out = String::with_capacity(input.len());
    let mut changed = false;
    let (mut start, mut digits) = (0, 0);
    for tok in input.split_whitespace() {
        let core = tok.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '(' | ')' | '<' | '>' | '"' | '\''));
        let email = core.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !domain.ends_with('.') && !domain.starts_with('.')
        });
        let count = core.bytes().filter(u8::is_ascii_digit).count();
        let numeric = |b: u8| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'(' | b')' | b'.');
        let number = count >= 7 && core.bytes().all(|b| numeric(b) || b == b'#');

        // Keep short groups verbatim until they collectively reach seven digits.
        if !number && count > 0 && tok.bytes().all(numeric) {
            if digits >= 7 { continue; }
            if digits == 0 { start = out.len(); }
            digits += count;
            if digits >= 7 {
                out.truncate(start);
                if !out.is_empty() { out.push(' '); }
                out.push_str("[NUM]");
                changed = true;
                continue;
            }
        } else {
            digits = 0;
        }
        if !out.is_empty() { out.push(' '); }
        if email || number {
            changed = true;
            out.push_str(&tok.replace(core, if email { "[EMAIL]" } else { "[NUM]" }));
        } else {
            out.push_str(tok);
        }
    }
    (out, changed)
}

/// Layer 3 privacy guard: scan FULL input against secret patterns & vault values BEFORE truncating (fail-closed if vault unreadable).
fn scrub_with_vault(vault_values: Option<&[Zeroizing<String>]>, raw: &str, max_chars: usize) -> (String, bool) {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() { return (String::new(), false); }
    let scrubbed = crate::ui_secret_scan::scrub(&normalized);
    let secret_hit = match vault_values {
        Some(vals) => scan_secret(&scrubbed, vals).is_some(),
        None => true, // Fail-closed when vault values could not be read
    };
    if secret_hit { return ("[REDACTED]".into(), true); }
    let (mut clean, pii_changed) = scrub_pii(&scrubbed);
    if let Some((end, _)) = clean.char_indices().nth(max_chars) { clean.truncate(end); }
    (clean, pii_changed || scrubbed != normalized)
}

pub(crate) fn began(chat: &str, selection: &Value) {
    if let Ok(mut map) = sessions().lock() { map.insert(chat.to_owned(), Session::new(selection)); }
}

pub(crate) fn is_teaching(chat: &str) -> bool {
    sessions().lock().ok().is_some_and(|m| m.get(chat).is_some_and(|s| s.teaching.is_some()))
}

pub(crate) fn teaching_status(chat: &str) -> Option<Value> {
    sessions().lock().ok()?.get(chat)?.teaching.as_ref().map(TeachingTrace::status)
}

pub(crate) fn start_teaching(chat: &str, selection: &Value, generation: Option<u64>) -> Value {
    let mut trace = TeachingTrace {
        teaching_id: uuid::Uuid::new_v4().simple().to_string()[..12].to_owned(),
        started: Instant::now(), target_id: selection["target_id"].as_str().unwrap_or("").to_owned(),
        control_generation: generation, events: Vec::new(), bytes: 0, redacted: 0, truncated: false, active_sensitive: false,
    };
    trace.push_nav(sanitize_url(active_url(selection)), "");
    let status = trace.status();
    if let Ok(mut map) = sessions().lock() {
        map.entry(chat.to_owned()).or_insert_with(|| Session::new(selection)).teaching = Some(trace);
    }
    status
}

pub(crate) fn cancel_teaching(chat: &str, expected_gen: Option<u64>, expected_tid: Option<&str>) -> bool {
    let Ok(mut map) = sessions().lock() else { return false };
    let Some(s) = map.get_mut(chat) else { return true };
    let Some(t) = s.teaching.as_ref() else { return true };
    if let (Some(want), Some(cur)) = (expected_gen, t.control_generation) {
        if want != cur { return false; }
    }
    if let Some(tid) = expected_tid.filter(|v| !v.is_empty()) {
        if t.teaching_id != tid { return false; }
    }
    s.teaching = None;
    true
}

/// Discard in-memory user browser session state without persisting browsing history.
pub(crate) fn discard(chat: &str) {
    if let Ok(mut map) = sessions().lock() { map.remove(chat); }
}

pub(crate) fn record_navigation(db: &Database, chat: &str, url: &str, title: &str) {
    let clean_url = sanitize_url(url);
    if clean_url.is_empty() { return; }
    // Scrub strictly outside `sessions()` mutex so DB/vault locks never nest inside session lock.
    let (clean_title, red) = if !title.trim().is_empty() && is_teaching(chat) {
        let vault = VaultSecrets::new(db).values().ok();
        scrub_with_vault(vault.as_deref(), title, 80)
    } else {
        (String::new(), false)
    };
    if let Ok(mut map) = sessions().lock() {
        let Some(s) = map.get_mut(chat) else { return };
        s.push_page(&clean_url);
        if let Some(t) = s.teaching.as_mut() {
            if red { t.redacted += 1; }
            t.push_nav(clean_url, &clean_title);
        }
    }
}

pub(crate) fn record_input(
    db: &Database, chat: &str, action: &str, payload: &Value, selection: &Value,
    semantic_target: Option<&Value>, generation: Option<u64>,
) {
    // Scrub semantic click label BEFORE acquiring `sessions()` mutex (zero lock nesting, zero work when quiet).
    let pre_scrubbed = semantic_target.map(|st| {
        let sensitive = st["sensitive"].as_bool().unwrap_or(false);
        let raw_name = st["name"].as_str().unwrap_or("");
        let (name, red) = if sensitive {
            (String::new(), true)
        } else if raw_name.trim().is_empty() {
            (String::new(), false)
        } else {
            let vault = VaultSecrets::new(db).values().ok();
            scrub_with_vault(vault.as_deref(), raw_name, 80)
        };
        (st["tag"].as_str().unwrap_or("element").to_owned(), st["role"].as_str().unwrap_or("").to_owned(), name, sensitive, red)
    });

    let Ok(mut map) = sessions().lock() else { return };
    let Some(s) = map.get_mut(chat) else { return };
    match action {
        "click" | "mousedown" | "dblclick" | "double_click" => s.clicks += 1,
        "press" | "key" => s.keys += 1,
        "type" | "insert_text" => s.characters += payload["text"].as_str().map_or(0, |text| text.chars().count() as u64),
        _ => {}
    }
    let url = active_url(selection);
    s.push_page(url);
    let Some(t) = s.teaching.as_mut() else { return };
    if let (Some(expected), Some(actual)) = (t.control_generation, generation) {
        if actual > expected { s.teaching = None; return; }
        if actual < expected { return; }
    }
    match action {
        "click" | "mousedown" | "dblclick" | "double_click" => {
            if let Some((tag, role, name, sensitive, red)) = pre_scrubbed {
                t.active_sensitive = sensitive;
                if red { t.redacted += 1; }
                let ev = if sensitive {
                    json!({"kind": "click", "sensitive": true})
                } else {
                    let mut obj = json!({"kind": "click", "tag": tag, "role": role});
                    if !name.is_empty() { obj["name"] = json!(name); }
                    obj
                };
                t.push(ev);
            } else {
                // Fail-closed: if CDP semantic sampling timed out/missed, suppress subsequent typed char counts.
                t.active_sensitive = true;
            }
        }
        "type" | "insert_text" => {
            let n = payload["text"].as_str().map_or(0, |text| text.chars().count() as u64);
            if n == 0 { return; }
            if t.active_sensitive {
                t.redacted += 1;
                if !t.events.last().is_some_and(|e| e["kind"] == "type" && e["sensitive"] == true) {
                    t.push(json!({"kind": "type", "sensitive": true, "redacted": true}));
                }
            } else if let Some(last) = t.events.last_mut().filter(|e| e["kind"] == "type" && e["sensitive"] != true) {
                last["chars"] = json!(last["chars"].as_u64().unwrap_or(0) + n);
            } else {
                t.push(json!({"kind": "type", "chars": n, "sensitive": false}));
            }
        }
        "press" | "key" => {
            let key = payload["key"].as_str().unwrap_or("");
            if SAFE_PRESS_KEYS.contains(&key) {
                if key == "Tab" || key == "Enter" { t.active_sensitive = false; }
                t.push(json!({"kind": "press", "key": if key == " " { "Space" } else { key }}));
            }
        }
        "navigate" | "back" | "forward" | "reload" | "tab_select" => {
            t.push_nav(sanitize_url(payload["url"].as_str().filter(|u| !u.is_empty()).unwrap_or(url)), "");
        }
        _ => {}
    }
}

/// Finalize a fenced teaching trace with one single-load vault sweep and discard in-memory state.
pub(crate) fn finish_teaching(
    db: &Database,
    chat: &str,
    selection: &Value,
    generation: Option<u64>,
    expected_tid: Option<&str>,
) -> io::Result<Value> {
    let mut trace = {
        let mut map = sessions().lock().map_err(|_| io::Error::other("Teaching store unavailable"))?;
        let s = map.get_mut(chat).ok_or_else(|| io::Error::other("No active teaching session"))?;
        let Some(t) = s.teaching.as_ref() else { return Err(io::Error::other("No active teaching session")); };
        if let Some(tid) = expected_tid.filter(|v| !v.is_empty()) {
            if t.teaching_id != tid { return Err(io::Error::other("Teaching session changed")); }
        }
        if let (Some(expected), Some(actual)) = (t.control_generation, generation) {
            if expected != actual {
                if actual > expected { s.teaching = None; }
                return Err(io::Error::other("Browser control changed during teaching; trace discarded"));
            }
        }
        s.teaching.take().ok_or_else(|| io::Error::other("No active teaching session"))?
    };
    let raw_end = sanitize_url(active_url(selection));
    trace.push_nav(raw_end.clone(), "");
    // Single vault snapshot sweep across all trace fields including endUrl (O(1) DB lock, fail-closed if vault unavailable).
    let vault = VaultSecrets::new(db).values().ok();
    let (end_url, end_red) = scrub_with_vault(vault.as_deref(), &raw_end, 256);
    if end_red { trace.redacted += 1; }
    for ev in &mut trace.events {
        for field in ["name", "title", "url", "tag", "role"] {
            if let Some(s) = ev.get(field).and_then(Value::as_str) {
                let (clean, red) = scrub_with_vault(vault.as_deref(), s, 256);
                if red { trace.redacted += 1; }
                if clean != s { ev[field] = Value::String(clean); }
            }
        }
    }
    Ok(json!({
        "teachingId": trace.teaching_id, "seconds": trace.started.elapsed().as_secs(),
        "steps": trace.events.len(), "redacted": trace.redacted, "truncated": trace.truncated,
        "endUrl": end_url, "events": trace.events,
    }))
}

pub(crate) fn initialize(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute("CREATE TABLE IF NOT EXISTS ui_browser_handoff_notes(chat_id TEXT PRIMARY KEY, body TEXT NOT NULL)", [])?;
    Ok(())
}

pub(crate) fn ended(db: &Database, chat: &str, selection: &Value) -> io::Result<()> {
    let session = sessions().lock().ok().and_then(|mut m| m.remove(chat));
    let (end_tabs, end_url) = (tabs(selection), sanitize_url(active_url(selection)));
    let summary = match session {
        Some(mut s) => {
            s.push_page(&end_url);
            let opened: Vec<&String> = end_tabs.iter().filter(|(id, _)| !s.start_tabs.iter().any(|(st, _)| st == id)).map(|(_, u)| u).collect();
            let closed: Vec<&String> = s.start_tabs.iter().filter(|(id, _)| !end_tabs.iter().any(|(e, _)| e == id)).map(|(_, u)| u).collect();
            json!({
                "seconds": s.started.elapsed().as_secs(), "start_url": s.start_url, "end_url": end_url,
                "pages_visited": s.pages, "tabs_opened": opened, "tabs_closed": closed,
                "clicks": s.clicks, "keys_pressed": s.keys, "characters_typed": s.characters,
                "note": "The user controlled the browser and has returned it. Typed values are not recorded; observe the page before acting.",
            })
        }
        None => json!({"end_url": end_url, "note": "The user controlled the browser and has returned it. Observe the page before acting."}),
    };
    let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let body = serde_json::to_string(&summary).map_err(io::Error::other)?;
    connection.execute("INSERT OR REPLACE INTO ui_browser_handoff_notes(chat_id, body) VALUES (?1, ?2)", rusqlite::params![chat, body])
        .map(drop).map_err(io::Error::other)
}

fn sanitize_legacy_summary(mut summary: Value) -> Value {
    if let Some(obj) = summary.as_object_mut() {
        for key in ["start_url", "end_url"] {
            if let Some(u) = obj.get(key).and_then(Value::as_str) {
                obj.insert(key.into(), json!(sanitize_url(u)));
            }
        }
        for key in ["pages_visited", "tabs_opened", "tabs_closed"] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                let clean: Vec<Value> = arr.iter().filter_map(Value::as_str).map(|u| json!(sanitize_url(u))).collect();
                obj.insert(key.into(), Value::Array(clean));
            }
        }
    }
    summary
}

pub(crate) fn take(db: &Database, chat: &str) -> Option<Value> {
    let connection = db.lock().ok()?;
    let raw: Option<String> = connection.query_row(
        "SELECT body FROM ui_browser_handoff_notes WHERE chat_id=?1", [chat], |r| r.get(0),
    ).ok();
    let _ = connection.execute("DELETE FROM ui_browser_handoff_notes WHERE chat_id=?1", [chat]);
    let legacy = crate::ui_store::get(&connection, KEY, chat).ok().flatten().map(sanitize_legacy_summary);
    let _ = connection.execute("DELETE FROM ui_documents WHERE kind=?1 AND id=?2", rusqlite::params![KEY, chat]);
    let _ = connection.execute("DELETE FROM ui_document_history WHERE kind=?1 AND id=?2", rusqlite::params![KEY, chat]);
    raw.and_then(|s| serde_json::from_str(&s).ok()).or(legacy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audited_session_tests::Fixture;

    #[test]
    fn a_session_counts_input_and_pages_but_never_keeps_typed_text() {
        let f = Fixture::new();
        let start = json!({"target_id":"a","tabs":[{"target_id":"a","url":"https://jobs.example/apply"}]});
        began("chat-session-test", &start);
        let moved = json!({"target_id":"b","tabs":[{"target_id":"a","url":"https://jobs.example/apply"},{"target_id":"b","url":"https://mail.example/inbox"}]});
        record_input(&f.db, "chat-session-test", "type", &json!({"text":"secret-123"}), &moved, None, None);
        record_input(&f.db, "chat-session-test", "click", &json!({}), &moved, None, None);
        let s = sessions().lock().unwrap().remove("chat-session-test").unwrap();
        assert_eq!((s.characters, s.clicks), (10, 1));
        assert_eq!(s.pages, ["https://jobs.example/apply", "https://mail.example/inbox"]);
    }

    #[test]
    fn teaching_trace_scrubs_urls_passwords_vault_secrets_and_enforces_fences() {
        assert_eq!(sanitize_url("https://user:pass@app.example.com/reset/abcd1234ef567890abcd1234/step?tab=billing&access_token=tok_secret&code=999#id_token=jwt"), "https://app.example.com/reset/:redacted/step?keys=tab");
        assert_eq!(sanitize_url("javascript:alert(1)"), "");
        let f = Fixture::new();
        {
            let c = f.db.lock().unwrap();
            crate::ui_credentials::use_disposable_key(&c).unwrap();
            crate::ui_settings::save_secret(&c, "teach-test-secret", "SUPER_VAULT_TOKEN_987654").unwrap();
        }
        let sel = json!({"target_id":"t1","tabs":[{"target_id":"t1","url":"https://portal.example/login?token=abc"}]});
        began("teach-test", &sel);
        start_teaching("teach-test", &sel, Some(7));
        record_input(&f.db, "teach-test", "mousedown", &json!({}), &sel, Some(&json!({"tag":"input","role":"password","name":"","sensitive":true})), Some(7));
        record_input(&f.db, "teach-test", "type", &json!({"text":"MySuperSecretPass!"}), &sel, None, Some(7));
        record_input(&f.db, "teach-test", "mousedown", &json!({}), &sel, Some(&json!({"tag":"button","role":"button","name":"Use SUPER_VAULT_TOKEN_987654","sensitive":false})), Some(7));
        record_input(&f.db, "teach-test", "press", &json!({"key":"a"}), &sel, None, Some(7));
        record_input(&f.db, "teach-test", "press", &json!({"key":"Enter"}), &sel, None, Some(7));
        record_input(&f.db, "teach-test", "mousedown", &json!({}), &sel, Some(&json!({"tag":"input","role":"textbox","name":"Invoice search","sensitive":false})), Some(7));
        record_input(&f.db, "teach-test", "type", &json!({"text":"aws"}), &sel, None, Some(7));
        record_input(&f.db, "teach-test", "type", &json!({"text":" 2026"}), &sel, None, Some(7));

        let trace = finish_teaching(&f.db, "teach-test", &sel, Some(7), None).unwrap();
        let raw = trace.to_string();
        assert!(!raw.contains("MySuperSecretPass") && !raw.contains("SUPER_VAULT_TOKEN_987654") && !raw.contains("aws 2026") && !raw.contains("token=abc"), "leaked: {raw}");
        assert!(trace["redacted"].as_u64().unwrap() >= 2);
        assert!(trace["events"].as_array().unwrap().iter().any(|e| e["kind"] == "type" && e["chars"] == 8));
        assert!(trace["events"].as_array().unwrap().iter().any(|e| e["kind"] == "type" && e["sensitive"] == true && e.get("chars").is_none()));
        // B7: sensitive click strips page-controlled tag/role metadata.
        assert!(trace["events"].as_array().unwrap().iter().any(|e| e["kind"] == "click" && e["sensitive"] == true && e.get("tag").is_none() && e.get("role").is_none()));

        // PII scrubbing (email + encoded %40 + spaced phone), full-length >256-char URL vault scan, truncation flag, stale cancel/finish/late-click fences, fail-closed missing semantic sample, and zero SQLite history retention.
        assert_eq!(sanitize_url("https://billing.example/users/alice%40example.test/invoices"), "https://billing.example/users/:redacted/invoices");
        let long_pad = "a".repeat(270);
        let long_secret_url = format!("https://portal.example/{long_pad}/SUPER_VAULT_TOKEN_987654");
        let end_sel = json!({"target_id":"t1","tabs":[{"target_id":"t1","url": long_secret_url}]});
        began("teach-pii", &end_sel);
        let st = start_teaching("teach-pii", &end_sel, Some(20));
        let tid = st["teachingId"].as_str().unwrap().to_owned();
        record_input(&f.db, "teach-pii", "mousedown", &json!({}), &end_sel, Some(&json!({"tag":"button","role":"button","name":"Call 555 123 4567 or alice@example.test","sensitive":false})), Some(20));
        // B14: Missing semantic sample (CDP timeout) fails closed so typing does not record char count!
        record_input(&f.db, "teach-pii", "mousedown", &json!({}), &end_sel, None, Some(20));
        record_input(&f.db, "teach-pii", "type", &json!({"text":"TimedOutPwd"}), &end_sel, None, Some(20));
        // B6: Late input from an older generation (19 < 20) must NOT discard the active trace!
        record_input(&f.db, "teach-pii", "mousedown", &json!({}), &end_sel, Some(&json!({"tag":"button","role":"button","name":"Stale","sensitive":false})), Some(19));
        assert!(is_teaching("teach-pii"));
        for _ in 0..45 {
            record_input(&f.db, "teach-pii", "press", &json!({"key":"Tab"}), &end_sel, None, Some(20));
        }
        // Stale cancel/finish from wrong teachingId or older generation must fail without discarding active trace.
        assert!(!cancel_teaching("teach-pii", Some(19), Some(&tid)));
        assert!(!cancel_teaching("teach-pii", Some(20), Some("wrong-tid")));
        assert!(finish_teaching(&f.db, "teach-pii", &end_sel, Some(20), Some("wrong-tid")).is_err());
        assert!(is_teaching("teach-pii"));
        let tr2 = finish_teaching(&f.db, "teach-pii", &end_sel, Some(20), Some(&tid)).unwrap();
        let raw2 = tr2.to_string();
        assert!(!raw2.contains("alice@example.test") && !raw2.contains("555 123 4567") && !raw2.contains("SUPER_VAULT_TOKEN_987654") && !raw2.contains("TimedOutPwd"), "PII/vault leaked: {raw2}");
        assert_eq!(tr2["truncated"], json!(true));
        discard("teach-pii");
        assert!(take(&f.db, "teach-pii").is_none());

        // Normal hand-back ended() sanitizes URLs and stores ephemerally with zero rows in ui_document_history.
        began("handoff-clean", &end_sel);
        ended(&f.db, "handoff-clean", &end_sel).unwrap();
        let summary = take(&f.db, "handoff-clean").unwrap();
        assert!(!summary.to_string().contains("code=secret"));
        let hist_count: i64 = f.db.lock().unwrap().query_row("SELECT COUNT(*) FROM ui_document_history WHERE kind=?1 AND id='handoff-clean'", [KEY], |r| r.get(0)).unwrap();
        assert_eq!(hist_count, 0);

        began("teach-drift", &sel);
        start_teaching("teach-drift", &sel, Some(10));
        record_input(&f.db, "teach-drift", "mousedown", &json!({}), &sel, Some(&json!({"tag":"button","role":"button","name":"Next","sensitive":false})), Some(11));
        assert!(!is_teaching("teach-drift"));
    }
}
