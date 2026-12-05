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
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tiny_http::{Header, Method, Request, Response};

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
    matches!(browser_error_code(error).as_deref(),
        Some("browser_binding_changed" | "browser_not_launched" | "target_not_owned" | "cdp_unavailable"))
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

fn form_document_matches(handoff: &Value, selection: &Value) -> bool {
    handoff["kind"] != "form" || selection["document_id"].as_str()
        .is_some_and(|document| !document.is_empty() && handoff["document_id"] == document)
}

pub(crate) fn pending_handoff(db: &Database, chat: &str) -> io::Result<Option<Value>> {
    pending_handoff_for(db, chat, HandoffLookup::Any)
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
    let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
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
         AND (?3 IS NULL OR id=?3)
         AND (?4 IS NULL OR (state='taken' AND generation=?4))
         ORDER BY COALESCE(json_extract(target,'$.kind'),'') IN ('form','session'),rowid DESC"
    ).map_err(io::Error::other)?.query_map(params![chat,identity,id,generation], |row| {
        Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?,
            row.get::<_,String>(2)?, row.get::<_,String>(3)?))
    }).map_err(io::Error::other)?.collect::<Result<Vec<_>,_>>().map_err(io::Error::other)?;
    for (turn,id,target,state) in rows {
        let target: Value = serde_json::from_str(&target)?;
        if matches!(target["kind"].as_str(), Some("form" | "session"))
            || crate::ui_questions::active(&connection, chat, &turn).map_err(io::Error::other)? {
            return Ok(Some(json!({"id":id,"turn_id":turn,"target":target["identity"],"state":state,
                "kind":target["kind"],"field":target["field"],"tab_handle":target["identity"]["tab"],
                "document_id":target["document_id"]})));
        }
    }
    Ok(None)
}

pub(crate) fn offer_tab_handoff(db: &Database, chat: &str, turn: &str, selection: &Value, kind: &str, field: &str) -> io::Result<Value> {
    let root = crate::ui_task_completion::scope(db, turn)?;
    let identity = handoff_target(selection);
    let (key, document) = if kind == "form" {
        let document = selection["document_id"].as_str().filter(|document| !document.is_empty())
            .ok_or_else(|| io::Error::other("Wait for the original form to become readable"))?;
        (format!("form:{identity}:{document}:{field}"), Some(document))
    } else {
        (format!("session:{identity}"), None)
    };
    let record = json!({"kind":kind,"identity":identity,"field":field,"document_id":document});
    let mut connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let transaction = connection.transaction().map_err(io::Error::other)?;
    let mut offered = transaction.execute(
        "INSERT OR IGNORE INTO ui_browser_handoffs(chat,turn,call_id,id,target,state) VALUES (?,?,?,?,?,'waiting')",
        params![chat, root, key, uuid::Uuid::new_v4().simple().to_string(), record.to_string()],
    ).map_err(io::Error::other)? != 0;
    if kind == "session" && !offered {
        // Return checks that the expired view is gone. A later expiration can
        // therefore open a new handoff even on the same single-page document.
        offered = transaction.execute(
            "UPDATE ui_browser_handoffs SET state='waiting',generation=NULL WHERE chat=? AND turn=? AND call_id=? AND state='returned'",
            params![chat, root, key],
        ).map_err(io::Error::other)? != 0;
    }
    let (id, state): (String, String) = transaction.query_row(
        "SELECT id,state FROM ui_browser_handoffs WHERE chat=? AND turn=? AND call_id=?",
        params![chat, root, key], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(io::Error::other)?;
    if offered {
        let label = if kind == "form" { format!("Manual selection needed for {field}") }
            else { "Website session expired. Sign in on the original tab".to_owned() };
        crate::webui::insert_event(&transaction, chat, turn, "event", json!({
            "kind":"browser_manual_handoff","label":label,
            "payload":{"handoff_id":id,"field":field,"kind":kind,"tab_handle":identity["tab"]},
        })).map_err(io::Error::other)?;
    }
    transaction.commit().map_err(io::Error::other)?;
    if offered { crate::ui_session_events::notify(); }
    Ok(json!({"id":id,"state":state,"kind":kind,"offered":offered,"tab_handle":identity["tab"]}))
}

pub(crate) fn returned_tab_handoffs(db: &Database, chat: &str, selection: &Value, observed_document: &Value) -> io::Result<Vec<String>> {
    let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let identity = handoff_target(selection).to_string();
    let mut query = connection.prepare(
        "SELECT id FROM ui_browser_handoffs WHERE chat=? AND state='returned'
         AND json_extract(target,'$.identity')=?
         AND (json_extract(target,'$.kind') IS NOT 'form' OR json_extract(target,'$.document_id')=?)
         ORDER BY rowid DESC LIMIT 16",
    ).map_err(io::Error::other)?;
    let document = observed_document.as_str().filter(|document| !document.is_empty());
    let rows = query.query_map(params![chat,identity,document], |row| row.get(0)).map_err(io::Error::other)?;
    rows.collect::<Result<_, _>>().map_err(io::Error::other)
}

fn mark_handoff_taken(db: &Database, chat: &str, handoff: &Value, authority: &Value) -> io::Result<()> {
    let updated = db.lock().map_err(|_| io::Error::other("database unavailable"))?.execute(
        "UPDATE ui_browser_handoffs SET state='taken',generation=?
         WHERE chat=? AND id=? AND state IN ('waiting','taken')",
        params![authority["generation"].to_string(),chat,handoff["id"].as_str()],
    ).map_err(io::Error::other)?;
    if updated != 1 {
        return Err(io::Error::other("Browser handoff changed"));
    }
    Ok(())
}

fn mark_handoff_returned(db: &Database, chat: &str, handoff: &Value, generation: &Value) -> io::Result<()> {
    db.lock().map_err(|_| io::Error::other("database unavailable"))?.execute(
        "UPDATE ui_browser_handoffs SET state='returned'
         WHERE chat=? AND id=? AND state='taken' AND generation=?",
        params![chat,handoff["id"].as_str(),generation.to_string()],
    ).map_err(io::Error::other)?;
    crate::ui_session_events::notify();
    Ok(())
}

pub(crate) fn handoff_record(db: &Database, chat: &str, turn: &str, call: &str) -> io::Result<Option<Value>> {
    let target: Option<String> = db.lock().map_err(|_| io::Error::other("database unavailable"))?
        .query_row(
            "SELECT target FROM ui_browser_handoffs WHERE chat=? AND turn=? AND call_id=?",
            params![chat,turn,call], |row| row.get(0),
        ).optional().map_err(io::Error::other)?;
    target.map(|value| serde_json::from_str(&value).map_err(io::Error::from)).transpose()
}

pub(crate) fn wait_for_handoff(
    db: &Database, chat: &str, turn: &str, call: &str, record: &Value,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<Vec<String>> {
    use std::sync::atomic::Ordering;
    let identity = &record["identity"];
    let target = record.to_string();
    let inserted = {
        let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        connection.execute(
            "INSERT OR IGNORE INTO ui_browser_handoffs(chat,turn,call_id,id,target,state)
             VALUES (?,?,?,?,?,'waiting')",
            params![chat,turn,call,uuid::Uuid::new_v4().simple().to_string(),target],
        ).map_err(io::Error::other)?
    };
    if inserted > 0 {
        crate::webui::emit(db, chat, turn, "event", json!({
            "kind":"browser_manual_handoff",
            "label":"Browser verification needs your input",
            "payload":{"tool_name":"browser_sign_in_handoff"}
        }))?;
    }
    kageha_contracts::request_budget::waiting(|| kageha_runtime::lifecycle::while_waiting(|| {
        let mut next_keepalive = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            {
                let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
                if cancel.load(Ordering::Relaxed)
                    || !crate::ui_questions::active(&connection, chat, turn).map_err(io::Error::other)? {
                    connection.execute(
                        "UPDATE ui_browser_handoffs SET state='deferred' WHERE chat=? AND turn=? AND call_id=?",
                        params![chat,turn,call],
                    ).map_err(io::Error::other)?;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "Browser handoff cancelled"));
                }
                let (original,state): (String,String) = connection.query_row(
                    "SELECT target,state FROM ui_browser_handoffs WHERE chat=? AND turn=? AND call_id=?",
                    params![chat,turn,call], |row| Ok((row.get(0)?,row.get(1)?)),
                ).map_err(io::Error::other)?;
                let original: Value = serde_json::from_str(&original)?;
                if &original["identity"] != identity || state == "deferred" {
                    return Err(crate::ui_tools::tool_error(io::ErrorKind::WouldBlock,
                        "browser_sign_in_pending", false,
                        "The browser handoff was deferred or the original tab changed. Preserve the draft and review any pending action."));
                }
                if state == "returned" {
                    return Ok(serde_json::from_value(original["receipts"].clone())?);
                }
            }
            if std::time::Instant::now() >= next_keepalive {
                // Read-only RPCs keep a managed private profile active while
                // the pane is closed. They never create an input lease.
                if let Ok(mut client) = connect(db, chat, "user") {
                    let _ = client.selection();
                }
                next_keepalive = std::time::Instant::now() + Duration::from_secs(30);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }))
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
    if !matches!(profile, "private" | "alternate") {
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
        ("browser_profile_disconnected", format!("The {profile} browser is not connected, so no page was opened and nothing was sent. Do not call browser_open for {profile} again. Ask the user to reconnect {profile} in the Browser panel, or open the page with profile private if signing in is not needed."))
    } else {
        ("browser_not_connected", format!("The {profile} browser is not connected, so no page was opened and nothing was sent. Take a browser_tabs reading, then try browser_open once more; if it fails again, tell the user the browser is unavailable."))
    };
    Err(crate::ui_tools::tool_error(io::ErrorKind::Other, code, false, &summary))
}

pub(crate) fn preview_status(db: &Database, chat: &str, selection: &Value) -> io::Result<Value> {
    let painted = db.lock().map_err(|_| io::Error::other("database unavailable"))?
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

pub(crate) fn inspection_selection(
    db: &Database,
    chat: &str,
    prepared: Client,
) -> io::Result<(Client, Value)> {
    let (mut client, reused) = connect_routed(db, chat, "agent", true, Some(prepared))?;
    let selection = match client.selection() {
        Err(error) if reused && browser_error_code(&error).is_none() => {
            client = connect(db, chat, "agent")?;
            client.selection()?
        }
        result => result?,
    };
    Ok((client, selection))
}

fn connect_routed(
    db: &Database,
    chat: &str,
    actor: &str,
    start: bool,
    prepared: Option<Client>,
) -> io::Result<(Client, bool)> {
    let _guard = crate::docker_desktop::lock(chat);
    let machine = {
        let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        crate::docker_desktop::binding(&connection, chat).map_err(io::Error::other)?
    };
    let remote = crate::ui_remote::selection(db, chat).map_err(|(_, error)| io::Error::other(error))?;
    let hosted = if let Some(machine) = machine {
        crate::docker_desktop::validate(db, chat, &machine)?;
        crate::machine_io::register(db, chat, &machine)?;
        true
    } else if let Some(session) = crate::linux_session::for_chat(db, chat, &remote, start)? {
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
    if actor == "agent" && !crate::docker_desktop::selected(db, chat)?
        && crate::ui_remote::selection(db, chat).map_err(|(_, error)| io::Error::other(error))?.is_null()
    {
        require_managed_target(db, chat)?;
    }
    let client = connect(db, chat, actor)?;
    claim_client(db, chat, actor, force, client)
}

fn claim_client(
    db: &Database,
    chat: &str,
    actor: &str,
    force: bool,
    mut client: Client,
) -> io::Result<(Client, Value)> {
    let connection = db
        .lock()
        .map_err(|_| io::Error::other("database unavailable"))?;
    if let Some(user) = crate::docker_desktop::user_driving(&connection, chat).map_err(io::Error::other)? {
        if user != (actor == "user") {
            return Err(io::Error::other("The other driver controls the Linux desktop"));
        }
    }
    let prior = connection
        .query_row(
            "SELECT epoch,owner,authority,expires_ms FROM ui_browser_control WHERE chat_id=?",
            [chat],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, u64>(3)?,
                ))
            },
        )
        .optional()
        .map_err(io::Error::other)?;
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

pub(crate) fn release(db: &Database, chat: &str, actor: &str, authority: &Value) -> io::Result<()> {
    let mut client = connect(db, chat, actor)?;
    client.call("release_control", json!({}), Some(authority))?;
    db.lock()
        .map_err(|_| io::Error::other("database unavailable"))?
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
    let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    crate::docker_desktop::user_driving(&connection, chat).map_err(io::Error::other)
}

pub(crate) fn release_user_control(connection: &Connection, chat: &str) -> io::Result<()> {
    let prior = connection
        .query_row(
            "SELECT epoch,owner,authority,expires_ms FROM ui_browser_control WHERE chat_id=?",
            [chat],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, u64>(3)?,
                ))
            },
        )
        .optional()
        .map_err(io::Error::other)?;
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
    let tabs: Vec<Value> = selection["tabs"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .enumerate()
        .map(|(index, tab)| {
            json!({
                "index":index,"tabHandle":tab["target_id"],"url":tab["url"],"title":tab["title"],
                "active":tab["target_id"]==selection["target_id"]
            })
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
        "id":item["name"],"backend":"rust","mode":if matches!(item["name"].as_str(),Some("private"|"alternate"|"machine")) {"private"}else{"personal"},
        "connected":item["connected"],"selected":item["selected"],"title":item["name"]
    })).collect();
    let layout = if selection["layout"].is_object() {
        json!({"mode":"panel","width":selection["layout"]["width"],"height":selection["layout"]["height"]})
    } else {
        json!({"mode":"native"})
    };
    let decision_route = crate::ui_browser_decisions::current_route(
        &*db.lock().map_err(|_| io::Error::other("database unavailable"))?, chat).unwrap_or(Value::Null);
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
        let same_tab = handoff["target"] == handoff_target(&selection);
        let same_document = form_document_matches(&handoff, &selection);
        let ready = same_tab && same_document && preview_status(db, chat, &selection)
            .is_ok_and(|status| status["displayed"] == true);
        let state = if same_tab && same_document {
            handoff["state"].as_str().unwrap_or("waiting")
        } else if same_tab && selection["document_id"].as_str().is_some_and(|document| !document.is_empty()) {
            "document-changed"
        } else {
            "reconnect"
        };
        json!({"id":handoff["id"],"tabHandle":handoff["target"]["tab"],"ready":ready,
            "kind":handoff["kind"],"field":handoff["field"],"state":state})
    });
    Ok(
        json!({"sessionId":chat,"bindingId":binding,"revision":selection["revision"],
        "decisionRoute":decision_route,"backend":"rust","selectedBackend":"rust","selectedProfile":profile,"availableProfiles":profiles,
        "canClaimUserTabs":matches!(profile,"chrome"|"comet"),"previewOnly":false,
        "inputStatus":selection["input_status"],"connectionStatus":if connected {"connected"}else{"disconnected"},"connected":connected,
        "owned":matches!(profile,"private"|"alternate"|"machine"),"url":active["url"].as_str().unwrap_or(""),
        "title":active["title"].as_str().unwrap_or(""),"tabs":tabs,
        "loginAccess":if connected && matches!(profile,"chrome"|"comet"){json!({"status":"active"})}else{Value::Null},
        "lockedBy":if owner==Some("user"){Some("user")}else{owner.map(|_|"agent")},
        "agentLocked":owner.is_some_and(|owner|owner!="user"),"canControl":owner.is_none() || owner==Some("user"),
        "controlGeneration":generation,"viewport":selection["viewport"],"layout":layout,
        "screencast":{"available":!frame.is_null() && !selection["viewport"].is_null()},
        "previewAcknowledgment":true,"manualHandoff":handoff,
        "runtimeRecovery":(selection["private_restore_pending"]==true)
            .then_some("Some tabs from the previous browser session have yet to be verified."),
        "targetIdentity":format!("rust:{}:{}",selection["browser_id"].as_str().unwrap_or(""),selection["target_id"].as_str().unwrap_or("")),
        "frameVersion":browser_client::milliseconds(),"frame":frame,"browserSessions":browser_sessions}),
    )
}

fn available_profiles(selection: &Value) -> Vec<String> {
    // Personal profiles are supported choices even when not yet connected.
    // A missing endpoint is explained during attachment rather than hidden.
    if selection["profile"] == "machine" {
        return vec!["machine".to_owned()];
    }
    let mut profiles = vec!["private".to_owned(), "alternate".to_owned(),"chrome".to_owned(),"comet".to_owned()];
    for profile in selection["available_profiles"]
        .as_array()
        .unwrap_or(&Vec::new())
    {
        if let Some(profile) = profile.as_str().filter(|value| *value == "lightpanda") {
            profiles.push(profile.into())
        }
    }
    profiles
}

/// Configured and locally enabled endpoints are discovered by the host. Model
/// and page content cannot supply an attachment endpoint.
fn personal_endpoint(profile: &str) -> Option<String> {
    let key = match profile {
        "chrome" => "KAGEHA_CHROME_CDP_ENDPOINT",
        "comet" => "KAGEHA_COMET_CDP_ENDPOINT",
        _ => return None,
    };
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
        .or_else(|| browser_client::profiles::discover().remove(profile))
}

fn personal_profile_unavailable(profile: &str) -> String {
    let (name, setting) = if profile == "chrome" {
        ("Chrome", "KAGEHA_CHROME_CDP_ENDPOINT")
    } else {
        ("Comet", "KAGEHA_COMET_CDP_ENDPOINT")
    };
    if cfg!(target_os = "macos") && crate::computer_host::configured() {
        return format!("Kageha could not connect to the managed {name} profile. To use your already-open {name} window, choose Mac browser windows in the Browser panel. For a managed profile, set {setting} to its loopback debugging endpoint.");
    }
    let host_guidance = if cfg!(target_os = "linux") {
        " If the Kageha host has a Linux browser configured in headless or desktop mode, choose This host to use it."
    } else {
        ""
    };
    format!("Kageha could not connect to the managed {name} profile. Set {setting} to its loopback debugging endpoint.{host_guidance}")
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

/// Names only. Cookies and unmanaged tabs stay inside each browser.
pub(crate) fn eligible_personal_profiles() -> Vec<&'static str> {
    ["chrome", "comet"].into_iter()
        .filter(|profile| personal_endpoint(profile).is_some_and(|endpoint| personal_port_listening(&endpoint)))
        .collect()
}

fn requested_profile<'a>(intent: &'a str, selected: &'a str, available: &[&'a str]) -> io::Result<&'a str> {
    match intent {
        "selected" => Ok(selected),
        "private" if selected == "alternate" => Ok(selected),
        "private" | "chrome" | "comet" => Ok(intent),
        "personal" if matches!(selected, "chrome" | "comet") => Ok(selected),
        "personal" => match available {
            [only] => Ok(only),
            [] => Err(personal_profile_blocked("Kageha could not find a local Chrome or Comet browser connection. Ask the user to connect a debug-enabled profile in the Browser panel or take control of Private browser and sign in there. Wait for them before opening the page again.")),
            _ => Err(io::Error::other("Multiple personal browsers are available. Use the one named in chat or ask the user to select one in the Browser panel.")),
        },
        _ => Err(io::Error::other("Unknown browser profile choice")),
    }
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
        let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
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
        crate::ui_turn_resume::LIVE_STATUSES),
        params![chat, browser_client::milliseconds()], |row| row.get(0),
    ).map_err(io::Error::other)
}

fn cleanup_call(client: &mut Client, method: &str, params: Value, timeout: Duration) -> io::Result<Value> {
    let deadline = std::time::Instant::now() + timeout;
    // If transport fails after dispatch, keep admissions fenced until the daemon deadline.
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let control = kageha_contracts::execution::Control { cancelled: &cancelled, deadline: Some(deadline) };
    let result = client.call_controlled(method, params, None, &browser_client::unique_id(), &control);
    if result.as_ref().is_err_and(|error| serde_json::from_str::<Value>(&error.to_string())
        .ok().is_none_or(|detail| !detail["error_code"].is_string()))
    {
        std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
        return Err(cleanup_unconfirmed());
    }
    result
}

fn recover_private_capacity(
    host: &crate::ui_tools::Tools<'_>,
    client: &mut Client,
    binding: &Value,
) -> io::Result<Value> {
    let discovered = idle_candidates(host.db, client)?;
    let runtime = crate::runtime_host::store(host.db).map_err(|(_, error)| io::Error::other(error))?;
    let mut connection = host.db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let gate = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    let active = runtime.active().map_err(io::Error::other)?;
    let mut candidates = Vec::new();
    for candidate in discovered {
        let chat = candidate["workspace_id"].as_str().unwrap_or_default();
        if chat != host.chat && !active.iter().any(|run| run.spec.session == chat) && idle_chat(&gate, chat)? {
            candidates.push(candidate);
        }
    }
    if host.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Browser open cancelled"));
    }
    cleanup_call(client, "recover_private_capacity", json!({"binding_id":binding,"candidates":candidates}), Duration::from_secs(8))
}

fn suspend_idle_browsers(db: &Database) -> io::Result<usize> {
    let mut client = Client::connect("browser-maintenance", "agent")?;
    let candidates = idle_candidates(db, &mut client)?;
    if candidates.is_empty() { return Ok(0); }
    let runtime = crate::runtime_host::store(db).map_err(|(_, error)| io::Error::other(error))?;
    let mut closed = 0;
    for candidate in candidates {
        let chat = candidate["workspace_id"].as_str().unwrap_or_default();
        let mut connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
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

fn switch_for_agent(
    host: &crate::ui_tools::Tools<'_>,
    client: &mut Client,
    params: Value,
    url: &str,
) -> io::Result<Value> {
    let target = managed_panel_target(host.db, host.chat)?;
    if let Some(profile) = params["profile"].as_str() {
        enforce_panel_profile(&target, host.turn, profile)?;
    }
    let first = client.call("switch_profile", params.clone(), None);
    let Err(error) = first else { return first };
    let detail = serde_json::from_str::<Value>(&error.to_string()).unwrap_or(Value::Null);
    if params["profile"] != "private" || detail["error_code"] != "browser_capacity_exceeded"
        || !(url == "about:blank" || url.len() <= 2048 && url::Url::parse(url).is_ok_and(|url|
            matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
            && url.username().is_empty() && url.password().is_none()))
    {
        return Err(error);
    }
    match recover_private_capacity(host, client, &params["binding_id"]) {
        Ok(result) if result["launch_error"].is_string() => Err(crate::ui_tools::tool_error(
            io::ErrorKind::Other, "browser_capacity_recovery_launch_failed", false,
            "Kageha closed one idle private browser, but the requested browser could not start.",
        )),
        Ok(result) => Ok(result),
        Err(recovery) => {
            let detail = serde_json::from_str::<Value>(&recovery.to_string()).unwrap_or(Value::Null);
            match detail["error_code"].as_str() {
                Some("action_outcome_uncertain") => Err(cleanup_unconfirmed()),
                Some("browser_capacity_exceeded") => Err(crate::ui_tools::tool_error(
                    io::ErrorKind::Other, "browser_capacity_exceeded", false,
                    "The private browser pool is full. Kageha found no eligible idle session to close.",
                )),
                Some("private_browser_cleanup_unavailable" | "unsupported_method") => Err(error),
                _ => Err(recovery),
            }
        }
    }
}

fn selection_after_agent_switch(client: &mut Client, result: &Value) -> io::Result<Value> {
    let mut selected = client.selection()?;
    if result["capacity_recovery"].is_object() {
        selected["capacity_recovery"] = result["capacity_recovery"].clone();
    }
    Ok(selected)
}

fn private_for_sign_in(
    host: &crate::ui_tools::Tools<'_>, client: &mut Client, selection: &Value, url: &str,
) -> io::Result<Value> {
    url::Url::parse(url).ok()
        .filter(|url| url.scheme() == "https" && url.host_str().is_some()
            && url.username().is_empty() && url.password().is_none())
        .ok_or_else(|| personal_profile_blocked("Use an HTTPS website for sign-in in the Private browser."))?;
    let profile = selection["profile"].as_str().filter(|profile| matches!(*profile, "private" | "alternate"))
        .unwrap_or("private");
    let mut selected = if selection["profile"] == profile && selection["browser_id"].as_str().is_some_and(|id| !id.is_empty()) {
        selection.clone()
    } else {
        let switched = switch_for_agent(host, client, json!({"profile":profile,"binding_id":selection["binding_id"]}), url)?;
        selection_after_agent_switch(client, &switched)?
    };
    if !matches!(selected["profile"].as_str(), Some("private" | "alternate")) {
        return Err(io::Error::other("The browser profile changed during recovery. Inspect browser_tabs."));
    }
    require_connected(&selected)?;
    selected["private_sign_in_fallback"] = json!(true);
    Ok(selected)
}

pub(crate) fn select_for_open(
    host: &crate::ui_tools::Tools<'_>,
    client: &mut Client,
    selection: &Value,
    intent: &str,
    url: &str,
) -> io::Result<Value> {
    let current = selection["profile"].as_str().unwrap_or("private");
    if host.machine.is_some() {
        if current != "machine" || !matches!(intent, "selected" | "private") {
            return Err(io::Error::other("This turn uses Chromium in the Docker workstation"));
        }
        require_connected(selection)?;
        return Ok(selection.clone());
    }

    let personal = |profile: &str| matches!(profile, "chrome" | "comet");
    let epoch = client.epoch.clone();
    let check_control = || -> io::Result<()> {
        if control(host.db, host.chat, &epoch)?.is_some_and(|(owner, _)| owner == "user") {
            return Err(io::Error::other("The user has browser control. Continue after they return it."));
        }
        Ok(())
    };
    check_control()?;
    let target = managed_panel_target(host.db, host.chat)?;
    let choices: Vec<_> = if intent == "personal" && !personal(current) {
        eligible_personal_profiles()
    } else {
        Vec::new()
    };
    let fallback = intent == "personal";
    let profile = match requested_profile(intent, current, &choices) {
        Ok(profile) => profile,
        Err(error) if fallback && personal_connection_lost(&error) => {
            return private_for_sign_in(host, client, selection, url);
        }
        Err(error) => return Err(error),
    };
    enforce_panel_profile(&target, host.turn, profile)?;
    if profile == current && (!personal(profile) || selection["browser_id"].as_str().is_some_and(|id| !id.is_empty())) {
        if profile != "private" || selection["browser_id"].as_str().is_some_and(|id| !id.is_empty()) {
            return Ok(reopen_profile(client, selection)?.unwrap_or_else(|| selection.clone()));
        }
        let switched = switch_for_agent(host, client, json!({"profile":profile,"binding_id":selection["binding_id"]}), url)?;
        return selection_after_agent_switch(client, &switched);
    }

    let mut params = json!({"profile":profile,"binding_id":selection["binding_id"]});
    if personal(profile) {
        let endpoint = match personal_endpoint(profile).filter(|endpoint| personal_port_listening(endpoint)) {
            Some(endpoint) => endpoint,
            None if fallback => return private_for_sign_in(host, client, selection, url),
            None => return Err(personal_profile_blocked(&personal_profile_unavailable(profile))),
        };
        let destination = url::Url::parse(url).ok()
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
            .ok_or_else(|| io::Error::other("Use an HTTP or HTTPS site for a personal profile"))?;
        let origin = destination.origin().ascii_serialization();
        let scope = json!({"binding_id":selection["binding_id"],"profile":profile,"url":url,
            "endpoint_digest":kageha_policy::input_digest(&json!(endpoint))});
        let detail = format!("Share the {profile} browser profile with this chat and open {origin}?");
        if !crate::ui_approvals::require(host.db, host.chat, host.turn, "browser_open", &detail, &scope, host.cancel)? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Sharing the personal browser profile was declined."));
        }
        check_control()?;
        params["endpoint"] = json!(endpoint);
        params["consent"] = json!(true);
    }
    let switched = match switch_for_agent(host, client, params, url) {
        Ok(result) => result,
        Err(error) if fallback && personal_connection_lost(&error) => {
            check_control()?;
            return private_for_sign_in(host, client, selection, url);
        }
        Err(error) => return Err(error),
    };
    let updated = selection_after_agent_switch(client, &switched)?;
    if updated["profile"] != profile {
        return Err(io::Error::other("Browser selection changed. Inspect browser_tabs before continuing."));
    }
    Ok(updated)
}

/// A login link in the navigation bar is common on public pages. Classify the
/// destination and visible interstitial together before suggesting a handoff.
pub(crate) fn access_hint(page: &Value, selection: &Value) -> Option<Value> {
    let tab = selection["tabs"].as_array().and_then(|tabs| tabs.iter()
        .find(|tab| tab["target_id"] == page["target_id"] && tab["url"] == page["url"]));
    let title = page["title"].as_str().or_else(|| tab.and_then(|tab| tab["title"].as_str()))
        .unwrap_or("").trim().to_ascii_lowercase();
    let challenge_frame = page["frames"].as_array().into_iter().flatten().any(|frame| {
        let Some(url) = frame["url"].as_str().and_then(|url| url::Url::parse(url).ok()) else {
            return false;
        };
        url.scheme() == "https" && match url.host_str() {
            Some("www.google.com" | "www.recaptcha.net") => url.path().ends_with("/bframe")
                && url.path().starts_with("/recaptcha/"),
            Some("newassets.hcaptcha.com" | "assets.hcaptcha.com") =>
                url.fragment().is_some_and(|fragment| fragment.split('&').any(|item| item == "frame=challenge")),
            _ => false,
        }
    });
    let challenge = page["text"].as_array().into_iter().flatten().filter_map(Value::as_str)
        .take(64).any(|line| matches!(line.trim().trim_end_matches('.').to_ascii_lowercase().as_str(),
            "performing security verification" | "verify you are human" | "checking your browser"));
    let challenge_prompt = page["text"].as_array().into_iter().flatten().filter_map(Value::as_str)
        .take(128).any(|line| {
            let line = line.trim().to_ascii_lowercase();
            line.starts_with("select all images") || line.starts_with("select all squares")
                || line.starts_with("please click each image")
        });
    if challenge_frame && (challenge_prompt || challenge) || challenge && (title.starts_with("just a moment") || title.contains("security verification") || title.is_empty()) {
        return Some(json!({"kind":"security_check","next":"Hand the interactive check to the user and resume after they return control."}));
    }
    let url = url::Url::parse(page["url"].as_str()?).ok()?;
    let account_host = matches!(url.host_str(), Some("accounts.google.com" | "login.microsoftonline.com" | "login.live.com" | "appleid.apple.com"));
    let login_path = url.path_segments().into_iter().flatten()
        .any(|part| matches!(part.to_ascii_lowercase().as_str(), "login" | "log-in" | "signin" | "sign-in" | "authwall"));
    let controls = page["controls"].as_array().into_iter().flatten();
    let expiry_text = |text: &str| matches!(text.trim().trim_end_matches('.').to_ascii_lowercase().as_str(),
        "your session has expired" | "session expired" | "your session expired" | "your session timed out");
    let expired = page["text"].as_array().into_iter().flatten().filter_map(Value::as_str).any(expiry_text)
        || page["ax"].as_array().into_iter().flatten().any(|node| {
            node["frame_id"] == page["main_frame_id"]
                && matches!(node["role"].as_str(), Some("dialog" | "alertdialog" | "heading"))
                && node["name"].as_str().is_some_and(expiry_text)
        });
    let recovery_control = controls.clone().any(|control| matches!(control["role"].as_str(), Some("button" | "link"))
        && control["name"].as_str().is_some_and(|name| {
            matches!(name.trim().to_ascii_lowercase().as_str(),
                "go back to home page" | "back to home page" | "sign in" | "sign in again" | "log in" | "log in again")
        }));
    if expired && recovery_control {
        return Some(json!({"kind":"session_expired","next":"Use the existing Browser panel handoff to restore access on this tab. Continue independent work, then inspect the same tab after control is returned."}));
    }
    let password_field = controls.clone().any(|control| control["input_type"] == "password");
    let sign_in_control = controls.clone().any(|control| control["role"] == "button" &&
        control["name"].as_str().is_some_and(|name|
            matches!(name.trim().to_ascii_lowercase().as_str(), "sign in" | "log in" | "login")));
    // A guest page can keep its URL and show an account gate over public content.
    let gate_prompt = |text: &str| {
        let text = text.trim().to_ascii_lowercase();
        ["sign in to view", "log in to view", "sign in to continue", "log in to continue"]
            .iter().any(|prefix| text == *prefix || text.strip_prefix(*prefix).is_some_and(|tail|
                tail.starts_with([' ', '.', '!', ':'])))
    };
    let modal = (page["text"].as_array().into_iter().flatten().filter_map(Value::as_str).any(gate_prompt)
        || page["ax"].as_array().into_iter().flatten().any(|node|
            node["frame_id"] == page["main_frame_id"]
                && matches!(node["role"].as_str(), Some("heading" | "dialog" | "StaticText"))
                && node["name"].as_str().is_some_and(gate_prompt)))
        && controls.clone().any(|control| matches!(control["role"].as_str(), Some("button" | "link")) &&
            control["name"].as_str().is_some_and(|name| {
                let name = name.trim().to_ascii_lowercase();
                name.starts_with("sign in with ") || name.starts_with("log in with ")
                    || name.starts_with("continue with ")
                    || matches!(name.as_str(), "sign in" | "log in")
            }));
    if !(account_host || login_path || (password_field && sign_in_control) || modal) {
        return None;
    }
    if matches!(selection["profile"].as_str(), Some("chrome" | "comet" | "cdp")) {
        let next = if cfg!(target_os = "macos") && crate::computer_host::configured() {
            "The managed profile reached sign-in. If the owner authorized an open Mac browser, use the exact window from Mac browser windows and verify sign-in there. Otherwise request a user handoff on this tab."
        } else {
            "The selected profile reached sign-in. Request a user handoff on this tab."
        };
        return Some(json!({"kind":"sign_in","next":next}));
    }
    let eligible = if selection["private_sign_in_fallback"] == true || selection["profile"] == "machine" {
        Vec::new()
    } else {
        eligible_personal_profiles()
    };
    Some(json!({"kind":"sign_in","eligible_personal_profiles":eligible,
        "next":if eligible.is_empty() && selection["profile"] != "machine"
            && cfg!(target_os = "macos") && crate::computer_host::configured() {
            "For requested account data, use an applicable integration or locate the authorized Mac browser with computer_apps and computer_windows. Inspect the exact window to verify the website and sign-in. If none is usable or the user chose private, request sign-in on this tab."
        } else if eligible.is_empty() {
            "Keep this tab open. Ask the user to take control in the Browser panel, sign in on this tab, and return control to resume on the same tab."
        } else {
            "For requested account data, use an applicable integration or open the original URL with profile=personal (or the profile the user named). Verify sign-in there. If the user chose private, keep this tab and request a user handoff."
        }}))
}

pub(crate) fn sign_in_fallback(snapshot: &mut Value, selection: &Value) {
    snapshot["profile_resolution"] = json!({"requested":"personal","used":selection["profile"],
        "reason":"personal_profile_unavailable","tab_handle":snapshot["target_id"],
        "next":"Inspect this tab for the requested account data. If sign-in is required, ask the user to take control in the Browser panel, sign in here, return control, and confirm in chat. Resume with browser_snapshot on this tab."});
    if matches!(snapshot["browser_access"]["kind"].as_str(), Some("sign_in" | "security_check")) {
        snapshot["browser_access"]["eligible_personal_profiles"] = json!([]);
    }
}

fn notify_panel_choice(db: &Database, chat: &str, profile: &Value, action: &str) -> io::Result<()> {
    let profile = match profile.as_str() {
        Some(p @ ("chrome" | "comet" | "private" | "alternate" | "lightpanda" | "embedded" | "machine" | "docker")) => p,
        _ => "selected",
    };
    notify_browser_target(db, chat, &format!(
        "Browser panel update: {action}. The selected managed profile is {profile}. Refresh browser_tabs and observe the selected tab before continuing. Respect user control."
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
            &format!("The user selected an open Mac browser in the right panel (pid {}, window_id {}). Inspect that exact window with computer_inspect before continuing.", target["pid"], target["window_id"])));
    }
    Ok(target)
}

fn enforce_panel_profile(target: &Value, turn: &str, profile: &str) -> io::Result<()> {
    if target["mode"] == "managed" && target["chosen_during_turn"] == turn && target["profile"] != profile {
        return Err(crate::ui_tools::tool_error(io::ErrorKind::WouldBlock, "browser_target_changed", false,
            "The user chose a different browser in the right panel during this turn. Read browser_tabs and use that profile."));
    }
    Ok(())
}

fn active_browser_turn(db: &Connection, chat: &str) -> rusqlite::Result<Option<String>> {
    let request: Option<String> = db.query_row(
        &format!("SELECT request_id FROM native_chat_turns WHERE chat_id=? AND status IN {}", crate::ui_turn_resume::LIVE_STATUSES),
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
    if matches!(target["mode"].as_str(), Some("native" | "managed")) {
        // A different browser can resolve the access blocker. Leave the
        // original tab intact, including any separate manual form handoff.
        tx.execute("UPDATE ui_browser_handoffs SET state='deferred' WHERE chat=? AND state IN ('waiting','taken')
            AND COALESCE(json_extract(target,'$.kind'),'') != 'form'
            AND (?2 IS NULL OR json_extract(target,'$.identity.profile') != ?2)",
            params![chat, target["profile"].as_str()]).map_err(io::Error::other)?;
    }
    tx.commit().map_err(io::Error::other)?;
    drop(connection);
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
        "SELECT CASE WHEN name LIKE 'computer_%' THEN 'computer' ELSE 'browser' END
         FROM (SELECT sequence, json_extract(payload,'$.name') AS name, json_extract(payload,'$.status') AS status
               FROM ui_events WHERE chat_id=? AND event='tool_card' ORDER BY sequence DESC LIMIT 160)
         WHERE status='done' AND name IN (
             'computer_inspect','computer_observe','computer_validate','computer_validate_draft','computer_execute',
             'computer_execute_batch','computer_execute_script',
             'browser_open','browser_navigate','browser_snapshot','browser_inspect','browser_validate',
             'browser_sign_in_handoff','browser_click','browser_fill','browser_upload')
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
                        "kind":handoff["kind"],"field":handoff["field"],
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

fn build_panel_command(action: &str, payload: &Value, selected: &Value) -> io::Result<Value> {
    let mut command = json!({"action": action});
    let keys: &[&str] = match action {
        "click" | "mousedown" | "mouseup" => &["x", "y", "button"],
        "move" => &["x", "y", "buttons"],
        "wheel" => &["x", "y", "deltaX", "deltaY"],
        "type" => &["text"],
        "press" => &["key"],
        "navigate" => &["url"],
        "back" | "forward" | "reload" | "focus" | "tab_new" | "tab_close" => &[],
        _ => return Err(io::Error::other("Unsupported browser action")),
    };
    if action == "tab_close" && payload["tabHandle"] != selected["target_id"] {
        return Err(io::Error::other("browser_binding_changed"));
    }
    for key in keys {
        if payload[*key].is_null() {
            continue;
        }
        command[match *key {
            "deltaX" => "delta_x",
            "deltaY" => "delta_y",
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

fn lease_handoff(db: &Database, chat: &str, action: &str, payload: &Value, selected: &Value, epoch: &str) -> io::Result<Option<Value>> {
    if action == "return" {
        return pending_handoff_for(db, chat, HandoffLookup::Taken(&payload["controlGeneration"]));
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

fn user_lease(db: &Database, chat: &str, epoch: &str, generation: &Value) -> io::Result<Value> {
    let (owner, authority) = control(db, chat, epoch)?
        .ok_or_else(|| io::Error::other("Browser control expired"))?;
    if owner != "user" || *generation != authority["generation"] {
        return Err(io::Error::other("Browser control changed"));
    }
    Ok(authority)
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
        db.lock().map_err(|_| io::Error::other("database unavailable"))?.execute(
            "UPDATE ui_browser_handoffs SET state='deferred'
             WHERE chat=? AND id=? AND state IN ('waiting','taken')",
            params![chat,pending["id"].as_str()],
        ).map_err(io::Error::other)?;
        return Ok(json!({"deferred":true}));
    }
    let action = payload["action"].as_str().unwrap_or("");
    let fast_input = name == "action"
        && matches!(
            action,
            "click" | "mousedown" | "mouseup" | "wheel" | "type" | "press" | "move"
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
    if !(name=="lease" && matches!(payload["action"].as_str(),Some("return"|"renew")))
        && !(name == "connect" && selected["profile"] == "machine") {
        matches(&selected, &payload["bindingId"])?;
    }
    if !matches!(name, "lease")
        && control(db, chat, &client.epoch)?.is_some_and(|(owner, _)| owner != "user")
    {
        return Err(io::Error::other("The agent is using this browser"));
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
                    .ok_or_else(|| io::Error::other("Choose a browser profile"))?
            };
            if !available_profiles(&selected)
                .iter()
                .any(|item| item == profile)
            {
                return Err(io::Error::other("browser_adapter_unavailable"));
            }
            let mut params = json!({"profile":profile,"binding_id":selected["binding_id"]});
            if matches!(profile, "chrome" | "comet") {
                if payload["consent"] != true {
                    return Err(io::Error::other("browser_profile_consent_required"));
                }
                let endpoint = personal_endpoint(profile).filter(|endpoint| personal_port_listening(endpoint))
                    .ok_or_else(|| personal_profile_blocked(&personal_profile_unavailable(profile)))?;
                params["consent"] = json!(true);
                params["endpoint"] = json!(endpoint);
            }
            if let Err(error) = client.call("switch_profile", params, None) {
                if matches!(profile, "chrome" | "comet") && personal_connection_lost(&error) {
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
                if handoff["id"] != payload["handoffId"]
                    || handoff["target"] != handoff_target(&selected) {
                    return Err(io::Error::other("Return to the original browser handoff tab"));
                }
                if !form_document_matches(handoff, &selected) {
                    return Err(io::Error::other("The original form could not be verified. Defer this handoff if the form changed."));
                }
                if action == "take" && preview_status(db, chat, &selected)?["displayed"] != true {
                    return Err(io::Error::other("Wait for the live preview of this tab"));
                }
                if action == "return" && handoff["kind"] == "session" {
                    let page = client.call("observe_tab", json!({"browser_id":selected["browser_id"],
                        "target_id":selected["target_id"],"compact":false}), None)?;
                    if access_hint(&page, &selected).is_some() {
                        return Err(io::Error::other("Restore access on the original tab before returning control"));
                    }
                }
            } else if payload["handoffId"].is_string() {
                return Err(io::Error::other("Browser handoff changed"));
            }
            if selected["profile"] == "machine" && machine_user(db,chat)?.is_some() && matches!(action, "take" | "return") {
                let _guard = crate::docker_desktop::lock(chat);
                if action == "return" {
                    user_lease(db, chat, &client.epoch, &payload["controlGeneration"])?;
                }
                {
                    let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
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
            if action == "take" || action == "renew" {
                if action == "renew" {
                    user_lease(db, chat, &client.epoch, &payload["controlGeneration"])?;
                }
                let (mut claimed, authority) = claim(db, chat, "user", action == "take")?;
                if let Some(handoff) = &handoff {
                    let latest = claimed.selection()?;
                    if handoff["target"] != handoff_target(&latest) || !form_document_matches(handoff, &latest) {
                        release(db, chat, "user", &authority)?;
                        return Err(io::Error::other("The browser tab changed during takeover"));
                    }
                    mark_handoff_taken(db, chat, handoff, &authority)?;
                }
            } else if action == "return" {
                let prior = user_lease(db, chat, &client.epoch, &payload["controlGeneration"])?;
                release(db, chat, "user", &prior)?;
                if let Some(handoff) = &handoff {
                    mark_handoff_returned(db, chat, handoff, &prior["generation"])?;
                }
            } else {
                return Err(io::Error::other("Unsupported browser lease operation"));
            }
        }
        "action" | "layout" => {
            if name == "action" && action == "tab_select" {
                client.call(
                    "select_tab",
                    json!({"binding_id":selected["binding_id"],"browser_id":selected["browser_id"],
                    "target_id":payload["tabHandle"]}),
                    None,
                )?;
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
                let (authority, temporary) = if name == "layout" {
                    if let Some((owner, authority)) = control(db, chat, &client.epoch)? {
                        if owner != "user" {
                            return Err(io::Error::other("The agent is using this browser"));
                        }
                        (authority, false)
                    } else {
                        let (_, authority) = claim(db, chat, "user", false)?;
                        (authority, true)
                    }
                } else {
                    let (owner, authority) = control(db, chat, &client.epoch)?
                        .ok_or_else(|| io::Error::other("Take control before sending input"))?;
                    if owner != "user" || payload["controlGeneration"] != authority["generation"] {
                        return Err(io::Error::other("Browser control changed"));
                    }
                    (authority, false)
                };
                let command = if name == "layout" {
                    if !matches!(payload["mode"].as_str(), Some("panel" | "native")) {
                        return Err(io::Error::other("Unsupported layout mode"));
                    }
                    let dpr = payload["dpr"].as_f64().unwrap_or(1.0).clamp(1.0, 3.0);
                    json!({"action":"layout","size":if payload["mode"]=="panel" {json!({"width":payload["width"],"height":payload["height"],"dpr":dpr})}else{Value::Null}})
                } else {
                    build_panel_command(action, payload, &selected)?
                };
                let result = client.call(
                    "panel_action",
                    json!({"selection":browser_client::target(&selected),
                    "viewport":selected["viewport"],"input":command}),
                    Some(&authority),
                );
                if temporary {
                    let _ = release(db, chat, "user", &authority);
                }
                if let Err(error) = result {
                    invalidate_selection_cache(chat);
                    return Err(error);
                }
                if fast_input && payload["fast"] == true {
                    let owner = control(db, chat, &client.epoch)?.map(|(owner, _)| owner);
                    let agent_locked = owner.as_deref().is_some_and(|o| o != "user");
                    let locked_by = owner;
                    let control_generation = authority.get("generation").cloned();
                    return_pooled_client(chat, "user", client);
                    return Ok(json!({
                        "sessionId": chat,
                        "backend": "rust",
                        "bindingId": selected["binding_id"],
                        "lockedBy": locked_by,
                        "canControl": !agent_locked,
                        "agentLocked": agent_locked,
                        "controlGeneration": control_generation,
                    }));
                }
            }
        }
        _ => return Err(io::Error::other("Unsupported browser operation")),
    }
    selected = client.selection()?;
    cache_selection(chat, &selected);
    if name == "promote" || name == "action" && action == "tab_select" {
        set_panel_target(db, chat, &json!({"mode":"managed","profile":selected["profile"]}))?;
    }
    let change = match (name, payload["action"].as_str()) {
        ("promote", _) => Some("the user chose a browser profile"),
        ("revoke-login", _) => Some("the user detached the personal browser"),
        ("action", Some("tab_select")) => Some("the user selected a managed tab"),
        ("lease", Some("return")) => Some("the user returned browser control"),
        _ => None,
    };
    if let Some(change) = change { notify_panel_choice(db, chat, &selected["profile"], change)?; }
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
                    if !self.viewport.is_empty() && width > 0 && height > 0 {
                        let geometry = format!("{width}x{height}");
                        if geometry != self.viewport {
                            return Ok(None);
                        }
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
        // tiny_http buffers the tail of a chunked body until another read.
        // An unchanged page may go several seconds without another JPEG.
        writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=kageha-frame\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nTransfer-Encoding: chunked\r\n\r\n")?;
        writer.flush()?;
        while let Some(frame) = self.next_frame()? {
            write!(writer, "{:x}\r\n", frame.len())?;
            writer.write_all(&frame)?;
            writer.write_all(b"\r\n")?;
            writer.flush()?;
        }
        writer.write_all(b"0\r\n\r\n")?;
        writer.flush()
    }
}

pub(crate) fn ws_accept_key(key: &str) -> String {
    let mut input = Vec::with_capacity(key.len() + 36);
    input.extend_from_slice(key.as_bytes());
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &input);
    data_encoding::BASE64.encode(digest.as_ref())
}

pub(crate) fn read_ws_frame<R: Read + ?Sized>(stream: &mut R) -> io::Result<Option<(u8, Vec<u8>)>> {
    const MAX_WS_PAYLOAD: usize = 65536;
    let mut assembled = Vec::new();
    let mut first_opcode = None;
    loop {
        let mut head = [0u8; 2];
        match stream.read_exact(&mut head) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && first_opcode.is_none() => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
        let fin = (head[0] & 0x80) != 0;
        let opcode = head[0] & 0x0f;
        let masked = (head[1] & 0x80) != 0;
        if !masked {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Unmasked WebSocket frame"));
        }
        let len = match head[1] & 0x7f {
            n @ 0..=125 => n as usize,
            126 => {
                let mut ext = [0u8; 2];
                stream.read_exact(&mut ext)?;
                u16::from_be_bytes(ext) as usize
            }
            _ => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "WebSocket frame too large"));
            }
        };
        if assembled.len() + len > MAX_WS_PAYLOAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "WebSocket message too large"));
        }
        let mut mask = [0u8; 4];
        stream.read_exact(&mut mask)?;
        let start = assembled.len();
        assembled.resize(start + len, 0);
        stream.read_exact(&mut assembled[start..])?;
        for (i, byte) in assembled[start..].iter_mut().enumerate() {
            *byte ^= mask[i & 3];
        }
        if matches!(opcode, 0x8..=0xA) {
            return Ok(Some((opcode, assembled)));
        }
        if first_opcode.is_none() {
            if opcode == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Unexpected continuation frame"));
            }
            first_opcode = Some(opcode);
        } else if opcode != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Expected continuation frame"));
        }
        if fin {
            return Ok(Some((first_opcode.unwrap_or(0x1), assembled)));
        }
    }
}

pub(crate) fn write_ws_frame<W: Write + ?Sized>(
    stream: &mut W,
    opcode: u8,
    payload: &[u8],
) -> io::Result<()> {
    let mut header = Vec::with_capacity(10);
    header.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len <= 125 {
        header.push(len as u8);
    } else if len <= 65535 {
        header.push(126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    stream.write_all(&header)?;
    stream.write_all(payload)?;
    stream.flush()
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
        "click" | "mousedown" | "mouseup" | "move" | "wheel" | "type" | "press"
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
    let selected = match cached_selection(chat, payload["bindingId"].as_str()) {
        Some(selection) => selection,
        None => {
            let s = match client.selection() {
                Ok(s) => s,
                Err(_) => {
                    let fresh = connect_with_start(db, chat, "user", false)?;
                    *client = fresh;
                    client.selection()?
                }
            };
            cache_selection(chat, &s);
            s
        }
    };
    if selected["binding_id"] != payload["bindingId"] {
        invalidate_selection_cache(chat);
        return Err(io::Error::other(
            "The browser view changed. Wait for the live preview and try again.",
        ));
    }
    let (owner, authority) = control(db, chat, &client.epoch)?
        .ok_or_else(|| io::Error::other("Take control before sending input"))?;
    if owner != "user" || payload["controlGeneration"] != authority["generation"] {
        return Err(io::Error::other("Browser control changed"));
    }
    let command = build_panel_command(action, payload, &selected)?;
    let call_result = client.call(
        "panel_action",
        json!({
            "selection": browser_client::target(&selected),
            "viewport": selected["viewport"],
            "input": command
        }),
        Some(&authority),
    );
    if let Err(error) = call_result {
        invalidate_selection_cache(chat);
        return Err(error);
    }
    Ok(json!({"ok": true, "bindingId": selected["binding_id"]}))
}

fn handle_ws<S: Read + Write + ?Sized>(stream: &mut S, db: &Database, chat: &str) -> io::Result<()> {
    let mut client = take_pooled_client(chat, "user");
    loop {
        let Some((opcode, data)) = read_ws_frame(stream)? else {
            break;
        };
        match opcode {
            0x8 => {
                let _ = write_ws_frame(stream, 0x8, &[]);
                break;
            }
            0x9 => {
                write_ws_frame(stream, 0xA, &data)?;
            }
            0xA => {}
            0x1 => {
                let text = String::from_utf8(data)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid UTF-8"))?;
                let payload: Value = serde_json::from_str(&text)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid JSON"))?;
                let id = payload.get("id").cloned();
                let reply = match dispatch_ws_input(db, chat, &mut client, &payload) {
                    Ok(mut value) => {
                        if let Some(id) = id {
                            value["id"] = id;
                        }
                        value
                    }
                    Err(error) => {
                        let mut value = json!({"ok": false, "error": error.to_string()});
                        if let Some(id) = id {
                            value["id"] = id;
                        }
                        value
                    }
                };
                write_ws_frame(stream, 0x1, reply.to_string().as_bytes())?;
            }
            _ => {}
        }
    }
    if let Some(client) = client {
        return_pooled_client(chat, "user", client);
    }
    Ok(())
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
        return match Client::connect(chat, "user").and_then(|mut client| client.call("recover_private_drafts", json!({}), None)) {
            Ok(value) => { server::response(request, 200, value); Ok(()) }
            Err(_) => { server::response(request, 503, json!({"error":"Private browser draft recovery is unavailable."})); Ok(()) }
        };
    }
    let url = request.url().to_owned();
    if request.method() == &Method::Get && name == "ws" {
        let key = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Sec-WebSocket-Key"))
            .map(|h| h.value.as_str().trim().to_owned())
            .filter(|k| !k.is_empty());
        let Some(key) = key else {
            server::response(request, 400, json!({"error": "Missing Sec-WebSocket-Key"}));
            return Ok(());
        };
        let accept = ws_accept_key(&key);
        let response = Response::empty(101)
            .with_header(Header::from_bytes("Sec-WebSocket-Accept", accept.as_bytes()).unwrap());
        let mut stream = request.upgrade("websocket", response);
        return match handle_ws(&mut *stream, db, chat) {
            Err(error) if server::client_disconnected(&error) => Ok(()),
            result => result,
        };
    }
    let binding =
        super::webui::form_decode(&super::webui::query(&url, "binding")).unwrap_or_default();
    if request.method() == &Method::Post && name == "paint" {
        let payload = super::webui::body(&mut request)?;
        let result = (|| -> io::Result<Value> {
            let selection = if let Some(cached) = cached_selection(chat, payload["bindingId"].as_str()) {
                cached
            } else {
                let mut client = take_pooled_client(chat, "user")
                    .map_or_else(|| connect(db, chat, "user"), Ok)?;
                let selection = match client.selection() {
                    Ok(selection) => selection,
                    Err(_) => {
                        client = connect(db, chat, "user")?;
                        client.selection()?
                    }
                };
                cache_selection(chat, &selection);
                return_pooled_client(chat, "user", client);
                selection
            };
            matches(&selection, &payload["bindingId"])?;
            if payload["displayed"] == false {
                db.lock().map_err(|_| io::Error::other("database unavailable"))?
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
            db.lock().map_err(|_| io::Error::other("database unavailable"))?
                .execute(
                    "INSERT INTO ui_browser_preview(chat_id,binding_id,painted_ms) VALUES (?,?,?)
                     ON CONFLICT(chat_id) DO UPDATE SET binding_id=excluded.binding_id,painted_ms=excluded.painted_ms",
                    params![chat, payload["bindingId"].as_str().unwrap_or(""), browser_client::milliseconds()],
                ).map_err(io::Error::other)?;
            preview_status(db, chat, &selection)
        })();
        match result {
            Ok(value) => server::response(request, 200, value),
            Err(error) => server::response(request, 409, json!({"error":error.to_string()})),
        }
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
            let mut writer = request.into_writer();
            return match frames.write_stream(&mut *writer) {
                Err(error) if server::client_disconnected(&error) => Ok(()),
                result => result,
            };
        }
        return Ok(());
    }
    let result = if request.method() == &Method::Get && name == "state" {
        state(db, chat)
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
        let connection = Connection::open_in_memory().unwrap();
        initialize(&connection).unwrap();
        let selection = |tab| json!({"browser_id":"browser","profile":"comet","target_id":tab,"document_id":"loader"});
        let original = selection("a");
        let other = selection("b");
        for tab in ["a", "b"] {
            let target = json!({"identity":handoff_target(&selection(tab)),"kind":"form","field":"Country","document_id":"loader"});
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
        let mut replacement = original.clone();
        replacement["document_id"] = json!("new-loader");
        assert!(form_document_matches(&handback, &original));
        assert!(!form_document_matches(&handback, &replacement));
        assert!(!form_document_matches(&json!({"kind":"form"}), &original));
        assert!(form_document_matches(&json!({"kind":"session"}), &replacement));
        mark_handoff_returned(&db, "chat", &handback, &json!(7)).unwrap();
        assert_eq!(returned_tab_handoffs(&db, "chat", &original, &json!("loader")).unwrap(), ["a"]);
        assert!(returned_tab_handoffs(&db, "chat", &original, &json!("new-loader")).unwrap().is_empty());
    }

    #[test]
    fn managed_panel_choice_fences_the_active_turn() {
        let connection = Connection::open_in_memory().unwrap();
        crate::ui_store::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        connection.execute_batch("CREATE TABLE native_chat_turns(chat_id,request_id,status);
            INSERT INTO native_chat_turns VALUES ('a','current','running');
            INSERT INTO ui_browser_handoffs(chat,turn,call_id,id,target,state) VALUES
              ('a','turn','call','first','{\"identity\":{\"profile\":\"private\"}}','waiting');").unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        set_panel_target(&db, "a", &json!({"mode":"managed","profile":"private"})).unwrap();
        let target = selected_panel_target(&db, "a").unwrap();
        let turn = crate::webui::turn_id("a", "current");
        assert!(enforce_panel_profile(&target, &turn, "private").is_ok());
        assert!(enforce_panel_profile(&target, &turn, "comet").is_err());
        assert!(enforce_panel_profile(&target, &crate::webui::turn_id("a", "next"), "comet").is_ok());
        let handoff_state = || db.lock().unwrap().query_row("SELECT state FROM ui_browser_handoffs", [],
            |row| row.get::<_, String>(0)).unwrap();
        assert_eq!(handoff_state(), "waiting");
        set_panel_target(&db, "a", &json!({"mode":"managed","profile":"comet"})).unwrap();
        assert_eq!(handoff_state(), "deferred");
    }

    #[test]
    fn native_window_choice_releases_the_waiting_browser_route_in_its_chat() {
        let connection = Connection::open_in_memory().unwrap();
        crate::ui_store::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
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
    fn browser_choice_respects_selected_sessions_and_asks_on_ambiguity() {
        assert_eq!(requested_profile("selected", "private", &["chrome"]).unwrap(), "private");
        assert_eq!(requested_profile("personal", "comet", &["chrome"]).unwrap(), "comet");
        assert_eq!(requested_profile("personal", "private", &["chrome"]).unwrap(), "chrome");
        assert!(requested_profile("personal", "private", &["chrome", "comet"]).is_err());
        let unavailable = requested_profile("personal", "private", &[]).unwrap_err();
        let outcome: Value = serde_json::from_str(&unavailable.to_string()).unwrap();
        assert_eq!(outcome["error_code"], "browser_profile_disconnected");
        assert_eq!(outcome["retryable"], false);
        assert_eq!(requested_profile("private", "chrome", &[]).unwrap(), "private");
        assert_eq!(requested_profile("comet", "chrome", &[]).unwrap(), "comet");
    }

    #[test]
    fn distinguishes_a_public_page_a_login_redirect_and_a_security_interstitial() {
        let selection = json!({"profile":"private"});
        let mut page = json!({"url":"https://example.org/jobs?next=/login", "text":["Sign in"]});
        assert!(access_hint(&page, &selection).is_none());
        page["url"] = json!("https://example.org/uas/login/");
        assert_eq!(access_hint(&page, &selection).unwrap()["kind"], "sign_in");
        assert!(access_hint(&page, &json!({"profile":"comet"})).unwrap()["next"].as_str().unwrap().contains("handoff"));
        page["text"] = json!(["Performing security verification"]);
        assert_eq!(access_hint(&page, &selection).unwrap()["kind"], "security_check");
    }

    #[test]
    fn detects_an_inline_sign_in_gate_without_misclassifying_a_public_sign_in_button() {
        let selection = json!({"profile":"private","private_sign_in_fallback":true});
        let mut page = json!({"url":"https://www.linkedin.com/jobs/search/",
            "controls":[{"role":"button","name":"Sign in with Email"}],
            "text":["Senior AI Engineer Jobs"]});
        assert!(access_hint(&page, &selection).is_none());
        page["ax"] = json!([{"role":"heading","name":"Sign in to view more jobs","frame_id":"main"}]);
        page["main_frame_id"] = json!("main");
        assert_eq!(access_hint(&page, &selection).unwrap()["kind"], "sign_in");
        page["controls"] = json!([]);
        assert!(access_hint(&page, &selection).is_none());
    }

    #[test]
    fn signed_in_choices_do_not_depend_on_launcher_environment() {
        let profiles=available_profiles(&json!({}));
        for name in ["private","alternate","chrome","comet"] {assert!(profiles.iter().any(|profile|profile==name));}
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
        assert!(detail(json!({"profile":"private"}))["summary"].as_str().unwrap().contains("browser_tabs"));
        // A connected browser passes.
        assert!(require_connected(&json!({"profile":"comet","browser_id":"d0d6"})).is_ok());
    }

    #[test]
    fn managed_profile_hint_only_names_available_native_windows() {
        let hint = personal_profile_unavailable("comet");
        assert!(hint.contains("KAGEHA_COMET_CDP_ENDPOINT"));
        assert_eq!(hint.contains("Mac browser windows"),
            cfg!(target_os = "macos") && crate::computer_host::configured());
    }

    #[test]
    fn websocket_handshake_frame_codec_and_panel_commands_work() {
        assert_eq!(ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");

        let msg = br#"{"id":7,"action":"mousedown","x":12,"y":34,"button":"left"}"#;
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut wire = Vec::new();
        wire.push(0x81);
        wire.push(0x80 | (msg.len() as u8));
        wire.extend_from_slice(&mask);
        for (i, b) in msg.iter().enumerate() {
            wire.push(b ^ mask[i & 3]);
        }
        let mut cursor = io::Cursor::new(wire);
        let (opcode, decoded) = read_ws_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(opcode, 0x1);
        assert_eq!(decoded, msg);

        let mut out = Vec::new();
        write_ws_frame(&mut out, 0x1, br#"{"ok":true}"#).unwrap();
        assert_eq!(out[0], 0x81);
        assert_eq!(out[1], 11);
        assert_eq!(&out[2..], br#"{"ok":true}"#);

        let selected = json!({"target_id": "tab-1"});
        let mv = build_panel_command("move", &json!({"x": 10, "y": 20, "buttons": 1}), &selected).unwrap();
        assert_eq!(mv, json!({"action": "move", "x": 10, "y": 20, "buttons": 1}));
        let down = build_panel_command("mousedown", &json!({"x": 5, "y": 6, "button": "left"}), &selected).unwrap();
        assert_eq!(down, json!({"action": "mousedown", "x": 5, "y": 6, "button": "left"}));
        let up = build_panel_command("mouseup", &json!({"x": 5, "y": 6, "button": "left"}), &selected).unwrap();
        assert_eq!(up, json!({"action": "mouseup", "x": 5, "y": 6, "button": "left"}));
    }
}
