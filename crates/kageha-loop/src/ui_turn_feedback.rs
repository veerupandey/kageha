//! A local, one-shot reaction for a workspace turn that is still working.
use crate::webui::{self, Database};
use regex::Regex;
use rusqlite::params;
use serde_json::json;
use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_secs(2);

fn reaction(message: &str) -> Option<&'static str> {
    static QUIET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?:/|(?:please[ ,]+)?(?:yes|no|approve|deny|confirm|cancel|stop|go ahead|do it|proceed)\b)",
            r"|\b(?:no|without|avoid|skip|stop using|don['’]t use) emojis?\b",
            r"|\b(?:emergency|urgent|hospital|injury|injured|died|death|funeral|grief|scam|fraud|lawsuit|bad news)\b",
        )).unwrap()
    });
    static INVESTIGATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:look (?:at|up|into|for)|check|read|research|investigate|compare|find|search|review|verify|see if)\b").unwrap()
    });
    let message = message
        .split_once("\n\nAttached files:\n")
        .map_or(message, |(text, _)| text)
        .trim();
    if QUIET.is_match(message) {
        return None;
    }
    Some(if INVESTIGATE.is_match(message) {
        "👀"
    } else {
        "👍"
    })
}

pub(crate) fn schedule(
    db: &Database,
    chat: &str,
    request: &str,
    turn: &str,
    message: &str,
    received: Instant,
) {
    let Some(emoji) = reaction(message) else {
        return;
    };
    let (db, chat, request, turn) = (
        db.clone(),
        chat.to_owned(),
        request.to_owned(),
        turn.to_owned(),
    );
    let _ = std::thread::Builder::new().name("turn-reaction".into()).spawn(move || {
        std::thread::sleep(GRACE.saturating_sub(received.elapsed()));
        let Ok(mut connection) = db.lock() else { return };
        let Ok(tx) = connection.transaction() else { return };
        // Read and write within one transaction so the reaction cannot follow
        // an already-published answer, progress update, or approval request.
        let pending = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM native_chat_turns
                WHERE chat_id=?1 AND request_id=?2 AND status='running'
                AND NOT EXISTS (
                    SELECT 1 FROM ui_events WHERE chat_id=?1 AND turn_id=?3
                    AND (event IN ('message', 'done') OR (event='event' AND json_extract(payload,'$.kind')
                        IN ('assistant_progress', 'model_first_visible_output', 'approval_required')))
                )
            )",
            params![chat, request, turn],
            |row| row.get::<_, bool>(0),
        );
        if matches!(pending, Ok(true))
            && webui::insert_event(&tx, &chat, &turn, "event", json!({
                "kind":"assistant_progress","label":"Working…","interesting":false,
                "payload":{"text":emoji,"origin":"local"}
            })).is_ok()
            && tx.commit().is_ok()
        {
            drop(connection);
            crate::ui_session_events::notify();
        }
    });
}
