//! Translate the existing browser-panel API into standalone browser RPCs.
use crate::{
    browser_client::{self, Client},
    server,
    webui::Database,
};
use kageha_runtime::lifecycle::RunStore;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use crate::http::{Header, Method, Request, Response, WsConnection};

fn database(db: &Database) -> io::Result<std::sync::MutexGuard<'_, Connection>> {
    db.lock().map_err(|_| io::Error::other("database unavailable"))
}

static PANEL_CLIENTS: OnceLock<Mutex<HashMap<(String, String, String), Client>>> = OnceLock::new();
static SELECTION_CACHE: OnceLock<Mutex<HashMap<(String, String), Value>>> = OnceLock::new();
fn state_dir_key() -> String {
    std::env::var("KAGEHA_BROWSER_STATE_DIR").unwrap_or_default()
}

fn cache_selection(chat: &str, selection: &Value) {
    let key = (state_dir_key(), chat.to_owned());
    if let Ok(mut cache) = SELECTION_CACHE.get_or_init(Default::default).lock() {
        if cache.len() > 128 {
            cache.clear();
        }
        cache.insert(key, selection.clone());
    }
}

fn cached_selection(chat: &str, binding_id: Option<&str>) -> Option<Value> {
    let binding = binding_id?;
    let key = (state_dir_key(), chat.to_owned());
    let cache = SELECTION_CACHE.get_or_init(Default::default).lock().ok()?;
    cache
        .get(&key)
        .filter(|value| value["binding_id"].as_str() == Some(binding))
        .cloned()
}

pub(crate) fn invalidate_selection_cache(chat: &str) {
    let key = (state_dir_key(), chat.to_owned());
    if let Ok(mut cache) = SELECTION_CACHE.get_or_init(Default::default).lock() {
        cache.remove(&key);
    }
}

fn take_pooled_client(chat: &str, actor: &str) -> Option<Client> {
    let key = (state_dir_key(), chat.to_owned(), actor.to_owned());
    PANEL_CLIENTS
        .get_or_init(Default::default)
        .lock()
        .ok()?
        .remove(&key)
}

fn return_pooled_client(chat: &str, actor: &str, client: Client) {
    let key = (state_dir_key(), chat.to_owned(), actor.to_owned());
    if let Ok(mut pool) = PANEL_CLIENTS.get_or_init(Default::default).lock() {
        if pool.len() > 32 {
            pool.clear();
        }
        pool.insert(key, client);
    }
}

fn browser_error_code(error: &io::Error) -> Option<String> {
    serde_json::from_str::<Value>(&error.to_string())
        .ok()
        .and_then(|detail| detail["error_code"].as_str().map(str::to_owned))
}

fn is_binding_changed(error: &io::Error) -> bool {
    matches!(
        browser_error_code(error).as_deref(),
        Some("browser_binding_changed" | "browser_not_launched" | "target_not_owned" | "cdp_unavailable")
    ) || error.to_string().contains("browser frame binding changed")
}

type HandoffWaitSlot = Arc<(Mutex<Option<(String, Option<Value>)>>, Condvar)>;

fn handoff_waiters() -> &'static Mutex<HashMap<String, HandoffWaitSlot>> {
    static WAITERS: OnceLock<Mutex<HashMap<String, HandoffWaitSlot>>> = OnceLock::new();
    WAITERS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) struct HandoffWaitGuard(String);
impl Drop for HandoffWaitGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = handoff_waiters().lock() {
            map.remove(&self.0);
        }
    }
}

pub(crate) fn register_handoff_waiter(id: &str) -> (HandoffWaitSlot, HandoffWaitGuard) {
    let slot: HandoffWaitSlot = Arc::new((Mutex::new(None), Condvar::new()));
    if let Ok(mut map) = handoff_waiters().lock() {
        map.insert(id.to_owned(), Arc::clone(&slot));
    }
    (slot, HandoffWaitGuard(id.to_owned()))
}

pub(crate) fn has_live_handoff_waiter(id: &str) -> bool {
    handoff_waiters().lock().is_ok_and(|map| map.contains_key(id))
}

pub(crate) fn notify_handoff_waiter(id: &str, state: &str, generation: Option<Value>) -> bool {
    let Some(slot) = handoff_waiters().lock().ok().and_then(|map| map.get(id).cloned()) else {
        return false;
    };
    let Ok(mut guard) = slot.0.lock() else { return false };
    *guard = Some((state.to_owned(), generation));
    slot.1.notify_all();
    true
}

pub(crate) fn wait_for_handoff(
    db: &Database,
    chat: &str,
    id: &str,
    cancel: &AtomicBool,
    timeout: Duration,
) -> io::Result<Option<(String, Option<Value>)>> {
    let (slot, _guard) = register_handoff_waiter(id);
    // Check DB after registering waiter to prevent any missed wakeup race.
    {
        let connection = database(db)?;
        let existing: Option<(String, Option<String>)> = connection
            .query_row(
                "SELECT state, generation FROM ui_browser_handoffs WHERE chat=? AND id=?",
                params![chat, id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(io::Error::other)?;
        if let Some((state, generation)) = existing {
            if matches!(state.as_str(), "returned" | "deferred") {
                let gen_val = generation.and_then(|g| serde_json::from_str::<Value>(&g).ok());
                return Ok(Some((state, gen_val)));
            }
        }
    }
    let deadline = Instant::now() + timeout;
    let mut last_poll = Instant::now();
    kageha_core::contracts::request_budget::waiting(|| {
        let mut guard = slot.0.lock().map_err(|_| io::Error::other("Handoff wait lock poisoned"))?;
        loop {
            if let Some(outcome) = guard.take() {
                return Ok(Some(outcome));
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            (guard, _) = slot
                .1
                .wait_timeout(guard, remaining.min(Duration::from_millis(200)))
                .map_err(|_| io::Error::other("Handoff wait failed"))?;
            if guard.is_none() && last_poll.elapsed() >= Duration::from_secs(1) {
                last_poll = Instant::now();
                drop(guard);
                // Re-check DB in case state transitioned or an active user lease expired while waiting.
                let polled = (|| -> io::Result<Option<(String, Option<Value>)>> {
                    let connection = database(db)?;
                    let row: Option<(String, Option<String>)> = connection
                        .query_row(
                            "SELECT state, generation FROM ui_browser_handoffs WHERE chat=? AND id=?",
                            params![chat, id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_err(io::Error::other)?;
                    let Some((state, generation)) = row else {
                        return Ok(None);
                    };
                    if matches!(state.as_str(), "returned" | "deferred") {
                        let gen_val = generation.and_then(|g| serde_json::from_str::<Value>(&g).ok());
                        return Ok(Some((state, gen_val)));
                    }
                    if state == "taken" {
                        let user_still_holds = control_record(&connection, chat)?.is_some_and(
                            |(_, owner, _, expires)| owner == "user" && expires > browser_client::milliseconds(),
                        );
                        if !user_still_holds {
                            let _ = connection.execute(
                                "UPDATE ui_browser_handoffs SET state='returned' WHERE chat=? AND id=? AND state='taken'",
                                params![chat, id],
                            );
                            let gen_val = generation.and_then(|g| serde_json::from_str::<Value>(&g).ok());
                            return Ok(Some(("returned".to_owned(), gen_val)));
                        }
                    }
                    Ok(None)
                })()?;
                if let Some(outcome) = polled {
                    return Ok(Some(outcome));
                }
                guard = slot.0.lock().map_err(|_| io::Error::other("Handoff wait lock poisoned"))?;
            }
        }
    })
}


pub(crate) fn initialize(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS ui_browser_control(chat_id TEXT PRIMARY KEY,
        epoch TEXT NOT NULL,owner TEXT NOT NULL,authority TEXT NOT NULL,expires_ms INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS ui_browser_preview(chat_id TEXT PRIMARY KEY,
        binding_id TEXT NOT NULL,painted_ms INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS ui_browser_handoffs(
            chat TEXT NOT NULL, turn TEXT NOT NULL, call_id TEXT NOT NULL, id TEXT NOT NULL UNIQUE,
            target TEXT NOT NULL, state TEXT NOT NULL, generation TEXT,
            PRIMARY KEY(chat,turn,call_id));")
}

// Browser and tab identity survive a daemon reconnect to the same private
// renderer. The browser-control lease separately fences service epochs.
pub(crate) fn handoff_target(selection: &Value) -> Value {
    json!({"browser":selection["browser_id"],"profile":selection["profile"],
        "tab":selection["target_id"]})
}

pub(crate) fn pending_handoff(db: &Database, chat: &str) -> io::Result<Option<Value>> {
    pending_handoff_for(db, chat, HandoffLookup::Any)
}

pub(crate) fn pending_handoff_for_tab(db: &Database, chat: &str, tab_handle: Option<&str>) -> io::Result<Option<Value>> {
    let connection = database(db)?;
    let open = open_handoffs(&connection, chat)?;
    if let Some(tid) = tab_handle.filter(|s| !s.is_empty()) {
        return Ok(open.into_iter().find(|h| h["tab_handle"].as_str() == Some(tid)));
    }
    Ok(open.into_iter().next())
}

pub(crate) fn tab_handoff(db: &Database, chat: &str, selection: &Value) -> io::Result<Option<Value>> {
    pending_handoff_for(db, chat, HandoffLookup::Tab(handoff_target(selection).to_string()))
}

enum HandoffLookup<'a> {
    Any,
    Tab(String),
    Id(&'a str),
    Taken(&'a Value),
}

fn pending_handoff_for(db: &Database, chat: &str, lookup: HandoffLookup<'_>) -> io::Result<Option<Value>> {
    let connection = database(db)?;
    find_pending_handoff(&connection, chat, None, lookup)
}

pub(crate) fn pending_handoff_in(connection: &rusqlite::Connection, chat: &str, identity: Option<String>, turn: Option<&str>) -> io::Result<Option<Value>> {
    find_pending_handoff(connection, chat, turn, identity.map_or(HandoffLookup::Any, HandoffLookup::Tab))
}

fn find_pending_handoff(connection: &rusqlite::Connection, chat: &str, turn: Option<&str>, lookup: HandoffLookup<'_>) -> io::Result<Option<Value>> {
    let (identity, id, generation) = match lookup {
        HandoffLookup::Any => (None, None, None),
        HandoffLookup::Tab(identity) => (Some(identity), None, None),
        HandoffLookup::Id(id) => (None, Some(id), None),
        HandoffLookup::Taken(generation) => (None, None, Some(generation.to_string())),
    };
    let rows = connection.prepare(
        "SELECT turn,id,target,state FROM ui_browser_handoffs
         WHERE chat=? AND state IN ('waiting','taken')
         AND (?2 IS NULL OR json_extract(target,'$.identity')=?2)
         AND (?3 IS NULL OR turn=?3)
         AND (?4 IS NULL OR id=?4)
         AND (?5 IS NULL OR (state='taken' AND generation=?5))
         ORDER BY COALESCE(json_extract(target,'$.kind'),'') IN ('session','verification'),rowid DESC"
    ).map_err(io::Error::other)?.query_map(params![chat,identity,turn,id,generation], |row| {
        Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?,
            row.get::<_,String>(2)?, row.get::<_,String>(3)?))
    }).map_err(io::Error::other)?.collect::<Result<Vec<_>,_>>().map_err(io::Error::other)?;
    for (turn,id,target,state) in rows {
        if let Some(handoff) = open_handoff_view(connection, chat, turn, id, &target, state)? {
            return Ok(Some(handoff));
        }
    }
    Ok(None)
}

/// A handoff the person can still act on: one for website access, or one of
/// a turn that is still running.
fn open_handoff_view(connection: &rusqlite::Connection, chat: &str, turn: String, id: String, target: &str, state: String)
    -> io::Result<Option<Value>> {
    let target: Value = serde_json::from_str(target)?;
    if !persistent_access_handoff(&target)
        && !crate::ui_questions::active(connection, chat, &turn).map_err(io::Error::other)? {
        return Ok(None);
    }
    let application_label = if target["kind"] == "verification" {
        target["application_label"].as_str().map(str::to_owned)
    } else {
        None
    };
    Ok(Some(json!({"id":id,"turn_id":turn,"target":target["identity"],"state":state,
        "application_label":application_label,
        "kind":target["kind"],"tab_handle":target["identity"]["tab"],
        "reason":target["reason"],"field":target["field"],"opened_at":target["opened_at"],
        "outcome_id":target["outcome_id"],"request_id":target["request_id"]})))
}

/// Every handoff in this chat that is waiting for the person, newest first.
pub(crate) fn open_handoffs(connection: &rusqlite::Connection, chat: &str) -> io::Result<Vec<Value>> {
    let rows = connection.prepare(
        "SELECT turn,id,target,state FROM ui_browser_handoffs
         WHERE chat=? AND state IN ('waiting','taken') ORDER BY rowid DESC"
    ).map_err(io::Error::other)?.query_map([chat], |row| {
        Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?,
            row.get::<_,String>(2)?, row.get::<_,String>(3)?))
    }).map_err(io::Error::other)?.collect::<Result<Vec<_>,_>>().map_err(io::Error::other)?;
    let mut open = Vec::new();
    for (turn,id,target,state) in rows {
        open.extend(open_handoff_view(connection, chat, turn, id, &target, state)?);
    }
    Ok(open)
}

/// The code in a person's reply, when the reply is just a one-time code:
/// "482913", "Code: 482913" or "the code is 482913", on the first line.
pub(crate) fn reply_code(message: &str) -> Option<String> {
    let line = message.lines().map(str::trim).find(|line| !line.is_empty())?;
    let lower = line.to_ascii_lowercase();
    let rest = ["the code is", "verification code:", "verification code", "code is", "code:", "code"]
        .iter().find_map(|prefix| lower.strip_prefix(prefix).map(|_| &line[prefix.len()..]))
        .unwrap_or(line).trim().trim_end_matches('.');
    // Spaced or dashed groups ("482 913") are digits only, so words never pass.
    let grouped = rest.contains([' ', '-']);
    let compact: String = rest.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    ((4..=12).contains(&compact.len()) && compact.chars().any(|c| c.is_ascii_digit())
        && compact.chars().all(|c| if grouped { c.is_ascii_digit() } else { c.is_ascii_alphanumeric() }))
        .then_some(compact)
}

/// Type a code the person sent into the waiting verification tab, as that
/// person: the host types it under the person's control, and the model never
/// sees the code. Returns `None` when no verification is waiting, otherwise
/// whether all code-entry commands were dispatched. Page state is observed separately.
pub(crate) fn enter_reply_code(db: &Database, chat: &str, code: &str) -> io::Result<Option<bool>> {
    let handoff = {
        let connection = database(db)?;
        let mut verifications = open_handoffs(&connection, chat)?.into_iter()
            .filter(|item| item["kind"] == "verification");
        let Some(handoff) = verifications.next() else { return Ok(None) };
        if handoff["state"] != "waiting" || verifications.next().is_some() {
            return Err(io::Error::other("Enter the code on the original verification tab"));
        }
        handoff
    };
    let (mut client, authority) = claim(db, chat, "user", true)?;
    let finish = |entered: bool, client: &mut Client| -> io::Result<Option<bool>> {
        if entered {
            mark_handoff_returned(db, chat, &handoff, &authority["generation"])?;
        } else {
            database(db)?.execute(
                "UPDATE ui_browser_handoffs SET state='waiting',generation=NULL WHERE chat=? AND id=? AND state='taken'",
                params![chat, handoff["id"].as_str()]).map_err(io::Error::other)?;
        }
        let _ = client.call("release_control", json!({}), Some(&authority));
        Ok(Some(entered))
    };
    let mut selected = client.selection()?;
    if handoff["target"] != handoff_target(&selected) {
        let _ = client.call("select_tab", json!({"binding_id":selected["binding_id"],"browser_id":selected["browser_id"],
            "target_id":handoff["tab_handle"]}), Some(&authority));
        selected = client.selection()?;
        if handoff["target"] != handoff_target(&selected) {
            return finish(false, &mut client);
        }
    }
    mark_handoff_taken(db, chat, &handoff, &authority)?;
    // One character at a time, so split one-box-per-character fields advance.
    let commands = std::iter::once(json!({"action":"focus_code"}))
        .chain(code.chars().map(|c| json!({"action":"type","text":c.to_string()})))
        .chain(std::iter::once(json!({"action":"press","key":"Enter"})));
    for command in commands {
        let params = panel_input_params(db, chat, &selected, &authority, command)?;
        if client.call("panel_action", params, Some(&authority)).is_err() {
            return finish(false, &mut client);
        }
    }
    finish(true, &mut client)
}

fn persistent_access_handoff(handoff: &Value) -> bool {
    matches!(handoff["kind"].as_str(), Some("session" | "verification"))
}

/// Hand the selected tab to its owner. The turn parks on the handoff and the
/// task resumes when control is returned (`prepare_input_resume`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_handoff(db: &Database, chat: &str, turn: &str, selection: &Value, kind: &str, label: &str,
    outcome: Option<&str>, request: Option<&str>,
) -> io::Result<Value> {
    let root = crate::ui_persistence::scope(db, turn)?;
    let identity = handoff_target(selection);
    let key = format!("{kind}:{identity}");
    let mut record = json!({"kind":kind,"identity":identity,"offered_turn":turn,"reason":label,
        "opened_at":crate::webui::now()});
    if let Some(outcome) = outcome { record["outcome_id"] = json!(outcome); }
    if let Some(request) = request { record["request_id"] = json!(request); }
    let mut connection = database(db)?;
    let transaction = connection.transaction().map_err(io::Error::other)?;
    let active_user_gen: Option<String> = if selection["background_tab"] == true {
        None
    } else {
        control_record(&transaction, chat)?
            .filter(|(_, owner, _, expires)| owner == "user" && *expires > browser_client::milliseconds())
            .and_then(|(_, _, auth, _)| serde_json::from_str::<Value>(&auth).ok())
            .and_then(|auth| auth.get("generation").cloned())
            .filter(|g| !g.is_null())
            .map(|g| g.to_string())
    };
    let initial_state = if active_user_gen.is_some() { "taken" } else { "waiting" };
    let mut offered = transaction.execute(
        "INSERT OR IGNORE INTO ui_browser_handoffs(chat,turn,call_id,id,target,state,generation) VALUES (?,?,?,?,?,?,?)",
        params![chat, root, key, uuid::Uuid::new_v4().simple().to_string(), record.to_string(), initial_state, active_user_gen],
    ).map_err(io::Error::other)? != 0;
    if !offered {
        // Return checks that the access gate is gone. A later gate can
        // therefore open a new handoff even on the same single-page document.
        offered = transaction.execute(
            "UPDATE ui_browser_handoffs SET state=?,generation=?,target=?
             WHERE chat=? AND turn=? AND call_id=? AND (state='returned'
               OR (state='deferred' AND COALESCE(json_extract(target,'$.offered_turn'),ui_browser_handoffs.turn)<>?))",
            params![initial_state, active_user_gen, record.to_string(), chat, root, key, turn],
        ).map_err(io::Error::other)? != 0;
        if !offered {
            if let Some(ref user_gen) = active_user_gen {
                // Attach an already-open handoff to the user's active control lease so Hand Back wakes it.
                let _ = transaction.execute(
                    "UPDATE ui_browser_handoffs SET state='taken',generation=?,target=?
                     WHERE chat=? AND turn=? AND call_id=? AND state IN ('waiting','taken')",
                    params![user_gen, record.to_string(), chat, root, key],
                );
            }
        }
    }
    let (id, state, target): (String, String, String) = transaction.query_row(
        "SELECT id,state,target FROM ui_browser_handoffs WHERE chat=? AND turn=? AND call_id=?",
        params![chat, root, key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).map_err(io::Error::other)?;
    let target: Value = serde_json::from_str(&target)?;
    if offered {
        crate::webui::insert_event(&transaction, chat, turn, "event", json!({
            "kind":"browser_manual_handoff","label":label,
            "payload":{"handoff_id":id,"kind":kind,"tab_handle":identity["tab"]},
        })).map_err(io::Error::other)?;
    }
    transaction.commit().map_err(io::Error::other)?;
    if offered { crate::ui_session_events::notify(); }
    Ok(json!({"id":id,"state":state,"kind":kind,"offered":offered,"tab_handle":identity["tab"],
        "outcome_id":target["outcome_id"],"request_id":target["request_id"]}))
}


fn mark_handoff_taken(db: &Database, chat: &str, handoff: &Value, authority: &Value) -> io::Result<()> {
    let updated = database(db)?.execute(
        "UPDATE ui_browser_handoffs SET state='taken',generation=?
         WHERE chat=? AND id=? AND state IN ('waiting','taken')",
        params![authority["generation"].to_string(),chat,handoff["id"].as_str()],
    ).map_err(io::Error::other)?;
    if updated != 1 {
        return Err(io::Error::other("Browser handoff changed"));
    }
    crate::ui_session_events::notify();
    Ok(())
}

fn mark_handoff_returned(db: &Database, chat: &str, handoff: &Value, generation: &Value) -> io::Result<()> {
    let handoff_id = handoff["id"].as_str().unwrap_or("");
    let live_waiting = !handoff_id.is_empty() && has_live_handoff_waiter(handoff_id);
    let mut connection = database(db)?;
    let transaction = connection.transaction().map_err(io::Error::other)?;
    let returned = if !generation.is_null() {
        let exact = transaction.execute(
            "UPDATE ui_browser_handoffs SET state='returned'
             WHERE chat=? AND id=? AND state='taken' AND generation=?",
            params![chat, handoff["id"].as_str(), generation.to_string()],
        ).map_err(io::Error::other)?;
        if exact == 1 {
            1
        } else {
            // Also resolve a waiting handoff when the user returns control on the same tab/chat.
            transaction.execute(
                "UPDATE ui_browser_handoffs SET state='returned', generation=?
                 WHERE chat=? AND id=? AND state='waiting'",
                params![generation.to_string(), chat, handoff["id"].as_str()],
            ).map_err(io::Error::other)?
        }
    } else {
        transaction.execute(
            "UPDATE ui_browser_handoffs SET state='returned'
             WHERE chat=? AND id=? AND state IN ('waiting','taken')",
            params![chat, handoff["id"].as_str()],
        ).map_err(io::Error::other)?
    };
    if returned != 1 {
        return Err(io::Error::other("Browser handoff changed"));
    }
    if persistent_access_handoff(handoff) && !live_waiting {
        crate::ui_job_controls::prepare_input_resume(&transaction, chat)?;
    }
    transaction.commit().map_err(io::Error::other)?;
    drop(connection);
    if !handoff_id.is_empty() {
        notify_handoff_waiter(handoff_id, "returned", Some(generation.clone()));
    }
    crate::ui_session_events::notify();
    Ok(())
}

pub(crate) fn defer_open_handoffs(connection: &rusqlite::Connection, chat: &str, turn: Option<&str>) -> io::Result<Vec<String>> {
    connection
        .prepare(
            "UPDATE ui_browser_handoffs SET state='deferred'
             WHERE chat=?1 AND state IN ('waiting','taken')
               AND (?2 IS NULL OR turn=?2 OR json_extract(target,'$.offered_turn')=?2)
             RETURNING id",
        )
        .map_err(io::Error::other)?
        .query_map(params![chat, turn], |row| row.get(0))
        .map_err(io::Error::other)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)
}

pub(crate) fn wake_deferred_handoffs(ids: &[String]) {
    for id in ids { notify_handoff_waiter(id, "deferred", None); }
}

/// Binding recovery for a chat whose selected profile has no running browser (first use,
/// or after the browser service restarted): relaunches the selected managed profile with
/// `switch_profile`, which reopens it with its saved state. Sends no page input. Returns
/// the new selection, or `None` when a browser is already running. A signed-in personal
/// profile can only be reconnected by the user in the browser panel.
pub(crate) fn reopen_profile(client: &mut Client, selection: &Value) -> io::Result<Option<Value>> {
    if !selection["browser_id"].as_str().unwrap_or("").is_empty() {
        return Ok(None);
    }
    let profile = selection["profile"].as_str().unwrap_or("private");
    if profile != "private" {
        return Err(io::Error::other(
            "The selected signed-in profile is disconnected. Ask the user to reconnect it in the browser panel; do not substitute a private profile.",
        ));
    }
    client.call(
        "switch_profile",
        json!({"profile":profile,"binding_id":selection["binding_id"]}),
        None,
    )?;
    client.selection().map(Some)
}

/// `open_tab` needs a connected browser. Without one the daemon can only answer
/// `invalid_params`, which gives the agent nothing to act on and invites retries.
pub(crate) fn require_connected(selection: &Value) -> io::Result<()> {
    if selection["browser_id"].as_str().is_some_and(|id| !id.is_empty()) {
        return Ok(());
    }
    let profile = selection["profile"].as_str().unwrap_or("private");
    // A signed-in profile can only be reconnected by the user in the Browser panel.
    let (code, summary) = if matches!(profile, "chrome" | "comet") {
        ("browser_profile_disconnected", format!("The {profile} browser is not connected, so no page was opened and nothing was sent. Ask the user to reconnect {profile} in the Browser panel, or switch to mode='private' if signing in is not needed."))
    } else {
        ("browser_not_connected", format!("The {profile} browser is not connected, so no page was opened and nothing was sent. Check browser(action='status') and retry once; if it fails again, tell the user the browser is unavailable."))
    };
    Err(crate::ui_tools::tool_error(io::ErrorKind::Other, code, false, &summary))
}

pub(crate) fn preview_status(db: &Database, chat: &str, selection: &Value) -> io::Result<Value> {
    let painted = database(db)?
        .query_row(
            "SELECT painted_ms FROM ui_browser_preview WHERE chat_id=? AND binding_id=?",
            params![chat, selection["binding_id"].as_str().unwrap_or("")],
            |row| row.get::<_, u64>(0),
        ).optional().map_err(io::Error::other)?;
    Ok(json!({
        "tab_handle": selection["target_id"],
        "binding_id": selection["binding_id"],
        "displayed": painted.is_some_and(|at| browser_client::milliseconds().checked_sub(at).is_some_and(|age| age < 15000)),
    }))
}

pub(crate) fn control(
    db: &Database,
    chat: &str,
    epoch: &str,
) -> io::Result<Option<(String, Value)>> {
    let row=db.lock().map_err(|_|io::Error::other("database unavailable"))?.query_row(
        "SELECT owner,authority FROM ui_browser_control WHERE chat_id=? AND epoch=? AND expires_ms>?",
        params![chat,epoch,browser_client::milliseconds()],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))
        .optional().map_err(io::Error::other)?;
    row.map(|(owner, authority)| Ok((owner, serde_json::from_str(&authority)?)))
        .transpose()
}

pub(crate) fn connect(db: &Database, chat: &str, actor: &str) -> io::Result<Client> {
    connect_with_start(db, chat, actor, actor == "agent")
}

fn connect_with_start(db: &Database, chat: &str, actor: &str, start: bool) -> io::Result<Client> {
    connect_routed(db, chat, actor, start, None).map(|(client, _)| client)
}


fn connect_routed(
    db: &Database,
    chat: &str,
    actor: &str,
    start: bool,
    prepared: Option<Client>,
) -> io::Result<(Client, bool)> {
    let _guard = crate::docker_desktop::lock(chat);
    let remote = crate::ui_remote::selection(db, chat).map_err(|(_, error)| io::Error::other(error))?;
    let hosted = if let Some(session) = crate::linux_session::for_chat(db, chat, &remote, start)? {
        let running = session.running(start, &std::sync::atomic::AtomicBool::new(false))
            .map_err(|_| io::Error::other("Linux Chromium is unavailable. Check the Linux session helper and reconnect."))?;
        crate::machine_io::register_linux(db, chat, &session, &running)?;
        if session.mode == "desktop" {
            let connection = db.lock().map_err(|_|io::Error::other("Database unavailable"))?;
            crate::docker_desktop::remember_display(&connection,chat,&session.key)?;
        }
        true
    } else if !remote.is_null() {
        return Err(io::Error::other("Browser control is unavailable on the selected SSH destination"));
    } else { false };
    if let Some(client) = prepared.filter(|client| {
        !hosted && client.workspace_id() == chat
            && std::env::var_os("KAGEHA_BROWSER_STATE_DIR").is_some_and(|root| {
                std::fs::canonicalize(root).is_ok_and(|root| root == client.root)
            })
    }) {
        return Ok((client, true));
    }
    let mut client = Client::connect(chat, actor)?;
    if hosted {
        let selection = client.selection()?;
        if selection["profile"] != "machine" || selection["browser_id"].as_str().is_none_or(str::is_empty) {
            client.call("switch_profile", json!({"profile":"machine","binding_id":selection["binding_id"]}), None)
                .map_err(|error| io::Error::other(format!("Linux Chromium is unavailable. Reconnect the selected environment and retry. {error}")))?;
            invalidate_selection_cache(chat);
        }
    }
    Ok((client, false))
}

pub(crate) fn claim(
    db: &Database,
    chat: &str,
    actor: &str,
    force: bool,
) -> io::Result<(Client, Value)> {
    if actor == "agent"
        && crate::ui_remote::selection(db, chat).map_err(|(_, error)| io::Error::other(error))?.is_null()
    {
        require_managed_target(db, chat)?;
    }
    let client = connect(db, chat, actor)?;
    claim_client(db, chat, actor, force, client)
}

fn control_record(connection: &Connection, chat: &str) -> io::Result<Option<(String, String, String, u64)>> {
    connection.query_row(
        "SELECT epoch,owner,authority,expires_ms FROM ui_browser_control WHERE chat_id=?", [chat],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional().map_err(io::Error::other)
}

fn claim_client(
    db: &Database,
    chat: &str,
    actor: &str,
    force: bool,
    mut client: Client,
) -> io::Result<(Client, Value)> {
    let connection = database(db)?;
    if let Some(user) = crate::docker_desktop::user_driving(&connection, chat).map_err(io::Error::other)? {
        if user != (actor == "user") {
            return Err(io::Error::other("The other driver controls the Linux desktop"));
        }
    }
    let prior = control_record(&connection, chat)?;
    if let Some((epoch, owner, authority, expires)) = prior {
        if epoch == client.epoch && expires > browser_client::milliseconds() && owner != actor {
            if !force {
                if actor == "agent" && owner == "user" {
                    return Err(crate::ui_tools::tool_error(io::ErrorKind::WouldBlock,
                        "browser_user_control", false,
                        "The user took control of the browser. Continue independent work and inspect the original tab after control returns."));
                }
                return Err(io::Error::other("Browser is controlled by another actor"));
            }
            let mut previous = Client::connect(chat, &owner)?;
            previous.call(
                "release_control",
                json!({}),
                Some(&serde_json::from_str::<Value>(&authority)?),
            )?;
        }
    }
    let result = client.call("claim_control", json!({"ttl_ms":60000}), None)?;
    connection.execute("INSERT INTO ui_browser_control(chat_id,epoch,owner,authority,expires_ms) VALUES (?,?,?,?,?)
        ON CONFLICT(chat_id) DO UPDATE SET epoch=excluded.epoch,owner=excluded.owner,authority=excluded.authority,expires_ms=excluded.expires_ms",
        params![chat,client.epoch,actor,result["authority"].to_string(),result["expires_ms"].as_u64()])
        .map_err(io::Error::other)?;
    Ok((client, result["authority"].clone()))
}

fn renew_user_lease(
    db: &Database,
    chat: &str,
    client: &mut Client,
    prior_authority: &Value,
) -> io::Result<Value> {
    let result = client
        .call(
            "claim_control",
            json!({"ttl_ms": 60000, "renew": true}),
            Some(prior_authority),
        )
        .map_err(|_| io::Error::other("Browser control expired"))?;
    let connection = database(db)?;
    connection
        .execute(
            "UPDATE ui_browser_control SET expires_ms=? WHERE chat_id=? AND epoch=? AND owner='user' AND authority=?",
            params![
                result["expires_ms"].as_u64(),
                chat,
                client.epoch,
                prior_authority.to_string(),
            ],
        )
        .map_err(io::Error::other)?;
    Ok(result["authority"].clone())
}

pub(crate) fn release(db: &Database, chat: &str, actor: &str, authority: &Value) -> io::Result<()> {
    if let Ok(mut client) = connect(db, chat, actor) {
        let _ = client.call("release_control", json!({}), Some(authority));
    }
    database(db)?
        .execute(
            "DELETE FROM ui_browser_control WHERE chat_id=? AND owner=? AND authority=?",
            params![chat, actor, authority.to_string()],
        )
        .map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn clear_control(connection: &Connection, chat: &str) -> io::Result<()> {
    let owner: Option<(String, String)> = connection.query_row(
        "SELECT owner,authority FROM ui_browser_control WHERE chat_id=?", [chat],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(io::Error::other)?;
    if let Some((owner, authority)) = owner {
        if let (Ok(mut client), Ok(authority)) = (Client::connect(chat, &owner), serde_json::from_str::<Value>(&authority)) {
            let _ = client.call("release_control", json!({}), Some(&authority));
        }
        connection.execute("DELETE FROM ui_browser_control WHERE chat_id=?", [chat]).map_err(io::Error::other)?;
    }
    connection.execute("DELETE FROM ui_browser_preview WHERE chat_id=?", [chat]).map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn machine_user(db: &Database, chat: &str) -> io::Result<Option<bool>> {
    let connection = database(db)?;
    crate::docker_desktop::user_driving(&connection, chat).map_err(io::Error::other)
}

pub(crate) fn release_user_control(connection: &Connection, chat: &str) -> io::Result<()> {
    let prior = control_record(&connection, chat)?;
    if let Some((_epoch, owner, authority, expires)) = prior {
        if owner.as_str() == "user" && expires > browser_client::milliseconds() {
            if let Ok(mut previous) = Client::connect(chat, &owner) {
                if let Ok(auth) = serde_json::from_str::<Value>(&authority) {
                    let _ = previous.call("release_control", json!({}), Some(&auth));
                }
            }
            connection
                .execute(
                    "DELETE FROM ui_browser_control WHERE chat_id=? AND owner='user'",
                    [chat],
                )
                .map_err(io::Error::other)?;
        }
    }
    if let Ok(mut stmt) = connection.prepare(
        "SELECT id FROM ui_browser_handoffs WHERE chat=? AND state IN ('waiting','taken')",
    ) {
        if let Ok(rows) = stmt.query_map([chat], |row| row.get::<_, String>(0)) {
            for id in rows.flatten() {
                notify_handoff_waiter(&id, "deferred", None);
            }
        }
    }
    Ok(())
}

fn base_binding(s: &str) -> &str {
    s.rsplit_once(':').map(|(base, _)| base).unwrap_or(s)
}

fn matches_base(selection: &Value, binding: &str) -> bool {
    let current = selection["binding_id"].as_str().unwrap_or("");
    current == binding || (!current.is_empty() && base_binding(current) == base_binding(binding))
}

fn matches(selection: &Value, binding: &Value) -> io::Result<()> {
    let Some(binding_str) = binding.as_str() else {
        return Err(io::Error::other("browser_binding_changed"));
    };
    if !matches_base(selection, binding_str) {
        return Err(io::Error::other("browser_binding_changed"));
    }
    Ok(())
}

pub(crate) fn view(
    db: &Database,
    chat: &str,
    client: &mut Client,
    selection: Value,
) -> io::Result<Value> {
    let current = control(db, chat, &client.epoch)?;
    let owner = current.as_ref().map(|(owner, _)| owner.as_str());
    let generation = current
        .as_ref()
        .filter(|(owner, _)| owner == "user")
        .map(|(_, authority)| authority["generation"].clone());
    let all_open_handoffs = open_handoffs(&*database(db)?, chat).unwrap_or_default();
    let tabs: Vec<Value> = selection["tabs"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .enumerate()
        .map(|(index, tab)| {
            let tid = tab["target_id"].as_str().unwrap_or("");
            let mut item = json!({
                "index":index,"tabHandle":tab["target_id"],"url":tab["url"],"title":tab["title"],
                "active":tab["target_id"]==selection["target_id"]
            });
            if !tid.is_empty() {
                if let Some(h) = all_open_handoffs.iter().find(|h| h["tab_handle"].as_str() == Some(tid)) {
                    item["handoff"] = json!({"id":h["id"],"state":h["state"],"reason":h["reason"]});
                }
                if let Some(w) = crate::lean_browser::tab_worker_info(chat, tid) {
                    item["worker"] = w;
                }
            }
            item
        })
        .collect();
    let active = tabs
        .iter()
        .find(|tab| tab["active"] == true)
        .cloned()
        .unwrap_or(json!({}));
    let binding = selection["binding_id"].as_str().unwrap_or("");
    let profile = selection["profile"].as_str().unwrap_or("private");
    let profiles = available_profiles(&selection);
    let frame = if active["url"]
        .as_str()
        .is_some_and(|url| !url.is_empty() && url != "about:blank")
    {
        json!({"url":format!("/api/sessions/{chat}/browser/frame?binding={binding}"),"bindingId":binding,
            "version":browser_client::milliseconds()})
    } else {
        Value::Null
    };
    let browser_sessions:Vec<Value>=selection["profiles"].as_array().unwrap_or(&Vec::new()).iter().map(|item|json!({
        "id":item["name"],"backend":"rust","mode":if item["name"].as_str().is_some_and(is_owned_profile) {"private"}else{"personal"},
        "connected":item["connected"],"selected":item["selected"],"title":item["name"]
    })).collect();
    let layout = if selection["layout"].is_object() {
        json!({"mode":"panel","width":selection["layout"]["width"],"height":selection["layout"]["height"]})
    } else {
        json!({"mode":"native"})
    };
    let decision_route = Value::Null;
    let connected = selection["browser_id"].as_str().is_some_and(|id| !id.is_empty());
    let taken_handoff = match generation.as_ref() {
        Some(generation) => pending_handoff_for(db, chat, HandoffLookup::Taken(generation))?,
        None => None,
    };
    let handoff = match taken_handoff {
        Some(handoff) => Some(handoff),
        None if connected => tab_handoff(db, chat, &selection)?,
        None => pending_handoff(db, chat)?,
    }.map(|handoff| {
        let matches = handoff["target"] == handoff_target(&selection);
        let ready = matches && preview_status(db, chat, &selection)
            .is_ok_and(|status| status["displayed"] == true);
        json!({"id":handoff["id"],"tabHandle":handoff["target"]["tab"],"ready":ready,
            "kind":handoff["kind"],"field":handoff["field"],"reason":handoff["reason"],
            "applicationLabel":handoff["application_label"],
            "state":if matches {handoff["state"].as_str().unwrap_or("waiting")} else {"reconnect"}})
    });
    let discovered = browser_client::profiles::discover_all();
    let discovered_json: Vec<Value> = discovered.iter().map(|b| b.to_json()).collect();
    let is_owned = is_owned_profile(profile);
    let is_external_cdp = is_external_profile(profile);
    let saved_lean = crate::lean_browser::saved_mode(db, chat);
    let external_jxa = saved_lean
        .as_ref()
        .filter(|v| v["transport"] == "applescript")
        .cloned();
    let is_external_jxa = external_jxa.is_some();
    let (selected_profile_out, url_out, title_out, tabs_out, connected_out, external_preview_url) =
        if let Some(jxa) = external_jxa {
            let mode = jxa["mode"].as_str().unwrap_or(profile).to_owned();
            let url = jxa["url"].as_str().unwrap_or("").to_owned();
            let title = jxa["title"].as_str().unwrap_or("").to_owned();
            let jxa_tabs: Vec<Value> = jxa["tabs"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(i, t)| {
                    json!({
                        "index": i,
                        "tabHandle": t["tab_handle"],
                        "url": t["url"].as_str().unwrap_or(""),
                        "title": t["title"].as_str().unwrap_or(""),
                        "active": t["active"] == true,
                    })
                })
                .collect();
            let preview_url = jxa["screenshot_path"]
                .as_str()
                .filter(|p| !p.is_empty())
                .map(|p| format!("/api/sessions/{chat}/files/{p}"));
            (mode, url, title, jxa_tabs, true, preview_url)
        } else {
            (
                profile.to_owned(),
                active["url"].as_str().unwrap_or("").to_owned(),
                active["title"].as_str().unwrap_or("").to_owned(),
                tabs,
                connected,
                None,
            )
        };
    Ok(
        json!({"sessionId":chat,"bindingId":binding,"revision":selection["revision"],
        "decisionRoute":decision_route,"backend":"rust","selectedBackend":"rust","selectedProfile":selected_profile_out,"availableProfiles":profiles,
        "discoveredBrowsers":discovered_json,"externalPreviewUrl":external_preview_url,
        "externalTransport":if is_external_jxa { json!("applescript") } else { Value::Null },
        "canClaimUserTabs":is_external_cdp,"previewOnly":false,
        "inputStatus":selection["input_status"],"connectionStatus":if connected_out {"connected"}else{"disconnected"},"connected":connected_out,
        "owned":is_owned && !is_external_jxa,"url":url_out,
        "title":title_out,"tabs":tabs_out,
        "loginAccess":if connected_out && (is_external_cdp || is_external_jxa){json!({"status":"active"})}else{Value::Null},
        "lockedBy":if owner==Some("user"){Some("user")}else{owner.map(|_|"agent")},
        "agentLocked":owner.is_some_and(|owner|owner!="user"),"canControl":owner.is_none() || owner==Some("user"),
        "controlGeneration":generation,"viewport":selection["viewport"],"layout":layout,
        "screencast":{"available":!is_external_jxa && !frame.is_null() && !selection["viewport"].is_null()},
        "previewAcknowledgment":true,"manualHandoff":handoff,
        "runtimeRecovery":(selection["private_restore_pending"]==true)
            .then_some("Some tabs from the previous browser session have yet to be verified."),
        "targetIdentity":format!("rust:{}:{}",selection["browser_id"].as_str().unwrap_or(""),selection["target_id"].as_str().unwrap_or("")),
        "frameVersion":browser_client::milliseconds(),"frame":frame,"browserSessions":browser_sessions}),
    )
}

fn is_owned_profile(profile: &str) -> bool {
    matches!(profile, "private" | "machine")
}

fn is_external_profile(profile: &str) -> bool {
    !is_owned_profile(profile) && profile != "headless"
}

fn available_profiles(selection: &Value) -> Vec<String> {
    // Personal profiles are supported choices even when not yet connected.
    // A missing endpoint is explained during attachment rather than hidden.
    if selection["profile"] == "machine" {
        return vec!["machine".to_owned()];
    }
    let mut profiles = vec!["private".to_owned(), "chrome".to_owned(), "comet".to_owned()];
    for browser in browser_client::profiles::discover_all() {
        if !profiles.contains(&browser.id) {
            profiles.push(browser.id);
        }
    }
    profiles
}

/// Configured and locally enabled endpoints are discovered by the host. Model
/// and page content cannot supply an attachment endpoint.
fn personal_endpoint(profile: &str) -> Option<String> {
    let key = match profile {
        "chrome" => Some("KAGEHA_CHROME_CDP_ENDPOINT"),
        "comet" => Some("KAGEHA_COMET_CDP_ENDPOINT"),
        _ => None,
    };
    key.and_then(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .or_else(|| browser_client::profiles::discover().remove(profile))
}

fn personal_profile_unavailable(profile: &str) -> String {
    let (name, setting) = if profile == "chrome" {
        ("Chrome", "KAGEHA_CHROME_CDP_ENDPOINT")
    } else if profile == "comet" {
        ("Comet", "KAGEHA_COMET_CDP_ENDPOINT")
    } else {
        (profile, "KAGEHA_BROWSER_ENDPOINTS")
    };
    format!("Could not attach to {name} over CDP. If {name} showed an \"Allow remote debugging?\" prompt, click Allow and retry; otherwise enable remote debugging in {name} (chrome://inspect/#remote-debugging) or set {setting}.")
}

fn personal_profile_blocked(summary: &str) -> io::Error {
    crate::ui_tools::tool_error(io::ErrorKind::NotConnected, "browser_profile_disconnected", false, summary)
}

// Check whether the explicitly configured loopback port can accept connections
// before offering it. The daemon still validates CDP after profile-sharing consent.
fn personal_port_listening(endpoint: &str) -> bool {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
    let Ok(url) = url::Url::parse(endpoint) else { return false; };
    if !matches!(url.scheme(), "http" | "ws") || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(port) = url.port_or_known_default() else { return false; };
    let hosts: &[IpAddr] = match url.host_str() {
        Some("localhost") => &[IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)],
        Some("127.0.0.1") => &[IpAddr::V4(Ipv4Addr::LOCALHOST)],
        Some("[::1]") => &[IpAddr::V6(Ipv6Addr::LOCALHOST)],
        _ => return false,
    };
    hosts.iter().any(|host| TcpStream::connect_timeout(&SocketAddr::new(*host, port),
        std::time::Duration::from_millis(100)).is_ok())
}

fn personal_connection_lost(error: &io::Error) -> bool {
    matches!(browser_error_code(error).as_deref(),
        Some("browser_profile_disconnected" | "cdp_unavailable" | "cdp_disconnected"
            | "cdp_invalid_endpoint" | "cdp_invalid_reply" | "browser_profile_endpoint_conflict"))
}

fn idle_candidates(db: &Database, client: &mut Client) -> io::Result<Vec<Value>> {
    use sha2::{Digest, Sha256};

    let report = client.call("private_idle_candidates", json!({}), None)?;
    let mut candidates = report["candidates"].as_array().cloned().unwrap_or_default();
    if candidates.iter().any(|candidate| candidate["profile_key"].is_string()) {
        let connection = database(db)?;
        let mut statement = connection.prepare(
            "SELECT id FROM ui_sessions UNION SELECT id FROM ui_documents WHERE kind='session-persona'",
        ).map_err(io::Error::other)?;
        let by_key = statement.query_map([], |row| row.get::<_, String>(0))
            .and_then(|rows| rows.map(|id| id.map(|id| (format!("{:x}", Sha256::digest(id.as_bytes())), id)))
                .collect::<rusqlite::Result<HashMap<_, _>>>()).map_err(io::Error::other)?;
        for candidate in &mut candidates {
            if let Some(chat) = candidate["profile_key"].as_str().and_then(|key| by_key.get(key)) {
                *candidate = json!({"workspace_id":chat,"browser_id":candidate["browser_id"]});
            }
        }
    }
    candidates.retain(|candidate| candidate["workspace_id"].is_string());
    Ok(candidates)
}

fn idle_chat(connection: &Connection, chat: &str) -> io::Result<bool> {
    connection.query_row(&format!(
        "SELECT (EXISTS(SELECT 1 FROM ui_sessions WHERE id=?1)
            OR EXISTS(SELECT 1 FROM ui_documents WHERE kind='session-persona' AND id=?1))
         AND NOT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=?1 AND status IN {})
         AND NOT EXISTS(SELECT 1 FROM ui_pending_admissions WHERE chat_id=?1)
         AND NOT EXISTS(SELECT 1 FROM ui_jobs WHERE (parent_chat=?1 OR child_chat=?1)
            AND state IN ('queued','running','cancelling','waiting_input'))
         AND NOT EXISTS(SELECT 1 FROM ui_browser_handoffs WHERE chat=?1
            AND state IN ('waiting','taken','deferred'))
         AND NOT EXISTS(SELECT 1 FROM ui_browser_control WHERE chat_id=?1 AND expires_ms>?2)",
        crate::runtime_host::LIVE_STATUSES),
        params![chat, browser_client::milliseconds()], |row| row.get(0),
    ).map_err(io::Error::other)
}

fn cleanup_call(client: &mut Client, method: &str, params: Value, timeout: Duration) -> io::Result<Value> {
    let deadline = std::time::Instant::now() + timeout;
    // If transport fails after dispatch, keep admissions fenced until the daemon deadline.
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let control = kageha_core::contracts::execution::Control { cancelled: &cancelled, deadline: Some(deadline) };
    let result = client.call_controlled(method, params, None, &browser_client::unique_id(), &control);
    if result.as_ref().is_err_and(|error| serde_json::from_str::<Value>(&error.to_string())
        .ok().is_none_or(|detail| !detail["error_code"].is_string()))
    {
        std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
        return Err(cleanup_unconfirmed());
    }
    result
}

pub(crate) fn recover_private_capacity_for_chat(
    db: &Database,
    chat: &str,
    cancel: &std::sync::atomic::AtomicBool,
    client: &mut Client,
    binding: &Value,
) -> io::Result<Value> {
    let discovered = idle_candidates(db, client)?;
    let runtime = crate::runtime_host::store(db).map_err(|(_, error)| io::Error::other(error))?;
    let mut connection = database(db)?;
    let gate = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    let active = runtime.active().map_err(io::Error::other)?;
    let mut candidates = Vec::new();
    for candidate in discovered {
        let candidate_chat = candidate["workspace_id"].as_str().unwrap_or_default();
        if candidate_chat != chat
            && !active.iter().any(|run| run.spec.session == candidate_chat)
            && idle_chat(&gate, candidate_chat)?
        {
            candidates.push(candidate);
        }
    }
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Browser open cancelled"));
    }
    cleanup_call(
        client,
        "recover_private_capacity",
        json!({"binding_id": binding, "candidates": candidates}),
        Duration::from_secs(8),
    )
}


fn suspend_idle_browsers(db: &Database) -> io::Result<usize> {
    let mut client = Client::connect("browser-maintenance", "agent")?;
    let candidates = idle_candidates(db, &mut client)?;
    if candidates.is_empty() { return Ok(0); }
    let runtime = crate::runtime_host::store(db).map_err(|(_, error)| io::Error::other(error))?;
    let mut closed = 0;
    for candidate in candidates {
        let chat = candidate["workspace_id"].as_str().unwrap_or_default();
        let mut connection = database(db)?;
        let gate = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(io::Error::other)?;
        if !idle_chat(&gate, chat)? || runtime.active().map_err(io::Error::other)?.iter().any(|run| run.spec.session == chat) {
            continue;
        }
        match cleanup_call(&mut client, "suspend_idle_private", candidate, Duration::from_secs(5)) {
            Ok(result) => closed += usize::from(result["closed"] == true),
            Err(error) => eprintln!("Kageha could not suspend an idle private browser: {error}"),
        }
    }
    Ok(closed)
}

pub(crate) fn start_idle_cleanup(db: Database) -> io::Result<()> {
    if !browser_client::configured() { return Ok(()); }
    std::thread::Builder::new().name("private-browser-cleanup".into()).spawn(move || loop {
        if let Ok(closed) = suspend_idle_browsers(&db) {
            if closed > 0 { eprintln!("Kageha suspended {closed} idle private browser session(s)"); }
        }
        std::thread::sleep(Duration::from_secs(15 * 60));
    })?;
    Ok(())
}

fn cleanup_unconfirmed() -> io::Error {
    crate::ui_tools::tool_error(io::ErrorKind::Other, "browser_cleanup_unconfirmed", false,
        "Kageha could not verify that the idle private browser exited. The browser open is still blocked.")
}





fn notify_panel_choice(db: &Database, chat: &str, profile: &Value, action: &str) -> io::Result<()> {
    let profile = match profile.as_str() {
        Some(p @ ("chrome" | "comet" | "private" | "machine")) => p,
        _ => "selected",
    };
    notify_browser_target(db, chat, &format!(
        "Browser panel update: {action}. The selected managed profile is {profile}. Check browser status or observe the selected tab before continuing. Respect user control."
    ))
}

pub(crate) fn panel_target(db: &rusqlite::Connection, chat: &str) -> rusqlite::Result<Value> {
    Ok(crate::ui_store::get(db, "browser-panel-target", chat)?.unwrap_or(Value::Null))
}

pub(crate) fn selected_panel_target(db: &Database, chat: &str) -> io::Result<Value> {
    let connection = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
    panel_target(&connection, chat).map_err(io::Error::other)
}

pub(crate) fn require_managed_target(db: &Database, chat: &str) -> io::Result<()> {
    managed_panel_target(db, chat).map(drop)
}

fn managed_panel_target(db: &Database, chat: &str) -> io::Result<Value> {
    let target = selected_panel_target(db, chat)?;
    if target["mode"] == "native" {
        return Err(crate::ui_tools::tool_error(io::ErrorKind::WouldBlock, "browser_target_changed", false,
            &format!("The user selected an open Mac browser in the right panel (pid {}, window_id {}). Inspect that exact window with `computer` (`action='observe'`, `op='inspect'`) before continuing.", target["pid"], target["window_id"])));
    }
    Ok(target)
}

fn active_browser_turn(db: &Connection, chat: &str) -> rusqlite::Result<Option<String>> {
    let request: Option<String> = db.query_row(
        &format!("SELECT request_id FROM native_chat_turns WHERE chat_id=? AND status IN {}", crate::runtime_host::LIVE_STATUSES),
        [chat], |row| row.get(0)).optional()?;
    Ok(request.map(|request| crate::webui::turn_id(chat, &request)))
}

pub(crate) fn set_panel_target(db: &Database, chat: &str, target: &Value) -> io::Result<()> {
    let mut connection = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
    let tx = connection.transaction().map_err(io::Error::other)?;
    let mut target = target.clone();
    let previous = panel_target(&tx, chat).map_err(io::Error::other)?;
    if target["mode"] == "managed" {
        target["chosen_during_turn"] = json!(active_browser_turn(&tx, chat).map_err(io::Error::other)?);
        target["previous_native_pid"] = if previous["mode"] == "native" { previous["pid"].clone() } else { previous["previous_native_pid"].clone() };
    } else if previous["mode"] == "native" && (previous["pid"] != target["pid"] || previous["window_id"] != target["window_id"]) {
        target["previous_window"] = json!({"pid":previous["pid"],"window_id":previous["window_id"]});
    }
    crate::ui_store::put(&tx, "browser-panel-target", chat, target.clone()).map_err(io::Error::other)?;
    let mut deferred_ids = Vec::new();
    if matches!(target["mode"].as_str(), Some("native" | "managed")) {
        // A different browser can resolve the access blocker. Leave the
        // original tab intact, including any separate manual form handoff.
        if let Ok(mut stmt) = tx.prepare(
            "SELECT id FROM ui_browser_handoffs WHERE chat=? AND state IN ('waiting','taken')
             AND COALESCE(json_extract(target,'$.kind'),'') != 'form'
             AND (?2 IS NULL OR json_extract(target,'$.identity.profile') != ?2)",
        ) {
            if let Ok(rows) = stmt.query_map(params![chat, target["profile"].as_str()], |row| row.get::<_, String>(0)) {
                deferred_ids.extend(rows.flatten());
            }
        }
        tx.execute("UPDATE ui_browser_handoffs SET state='deferred' WHERE chat=? AND state IN ('waiting','taken')
            AND COALESCE(json_extract(target,'$.kind'),'') != 'form'
            AND (?2 IS NULL OR json_extract(target,'$.identity.profile') != ?2)",
            params![chat, target["profile"].as_str()]).map_err(io::Error::other)?;
    }
    tx.commit().map_err(io::Error::other)?;
    drop(connection);
    for id in deferred_ids {
        notify_handoff_waiter(&id, "deferred", None);
    }
    #[cfg(feature = "computer")]
    if target["mode"] == "managed" {
        crate::computer_host::release_browser_window(chat, previous["mode"] == "native")?;
    }
    crate::ui_session_events::notify();
    Ok(())
}

pub(crate) fn notify_browser_target(db: &Database, chat: &str, note: &str) -> io::Result<()> {
    use kageha_runtime::lifecycle::{RunStore, Steering};
    let turn = {
        let connection = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
        active_browser_turn(&connection, chat).map_err(io::Error::other)?
    };
    let Some(turn) = turn else { return Ok(()); };
    let store = crate::runtime_host::store(db).map_err(|(_, e)| io::Error::other(e))?;
    if let Some(run) = store.find_turn(&turn).map_err(io::Error::other)?.filter(|r| r.spec.session == chat && !r.state.terminal() && !r.cancel_requested) {
        // No tab title or URL enters the trusted steering channel.
        if let Err(error) = store.steer(&run.spec.id, &Steering { id: uuid::Uuid::new_v4().to_string(), body: note.into() }) {
            if store.get(&run.spec.id).map_err(io::Error::other)?.is_some_and(|r| !r.state.terminal() && !r.cancel_requested) {
                return Err(io::Error::other(error));
            }
        }
    }
    Ok(())
}

pub(crate) fn live_surface(db: &rusqlite::Connection, chat: &str, target: &Value) -> rusqlite::Result<Option<String>> {
    match target["mode"].as_str() {
        Some("native") => return Ok(Some("computer".into())),
        Some("managed") => return Ok(Some("browser".into())),
        _ => {}
    }
    db.query_row(
        "SELECT CASE WHEN name = 'computer' OR name LIKE 'computer_%' THEN 'computer' ELSE 'browser' END
         FROM (SELECT sequence, json_extract(payload,'$.name') AS name, json_extract(payload,'$.status') AS status
               FROM ui_events WHERE chat_id=? AND event='tool_card' ORDER BY sequence DESC LIMIT 160)
         WHERE status='done' AND (
             name IN ('browser', 'computer') OR name LIKE 'computer_%'
         )
         ORDER BY sequence DESC LIMIT 1", [chat], |row| row.get(0)).optional()
}

pub(crate) fn state(db: &Database, chat: &str) -> io::Result<Value> {
    let selected = connect(db, chat, "user")
        .and_then(|mut client| client.selection().map(|selection| (client, selection)));
    let (mut client, selection) = match selected {
        Ok(selected) => selected,
        Err(error) => {
            if let Some(handoff) = pending_handoff(db, chat)? {
                return Ok(json!({"sessionId":chat,"backend":"rust","connected":false,
                    "url":"","title":"","tabs":[],"lockedBy":null,"canControl":false,"targetIdentity":"",
                    "manualHandoff":{"id":handoff["id"],"tabHandle":handoff["target"]["tab"],
                        "kind":handoff["kind"],"field":handoff["field"],"reason":handoff["reason"],
                        "applicationLabel":handoff["application_label"],
                        "ready":false,"state":"reconnect"}}));
            }
            return Err(error);
        }
    };
    if selection["profile"] == "machine" && machine_user(db, chat)? == Some(true)
        && control(db, chat, &client.epoch)?.is_none() {
        let _guard = crate::docker_desktop::lock(chat);
        (client, _) = claim_client(db, chat, "user", true, client)?;
    }
    cache_selection(chat, &selection);
    view(db, chat, &mut client, selection)
}

fn build_panel_command(action: &str, payload: &Value, _selected: &Value) -> io::Result<Value> {
    let mut command = json!({"action": action});
    let keys: &[&str] = match action {
        "click" | "mousedown" | "mouseup" => &["x", "y", "button", "clickCount", "click_count", "modifiers"],
        "move" => &["x", "y", "buttons", "modifiers"],
        "wheel" => &["x", "y", "deltaX", "deltaY", "modifiers"],
        "type" => &["text"],
        "press" | "keyup" => &["key"],
        "navigate" => &["url"],
        "back" | "forward" | "reload" | "focus" | "focus_code" | "tab_new" | "tab_close" => &[],
        _ => return Err(io::Error::other("Unsupported browser action")),
    };
    for key in keys {
        if payload[*key].is_null() {
            continue;
        }
        command[match *key {
            "deltaX" => "delta_x",
            "deltaY" => "delta_y",
            "clickCount" => "click_count",
            key => key,
        }] = payload[*key].clone();
    }
    if action == "navigate" {
        if let Some(raw_url) = payload["url"].as_str() {
            let trimmed = raw_url.trim();
            let normalized = if !trimmed.is_empty()
                && !trimmed.contains("://")
                && !trimmed.starts_with("about:")
                && !trimmed.starts_with("data:")
                && !trimmed.starts_with("javascript:")
            {
                if trimmed.starts_with("localhost")
                    || trimmed.starts_with("127.0.0.1")
                    || trimmed.starts_with("[::1]")
                {
                    format!("http://{trimmed}")
                } else {
                    format!("https://{trimmed}")
                }
            } else {
                trimmed.to_string()
            };
            command["url"] = Value::String(normalized);
        }
    }
    Ok(command)
}

#[derive(Debug, PartialEq)]
enum LayoutAuth {
    /// Use the current owner's grant without changing it.
    Current,
    /// Nobody holds the browser: apply it at once as a display-only request
    /// that never claims, so it can never block an agent claim or show the
    /// panel as user-controlled.
    Display,
}

fn layout_authority(owner: Option<&str>) -> LayoutAuth {
    match owner {
        Some(_) => LayoutAuth::Current,
        None => LayoutAuth::Display,
    }
}

/// The browser panel layout command for a viewer request.
fn layout_command(payload: &Value) -> io::Result<Value> {
    let mode = payload["mode"].as_str();
    if !matches!(mode, Some("panel" | "native")) {
        return Err(io::Error::other("Unsupported layout mode"));
    }
    if mode == Some("native") {
        return Ok(json!({"action":"layout","size":Value::Null}));
    }
    let dpr = payload["dpr"].as_f64().unwrap_or(1.0).clamp(1.0, 3.0);
    let mobile = payload["mobile"].as_bool().unwrap_or(false);
    Ok(json!({"action":"layout","size":{"width":payload["width"],"height":payload["height"],"dpr":dpr,"mobile":mobile}}))
}

fn ws_layout_command(action: &str, payload: &Value) -> io::Result<Value> {
    if payload["mode"].is_null()
        && (action == "resize" || (payload["width"].is_number() && payload["height"].is_number()))
    {
        let mut normalized = payload.clone();
        normalized["mode"] = json!("panel");
        layout_command(&normalized)
    } else {
        layout_command(payload)
    }
}

fn apply_panel_layout(
    db: &Database,
    chat: &str,
    client: &mut Client,
    selected: &Value,
    command: Value,
) -> io::Result<Value> {
    // Layout only sizes the view. Under the agent it uses the agent's
    // current grant as-is: no claim, no new generation, same owner.
    let mut owner_client = None;
    let current = control(db, chat, &client.epoch)?;
    let auth = layout_authority(current.as_ref().map(|(owner, _)| owner.as_str()));
    let authority = match (auth, current) {
        (LayoutAuth::Current, Some((owner, authority))) => {
            if owner != "user" {
                owner_client = Some(connect_with_start(db, chat, &owner, false)?);
            }
            Some(authority)
        }
        // Idle: the daemon accepts a display-only layout from the
        // user panel with no grant, and refuses it if anyone
        // claimed in between.
        _ => None,
    };
    let params = panel_input_params(
        db,
        chat,
        selected,
        authority.as_ref().unwrap_or(&Value::Null),
        command,
    )?;
    match owner_client.as_mut() {
        Some(owner_client) => owner_client.call("panel_action", params, authority.as_ref()),
        None => client.call("panel_action", params, authority.as_ref()),
    }
}

fn panel_input_params(db: &Database, chat: &str, selected: &Value, authority: &Value, command: Value) -> io::Result<Value> {
    let verification_input = matches!(command["action"].as_str(), Some("click" | "mousedown" | "mouseup" | "type" | "press" | "focus_code" | "attach_files"));
    let mut params = json!({"selection":browser_client::target(selected),"viewport":selected["viewport"],"input":command});
    if verification_input {
        // Both panel transports have already checked the authenticated user's
        // active lease. Derive the exception from that lease and durable handoff.
        let handoff = pending_handoff_for(db, chat, HandoffLookup::Taken(&authority["generation"]))?;
        if let Some(handoff) = handoff.filter(|handoff| handoff["kind"] == "verification"
            && handoff["target"] == handoff_target(selected) && handoff["request_id"].is_string()) {
            params["verification_request_id"] = handoff["request_id"].clone();
        }
    }
    Ok(params)
}

fn lease_handoff(db: &Database, chat: &str, action: &str, payload: &Value, selected: &Value, epoch: &str) -> io::Result<Option<Value>> {
    if action == "return" {
        if !payload["controlGeneration"].is_null() {
            if let Some(taken) = pending_handoff_for(db, chat, HandoffLookup::Taken(&payload["controlGeneration"]))? {
                return Ok(Some(taken));
            }
        }
        if let Some(id) = payload["handoffId"].as_str() {
            return pending_handoff_for(db, chat, HandoffLookup::Id(id));
        }
        return Ok(None);
    }
    if action != "take" { return Ok(None); }
    if let Some((owner, authority)) = control(db, chat, epoch)? {
        if owner == "user" {
            if let Some(active) = pending_handoff_for(db, chat, HandoffLookup::Taken(&authority["generation"]))? {
                return Ok(Some(active));
            }
        }
    }
    match payload["handoffId"].as_str() {
        Some(id) => pending_handoff_for(db, chat, HandoffLookup::Id(id)),
        None => tab_handoff(db, chat, selected),
    }
}

fn require_user_control(
    db: &Database,
    chat: &str,
    epoch: &str,
    expected_generation: &Value,
    allow_null_generation: bool,
    missing_message: &str,
    changed_message: &str,
) -> io::Result<Value> {
    let (owner, authority) = control(db, chat, epoch)?
        .ok_or_else(|| io::Error::other(missing_message))?;
    if owner != "user"
        || ((!allow_null_generation || !expected_generation.is_null())
            && expected_generation != &authority["generation"])
    {
        return Err(io::Error::other(changed_message));
    }
    Ok(authority)
}

fn sync_applescript_browser(
    db: &Database,
    chat: &str,
    browser: &browser_client::profiles::DiscoveredBrowser,
    capture_screenshot: bool,
    prior_screenshot: Option<String>,
) -> io::Result<()> {
    let browser_client::profiles::Transport::AppleScript { app_name, dialect } = &browser.transport else {
        return Err(io::Error::other("Browser is not using AppleScript transport"));
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let status = crate::macos_browser::execute(
        &browser.id,
        app_name,
        *dialect,
        &json!({"action": "status"}),
        &cancel,
    )?;
    let mut screenshot_path = prior_screenshot;
    if capture_screenshot {
        let temp = tempfile::Builder::new().suffix(".jpg").tempfile()?;
        if crate::macos_browser::capture_window(status["window_id"].as_str(), temp.path()).is_ok() {
            if let Ok(bytes) = std::fs::read(temp.path()) {
                let rel = format!("artifacts/browser/panel-{}.jpg", browser_client::milliseconds());
                let workspace = crate::ui_workspace::open_for_chat(db, chat)?;
                let change = workspace.write(&rel, &bytes)?;
                let _ = crate::ui_workspace::register_changes(db, chat, "panel", &[change]);
                screenshot_path = Some(rel);
            }
        }
    }
    let active_tab = status["tabs"]
        .as_array()
        .and_then(|tabs| tabs.iter().find(|t| t["active"] == true).or_else(|| tabs.first()));
    let mut saved = json!({
        "mode": browser.id,
        "name": browser.name,
        "transport": "applescript",
        "url": active_tab.and_then(|t| t["url"].as_str()).unwrap_or(""),
        "title": active_tab.and_then(|t| t["title"].as_str()).unwrap_or(""),
        "tab": status["selected"],
        "tabs": status["tabs"],
        "updated_ms": browser_client::milliseconds(),
    });
    if let Some(path) = screenshot_path {
        saved["screenshot_path"] = json!(path);
    }
    crate::lean_browser::store_mode(db, chat, saved);
    Ok(())
}

fn operation(db: &Database, chat: &str, name: &str, payload: &Value) -> io::Result<Value> {
    if name == "use" {
        let mut client = connect(db, chat, "user")?;
        let selection = client.selection()?;
        matches(&selection, &payload["bindingId"])?;
        require_connected(&selection)?;
        set_panel_target(db, chat, &json!({"mode":"managed","profile":selection["profile"]}))?;
        notify_panel_choice(db, chat, &selection["profile"], "the user chose this managed browser")?;
        return view(db, chat, &mut client, selection);
    }
    if name == "lease" && payload["action"] == "defer-handoff" {
        let id = payload["handoffId"].as_str().unwrap_or_default();
        let pending = pending_handoff_for(db, chat, HandoffLookup::Id(id))?
            .ok_or_else(|| io::Error::other("Browser handoff changed"))?;
        {
            let connection = database(db)?;
            connection.execute(
                "UPDATE ui_browser_handoffs SET state='deferred'
                 WHERE chat=? AND id=? AND state IN ('waiting','taken')",
                params![chat,pending["id"].as_str()],
            ).map_err(io::Error::other)?;
            let _ = release_user_control(&connection, chat);
        }
        if let Some(pending_id) = pending["id"].as_str() {
            notify_handoff_waiter(pending_id, "deferred", None);
        }
        crate::ui_session_events::notify();
        return Ok(json!({"deferred":true,"handoff":Value::Null,"lockedBy":Value::Null,"controlGeneration":Value::Null}));
    }
    let action = payload["action"].as_str().unwrap_or("");
    let routed_name = if name == "command" {
        match action {
            "promote" => "promote",
            "layout" | "resize" => "layout",
            _ => "action",
        }
    } else {
        name
    };
    let name = routed_name;
    let fast_input = name == "action"
        && matches!(
            action,
            "click" | "mousedown" | "mouseup" | "wheel" | "type" | "press" | "keyup" | "move"
        );
    let pooled = if fast_input {
        take_pooled_client(chat, "user")
    } else {
        None
    };
    let (mut client, can_pool) = match pooled {
        Some(client) => (client, true),
        None => (connect_with_start(db, chat, "user", name == "connect")?, fast_input),
    };
    let cached = if fast_input {
        cached_selection(chat, payload["bindingId"].as_str())
    } else {
        None
    };
    let mut selected = match cached {
        Some(selection) => selection,
        None => match client.selection() {
            Ok(selection) => {
                cache_selection(chat, &selection);
                selection
            }
            Err(_) if fast_input && can_pool => {
                client = connect_with_start(db, chat, "user", false)?;
                let selection = client.selection()?;
                cache_selection(chat, &selection);
                selection
            }
            Err(error) => return Err(error),
        },
    };
    // Preview input must reach the exact document and viewport the user saw.
    // A newer revision may represent a different tab in the same browser.
    if fast_input && selected["binding_id"] != payload["bindingId"] {
        invalidate_selection_cache(chat);
        return Err(io::Error::other("The browser view changed. Wait for the live preview and try again."));
    }
    if !fast_input {
        invalidate_selection_cache(chat);
    }
    // Returning/renewing an existing lease is fenced by owner, epoch and
    // generation below. A navigation may change the page binding meanwhile;
    // it must not prevent its owner from relinquishing control.
    let relaxed_binding = (name == "lease" && matches!(payload["action"].as_str(), Some("take" | "return" | "renew")))
        || (name == "connect" && selected["profile"] == "machine")
        || (payload["bindingId"].is_null()
            && (name == "promote"
                || name == "layout"
                || (name == "action" && matches!(action, "tab_new" | "tab_close" | "tab_select" | "open_in_tab"))));
    if !relaxed_binding {
        matches(&selected, &payload["bindingId"])?;
    }
    if !matches!(name, "lease" | "layout") {
        // A browser switch waits for the agent's current action to finish
        // instead of failing; the agent then learns of the switch at once.
        let mut waited = 0;
        while control(db, chat, &client.epoch)?.is_some_and(|(owner, _)| owner != "user") {
            if !matches!(name, "promote" | "connect") || waited >= 40 {
                return Err(io::Error::other("The agent is using this browser"));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            waited += 1;
        }
    }
    match name {
        "connect" | "promote" => {
            let profile = if name == "connect" {
                selected["profile"].as_str().unwrap_or("private")
            } else {
                payload["browserSession"]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .or_else(|| {
                        payload["target"]
                            .as_str()
                            .and_then(|value| value.strip_prefix("profile:"))
                    })
                    .or_else(|| payload["profile"].as_str().filter(|value| !value.is_empty()))
                    .ok_or_else(|| io::Error::other("Choose a browser profile"))?
            };
            if !available_profiles(&selected)
                .iter()
                .any(|item| item == profile)
            {
                return Err(io::Error::other("browser_adapter_unavailable"));
            }
            let is_external = is_external_profile(profile);
            if is_external {
                if let Some(browser) = browser_client::profiles::find(profile) {
                    if matches!(browser.transport, browser_client::profiles::Transport::AppleScript { .. }) {
                        sync_applescript_browser(db, chat, &browser, false, None)?;
                        crate::ui_session_events::notify();
                        return view(db, chat, &mut client, selected);
                    }
                }
            }
            // Clear any saved AppleScript/JXA state when switching back to a daemon CDP profile.
            crate::lean_browser::store_mode(db, chat,
                json!({"mode": profile, "transport": "cdp", "updated_ms": browser_client::milliseconds()}),
            );
            let mut params = json!({"profile":profile,"binding_id":selected["binding_id"]});
            if is_external {
                // Explicit UI profile promotion or connect authorizes attaching to the local browser.
                if payload.get("consent") == Some(&json!(false)) {
                    return Err(io::Error::other("browser_profile_consent_required"));
                }
                let endpoint = personal_endpoint(profile).filter(|endpoint| personal_port_listening(endpoint))
                    .ok_or_else(|| personal_profile_blocked(&personal_profile_unavailable(profile)))?;
                params["consent"] = json!(true);
                params["endpoint"] = json!(endpoint);
            }
            if let Err(error) = client.call("switch_profile", params, None) {
                if is_external && personal_connection_lost(&error) {
                    return Err(personal_profile_blocked(&personal_profile_unavailable(profile)));
                }
                return Err(error);
            }
        }
        "revoke-login" => {
            client.call(
                "detach_profile",
                json!({"binding_id":selected["binding_id"]}),
                None,
            )?;
        }
        "lease" => {
            let action = payload["action"].as_str().unwrap_or("take");
            let handoff = lease_handoff(db, chat, action, payload, &selected, &client.epoch)?;
            if let Some(handoff) = &handoff {
                if payload["handoffId"].is_string() && handoff["id"] != payload["handoffId"] {
                    return Err(io::Error::other("Return to the original browser handoff tab"));
                }
                // Automatically focus/claim the handoff tab when another tab in the same browser/profile is active.
                if matches!(action, "take" | "return")
                    && handoff["target"] != handoff_target(&selected)
                    && handoff["target"]["browser"] == selected["browser_id"]
                    && handoff["target"]["profile"] == selected["profile"]
                {
                    if let Some(tab_handle) = handoff["tab_handle"].as_str().filter(|s| !s.is_empty()) {
                        let params = json!({"binding_id": selected["binding_id"], "browser_id": selected["browser_id"], "target_id": tab_handle});
                        if client.call("select_tab", params, None).is_ok() {
                            if let Ok(refreshed) = client.selection() { selected = refreshed; }
                        }
                    }
                }
                if action == "take"
                    && payload["handoffId"].is_string()
                    && handoff["target"] != handoff_target(&selected)
                {
                    return Err(io::Error::other("Return to the original browser handoff tab"));
                }
            } else if payload["handoffId"].is_string() {
                return Err(io::Error::other("Browser handoff changed"));
            }
            if selected["profile"] == "machine" && machine_user(db,chat)?.is_some() && matches!(action, "take" | "return") {
                let _guard = crate::docker_desktop::lock(chat);
                if action == "return" {
                    require_user_control(
                        db, chat, &client.epoch, &payload["controlGeneration"], false,
                        "Browser control expired", "Browser control changed",
                    )?;
                }
                {
                    let connection = database(db)?;
                    if crate::docker_desktop::user_driving(&connection, chat).map_err(io::Error::other)?.is_none() {
                        return Err(io::Error::other("The Linux desktop selection changed"));
                    }
                    crate::docker_desktop::change_driver(&connection, chat, action == "take")?;
                }
                if action == "take" {
                    let (claimed, authority) = claim_client(db, chat, "user", true, client)?;
                    client = claimed;
                    if let Some(handoff) = &handoff {
                        mark_handoff_taken(db, chat, handoff, &authority)?;
                    }
                } else if let Some(handoff) = &handoff {
                    mark_handoff_returned(db, chat, handoff, &payload["controlGeneration"])?;
                }
                return view(db, chat, &mut client, selected);
            }
            if action == "take" {
                let (mut claimed, authority) = claim(db, chat, "user", true)?;
                if let Some(handoff) = &handoff {
                    let latest = claimed.selection()?;
                    if handoff["target"] != handoff_target(&latest) {
                        release(db, chat, "user", &authority)?;
                        return Err(io::Error::other("The browser tab changed during takeover"));
                    }
                    mark_handoff_taken(db, chat, handoff, &authority)?;
                }
            } else if action == "renew" {
                let authority = require_user_control(
                    db, chat, &client.epoch, &payload["controlGeneration"], false,
                    "Browser control expired", "Browser control changed",
                )?;
                renew_user_lease(db, chat, &mut client, &authority)?;
            } else if action == "return" {
                let user_lease = control(db, chat, &client.epoch)?
                    .and_then(|(owner, authority)| (owner == "user").then_some(authority));
                if let Some(authority) = user_lease {
                    // Only require matching generation when no explicit handoffId is returned,
                    // so returning a handoff never leaves the user trapped holding control.
                    if payload["handoffId"].is_null()
                        && !payload["controlGeneration"].is_null()
                        && payload["controlGeneration"] != authority["generation"]
                    {
                        return Err(io::Error::other("Browser control changed"));
                    }
                    release(db, chat, "user", &authority)?;
                    if let Some(handoff) = &handoff {
                        mark_handoff_returned(db, chat, handoff, &authority["generation"])?;
                    }
                } else if let Some(handoff) = &handoff {
                    // User completed a waiting handoff directly (e.g. from chat card or external browser).
                    mark_handoff_returned(db, chat, handoff, &Value::Null)?;
                } else {
                    return Err(io::Error::other("Browser control expired"));
                }
            } else {
                return Err(io::Error::other("Unsupported browser lease operation"));
            }
        }
        "action" | "layout" => {
            if name == "action" && action == "tab_select" {
                let _verification_guard = if let Some(id) = payload["handoffId"].as_str() {
                    // Serialize with claim_client so a delayed panel focus cannot interrupt a takeover.
                    let connection = database(db)?;
                    find_pending_handoff(&connection, chat, None, HandoffLookup::Id(id))?
                        .filter(|handoff| handoff["kind"] == "verification" && handoff["state"] == "waiting"
                            && handoff["tab_handle"] == payload["tabHandle"]
                            && handoff["target"]["browser"] == selected["browser_id"]
                            && handoff["target"]["profile"] == selected["profile"])
                        .ok_or_else(|| io::Error::other("Select the original tab to review this browser handoff."))?;
                    let controlled = connection.query_row(
                        "SELECT EXISTS(SELECT 1 FROM ui_browser_control WHERE chat_id=? AND epoch=? AND expires_ms>?)",
                        params![chat, client.epoch, browser_client::milliseconds()], |row| row.get::<_, bool>(0),
                    ).map_err(io::Error::other)?;
                    if controlled {
                        return Err(io::Error::other("The browser is already under active control."));
                    }
                    Some(connection)
                } else {
                    None
                };
                client.call(
                    "select_tab",
                    json!({"binding_id":selected["binding_id"],"browser_id":selected["browser_id"],
                    "target_id":payload["tabHandle"]}),
                    None,
                )?;
            } else if name == "action" && matches!(action, "tab_new" | "tab_close") {
                let (authority, transient) = match control(db, chat, &client.epoch)? {
                    Some((owner, authority)) if owner == "user" => {
                        if !payload["controlGeneration"].is_null()
                            && payload["controlGeneration"] != authority["generation"]
                        {
                            return Err(io::Error::other("Browser control changed"));
                        }
                        (authority, false)
                    }
                    Some(_) => return Err(io::Error::other("The agent is using this browser")),
                    None => {
                        let (_, authority) = claim(db, chat, "user", false)?;
                        (authority, true)
                    }
                };
                let call_result = if action == "tab_new" {
                    let raw_url = payload["url"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("about:blank");
                    client.call(
                        "open_tab",
                        json!({"browser_id": selected["browser_id"], "url": raw_url}),
                        Some(&authority),
                    )
                } else {
                    let target_id = payload["tabHandle"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| selected["target_id"].as_str().filter(|s| !s.is_empty()))
                        .ok_or_else(|| io::Error::other("No tab is selected"))?;
                    client.call(
                        "close_tab",
                        json!({
                            "binding_id": selected["binding_id"],
                            "browser_id": selected["browser_id"],
                            "target_id": target_id,
                        }),
                        Some(&authority),
                    )
                };
                if transient {
                    let _ = release(db, chat, "user", &authority);
                }
                call_result.inspect_err(|_| invalidate_selection_cache(chat))?;
            } else if name == "action" && action == "open_in_tab" {
                let profile = selected["profile"].as_str().unwrap_or("private");
                let target_id = payload["tabHandle"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| selected["target_id"].as_str().filter(|s| !s.is_empty()));
                let is_external = is_external_profile(profile);
                let mut focused_external = false;
                if is_external {
                    if let Some(tid) = target_id {
                        let _ = client.call(
                            "select_tab",
                            json!({"binding_id": selected["binding_id"], "browser_id": selected["browser_id"], "target_id": tid}),
                            None,
                        );
                    }
                    #[cfg(target_os = "macos")]
                    {
                        let app_name = match profile {
                            "comet" => Some("Comet"),
                            "chrome" => Some("Google Chrome"),
                            "chrome-canary" => Some("Google Chrome Canary"),
                            "chrome-beta" => Some("Google Chrome Beta"),
                            "brave" => Some("Brave Browser"),
                            "arc" => Some("Arc"),
                            "edge" => Some("Microsoft Edge"),
                            "safari" => Some("Safari"),
                            _ => None,
                        };
                        if let Some(app) = app_name {
                            let _ = std::process::Command::new("/usr/bin/open")
                                .args(["-a", app])
                                .status();
                            focused_external = true;
                        }
                    }
                }
                let mut result = view(db, chat, &mut client, selected)?;
                result["focusedExternal"] = json!(focused_external);
                return Ok(result);
            } else if name == "action" && matches!(action, "list_user_tabs" | "claim_user_tab") {
                let candidates = if action == "list_user_tabs" {
                    Some(client.call("list_user_tabs", json!({}), None)?)
                } else {
                    if payload["candidateBindingId"] != selected["binding_id"] {
                        return Err(io::Error::other("browser_binding_changed"));
                    }
                    client.call("claim_user_tab",json!({"binding_id":selected["binding_id"],"browser_id":selected["browser_id"],
                        "target_id":payload["tabHandle"],"url":payload["url"],"title":payload["title"]}),None)?;
                    None
                };
                let current = client.selection()?;
                cache_selection(chat, &current);
                if action == "claim_user_tab" {
                    set_panel_target(db, chat, &json!({"mode":"managed","profile":current["profile"]}))?;
                    notify_panel_choice(db, chat, &current["profile"], "the user shared an open tab")?;
                }
                let mut result = view(db, chat, &mut client, current)?;
                if let Some(candidates) = candidates {
                    result["userTabCandidates"] = candidates["tabs"].clone()
                }
                return Ok(result);
            } else {
                let result = if name == "layout" {
                    let command = ws_layout_command(action, payload)?;
                    apply_panel_layout(db, chat, &mut client, &selected, command)
                } else {
                    let authority = require_user_control(
                        db, chat, &client.epoch, &payload["controlGeneration"], false,
                        "Take control before sending input", "Browser control changed",
                    )?;
                    let command = build_panel_command(action, payload, &selected)?;
                    let params = panel_input_params(db, chat, &selected, &authority, command)?;
                    client.call("panel_action", params, Some(&authority))
                };
                let result = result.inspect_err(|_| invalidate_selection_cache(chat))?;
                if fast_input && payload["fast"] == true {
                    let current_ctrl = control(db, chat, &client.epoch)?;
                    let owner = current_ctrl.as_ref().map(|(owner, _)| owner.clone());
                    let agent_locked = owner.as_deref().is_some_and(|o| o != "user");
                    let locked_by = owner;
                    let control_generation = current_ctrl
                        .as_ref()
                        .and_then(|(_, authority)| authority.get("generation").cloned());
                    return_pooled_client(chat, "user", client);
                    return Ok(json!({
                        "sessionId": chat,
                        "backend": "rust",
                        "bindingId": selected["binding_id"],
                        "lockedBy": locked_by,
                        "canControl": !agent_locked,
                        "agentLocked": agent_locked,
                        "controlGeneration": control_generation,
                        "fileChooser": result["file_chooser"],
                        "cssCursor": result["css_cursor"],
                    }));
                }
            }
        }
        _ => return Err(io::Error::other("Unsupported browser operation")),
    }
    selected = client.selection()?;
    cache_selection(chat, &selected);
    match (name, payload["action"].as_str()) {
        ("lease", Some("take")) => crate::browser_user_session::began(chat, &selected),
        ("lease", Some("return")) => crate::browser_user_session::ended(db, chat, &selected)?,
        ("action", Some(input)) => crate::browser_user_session::input(chat, input, payload, &selected),
        _ => {}
    }
    if name == "promote" || name == "action" && action == "tab_select" {
        set_panel_target(db, chat, &json!({"mode":"managed","profile":selected["profile"]}))?;
    }
    let change = match (name, payload["action"].as_str()) {
        ("promote", _) => Some("the user chose a browser profile"),
        ("revoke-login", _) => Some("the user detached the personal browser"),
        ("action", Some("tab_select")) => Some("the user selected a managed tab"),
        ("lease", Some("return")) => Some("the user returned browser control; the next browser tool result includes user_session with what they did"),
        _ => None,
    };
    if let Some(change) = change { notify_panel_choice(db, chat, &selected["profile"], change)?; }
    if name == "lease" && payload["action"] == "take" {
        notify_browser_target(db, chat, "Browser panel update: the user took control of the browser. Visual browser mutations are paused until they return control; read-only status/observe and headless mode still work. When you need browser control back to continue, call browser(action=\"handoff\", wait=true, reason=\"...\") to wait for them to hand back control, or call ask_human with clear clickable options instead of ending the turn in plain text.")?;
    }
    let view = view(db, chat, &mut client, selected);
    if fast_input {
        return_pooled_client(chat, "user", client);
    }
    view
}

struct Frames {
    client: Client,
    selected: Value,
    viewport: String,
    first: bool,
    sequence: u64,
}

type PreviewFrame = (Option<Vec<u8>>, u64, u64, u64);

fn read_preview_frame(
    sequence: u64,
    wait_ms: u64,
    mut read: impl FnMut(u64, u64) -> io::Result<PreviewFrame>,
) -> io::Result<PreviewFrame> {
    match read(sequence, wait_ms) {
        Err(error) if browser_error_code(&error).as_deref() == Some("cdp_disconnected") => {
            // The browser service checks the same tab and binding on every
            // request. A recreated screencast starts numbering frames at one.
            read(0, 4000)
        }
        result => result,
    }
}

impl Frames {
    fn next_frame(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            let wait_ms = if self.first { 4000 } else { 1500 };
            let frame = read_preview_frame(self.sequence, wait_ms, |sequence, wait| {
                self.client.stream_frame(&self.selected, sequence, wait)
            });
            match frame {
                Ok((Some(bytes), seq, width, height)) => {
                    self.first = false;
                    self.sequence = seq;
                    if width > 0 && height > 0 {
                        self.viewport = format!("{width}x{height}");
                    }
                    let mut frame = format!(
                        "--kageha-frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                        bytes.len()
                    )
                    .into_bytes();
                    frame.extend_from_slice(&bytes);
                    frame.extend_from_slice(b"\r\n");
                    return Ok(Some(frame));
                }
                Ok((None, seq, _, _)) => {
                    self.first = false;
                    self.sequence = seq;
                    continue;
                }
                Err(error) if is_binding_changed(&error)
                    || browser_error_code(&error).as_deref() == Some("cdp_disconnected") => {
                    return Ok(None);
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn write_stream(&mut self, writer: &mut dyn Write) -> io::Result<()> {
        writer.flush()?;
        while let Some(frame) = self.next_frame()? {
            writer.write_all(&frame)?;
            writer.flush()?;
        }
        writer.flush()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LiveMeta {
    binding_id: String,
    url: String,
    title: String,
    loading: bool,
    width: u64,
    height: u64,
    css_cursor: String,
    is_browser_step_active: bool,
}

fn extract_live_meta(meta: &Value, selected: &Value, prev: Option<&LiveMeta>) -> LiveMeta {
    let active_tab = selected["tabs"]
        .as_array()
        .and_then(|tabs| tabs.iter().find(|tab| tab["target_id"] == selected["target_id"]));
    let binding_id = meta["binding_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| selected["binding_id"].as_str())
        .unwrap_or("")
        .to_owned();
    let url = meta["url"]
        .as_str()
        .or_else(|| prev.map(|p| p.url.as_str()))
        .or_else(|| active_tab.and_then(|t| t["url"].as_str()))
        .unwrap_or("")
        .to_owned();
    let title = meta["title"]
        .as_str()
        .or_else(|| prev.map(|p| p.title.as_str()))
        .or_else(|| active_tab.and_then(|t| t["title"].as_str()))
        .unwrap_or("")
        .to_owned();
    let loading = meta["loading"]
        .as_bool()
        .unwrap_or_else(|| prev.is_some_and(|p| p.loading));
    let width = meta["width"]
        .as_u64()
        .filter(|w| *w > 0)
        .or_else(|| prev.map(|p| p.width).filter(|w| *w > 0))
        .or_else(|| selected["viewport"]["width"].as_u64())
        .unwrap_or(0);
    let height = meta["height"]
        .as_u64()
        .filter(|h| *h > 0)
        .or_else(|| prev.map(|p| p.height).filter(|h| *h > 0))
        .or_else(|| selected["viewport"]["height"].as_u64())
        .unwrap_or(0);
    let css_cursor = meta["css_cursor"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| prev.map(|p| p.css_cursor.as_str()).filter(|s| !s.is_empty()))
        .unwrap_or("default")
        .to_owned();
    let is_browser_step_active = meta["is_browser_step_active"].as_bool().unwrap_or(false);
    LiveMeta {
        binding_id,
        url,
        title,
        loading,
        width,
        height,
        css_cursor,
        is_browser_step_active,
    }
}

fn live_envelope(kind: &str, mut fields: Value) -> Value {
    fields["kind"] = json!(kind);
    fields
}

fn live_meta_envelope(meta: &LiveMeta) -> Value {
    live_envelope("meta", json!({
        "bindingId": meta.binding_id,
        "url": meta.url,
        "title": meta.title,
        "loading": meta.loading,
        "width": meta.width,
        "height": meta.height,
        "cssCursor": meta.css_cursor,
        "isBrowserStepActive": meta.is_browser_step_active,
    }))
}

fn live_pointer_envelope(meta: &Value) -> Value {
    live_envelope("pointer", json!({
        "cursor": meta["agent_cursor"],
        "isBrowserStepActive": meta["is_browser_step_active"].as_bool().unwrap_or(false),
    }))
}

fn live_state_envelope(state: Value) -> Value {
    live_envelope("state", json!({
        "state": state,
    }))
}

fn has_connected_tab(selection: &Value) -> bool {
    selection["browser_id"].as_str().is_some_and(|id| !id.is_empty())
        && selection["target_id"].as_str().is_some_and(|id| !id.is_empty())
}

fn ws_ack_envelope(id: Option<Value>, result: io::Result<Value>) -> Value {
    let mut value = match result {
        Ok(mut ok) => {
            ok["kind"] = json!("ack");
            ok
        }
        Err(error) => json!({
            "kind": "ack",
            "ok": false,
            "error": error.to_string(),
        }),
    };
    if let Some(id) = id {
        value["id"] = id;
    }
    value
}

fn same_tab_after_navigation(
    previous: &Value,
    fresh: &Value,
    payload_binding: Option<&str>,
) -> bool {
    let Some(binding) = payload_binding.filter(|s| !s.is_empty()) else {
        return false;
    };
    if fresh["binding_id"].as_str() == Some(binding) || matches_base(fresh, binding) {
        return true;
    }
    let prev_browser = previous["browser_id"].as_str().unwrap_or("");
    let prev_target = previous["target_id"].as_str().unwrap_or("");
    !prev_browser.is_empty()
        && !prev_target.is_empty()
        && fresh["browser_id"].as_str() == Some(prev_browser)
        && fresh["target_id"].as_str() == Some(prev_target)
        && matches_base(previous, binding)
}

fn refresh_input_selection(db: &Database, chat: &str, client: &mut Client, start: bool) -> io::Result<Value> {
    let selection = client.selection().or_else(|_| {
        *client = connect_with_start(db, chat, "user", start)?;
        client.selection()
    })?;
    cache_selection(chat, &selection);
    Ok(selection)
}

fn dispatch_ws_input(
    db: &Database,
    chat: &str,
    client_slot: &mut Option<Client>,
    payload: &Value,
) -> io::Result<Value> {
    let action = payload["action"].as_str().unwrap_or("");
    if !matches!(
        action,
        "click"
            | "mousedown"
            | "mouseup"
            | "move"
            | "wheel"
            | "type"
            | "press"
            | "keyup"
            | "resize"
            | "layout"
            | "auto_take"
    ) {
        return Err(io::Error::other("Unsupported browser action"));
    }
    let client = match client_slot.as_mut() {
        Some(client) => client,
        None => {
            let fresh = connect_with_start(db, chat, "user", false)?;
            *client_slot = Some(fresh);
            client_slot.as_mut().unwrap()
        }
    };
    if matches!(action, "resize" | "layout") {
        let command = ws_layout_command(action, payload)?;
        let selected = refresh_input_selection(db, chat, client, false)?;
        apply_panel_layout(db, chat, client, &selected, command)
            .inspect_err(|_| invalidate_selection_cache(chat))?;
        let final_binding = client
            .selection()
            .ok()
            .inspect(|s| cache_selection(chat, s))
            .map(|s| s["binding_id"].clone())
            .unwrap_or_else(|| selected["binding_id"].clone());
        return Ok(json!({
            "kind": "ack",
            "ok": true,
            "bindingId": final_binding,
        }));
    }
    let payload_binding = payload["bindingId"].as_str();
    let mut selected = match cached_selection(chat, payload_binding) {
        Some(selection) => selection,
        None => {
            refresh_input_selection(db, chat, client, false)?
        }
    };
    if selected["binding_id"] != payload["bindingId"] {
        if let Some(binding) = payload_binding.filter(|b| matches_base(&selected, b)) {
            let _ = binding;
        } else {
            let fresh = match client.selection() {
                Ok(s) => s,
                Err(_) => {
                    invalidate_selection_cache(chat);
                    return Err(io::Error::other(
                        "The browser view changed. Wait for the live preview and try again.",
                    ));
                }
            };
            cache_selection(chat, &fresh);
            if same_tab_after_navigation(&selected, &fresh, payload_binding) {
                selected = fresh;
            } else {
                invalidate_selection_cache(chat);
                return Err(io::Error::other(
                    "The browser view changed. Wait for the live preview and try again.",
                ));
            }
        }
    }
    let auto_take = payload["autoTake"] == true || action == "auto_take";
    let mut lease_acquired = false;
    let mut generation_synced = false;
    let authority = match control(db, chat, &client.epoch)? {
        Some((owner, authority)) if owner == "user" => {
            if payload["controlGeneration"] != authority["generation"] {
                generation_synced = true;
            }
            authority
        }
        Some(_) => {
            return Err(io::Error::other("The agent is using this browser"));
        }
        None if auto_take => {
            let (_, authority) = claim(db, chat, "user", false)?;
            crate::browser_user_session::began(chat, &selected);
            if let Ok(Some(handoff)) = tab_handoff(db, chat, &selected) {
                let _ = mark_handoff_taken(db, chat, &handoff, &authority);
            }
            crate::ui_session_events::notify();
            lease_acquired = true;
            authority
        }
        None => {
            return Err(io::Error::other("Take control before sending input"));
        }
    };
    if action == "auto_take" {
        return Ok(json!({
            "kind": "ack",
            "ok": true,
            "bindingId": selected["binding_id"],
            "leaseAcquired": lease_acquired,
            "controlGeneration": authority["generation"],
        }));
    }
    let command = build_panel_command(action, payload, &selected)?;
    let params = panel_input_params(db, chat, &selected, &authority, command)?;
    let result = client
        .call("panel_action", params, Some(&authority))
        .inspect_err(|_| invalidate_selection_cache(chat))?;
    let mut ack = json!({
        "kind": "ack",
        "ok": true,
        "bindingId": selected["binding_id"],
        "fileChooser": result["file_chooser"],
        "cssCursor": result["css_cursor"],
    });
    if lease_acquired {
        ack["leaseAcquired"] = json!(true);
        ack["controlGeneration"] = authority["generation"].clone();
    } else if auto_take || generation_synced {
        ack["controlGeneration"] = authority["generation"].clone();
    }
    Ok(ack)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileSelection {
    binding_id: String,
    control_generation: u64,
    chooser_id: String,
    files: Vec<SelectedFile>,
}

#[derive(serde::Deserialize)]
struct SelectedFile {
    name: String,
    size: u64,
}

fn attach_panel_files(db: &Database, chat: &str, request: &mut Request) -> io::Result<Value> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let invalid = || io::Error::other("Invalid browser file selection.");
    let metadata = request.headers().iter()
        .find(|header| header.field.equiv("X-Kageha-File-Selection"))
        .filter(|header| header.value.as_str().len() <= 8192)
        .and_then(|header| super::webui::form_decode(header.value.as_str()))
        .ok_or_else(invalid)?;
    let upload: FileSelection = serde_json::from_str(&metadata).map_err(|_| invalid())?;
    if !(1..=8).contains(&upload.files.len()) || uuid::Uuid::parse_str(&upload.chooser_id).is_err() {
        return Err(invalid());
    }
    let mut size = 0u64;
    for file in &upload.files {
        if file.name.is_empty() || file.name.len() > 255 || matches!(file.name.as_str(), "." | "..")
            || file.name.contains(['/', '\\']) || file.name.chars().any(char::is_control) {
            return Err(invalid());
        }
        size = size.saturating_add(file.size);
    }
    if size > crate::ui_uploads::MAX_BYTES as u64 {
        return Err(io::Error::other("Select files totaling 16 MiB or less."));
    }

    let mut client = connect(db, chat, "user")?;
    let selected = client.selection()?;
    matches(&selected, &json!(upload.binding_id))?;
    if selected["profile"] != "private" {
        return Err(invalid());
    }
    let authority = require_user_control(
        db, chat, &client.epoch, &json!(upload.control_generation), false,
        "Take control before attaching files.", "Browser control changed. Click Attach again.",
    )?;
    let batch = tempfile::Builder::new()
        .prefix("panel-files-")
        .rand_bytes(32)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&client.root)?;
    let source = request.as_reader();
    for (index, file) in upload.files.iter().enumerate() {
        let directory = batch.path().join(index.to_string());
        std::fs::create_dir(&directory)?;
        let mut output = std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600)
            .open(directory.join(&file.name))?;
        if io::copy(&mut source.take(file.size), &mut output)? != file.size {
            return Err(invalid());
        }
    }
    if source.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    let names: Vec<_> = upload.files.iter().map(|file| &file.name).collect();
    let batch_id = batch.path().file_name().and_then(|name| name.to_str()).ok_or_else(invalid)?;
    let params = panel_input_params(db, chat, &selected, &authority, json!({
        "action":"attach_files", "chooser_id":upload.chooser_id,
        "batch":batch_id, "names":names,
    }))?;
    client.call("panel_action", params, Some(&authority)).map_err(|error| {
        match browser_error_code(&error).as_deref() {
            Some("file_chooser_unavailable" | "browser_binding_changed" | "cdp_command_failed") =>
                io::Error::other("The attachment field changed. Click Attach again."),
            Some("action_outcome_uncertain") =>
                io::Error::other("Attachment could not be confirmed. Check the page for your file."),
            _ => error,
        }
    })
}

fn handle_ws(stream: &mut WsConnection, db: &Database, chat: &str) -> io::Result<()> {
    let mut client = take_pooled_client(chat, "user");
    loop {
        let Some((opcode, data)) = stream.recv()? else {
            break;
        };
        match opcode {
            0x8 => {
                let _ = stream.send(0x8, &[]);
                break;
            }
            0x9 => {
                stream.send(0xA, &data)?;
            }
            0xA => {}
            0x1 => {
                let text = String::from_utf8(data)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid UTF-8"))?;
                let payload: Value = serde_json::from_str(&text)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid JSON"))?;
                let id = payload.get("id").cloned();
                let reply = ws_ack_envelope(id, dispatch_ws_input(db, chat, &mut client, &payload));
                stream.send(0x1, reply.to_string().as_bytes())?;
            }
            _ => {}
        }
    }
    if let Some(client) = client {
        return_pooled_client(chat, "user", client);
    }
    Ok(())
}

fn handle_live_ws(stream: &mut WsConnection, db: &Database, chat: &str) -> io::Result<()> {
    const PING_INTERVAL: Duration = Duration::from_secs(15);
    const RETRY_IDLE_WAIT: Duration = Duration::from_millis(400);
    const STATE_PUSH_MIN_INTERVAL: Duration = Duration::from_millis(250);

    let mut client_opt: Option<Client> = None;
    let mut selected_opt: Option<Value> = None;
    let mut seq: u64 = 0;
    let mut cursor_seq: u64 = 0;
    let mut first = true;
    let mut last_meta: Option<LiveMeta> = None;
    let mut last_cursor_json: Option<Value> = None;
    let mut last_state_fingerprint: Option<String> = None;
    let mut last_state_push = Instant::now() - STATE_PUSH_MIN_INTERVAL;
    let mut last_write = Instant::now();
    let mut consecutive_errors: u32 = 0;

    let maybe_ping = |stream: &mut WsConnection, last_write: &mut Instant| -> io::Result<()> {
        if last_write.elapsed() >= PING_INTERVAL {
            stream.send(0x9, b"ping")?;
            *last_write = Instant::now();
        }
        Ok(())
    };

    loop {
        if client_opt.is_none() {
            match connect_with_start(db, chat, "user", false) {
                Ok(client) => {
                    client_opt = Some(client);
                    consecutive_errors = 0;
                }
                Err(_) => {
                    maybe_ping(stream, &mut last_write)?;
                    std::thread::sleep(RETRY_IDLE_WAIT);
                    continue;
                }
            }
        }
        let client = client_opt.as_mut().unwrap();
        if selected_opt.is_none() {
            let selection = match client.selection() {
                Ok(sel) => sel,
                Err(_) => {
                    client_opt = None;
                    maybe_ping(stream, &mut last_write)?;
                    std::thread::sleep(RETRY_IDLE_WAIT);
                    continue;
                }
            };
            cache_selection(chat, &selection);
            if let Ok(view_json) = view(db, chat, client, selection.clone()) {
                let fp = json!([
                    view_json["bindingId"],
                    view_json["connected"],
                    view_json["url"],
                    view_json["title"],
                    view_json["selectedProfile"],
                    view_json["lockedBy"],
                    view_json["controlGeneration"],
                    view_json["tabs"],
                    view_json["manualHandoff"],
                ])
                .to_string();
                if last_state_fingerprint.as_deref() != Some(fp.as_str()) {
                    let env = live_state_envelope(view_json);
                    stream.send(0x1, env.to_string().as_bytes())?;
                    last_write = Instant::now();
                    last_state_push = Instant::now();
                    last_state_fingerprint = Some(fp);
                }
            }
            if !has_connected_tab(&selection) {
                maybe_ping(stream, &mut last_write)?;
                std::thread::sleep(RETRY_IDLE_WAIT);
                continue;
            }
            selected_opt = Some(selection);
            seq = 0;
            first = true;
            last_meta = None;
        }

        let wait_ms = if first { 2500 } else { 1000 };
        let selected = selected_opt.as_mut().unwrap();
        match client.stream_frame_with_meta(selected, seq, cursor_seq, wait_ms) {
            Ok((maybe_bytes, meta)) => {
                consecutive_errors = 0;
                first = false;
                seq = meta["sequence"].as_u64().unwrap_or(seq);
                if let Some(bytes) = maybe_bytes {
                    stream.send(0x2, &bytes)?;
                    last_write = Instant::now();
                }

                let next_cursor_seq = meta["cursor_seq"].as_u64().unwrap_or(cursor_seq);
                let cursor_present = meta.get("agent_cursor").is_some_and(|v| !v.is_null());
                let cursor_changed = next_cursor_seq != cursor_seq
                    || (cursor_present && last_cursor_json.as_ref() != Some(&meta["agent_cursor"]));
                if cursor_changed {
                    cursor_seq = next_cursor_seq;
                    if cursor_present {
                        last_cursor_json = Some(meta["agent_cursor"].clone());
                        let env = live_pointer_envelope(&meta);
                        stream.send(0x1, env.to_string().as_bytes())?;
                        last_write = Instant::now();
                    }
                }

                let next_meta = extract_live_meta(&meta, selected, last_meta.as_ref());
                if last_meta.as_ref() != Some(&next_meta) {
                    let nav_changed = last_meta.as_ref().is_some_and(|prev| {
                        prev.binding_id != next_meta.binding_id
                            || (!next_meta.url.is_empty() && prev.url != next_meta.url)
                    });
                    if !next_meta.binding_id.is_empty()
                        && selected["binding_id"].as_str() != Some(next_meta.binding_id.as_str())
                    {
                        selected["binding_id"] = json!(next_meta.binding_id);
                    }
                    let env = live_meta_envelope(&next_meta);
                    stream.send(0x1, env.to_string().as_bytes())?;
                    last_write = Instant::now();
                    last_meta = Some(next_meta);

                    if nav_changed && last_state_push.elapsed() >= STATE_PUSH_MIN_INTERVAL {
                        if let Ok(fresh) = client.selection() {
                            cache_selection(chat, &fresh);
                            *selected = fresh;
                            if let Ok(view_json) = view(db, chat, client, selected.clone()) {
                                let env = live_state_envelope(view_json);
                                stream.send(0x1, env.to_string().as_bytes())?;
                                last_write = Instant::now();
                                last_state_push = Instant::now();
                                last_state_fingerprint = None;
                            }
                        }
                    }
                }

                maybe_ping(stream, &mut last_write)?;
            }
            Err(error) => {
                // Zero-blank resilience: never close the WebSocket on transient binding or CDP shifts.
                let binding_or_cdp = is_binding_changed(&error)
                    || browser_error_code(&error).as_deref() == Some("cdp_disconnected");
                if !binding_or_cdp {
                    client_opt = None;
                }
                selected_opt = None;
                seq = 0;
                first = true;
                last_meta = None;
                last_state_fingerprint = None;
                consecutive_errors = consecutive_errors.saturating_add(1);
                maybe_ping(stream, &mut last_write)?;
                if !binding_or_cdp || consecutive_errors > 2 {
                    std::thread::sleep(RETRY_IDLE_WAIT);
                } else {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

fn respond_json(request: Request, result: io::Result<Value>) {
    match result {
        Ok(value) => server::response(request, 200, value),
        Err(error) => server::response(request, 409, json!({"error":error.to_string()})),
    }
}

pub(crate) fn handle(
    mut request: Request,
    db: &Database,
    chat: &str,
    name: &str,
) -> io::Result<()> {
    if let Err(error) = crate::ui_uploads::root_path(db, chat) {
        server::response(request, 404, json!({"error":error.to_string()}));
        return Ok(());
    }
    if request.method() == &Method::Get && name == "drafts" {
        server::response(request, 200, json!({"drafts":[],"input_sent":false}));
        return Ok(());
    }
    let url = request.url().to_owned();
    if request.method() == &Method::Get && matches!(name, "ws" | "live-ws") {
        let Some(mut stream) = request.upgrade_ws()? else {
            return Ok(());
        };
        let result = if name == "live-ws" {
            handle_live_ws(&mut stream, db, chat)
        } else {
            handle_ws(&mut stream, db, chat)
        };
        return match result {
            Err(error) if server::client_disconnected(&error) => Ok(()),
            result => result,
        };
    }
    let binding =
        super::webui::form_decode(&super::webui::query(&url, "binding")).unwrap_or_default();
    if request.method() == &Method::Post && name == "refresh-snapshot" {
        let result = (|| -> io::Result<Value> {
            let saved = crate::lean_browser::saved_mode(db, chat)
                .filter(|v| v["transport"] == "applescript")
                .ok_or_else(|| io::Error::other("No active AppleScript browser"))?;
            let browser = browser_client::profiles::find(saved["mode"].as_str().unwrap_or("safari"))
                .ok_or_else(|| io::Error::other("Browser is no longer available"))?;
            let prior = saved["screenshot_path"].as_str().map(str::to_owned);
            sync_applescript_browser(db, chat, &browser, true, prior)?;
            state(db, chat)
        })();
        respond_json(request, result);
        return Ok(());
    }
    if request.method() == &Method::Post && name == "paint" {
        let payload = super::webui::body(&mut request)?;
        let result = (|| -> io::Result<Value> {
            let selection = if let Some(cached) = cached_selection(chat, payload["bindingId"].as_str()) {
                cached
            } else {
                let mut client = take_pooled_client(chat, "user")
                    .map_or_else(|| connect(db, chat, "user"), Ok)?;
                let selection = refresh_input_selection(db, chat, &mut client, true)?;
                return_pooled_client(chat, "user", client);
                selection
            };
            matches(&selection, &payload["bindingId"])?;
            if payload["displayed"] == false {
                database(db)?
                    .execute("DELETE FROM ui_browser_preview WHERE chat_id=? AND binding_id=?",
                        params![chat, payload["bindingId"].as_str().unwrap_or("")])
                    .map_err(io::Error::other)?;
                return preview_status(db, chat, &selection);
            }
            if payload["displayed"] != true {
                return Err(io::Error::other("A paint acknowledgment needs displayed=true or false"));
            }
            if selection["target_id"].as_str().is_none_or(str::is_empty) {
                return Err(io::Error::other("No tab is selected"));
            }
            database(db)?
                .execute(
                    "INSERT INTO ui_browser_preview(chat_id,binding_id,painted_ms) VALUES (?,?,?)
                     ON CONFLICT(chat_id) DO UPDATE SET binding_id=excluded.binding_id,painted_ms=excluded.painted_ms",
                    params![chat, payload["bindingId"].as_str().unwrap_or(""), browser_client::milliseconds()],
                ).map_err(io::Error::other)?;
            preview_status(db, chat, &selection)
        })();
        respond_json(request, result);
        return Ok(());
    }
    if request.method() == &Method::Get && matches!(name, "frame" | "stream") {
        let setup = (|| -> io::Result<_> {
            let mut client = connect(db, chat, "user")?;
            let selected = client.selection()?;
            matches(&selected, &json!(binding))?;
            Ok((client, selected))
        })();
        let (mut client, selected) = match setup {
            Ok(value) => value,
            Err(error) => {
                server::response(request, 409, json!({"error":error.to_string()}));
                return Ok(());
            }
        };
        if name == "frame" {
            let bytes = match client.frame(&selected) {
                Ok(bytes) => bytes,
                Err(error) => {
                    server::response(request, 409, json!({"error":error.to_string()}));
                    return Ok(());
                }
            };
            let _ = request.respond(
                Response::from_data(bytes)
                    .with_header(Header::from_bytes("Content-Type", "image/jpeg").unwrap())
                    .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
            );
        } else {
            let viewport = super::webui::query(&url, "viewport");
            let mut frames = Frames {
                client,
                selected,
                viewport,
                first: true,
                sequence: 0,
            };
            let mut writer = request.into_stream_writer(
                200,
                &[
                    ("Content-Type", "multipart/x-mixed-replace; boundary=kageha-frame"),
                    ("Cache-Control", "no-store"),
                    ("X-Accel-Buffering", "no"),
                ],
            );
            return match frames.write_stream(&mut writer) {
                Err(error) if server::client_disconnected(&error) => Ok(()),
                result => result,
            };
        }
        return Ok(());
    }
    let result = if request.method() == &Method::Get && name == "state" {
        state(db, chat)
    } else if request.method() == &Method::Post && name == "attach-files" {
        attach_panel_files(db, chat, &mut request)
    } else if request.method() == &Method::Post && name == "visible" {
        let payload = super::webui::body(&mut request)?;
        let binding = payload["bindingId"].as_str()
            .ok_or_else(|| io::Error::other("browser_binding_changed"))?;
        connect(db, chat, "user").and_then(|mut client| client.call(
            "note_private_browser_view", json!({"binding_id":binding}), None,
        ))
    } else if request.method() == &Method::Post {
        let payload = super::webui::body(&mut request)?;
        operation(db, chat, name, &payload)
    } else {
        Err(io::Error::other("Unsupported browser operation"))
    };
    match result {
        Ok(value) => server::response(request, 200, value),
        Err(error) => {
            let message = error.to_string();
            let detail = serde_json::from_str::<Value>(&message).unwrap_or(Value::Null);
            if matches!(detail["error_code"].as_str(), Some("comet_restart_required" | "browser_profile_disconnected")) {
                server::response(request, 409, json!({"error":detail["summary"],"code":detail["error_code"]}));
            } else {
                server::response(request, 409, json!({"error":message}));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    fn test_connection(with_store: bool) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        if with_store { crate::ui_store::initialize(&connection).unwrap(); }
        initialize(&connection).unwrap();
        connection
    }

    #[test]
    fn layout_command_passes_mobile_and_clamps_dpr() {
        let command = layout_command(&json!({"mode":"panel","width":390,"height":736,"dpr":4.0,"mobile":true})).unwrap();
        assert_eq!(command, json!({"action":"layout","size":{"width":390,"height":736,"dpr":3.0,"mobile":true}}));
    }

    #[test]
    fn layout_command_defaults_to_desktop() {
        let command = layout_command(&json!({"mode":"panel","width":800,"height":600})).unwrap();
        assert_eq!(command["size"]["mobile"], false);
        assert_eq!(command["size"]["dpr"], 1.0);
        let native = layout_command(&json!({"mode":"native","mobile":true})).unwrap();
        assert_eq!(native, json!({"action":"layout","size":null}));
    }

    #[test]
    fn layout_command_rejects_unknown_modes() {
        assert!(layout_command(&json!({"mode":"fullscreen","width":1,"height":1})).is_err());
        assert!(layout_command(&json!({"width":1,"height":1})).is_err());
    }

    #[test]
    fn layout_keeps_the_current_owner() {
        // The agent keeps its grant and generation; an idle browser is sized
        // without any claim.
        assert_eq!(layout_authority(Some("agent")), LayoutAuth::Current);
        assert_eq!(layout_authority(Some("user")), LayoutAuth::Current);
        assert_eq!(layout_authority(None), LayoutAuth::Display);
    }

    #[test]
    fn a_reply_that_is_only_a_code_is_recognized() {
        use super::reply_code;
        for (reply, code) in [("482913", Some("482913")), ("Code: 4H8K2Q\n\nOn Dec 6 someone wrote:", Some("4H8K2Q")),
            ("the code is 482 913.", Some("482913")), ("2024 was great", None), ("Thanks!", None),
            ("Please apply to Clover", None), ("ABCDEF", None), ("12", None)] {
            assert_eq!(reply_code(reply).as_deref(), code, "{reply}");
        }
    }


    #[test]
    fn preview_resets_its_cursor_once_after_a_dropped_connection() {
        let mut reads = Vec::new();
        let frame = read_preview_frame(81, 1500, |sequence, wait| {
            reads.push((sequence, wait));
            if sequence == 0 {
                Ok((Some(vec![1]), 1, 800, 600))
            } else {
                Err(io::Error::other(r#"{"error_code":"cdp_disconnected"}"#))
            }
        }).unwrap();
        assert_eq!(reads, [(81, 1500), (0, 4000)]);
        assert_eq!(frame, (Some(vec![1]), 1, 800, 600));

        for (code, expected_reads) in [("cdp_disconnected", 2), ("browser_binding_changed", 1)] {
            let mut reads = 0;
            let error = read_preview_frame(81, 1500, |_, _| {
                reads += 1;
                Err(io::Error::other(json!({"error_code":code}).to_string()))
            }).unwrap_err();
            assert_eq!(reads, expected_reads);
            assert!(error.to_string().contains(code));
        }
    }

    #[test]
    fn panel_switch_steers_only_the_current_run_in_the_same_chat() {
        use kageha_runtime::lifecycle::RunStore;
        let temp = tempfile::tempdir().unwrap();
        let connection = Connection::open(temp.path().join("app.sqlite")).unwrap();
        connection.execute_batch("CREATE TABLE native_chat_turns(chat_id,request_id,status);
            INSERT INTO native_chat_turns VALUES ('a','old','complete'),('a','current','running'),('b','other','running');").unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let store = crate::runtime_host::store(&db).unwrap();
        for (chat, request) in [("a","old"), ("a","current"), ("b","other")] {
            let spec = crate::runtime_host::spec(temp.path(),chat,request,request,"main","Read the fixture",0,None,None,vec![],Value::Null,4);
            store.stage(&spec, 10).unwrap();
        }
        notify_panel_choice(&db, "a", &json!("comet"), "the user chose a browser profile").unwrap();
        let received = store.steering("current").unwrap();
        assert_eq!(received.len(), 1);
        assert!(received[0].body.contains("selected managed profile is comet"));
        assert!(store.steering("old").unwrap().is_empty());
        assert!(store.steering("other").unwrap().is_empty());
    }

    #[test]
    fn simultaneous_handoffs_keep_the_selected_tab_and_taken_lease_distinct() {
        let connection = test_connection(false);
        let selection = |tab| json!({"browser_id":"browser","profile":"comet","target_id":tab});
        let original = selection("a");
        let other = selection("b");
        for tab in ["a", "b"] {
            let target = json!({"identity":handoff_target(&selection(tab)),"kind":"session"});
            connection.execute(
                "INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state)
                 VALUES ('chat','turn',?1,?1,?2,'waiting')",
                params![tab, target.to_string()],
            ).unwrap();
        }
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        assert_eq!(pending_handoff(&db, "chat").unwrap().unwrap()["id"], "b");
        assert_eq!(tab_handoff(&db, "chat", &original).unwrap().unwrap()["id"], "a");
        assert!(tab_handoff(&db, "chat", &selection("c")).unwrap().is_none());
        let taken = lease_handoff(&db, "chat", "take", &json!({"handoffId":"a"}), &original, "epoch")
            .unwrap().unwrap();
        assert_eq!(taken["id"], "a");
        mark_handoff_taken(&db, "chat", &taken, &json!({"generation":7})).unwrap();
        let handback = lease_handoff(&db, "chat", "return", &json!({"controlGeneration":7}), &other, "epoch")
            .unwrap().unwrap();
        assert_eq!(handback["target"], handoff_target(&original));
        assert!(lease_handoff(&db, "chat", "return", &json!({"controlGeneration":8}), &other, "epoch")
            .unwrap().is_none());
    }

    #[test]
    fn panel_passes_the_submission_only_for_input_on_the_taken_verification_tab() {
        let connection = test_connection(false);
        let selection = json!({"browser_id":"browser","profile":"private","target_id":"apply"});
        let record = json!({"identity":handoff_target(&selection),"kind":"verification",
            "outcome_id":"apply-outcome","request_id":"submit-receipt"});
        connection.execute("INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state)
             VALUES ('chat','turn','verification','handoff',?,'waiting')", [record.to_string()]).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let authority = json!({"generation":7});
        let params = |selected: &Value, authority: &Value, action: &str| {
            panel_input_params(&db, "chat", selected, authority, json!({"action":action})).unwrap()
        };
        assert!(params(&selection, &authority, "type")["verification_request_id"].is_null());
        let handoff = tab_handoff(&db, "chat", &selection).unwrap().unwrap();
        mark_handoff_taken(&db, "chat", &handoff, &authority).unwrap();
        assert_eq!(params(&selection, &authority, "type")["verification_request_id"], "submit-receipt");
        assert!(params(&selection, &authority, "navigate")["verification_request_id"].is_null());
        assert!(params(&selection, &json!({"generation":8}), "type")["verification_request_id"].is_null());
        let mut other = selection.clone();
        other["target_id"] = json!("other");
        assert!(params(&other, &authority, "type")["verification_request_id"].is_null());
    }

    #[test]
    fn managed_panel_choice_fences_the_active_turn() {
        let connection = test_connection(true);
        connection.execute_batch("CREATE TABLE native_chat_turns(chat_id,request_id,status);
            INSERT INTO native_chat_turns VALUES ('a','current','running');
            INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state) VALUES
              ('a','turn','call','first','{\"identity\":{\"profile\":\"private\"}}','waiting');").unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        set_panel_target(&db, "a", &json!({"mode":"managed","profile":"private"})).unwrap();
        let target = selected_panel_target(&db, "a").unwrap();
        assert_eq!(target["profile"], "private");
        let handoff_state = || db.lock().unwrap().query_row("SELECT state FROM ui_browser_handoffs", [],
            |row| row.get::<_, String>(0)).unwrap();
        assert_eq!(handoff_state(), "waiting");
        set_panel_target(&db, "a", &json!({"mode":"managed","profile":"comet"})).unwrap();
        assert_eq!(handoff_state(), "deferred");
    }

    #[test]
    fn native_window_choice_releases_the_waiting_browser_route_in_its_chat() {
        let connection = test_connection(true);
        connection.execute_batch("INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state) VALUES
            ('selected','turn','call','first','{}','waiting'),('other','turn','call','second','{}','waiting');").unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let target = json!({"mode":"native","pid":7,"window_id":8});
        set_panel_target(&db, "selected", &target).unwrap();
        assert!(require_managed_target(&db, "selected").is_err());
        assert!(require_managed_target(&db, "other").is_ok());
        let connection = db.lock().unwrap();
        assert_eq!(live_surface(&connection, "selected", &target).unwrap().as_deref(), Some("computer"));
        let waiting: String = connection.query_row(
            "SELECT group_concat(state,',') FROM (SELECT state FROM ui_browser_handoffs ORDER BY id)",
            [], |row| row.get(0)).unwrap();
        assert_eq!(waiting, "deferred,waiting");
    }

    #[test]
    fn signed_in_choices_do_not_depend_on_launcher_environment() {
        let profiles=available_profiles(&json!({}));
        for name in ["private","chrome","comet"] {assert!(profiles.iter().any(|profile|profile==name));}
    }

    #[test]
    fn displayed_preview_requires_fresh_evidence_for_the_current_binding() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        initialize(&connection).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let selected = json!({"binding_id": "epoch:tab:1", "target_id": "original"});
        assert_eq!(preview_status(&db, "chat", &selected).unwrap()["displayed"], false);
        let now = browser_client::milliseconds();
        for (binding, at, expected) in [
            ("epoch:tab:1", now, true),
            ("epoch:other:2", now, false),
            ("epoch:tab:1", now - 16000, false),
            ("epoch:tab:1", now + 60000, false),
        ] {
            db.lock().unwrap().execute(
                "INSERT OR REPLACE INTO ui_browser_preview(chat_id,binding_id,painted_ms) VALUES (?,?,?)",
                params!["chat", binding, at],
            ).unwrap();
            assert_eq!(preview_status(&db, "chat", &selected).unwrap()["displayed"], expected);
            assert_eq!(preview_status(&db, "another-chat", &selected).unwrap()["displayed"], false);
        }
    }

    #[test]
    fn opening_a_page_without_a_connected_browser_fails_with_a_specific_non_retryable_error() {
        let detail = |selection: Value| -> Value {
            let error = require_connected(&selection).unwrap_err();
            serde_json::from_str(&error.to_string()).unwrap()
        };
        let comet = detail(json!({"profile":"comet","browser_id":null,"binding_id":"b:1"}));
        assert_eq!(comet["error_code"], "browser_profile_disconnected");
        assert_eq!(comet["retryable"], false);
        let text = comet["summary"].as_str().unwrap();
        assert!(text.contains("nothing was sent") && text.contains("Browser panel"), "{text}");
        // An empty id is the same as no browser.
        assert_eq!(detail(json!({"profile":"private","browser_id":""}))["error_code"], "browser_not_connected");
        assert!(detail(json!({"profile":"private"}))["summary"].as_str().unwrap().contains("browser(action='status')"));
        // A connected browser passes.
        assert!(require_connected(&json!({"profile":"comet","browser_id":"d0d6"})).is_ok());
    }

    #[test]
    fn managed_profile_hint_only_names_available_native_windows() {
        let hint = personal_profile_unavailable("comet");
        assert!(hint.contains("KAGEHA_COMET_CDP_ENDPOINT"));
        assert!(hint.contains("chrome://inspect/#remote-debugging"));
        assert!(!hint.contains("Mac browser windows"));
    }

    #[test]
    fn panel_commands_work() {
        let selected = json!({"target_id": "tab-1"});
        let mv = build_panel_command("move", &json!({"x": 10, "y": 20, "buttons": 1, "modifiers": 8}), &selected).unwrap();
        assert_eq!(mv, json!({"action": "move", "x": 10, "y": 20, "buttons": 1, "modifiers": 8}));
        let down = build_panel_command("mousedown", &json!({"x": 5, "y": 6, "button": "left", "modifiers": 4}), &selected).unwrap();
        assert_eq!(down, json!({"action": "mousedown", "x": 5, "y": 6, "button": "left", "modifiers": 4}));
        let up = build_panel_command("mouseup", &json!({"x": 5, "y": 6, "button": "left", "modifiers": 4}), &selected).unwrap();
        assert_eq!(up, json!({"action": "mouseup", "x": 5, "y": 6, "button": "left", "modifiers": 4}));
        let wheel = build_panel_command("wheel", &json!({"x": 5, "y": 6, "deltaX": 0, "deltaY": 120, "modifiers": 2}), &selected).unwrap();
        assert_eq!(wheel, json!({"action": "wheel", "x": 5, "y": 6, "delta_x": 0, "delta_y": 120, "modifiers": 2}));
        let dbl = build_panel_command("click", &json!({"x": 5, "y": 6, "button": "right", "clickCount": 2}), &selected).unwrap();
        assert_eq!(dbl, json!({"action": "click", "x": 5, "y": 6, "button": "right", "click_count": 2}));
        let keyup = build_panel_command("keyup", &json!({"key": "Shift"}), &selected).unwrap();
        assert_eq!(keyup, json!({"action": "keyup", "key": "Shift"}));
    }

    #[test]
    fn ws_ack_envelope_and_resize_routing_are_well_formed() {
        let ok = ws_ack_envelope(
            Some(json!(11)),
            Ok(json!({"ok": true, "bindingId": "b:1", "cssCursor": "pointer"})),
        );
        assert_eq!(ok["kind"], "ack");
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["id"], 11);
        assert_eq!(ok["cssCursor"], "pointer");

        let err = ws_ack_envelope(Some(json!(12)), Err(io::Error::other("boom")));
        assert_eq!(err["kind"], "ack");
        assert_eq!(err["ok"], false);
        assert_eq!(err["id"], 12);
        assert_eq!(err["error"], "boom");

        // WS `resize` defaults to panel layout without requiring an explicit `mode` field.
        let resize = ws_layout_command("resize", &json!({"width": 960, "height": 720, "dpr": 2.0})).unwrap();
        assert_eq!(resize, json!({"action": "layout", "size": {"width": 960, "height": 720, "dpr": 2.0, "mobile": false}}));

        // Same-tab navigation bumps binding revision while preserving browser_id + target_id.
        let prev = json!({"binding_id": "epoch:b1:t1:1", "browser_id": "b1", "target_id": "t1"});
        let fresh_same_tab = json!({"binding_id": "epoch:b1:t1:2", "browser_id": "b1", "target_id": "t1"});
        let fresh_other_tab = json!({"binding_id": "epoch:b1:t2:2", "browser_id": "b1", "target_id": "t2"});
        assert!(same_tab_after_navigation(&prev, &fresh_same_tab, Some("epoch:b1:t1:1")));
        assert!(!same_tab_after_navigation(&prev, &fresh_other_tab, Some("epoch:b1:t1:1")));

        // Live-ws envelopes preserve exact wire keys.
        let meta = extract_live_meta(
            &json!({"binding_id": "b:2", "url": "https://example.org", "title": "Ex", "loading": true, "width": 1280, "height": 800, "css_cursor": "text", "is_browser_step_active": true}),
            &prev,
            None,
        );
        let env = live_meta_envelope(&meta);
        assert_eq!(env["kind"], "meta");
        assert_eq!(env["cssCursor"], "text");
        assert_eq!(env["isBrowserStepActive"], true);
        let ptr = live_pointer_envelope(&json!({"agent_cursor": {"active": true, "x": 12, "y": 34}, "is_browser_step_active": true}));
        assert_eq!(ptr["kind"], "pointer");
        assert_eq!(ptr["cursor"]["x"], 12);
        assert_eq!(ptr["isBrowserStepActive"], true);
    }

    #[test]
    fn live_handoff_waiter_wakes_immediately_on_return() {
        let connection = test_connection(false);
        let selection = json!({"browser_id": "b1", "profile": "private", "target_id": "t1"});
        let record = json!({"identity": handoff_target(&selection), "kind": "session"});
        connection
            .execute(
                "INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state,generation)
                 VALUES ('chat','turn','call','h-live',?,'taken','7')",
                [record.to_string()],
            )
            .unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let db_bg = db.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let handle = std::thread::spawn(move || {
            wait_for_handoff(&db_bg, "chat", "h-live", &cancel_bg, Duration::from_secs(5))
        });
        for _ in 0..50 {
            if has_live_handoff_waiter("h-live") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(has_live_handoff_waiter("h-live"));
        let handoff = json!({"id": "h-live", "kind": "session"});
        mark_handoff_returned(&db, "chat", &handoff, &json!(7)).unwrap();
        let outcome = handle.join().unwrap().unwrap().unwrap();
        assert_eq!(outcome.0, "returned");
        assert_eq!(outcome.1, Some(json!(7)));
    }

    #[test]
    fn open_handoff_attaches_to_existing_user_control_and_wakes_waiter_on_return() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        crate::webui::initialize(&connection).unwrap();
        crate::ui_persistence::initialize(&connection).unwrap();
        let future_ms = browser_client::milliseconds() + 60_000;
        connection
            .execute(
                "INSERT INTO ui_browser_control(chat_id,epoch,owner,authority,expires_ms) VALUES ('chat','ep','user',?,?)",
                params![json!({"generation": 12, "grant_id": "g12"}).to_string(), future_ms],
            )
            .unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let selection = json!({"browser_id": "chrome-1", "profile": "chrome", "target_id": "tab-1"});
        let handoff = open_handoff(&db, "chat", "turn-1", &selection, "session", "Complete CAPTCHA", None, None).unwrap();
        assert_eq!(handoff["state"], "taken");
        let handoff_id = handoff["id"].as_str().unwrap().to_owned();

        let db_bg = db.clone();
        let id_bg = handoff_id.clone();
        let cancel_bg = Arc::new(AtomicBool::new(false));
        let cancel_thread = Arc::clone(&cancel_bg);
        let waiter = std::thread::spawn(move || {
            wait_for_handoff(&db_bg, "chat", &id_bg, &cancel_thread, Duration::from_secs(5))
        });
        for _ in 0..50 {
            if has_live_handoff_waiter(&handoff_id) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(has_live_handoff_waiter(&handoff_id));
        let matched = lease_handoff(&db, "chat", "return", &json!({"controlGeneration": 12}), &selection, "ep")
            .unwrap()
            .expect("return should match handoff attached to active user generation");
        assert_eq!(matched["id"], handoff_id);
        mark_handoff_returned(&db, "chat", &matched, &json!(12)).unwrap();
        let outcome = waiter.join().unwrap().unwrap().unwrap();
        assert_eq!(outcome.0, "returned");
        assert_eq!(outcome.1, Some(json!(12)));
    }

    #[test]
    fn defer_open_handoffs_scopes_by_turn_and_wakes_live_waiters() {
        let connection = test_connection(false);
        let t1_target = json!({"identity":{"browser":"b","profile":"chrome","tab":"t1"},"kind":"session","offered_turn":"turn-1"});
        let t2_target = json!({"identity":{"browser":"b","profile":"chrome","tab":"t2"},"kind":"session","offered_turn":"turn-2"});
        connection
            .execute(
                "INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state) VALUES ('chat','root-1','session:t1','h-1',?,'waiting')",
                [t1_target.to_string()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state) VALUES ('chat','root-2','session:t2','h-2',?,'taken')",
                [t2_target.to_string()],
            )
            .unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let db_bg = db.clone();
        let cancel_bg = Arc::new(AtomicBool::new(false));
        let cancel_thread = Arc::clone(&cancel_bg);
        let waiter = std::thread::spawn(move || {
            wait_for_handoff(&db_bg, "chat", "h-1", &cancel_thread, Duration::from_secs(5))
        });
        for _ in 0..50 {
            if has_live_handoff_waiter("h-1") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(has_live_handoff_waiter("h-1"));

        let deferred = {
            let conn = database(&db).unwrap();
            defer_open_handoffs(&conn, "chat", Some("turn-1")).unwrap()
        };
        assert_eq!(deferred, vec!["h-1".to_owned()]);
        wake_deferred_handoffs(&deferred);

        let outcome = waiter.join().unwrap().unwrap().unwrap();
        assert_eq!(outcome.0, "deferred");
        let conn = database(&db).unwrap();
        let states: Vec<(String, String)> = conn
            .prepare("SELECT id, state FROM ui_browser_handoffs WHERE chat='chat' ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(states, vec![("h-1".into(), "deferred".into()), ("h-2".into(), "taken".into())]);
    }

    #[test]
    fn defer_handoff_releases_user_control_and_clears_handoff_state() {
        let connection = test_connection(false);
        let future_ms = browser_client::milliseconds() + 60_000;
        let auth = json!({"generation": 5, "grant_id": "g5"});
        connection
            .execute(
                "INSERT INTO ui_browser_control(chat_id,epoch,owner,authority,expires_ms) VALUES ('chat','ep','user',?,?)",
                params![auth.to_string(), future_ms],
            )
            .unwrap();
        let target = json!({"identity":{"browser":"b","profile":"chrome","tab":"t1"},"kind":"session","offered_turn":"turn-1"});
        connection
            .execute(
                "INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state,generation) VALUES ('chat','turn-1','session:t1','h-defer',?,'taken','5')",
                [target.to_string()],
            )
            .unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();

        let res = operation(&db, "chat", "lease", &json!({"action": "defer-handoff", "handoffId": "h-defer"})).unwrap();
        assert_eq!(res["deferred"], json!(true));
        assert!(res["lockedBy"].is_null());
        assert!(res["handoff"].is_null());

        let conn = database(&db).unwrap();
        assert!(control_record(&conn, "chat").unwrap().is_none());
        let state: String = conn
            .query_row("SELECT state FROM ui_browser_handoffs WHERE id='h-defer'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(state, "deferred");
    }
}
