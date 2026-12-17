//! Dual-brain asynchronous visual worker for Live sessions.
//!
//! Runs independently from the realtime voice/audio transport with separate
//! cancellation domains:
//! - Routine voice barge-in (`Event::Interrupted` / `{ barge: true }`) never
//!   cancels valid in-flight visual canvas work.
//! - A newer user semantic direction supersedes stale visual generations via a
//!   latest-value `watch` channel and generation/base-revision guards.
//! - Live pause/close cancels the worker cleanly.
use crate::{ui_canvas, ui_settings, webui::Database};
use kageha_core::contracts::execution::{Control, ModelPort, ModelRequest, Role};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

const MAX_SUMMARY_BLOCKS: usize = 24;
const VISUAL_MODEL_TIMEOUT: Duration = Duration::from_secs(16);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedBlock {
    pub(crate) block_id: String,
    pub(crate) title: Option<String>,
    pub(crate) surface_id: Option<String>,
}

impl SelectedBlock {
    pub(crate) fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let block_id = obj
            .get("block_id")
            .or_else(|| obj.get("blockId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 64)?
            .to_owned();
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(120).collect());
        let surface_id = obj
            .get("surface_id")
            .or_else(|| obj.get("surfaceId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(str::to_owned);
        Some(Self { block_id, title, surface_id })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct VisualIntent {
    pub(crate) generation: u64,
    pub(crate) transcript: String,
    pub(crate) selected_block: Option<SelectedBlock>,
    pub(crate) recent: Vec<(String, String)>,
}

type VisualRunner =
    Arc<dyn Fn(&VisualIntent, &Value, &AtomicBool) -> io::Result<Option<Value>> + Send + Sync>;

pub(crate) struct VisualWorker {
    tx: watch::Sender<Option<VisualIntent>>,
    latest_generation: Arc<AtomicU64>,
    session_cancel: Arc<AtomicBool>,
    active_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl VisualWorker {
    pub(crate) fn spawn(
        db: Database,
        chat: String,
        turn: String,
        providers: Vec<ui_settings::Provider>,
        ws_out: mpsc::Sender<(u8, Vec<u8>)>,
    ) -> Self {
        let runner: VisualRunner = Arc::new(move |intent, board_summary, cancel| {
            call_visual_model(&providers, intent, board_summary, cancel)
        });
        Self::spawn_with_runner(db, chat, turn, ws_out, runner)
    }

    pub(crate) fn spawn_with_runner(
        db: Database,
        chat: String,
        turn: String,
        ws_out: mpsc::Sender<(u8, Vec<u8>)>,
        runner: VisualRunner,
    ) -> Self {
        let (tx, mut rx) = watch::channel::<Option<VisualIntent>>(None);
        let latest_generation = Arc::new(AtomicU64::new(0));
        let session_cancel = Arc::new(AtomicBool::new(false));
        let active_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::new(Mutex::new(None));

        let latest_bg = Arc::clone(&latest_generation);
        let session_bg = Arc::clone(&session_cancel);
        let active_bg = Arc::clone(&active_cancel);

        std::thread::spawn(move || {
            while !session_bg.load(Ordering::Acquire) {
                let intent = loop {
                    if session_bg.load(Ordering::Acquire) {
                        return;
                    }
                    if rx.has_changed().unwrap_or(false) {
                        if let Some(next) = rx.borrow_and_update().clone() {
                            break next;
                        }
                    }
                    // Lightweight blocking poll on the watch channel so this worker
                    // never requires a nested Tokio runtime or starves audio tasks.
                    if tx_closed(&rx) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                };

                if session_bg.load(Ordering::Acquire)
                    || latest_bg.load(Ordering::Acquire) != intent.generation
                {
                    continue;
                }

                let (base_version, summary, has_board) = match snapshot_board(&db, &chat) {
                    Ok(snap) => snap,
                    Err(_) => continue,
                };

                if !should_visualize(&intent.transcript, has_board, intent.selected_block.is_some()) {
                    continue;
                }

                let gen_cancel = Arc::new(AtomicBool::new(false));
                if let Ok(mut slot) = active_bg.lock() {
                    if session_bg.load(Ordering::Acquire)
                        || latest_bg.load(Ordering::Acquire) != intent.generation
                    {
                        continue;
                    }
                    *slot = Some(Arc::clone(&gen_cancel));
                }

                emit_ws(&ws_out, json!({"visual": "updating", "generation": intent.generation}));

                let result = runner(&intent, &summary, &gen_cancel);

                if let Ok(mut slot) = active_bg.lock() {
                    if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &gen_cancel)) {
                        *slot = None;
                    }
                }

                if session_bg.load(Ordering::Acquire)
                    || gen_cancel.load(Ordering::Acquire)
                    || latest_bg.load(Ordering::Acquire) != intent.generation
                {
                    continue;
                }

                match result {
                    Ok(Some(patch)) => {
                        let current_version = snapshot_board(&db, &chat)
                            .map(|(v, _, _)| v)
                            .unwrap_or(-1);
                        if current_version != base_version {
                            emit_ws(&ws_out, json!({"visual": "idle", "stale": true}));
                            continue;
                        }
                        if session_bg.load(Ordering::Acquire)
                            || latest_bg.load(Ordering::Acquire) != intent.generation
                        {
                            continue;
                        }
                        match ui_canvas::apply(&db, &chat, &turn, &patch) {
                            Ok(receipt) if receipt["applied"] == true => {
                                emit_ws(
                                    &ws_out,
                                    json!({
                                        "visual": "ready",
                                        "generation": intent.generation,
                                        "version": receipt["version"],
                                        "changed": receipt["changed"],
                                    }),
                                );
                            }
                            _ => emit_ws(&ws_out, json!({"visual": "idle"})),
                        }
                    }
                    _ => emit_ws(&ws_out, json!({"visual": "idle"})),
                }
            }
        });

        Self { tx, latest_generation, session_cancel, active_cancel }
    }

    /// Submit a settled user direction to the visual brain without blocking voice.
    /// Returns the new generation id if dispatched.
    pub(crate) fn submit(
        &self,
        transcript: &str,
        selected_block: Option<SelectedBlock>,
        recent: &VecDeque<(String, String)>,
    ) -> Option<u64> {
        let clean = transcript.trim();
        if clean.is_empty() || self.session_cancel.load(Ordering::Acquire) {
            return None;
        }
        let generation = self.latest_generation.fetch_add(1, Ordering::AcqRel) + 1;
        // Supersede any stale in-flight visual generation (new user direction wins).
        if let Ok(slot) = self.active_cancel.lock() {
            if let Some(cancel) = slot.as_ref() {
                cancel.store(true, Ordering::Release);
            }
        }
        let intent = VisualIntent {
            generation,
            transcript: clean.chars().take(600).collect(),
            selected_block,
            recent: recent.iter().rev().take(4).rev().cloned().collect(),
        };
        let _ = self.tx.send(Some(intent));
        Some(generation)
    }

    /// Cancel and shut down the visual worker (called ONLY on Live pause/close,
    /// never on routine voice barge-in).
    pub(crate) fn shutdown(&self) {
        self.session_cancel.store(true, Ordering::Release);
        if let Ok(slot) = self.active_cancel.lock() {
            if let Some(cancel) = slot.as_ref() {
                cancel.store(true, Ordering::Release);
            }
        }
    }
}

impl Drop for VisualWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn tx_closed(rx: &watch::Receiver<Option<VisualIntent>>) -> bool {
    matches!(rx.has_changed(), Err(_))
}

fn emit_ws(ws_out: &mpsc::Sender<(u8, Vec<u8>)>, payload: Value) {
    if ws_out.capacity() > 4 {
        let _ = ws_out.try_send((1, payload.to_string().into_bytes()));
    }
}

fn snapshot_board(db: &Database, chat: &str) -> io::Result<(i64, Value, bool)> {
    let conn = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
    ui_canvas::initialize(&conn).map_err(io::Error::other)?;
    let board = ui_canvas::stored(&conn, chat).map_err(io::Error::other)?;
    let version = board["version"].as_i64().unwrap_or(0);
    let blocks = board["blocks"].as_array().cloned().unwrap_or_default();
    let has_board = !blocks.is_empty();
    let compact: Vec<Value> = blocks
        .iter()
        .take(MAX_SUMMARY_BLOCKS)
        .map(|b| {
            json!({
                "id": b["id"],
                "type": b["type"],
                "title": b["title"],
                "size": b["size"],
                "emphasis": b["emphasis"],
                "group": b["group"],
            })
        })
        .collect();
    let summary = json!({
        "version": version,
        "title": board["title"],
        "layout": board["layout"],
        "blocks": compact,
    });
    Ok((version, summary, has_board))
}

pub(crate) fn should_visualize(transcript: &str, has_board: bool, has_selection: bool) -> bool {
    let lower = transcript.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let words: Vec<&str> = lower.split_whitespace().collect();
    const ACK: &[&str] = &[
        "ok", "okay", "yes", "yeah", "yep", "no", "nope", "thanks", "thank", "cool", "great",
        "nice", "sure", "got", "it", "stop", "wait", "pause", "hello", "hi", "hey", "hmm", "uh",
    ];
    if words.len() <= 2 && words.iter().all(|w| ACK.contains(&w.trim_matches(|c: char| !c.is_alphanumeric()))) {
        return false;
    }
    if has_selection && words.len() >= 2 {
        return true;
    }
    const VISUAL_KEYWORDS: &[&str] = &[
        "show", "draw", "chart", "graph", "plot", "table", "compare", "comparison", "diagram",
        "layout", "dashboard", "canvas", "card", "kpi", "metric", "metrics", "timeline",
        "calculator", "sketch", "visualize", "visual", "mockup", "wireframe", "prototype",
        "breakdown", "checklist", "board", "bento", "grid", "stage", "bigger", "smaller", "wider",
        "compact", "highlight", "remove", "delete", "clear", "hide", "focus", "side by side",
        "split", "column", "columns", "row", "rows", "summary card", "interactive", "widget",
    ];
    if VISUAL_KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return true;
    }
    if has_board && words.len() >= 4 {
        const EDIT_VERBS: &[&str] = &[
            "add", "change", "update", "make", "put", "move", "swap", "replace", "turn", "keep",
            "drop", "rename", "color", "sort", "filter", "group",
        ];
        if EDIT_VERBS.iter().any(|v| words.iter().any(|w| w.trim_matches(|c: char| !c.is_alphanumeric()) == *v)) {
            return true;
        }
    }
    false
}

fn call_visual_model(
    providers: &[ui_settings::Provider],
    intent: &VisualIntent,
    board_summary: &Value,
    cancel: &AtomicBool,
) -> io::Result<Option<Value>> {
    if providers.is_empty() || cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    // Use up to 2 fastest configured providers for low-latency visual mutation.
    let subset: Vec<ui_settings::Provider> = providers.iter().take(2).cloned().collect();
    let model = crate::ui_credentials::model(subset)?;
    let system = concat!(
        "You are Kageha's silent Visual Brain running in parallel with Live voice. ",
        "Given the user's latest spoken/typed direction, optional pointed canvas block, and current Canvas summary, ",
        "output ONLY one raw JSON object (no markdown, no explanation):\n",
        "- If no visual Canvas update is helpful right now, output: {\"noop\":true}\n",
        "- Otherwise output a valid Kageha `canvas` payload with keys: ",
        "{\"action\":\"upsert\"|\"patch\"|\"remove\"|\"clear\"|\"focus\", \"panel\":{\"open\":true}, ",
        "\"layout\"?:{\"mode\":\"bento\"|\"stack\"|\"grid\"|\"stage\",\"gap\"?:\"sm\"|\"md\"|\"lg\",\"density\"?:\"comfortable\"|\"compact\"}, ",
        "\"blocks\"?:[{\"id\":\"stable_snake_id\",\"type\":\"markdown\"|\"kpi\"|\"table\"|\"chart\"|\"code\"|\"callout\"|\"actions\"|\"html\"|\"controls\",",
        "\"title\"?:...,\"subtitle\"?:...,\"size\"?:\"xs\"|\"sm\"|\"md\"|\"lg\"|\"xl\"|\"full\",\"tone\"?:\"neutral\"|\"accent\"|\"success\"|\"warning\"|\"danger\",",
        "\"emphasis\"?:\"hero\"|\"normal\"|\"subtle\",\"data\":{...}}], \"ids\"?:[...]}.\n",
        "Rules: prefer `patch` or `upsert` preserving existing block ids. ",
        "If `selected_block` is provided and the user says 'this'/'it', target that block's id. ",
        "Never include untrusted claims or fabricated numbers unless clearly labeled as placeholder/example. Keep JSON compact."
    );
    let user_payload = json!({
        "transcript": intent.transcript,
        "selected_block": intent.selected_block.as_ref().map(|s| json!({
            "block_id": s.block_id,
            "title": s.title,
            "surface_id": s.surface_id,
        })),
        "recent": intent.recent,
        "current_board": board_summary,
    });
    let req = ModelRequest {
        messages: vec![
            json!({"role": "system", "content": system}),
            json!({"role": "user", "content": user_payload.to_string()}),
        ],
        tools: vec![],
        role: Role::Executor,
    };
    let control = Control {
        cancelled: cancel,
        deadline: Some(Instant::now() + VISUAL_MODEL_TIMEOUT),
    };
    let reply = model.complete(req, &control)?;
    let text = extract_text(&reply.content);
    parse_visual_patch(&text)
}

fn extract_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = content.as_array() {
        return arr
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
}

pub(crate) fn parse_visual_patch(raw: &str) -> io::Result<Option<Value>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let cleaned = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim().strip_suffix("```").unwrap_or(s).trim())
        .unwrap_or(trimmed);
    let candidate = if cleaned.starts_with('{') {
        cleaned
    } else if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if end > start { &cleaned[start..=end] } else { return Ok(None); }
    } else {
        return Ok(None);
    };
    let parsed: Value = serde_json::from_str(candidate)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if parsed["noop"] == true {
        return Ok(None);
    }
    if parsed["action"].as_str().is_none() {
        return Ok(None);
    }
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audited_session_tests::{Fixture, CHAT};
    use std::sync::Barrier;

    #[test]
    fn gating_skips_acks_and_triggers_on_visual_or_pointed_edits() {
        assert!(!should_visualize("okay", false, false));
        assert!(!should_visualize("thanks!", true, false));
        assert!(should_visualize("compare Q3 and Q4 in a table", false, false));
        assert!(should_visualize("make this smaller", true, true));
        assert!(should_visualize("add another column for margin", true, false));
        assert!(!should_visualize("what time is it", false, false));
    }

    #[test]
    fn parse_visual_patch_handles_fences_and_noop() {
        assert_eq!(parse_visual_patch("{\"noop\":true}").unwrap(), None);
        let parsed = parse_visual_patch("```json\n{\"action\":\"clear\"}\n```").unwrap();
        assert_eq!(parsed, Some(json!({"action": "clear"})));
    }

    #[test]
    fn newer_direction_supersedes_slow_generation_and_preserves_latest_canvas() {
        let f = Fixture::new();
        let (tx, mut rx) = mpsc::channel(32);
        let entered_gen1 = Arc::new(Barrier::new(2));
        let release_gen1 = Arc::new(Barrier::new(2));
        let entered_bg = Arc::clone(&entered_gen1);
        let release_bg = Arc::clone(&release_gen1);

        let runner: VisualRunner = Arc::new(move |intent, _board, cancel| {
            if intent.generation == 1 {
                entered_bg.wait();
                release_bg.wait();
                // Even if gen 1 ignores cancel and returns a late patch, it must be rejected.
                let _ = cancel.load(Ordering::Acquire);
                return Ok(Some(json!({
                    "action": "upsert",
                    "blocks": [{"id": "stale_card", "type": "markdown", "title": "Stale", "data": {"text": "old"}}]
                })));
            }
            Ok(Some(json!({
                "action": "upsert",
                "blocks": [{"id": "fresh_card", "type": "markdown", "title": "Fresh", "data": {"text": "new"}}]
            })))
        });

        let worker = VisualWorker::spawn_with_runner(
            f.db.clone(),
            CHAT.to_owned(),
            "live-turn-1".to_owned(),
            tx,
            runner,
        );
        let recent = VecDeque::new();
        assert_eq!(worker.submit("show a comparison table", None, &recent), Some(1));
        entered_gen1.wait();
        // Submit newer direction while gen 1 is blocked (must not block caller!)
        assert_eq!(worker.submit("draw a fresh dashboard card", None, &recent), Some(2));
        release_gen1.wait();

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_ready_gen2 = false;
        while Instant::now() < deadline {
            if let Ok((_, bytes)) = rx.try_recv() {
                let ev: Value = serde_json::from_slice(&bytes).unwrap();
                if ev["visual"] == "ready" && ev["generation"] == 2 {
                    saw_ready_gen2 = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_ready_gen2, "expected generation 2 ready event");

        let conn = f.db.lock().unwrap();
        let board = ui_canvas::stored(&conn, CHAT).unwrap();
        let ids: Vec<_> = board["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["fresh_card"]);
        worker.shutdown();
    }

    #[test]
    fn concurrent_board_edit_blocks_stale_visual_overwrite() {
        let f = Fixture::new();
        let (tx, mut rx) = mpsc::channel(32);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let entered_bg = Arc::clone(&entered);
        let release_bg = Arc::clone(&release);

        let runner: VisualRunner = Arc::new(move |_intent, _board, _cancel| {
            entered_bg.wait();
            release_bg.wait();
            Ok(Some(json!({
                "action": "upsert",
                "blocks": [{"id": "late_visual", "type": "markdown", "data": {"text": "should not overwrite"}}]
            })))
        });

        let worker = VisualWorker::spawn_with_runner(
            f.db.clone(),
            CHAT.to_owned(),
            "live-turn-2".to_owned(),
            tx,
            runner,
        );
        let recent = VecDeque::new();
        worker.submit("show metrics chart", None, &recent);
        entered.wait();

        // Simulate concurrent board update while visual worker was computing.
        ui_canvas::apply(
            &f.db,
            CHAT,
            "live-turn-2",
            &json!({
                "action": "upsert",
                "blocks": [{"id": "user_card", "type": "markdown", "data": {"text": "kept"}}]
            }),
        )
        .unwrap();
        release.wait();

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_stale = false;
        while Instant::now() < deadline {
            if let Ok((_, bytes)) = rx.try_recv() {
                let ev: Value = serde_json::from_slice(&bytes).unwrap();
                if ev["stale"] == true {
                    saw_stale = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_stale, "expected stale visual patch to be skipped");

        let conn = f.db.lock().unwrap();
        let board = ui_canvas::stored(&conn, CHAT).unwrap();
        let ids: Vec<_> = board["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["user_card"]);
        worker.shutdown();
    }
}
