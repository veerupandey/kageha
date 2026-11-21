//! What the user did while holding browser control, handed to the agent as data.
//!
//! The panel records the pages and tabs the user moved through and how much they
//! clicked and typed. Typed text is never kept. When control returns, the summary
//! is stored and the agent's next browser tool result carries it, so the agent
//! continues from what actually changed instead of guessing.
use crate::webui::Database;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    sync::{Mutex, OnceLock},
    time::Instant,
};

const KEY: &str = "browser-user-session";
const MAX_PAGES: usize = 12;

struct Session {
    started: Instant,
    start_url: String,
    start_tabs: Vec<(String, String)>,
    pages: Vec<String>,
    clicks: u64,
    keys: u64,
    characters: u64,
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

fn tabs(selection: &Value) -> Vec<(String, String)> {
    selection["tabs"].as_array().into_iter().flatten().map(|tab| (
        tab["target_id"].as_str().unwrap_or("").to_owned(),
        tab["url"].as_str().unwrap_or("").to_owned(),
    )).collect()
}

fn active_url(selection: &Value) -> String {
    selection["tabs"].as_array().into_iter().flatten()
        .find(|tab| tab["target_id"] == selection["target_id"])
        .and_then(|tab| tab["url"].as_str())
        .unwrap_or("")
        .to_owned()
}

/// The user took control: remember where the browser was.
pub(crate) fn began(chat: &str, selection: &Value) {
    let start_url = active_url(selection);
    if let Ok(mut sessions) = sessions().lock() {
        sessions.insert(chat.to_owned(), Session {
            started: Instant::now(),
            pages: vec![start_url.clone()].into_iter().filter(|url| !url.is_empty()).collect(),
            start_url,
            start_tabs: tabs(selection),
            clicks: 0,
            keys: 0,
            characters: 0,
        });
    }
}

/// One user input in the panel. Only counts and page addresses are kept.
pub(crate) fn input(chat: &str, action: &str, payload: &Value, selection: &Value) {
    let Ok(mut sessions) = sessions().lock() else { return };
    let Some(session) = sessions.get_mut(chat) else { return };
    match action {
        "click" | "dblclick" | "double_click" => session.clicks += 1,
        "press" | "key" => session.keys += 1,
        "type" | "insert_text" => {
            session.characters += payload["text"].as_str().map_or(0, |text| text.chars().count() as u64)
        }
        _ => {}
    }
    let url = active_url(selection);
    if !url.is_empty() && session.pages.last() != Some(&url) && session.pages.len() < MAX_PAGES {
        session.pages.push(url);
    }
}

/// The user returned control: store what changed for the agent's next browser call.
pub(crate) fn ended(db: &Database, chat: &str, selection: &Value) -> io::Result<()> {
    let session = sessions().lock().ok().and_then(|mut sessions| sessions.remove(chat));
    let end_tabs = tabs(selection);
    let end_url = active_url(selection);
    let summary = match session {
        Some(session) => {
            let opened: Vec<&String> = end_tabs.iter()
                .filter(|(id, _)| !session.start_tabs.iter().any(|(start, _)| start == id))
                .map(|(_, url)| url).collect();
            let closed: Vec<&String> = session.start_tabs.iter()
                .filter(|(id, _)| !end_tabs.iter().any(|(end, _)| end == id))
                .map(|(_, url)| url).collect();
            let mut pages = session.pages.clone();
            if !end_url.is_empty() && pages.last() != Some(&end_url) && pages.len() < MAX_PAGES {
                pages.push(end_url.clone());
            }
            json!({
                "seconds": session.started.elapsed().as_secs(),
                "start_url": session.start_url,
                "end_url": end_url,
                "pages_visited": pages,
                "tabs_opened": opened,
                "tabs_closed": closed,
                "clicks": session.clicks,
                "keys_pressed": session.keys,
                "characters_typed": session.characters,
                "note": "The user controlled the browser and has returned it. Typed values are not recorded; observe the page before acting.",
            })
        }
        None => json!({
            "end_url": end_url,
            "note": "The user controlled the browser and has returned it. Observe the page before acting.",
        }),
    };
    let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    crate::ui_store::put(&connection, KEY, chat, summary).map(drop).map_err(io::Error::other)
}

/// The stored summary, once: the first browser tool result after a return carries it.
pub(crate) fn take(db: &Database, chat: &str) -> Option<Value> {
    let connection = db.lock().ok()?;
    let summary = crate::ui_store::get(&connection, KEY, chat).ok().flatten()?;
    connection.execute("DELETE FROM ui_documents WHERE kind=? AND id=?", rusqlite::params![KEY, chat]).ok()?;
    Some(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_counts_input_and_pages_but_never_keeps_typed_text() {
        let start = json!({"target_id":"a","tabs":[{"target_id":"a","url":"https://jobs.example/apply"}]});
        began("chat-session-test", &start);
        let moved = json!({"target_id":"b","tabs":[{"target_id":"a","url":"https://jobs.example/apply"},
            {"target_id":"b","url":"https://mail.example/inbox"}]});
        input("chat-session-test", "type", &json!({"text":"secret-123"}), &moved);
        input("chat-session-test", "click", &json!({}), &moved);
        let session = sessions().lock().unwrap().remove("chat-session-test").unwrap();
        assert_eq!(session.characters, 10);
        assert_eq!(session.clicks, 1);
        assert_eq!(session.pages, ["https://jobs.example/apply", "https://mail.example/inbox"]);
    }
}
