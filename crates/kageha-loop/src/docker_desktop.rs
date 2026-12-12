//! Chat-owned Linux X11 display host (remote SSH desktop or local Linux X11 session).
use crate::{
    computer_host::pointer::PointerHistory,
    http::{Method, Request},
    webui::Database,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
};

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_x11_desktops(
        chat TEXT PRIMARY KEY, name TEXT NOT NULL, user_control INTEGER NOT NULL DEFAULT 0,
        agent_access INTEGER NOT NULL DEFAULT 1, user_frame TEXT, agent_frame TEXT)",
    )
}

static LOCKS: [Mutex<()>; 32] = [const { Mutex::new(()) }; 32];
static POINTERS: Mutex<VecDeque<DesktopPointer>> = Mutex::new(VecDeque::new());
static POINTER_SCOPE: AtomicU64 = AtomicU64::new(1);

struct DesktopPointer {
    chat: String,
    epoch: String,
    width: u32,
    height: u32,
    scope: u64,
    history: PointerHistory,
}

fn clear_pointer(chat: &str) {
    POINTERS.lock().unwrap_or_else(|p| p.into_inner()).retain(|p| p.chat != chat);
}

fn record_pointer(chat: &str, epoch: &str, width: u32, height: u32, args: &Value, words: &[String]) {
    if !matches!(args["action"].as_str(), Some("click" | "move" | "drag" | "drag_handle" | "scroll")) {
        return;
    }
    let mut pointers = POINTERS.lock().unwrap_or_else(|p| p.into_inner());
    let previous = pointers.iter().position(|p| p.chat == chat).and_then(|i| pointers.remove(i));
    let mut pointer = previous
        .filter(|p| p.epoch == epoch && p.width == width && p.height == height)
        .unwrap_or_else(|| DesktopPointer {
            chat: chat.into(),
            epoch: epoch.into(),
            width,
            height,
            scope: POINTER_SCOPE.fetch_add(1, Ordering::Relaxed),
            history: PointerHistory::default(),
        });
    pointer.history.record_desktop(args, words, width, height);
    pointers.push_back(pointer);
    if pointers.len() > 32 { pointers.pop_front(); }
}

pub(crate) fn lock(chat: &str) -> std::sync::MutexGuard<'static, ()> {
    let mut hash = DefaultHasher::new();
    chat.hash(&mut hash);
    LOCKS[hash.finish() as usize % LOCKS.len()].lock().unwrap_or_else(|p| p.into_inner())
}

fn database(db: &Database) -> std::sync::MutexGuard<'_, Connection> {
    db.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn user_driving(db: &Connection, chat: &str) -> rusqlite::Result<Option<bool>> {
    db.query_row("SELECT user_control FROM ui_x11_desktops WHERE chat=?", [chat], |r| r.get(0)).optional()
}

pub(crate) fn change_driver(db: &Connection, chat: &str, user: bool) -> io::Result<()> {
    crate::web_browser::clear_control(db, chat)?;
    db.execute("UPDATE ui_x11_desktops SET user_control=?,user_frame=NULL,agent_frame=NULL WHERE chat=?", params![user, chat])
        .map_err(io::Error::other)?;
    clear_pointer(chat);
    Ok(())
}

pub(crate) fn busy(db: &Connection, chat: &str) -> rusqlite::Result<bool> {
    db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=?1 AND status IN {}
              UNION ALL SELECT 1 FROM ui_jobs WHERE parent_chat=?1 AND state IN ('queued','running','waiting_input'))",
            crate::runtime_host::LIVE_STATUSES
        ),
        [chat],
        |r| r.get(0),
    )
}

pub(crate) fn private_directory(db: &Database, chat: &str, child: &str) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let path = crate::ui_uploads::root(db, chat)?.join(child);
    match std::fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    crate::browser_client::private(&path)?;
    if !std::fs::symlink_metadata(&path)?.is_dir() {
        return Err(io::Error::other("Invalid workspace directory"));
    }
    Ok(path)
}

struct Desktop {
    name: String,
    user: bool,
    access: bool,
    session: crate::linux_session::Session,
}

impl Desktop {
    fn provider(&self) -> &'static str { self.session.provider() }

    fn state(&self, chat: &str) -> Value {
        let (epoch, error) = match self.session.running(false, &AtomicBool::new(false)) {
            Ok(running) => (Some(running.epoch), None),
            Err(_) => (None, Some("Start or reconnect the Linux desktop. Check the Linux session helper if it does not start.")),
        };
        json!({
            "provider": self.provider(), "runtime": "rust", "app": "Linux Desktop", "sessionId": chat,
            "localProvider": crate::computer_host::local_provider(),
            "available": true, "connected": epoch.is_some(), "previewAvailable": epoch.is_some(),
            "canControl": self.user, "serviceEpoch": epoch, "containerName": Value::Null,
            "lockedBy": if self.user { "user" } else { "agent" }, "inputAuthorized": self.access, "error": error
        })
    }

    fn generation(&self, cancel: &AtomicBool) -> io::Result<String> {
        Ok(self.session.running(false, cancel)?.epoch)
    }
}

fn linux_desktop(db: &Database, chat: &str, remote: &Value, remember: bool) -> io::Result<Option<Desktop>> {
    if crate::linux_session::mode(remote) != Some("desktop") { return Ok(None); }
    let session = crate::linux_session::for_chat(db, chat, remote, remember)?.expect("desktop mode");
    let db = database(db);
    if remember { remember_display(&db, chat, &session.key)?; }
    let (user, access) = db
        .query_row("SELECT user_control,agent_access FROM ui_x11_desktops WHERE chat=? AND name=?", params![chat, session.key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional().map_err(io::Error::other)?.unwrap_or((false, true));
    Ok(Some(Desktop { name: session.key.clone(), user, access, session }))
}

pub(crate) fn remember_display(db: &Connection, chat: &str, key: &str) -> io::Result<()> {
    db.execute(
        "INSERT INTO ui_x11_desktops(chat,name) VALUES(?,?) ON CONFLICT(chat) DO UPDATE SET
         name=excluded.name,user_control=0,agent_access=1,user_frame=NULL,agent_frame=NULL WHERE name!=excluded.name",
        params![chat, key],
    ).map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn computer_admin(db: &Database, chat: &str, command: &str) -> io::Result<Value> {
    let message: String = match command.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["/computer"] | ["/computer", "help" | "?" | "-h" | "--help"] =>
            "Open Computer to see the desktop for the selected execution target. Send /computer followed by a task, or use /computer status.".into(),
        ["/computer", "status" | "doctor"] if chat.is_empty() => "Select a chat to check its desktop readiness.".into(),
        ["/computer", "status" | "doctor"] => {
            let _guard = lock(chat);
            let remote = crate::ui_remote::selection(db, chat).map_err(|(_, e)| io::Error::other(e))?;
            let state = if let Some(d) = linux_desktop(db, chat, &remote, false)? { d.state(chat) }
                else if remote.is_null() { crate::computer_host::status(chat) }
                else { json!({"error": "The selected SSH host is configured for shell and files. Enable Remote desktop in Settings to use its Linux display."}) };
            if let Some(detail) = state["error"].as_str() { detail.into() }
            else if state["connected"] == true { "The selected desktop is connected.".into() }
            else if state["available"] == true { "Open Computer to start or reconnect the selected desktop.".into() }
            else { "Desktop control is not available for this target.".into() }
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "Send a desktop task in chat as /computer <task>")),
    };
    Ok(json!({"ok": true, "message": message}))
}

fn capture(db: &Database, chat: &str, d: &Desktop, owner: &str, cancel: &AtomicBool) -> io::Result<Value> {
    let generation = d.session.running(owner != "panel", cancel)?.epoch;
    let bytes = d.session.operation("frame", &generation, &[], cancel, 4 * 1024 * 1024)?;
    let (width, height) = image::ImageReader::new(io::Cursor::new(&bytes))
        .with_guessed_format()?.into_dimensions().map_err(io::Error::other)?;
    let frame = format!("{}:{}:{}:{}:{}:{}", uuid::Uuid::new_v4(), crate::ui_store::now() as u64, width, height, owner, generation);
    let assignments = if owner == "panel" { "user_frame=json_array(?,json_extract(user_frame,'$[0]'))" } else { "agent_frame=?" };
    database(db).execute(&format!("UPDATE ui_x11_desktops SET {assignments} WHERE chat=? AND name=?"), params![frame, chat, d.name]).map_err(io::Error::other)?;
    let pointer = if owner == "panel" && !d.user && d.access {
        POINTERS.lock().unwrap_or_else(|p| p.into_inner()).iter()
            .find(|p| p.chat == chat && p.epoch == generation && p.width == width && p.height == height)
            .map(|p| p.history.desktop_view(&generation, p.scope))
    } else { None };
    Ok(json!({"status":"ok","frame_id":frame,"observation_id":frame,"service_epoch":generation,"agent_pointer":pointer,
        "result":{"width":width,"height":height,"image":{"mime_type":"image/jpeg","data":data_encoding::BASE64.encode(&bytes)}}}))
}

fn action(d: &Desktop, args: &Value, width: u32, height: u32, epoch: &str, cancel: &AtomicBool) -> io::Result<Vec<String>> {
    let act = args["action"].as_str().unwrap_or("");
    if matches!(act, "terminal" | "launch") {
        let app = if act == "terminal" { None } else {
            Some(args["app"].as_str().filter(|n| n.len() <= 80
                && n.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
                .ok_or_else(|| io::Error::other("Invalid Linux desktop action or arguments"))?)
        };
        return d.session.operation(act, epoch, &app.into_iter().collect::<Vec<_>>(), cancel, 4096).map(|_| Vec::new());
    }
    let words = kageha_computer::backends::linux::xdotool_args_for_action(act, args, width, height).map_err(io::Error::other)?;
    let arguments: Vec<_> = words.iter().map(String::as_str).collect();
    d.session.operation("input", epoch, &arguments, cancel, 4096)?;
    Ok(words)
}

fn input(db: &Database, chat: &str, d: &Desktop, owner: &str, frame: &str, args: &Value, cancel: &AtomicBool) -> io::Result<Value> {
    let panel = owner == "panel";
    if panel != d.user || (!panel && !d.access) {
        return Err(io::Error::other("Control belongs to another driver or agent access is disabled"));
    }
    let parts: Vec<_> = frame.splitn(6, ':').collect();
    if parts.len() != 6 || parts[4] != owner
        || (crate::ui_store::now() as u64).saturating_sub(parts[1].parse().unwrap_or(0)) > 30
        || parts[5] != d.generation(cancel)?
    {
        return Err(io::Error::other("Observe the Linux desktop again before input"));
    }
    let pred = if panel { "EXISTS(SELECT 1 FROM json_each(user_frame) WHERE value=?)" } else { "agent_frame=?" };
    let n = database(db).execute(&format!("UPDATE ui_x11_desktops SET user_frame=NULL,agent_frame=NULL WHERE chat=? AND name=? AND {pred}"), params![chat, d.name, frame]).map_err(io::Error::other)?;
    if n != 1 { return Err(io::Error::other("The desktop frame changed or was already used. Observe again.")); }
    let (width, height) = (parts[2].parse().unwrap_or(0), parts[3].parse().unwrap_or(0));
    let command = action(d, args, width, height, parts[5], cancel)?;
    if !panel { record_pointer(chat, parts[5], width, height, args, &command); }
    Ok(json!({"status": "ok", "provider": d.provider()}))
}

pub(crate) fn handle(mut request: Request, db: &Database, chat: &str, op: &str) -> io::Result<()> {
    let _guard = lock(chat);
    let expected = request.headers().iter().find(|h| h.field.equiv("X-Kageha-Computer")).map(|h| h.value.as_str().to_owned()).unwrap_or_default();
    let remote = crate::ui_remote::selection(db, chat).map_err(|(_, e)| io::Error::other(e))?;
    let linux = crate::linux_session::mode(&remote) == Some("desktop");
    if !remote.is_null() && !linux {
        let error = "Desktop control is unavailable on the selected SSH destination";
        if request.method() == &Method::Get && op == "state" {
            crate::server::response(request, 200, json!({"provider":"ssh","available":false,"connected":false,"error":error}));
        } else {
            crate::server::response(request, 409, json!({"error": error}));
        }
        return Ok(());
    }
    if op != "provider" && !linux {
        if matches!(expected.as_str(), "linux_host" | "ssh_desktop") {
            crate::server::response(request, 409, json!({"error": "The Linux desktop is no longer selected"}));
            return Ok(());
        }
        drop(_guard);
        return crate::computer_host::handle(request, db, chat, op);
    }
    let result = (|| {
        if op == "provider" && request.method() == &Method::Post {
            let body = crate::webui::body(&mut request)?;
            if !remote.is_null() { return Err(io::Error::other("Change the execution target before selecting another desktop")); }
            if body["provider"] == "linux_host" || body["provider"] == "local_mac" && crate::linux_session::local_mode() == Some("desktop") {
                return Ok(linux_desktop(db, chat, &remote, false)?.ok_or_else(|| io::Error::other("Linux host desktop is disabled"))?.state(chat));
            }
            if body["provider"] == "local_mac" || (crate::computer_host::native_x11() && body["provider"] == "local_x11") {
                return Ok(crate::computer_host::status(chat));
            }
            return Err(io::Error::other("Unknown computer provider"));
        }
        let d = linux_desktop(db, chat, &remote, request.method() == &Method::Post)?.ok_or_else(|| io::Error::other("Linux desktop is unavailable"))?;
        if !expected.is_empty() && expected != d.provider() { return Err(io::Error::other("Desktop selection changed")); }
        match (request.method().clone(), op) {
            (Method::Get, "state") => Ok(d.state(chat)),
            (Method::Get, "preview") => capture(db, chat, &d, "panel", &AtomicBool::new(false)),
            (Method::Post, "lease" | "access") => {
                let body = crate::webui::body(&mut request)?;
                let (column, on) = if op == "access" {
                    ("agent_access", body["allow"].as_bool())
                } else {
                    ("user_control", match body["action"].as_str() { Some("take") => Some(true), Some("return") => Some(false), _ => None })
                };
                let on = on.ok_or_else(|| io::Error::other("Invalid desktop control change"))?;
                {
                    let connection = database(db);
                    if column == "user_control" { crate::web_browser::clear_control(&connection, chat)?; }
                    connection.execute(&format!("UPDATE ui_x11_desktops SET {column}=?,user_frame=NULL,agent_frame=NULL WHERE chat=? AND name=?"), params![on, chat, d.name]).map_err(io::Error::other)?;
                }
                clear_pointer(chat);
                Ok(linux_desktop(db, chat, &remote, false)?.ok_or_else(|| io::Error::other("Linux desktop is unavailable"))?.state(chat))
            }
            (Method::Post, "action") => {
                let body = crate::webui::body(&mut request)?;
                input(db, chat, &d, "panel", body["frame_id"].as_str().unwrap_or(""), &body, &AtomicBool::new(false))
            }
            (Method::Post, "refresh") => {
                d.session.running(true, &AtomicBool::new(false))?;
                crate::machine_io::unregister(chat)?;
                let connection = database(db);
                crate::web_browser::clear_control(&connection, chat)?;
                connection.execute("UPDATE ui_x11_desktops SET user_frame=NULL,agent_frame=NULL WHERE chat=?", [chat]).map_err(io::Error::other)?;
                drop(connection);
                clear_pointer(chat);
                Ok(d.state(chat))
            }
            _ => Err(io::Error::other("Unsupported operation on the Linux desktop")),
        }
    })();
    match result {
        Ok(v) => crate::server::response(request, 200, v),
        Err(e) => crate::server::response(request, 409, json!({"error": e.to_string()})),
    }
    Ok(())
}

pub(crate) fn remove(c: &Connection, chat: &str) -> io::Result<()> {
    clear_pointer(chat);
    crate::machine_io::unregister(chat)?;
    c.execute("DELETE FROM ui_x11_desktops WHERE chat=?", [chat]).map_err(io::Error::other)?;
    Ok(())
}

fn normalize_desktop_step(method: &str, raw_args: &Value, fallback: &Value) -> io::Result<Value> {
    let mut out = match raw_args.as_object() {
        Some(obj) => Value::Object(obj.clone()),
        None => {
            let mut m = serde_json::Map::new();
            if let Some(obj) = fallback.as_object() {
                for (k, v) in obj {
                    if !matches!(k.as_str(), "action" | "op" | "method" | "args" | "steps" | "observation_id" | "reason" | "mode") {
                        m.insert(k.clone(), v.clone());
                    }
                }
            }
            Value::Object(m)
        }
    };
    let mapped = match method.trim() {
        "click" | "mouse_click" | "left_click" => "click",
        "double_click" => {
            out["count"] = json!(2);
            "click"
        }
        "right_click" => {
            out["button"] = json!("right");
            "click"
        }
        "move" | "mouse_move" => "move",
        "drag" | "mouse_drag" => "drag",
        "drag_handle" => "drag_handle",
        "scroll" => "scroll",
        "type" | "type_text" => "type",
        "key" | "press_key" | "hotkey" => "key",
        "key_down" => "key_down",
        "key_up" => "key_up",
        "launch" | "launch_app" => "launch",
        "terminal" => "terminal",
        other => {
            return Err(io::Error::other(format!(
                "Unsupported Linux desktop method '{other}'. Supported methods: click, double_click, right_click, move, drag, scroll, type_text, press_key, key_down, key_up, launch."
            )));
        }
    };
    out["action"] = json!(mapped);
    Ok(out)
}

pub(crate) fn tool(host: &crate::ui_tools::Tools<'_>, call: &Value) -> io::Result<String> {
    let (db, chat, turn) = (host.db, host.chat, host.turn);
    let guard = lock(chat);
    let workstation = || linux_desktop(db, chat, &host.remote, true)?.ok_or_else(|| io::Error::other("Linux desktop is unavailable"));
    let d = workstation()?;
    let args = &call["arguments"];
    let result = match call["name"].as_str() {
        Some("computer_info" | "computer_permissions") => {
            let _ = d.session.running(true, host.cancel);
            d.state(chat)
        }
        Some("computer_observe" | "computer_inspect") => {
            let mut v = capture(db, chat, &d, turn, host.cancel)?;
            let image = v["result"].as_object_mut().unwrap().remove("image").unwrap();
            let bytes = data_encoding::BASE64.decode(image["data"].as_str().unwrap_or("").as_bytes()).map_err(io::Error::other)?;
            let route = crate::ui_vision::route(db, host.providers.first(), host.role_providers.planner.first(), host.media_preferences["vision"].as_str());
            drop(guard);
            v["screen"] = json!(crate::ui_vision::with_vision(route, host.cancel, |vision| Ok(crate::ui_vision::read_image(db, "Linux desktop.jpg", &bytes, vision, None, &host.attachments)))?);
            v
        }
        Some("computer_launch_app") => {
            if d.user || !d.access {
                return Err(io::Error::other("Agent control is disabled on this Linux desktop; use the Computer panel to enable it or return control."));
            }
            let app = args["app"].as_str().or_else(|| args["bundle_id"].as_str()).map(str::trim)
                .filter(|n| !n.is_empty() && n.len() <= 80
                    && n.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                    && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
                .ok_or_else(|| io::Error::other("Provide a Linux application command name in `app` (e.g. 'galculator', 'mousepad', 'xterm')."))?;
            let scope = json!({"provider": d.provider(), "session": d.name, "action": "launch", "app": app});
            drop(guard);
            if !crate::ui_approvals::require(db, chat, turn, "computer_launch_app", &format!("Launch {app} on the Linux desktop"), &scope, host.cancel)? {
                return Err(io::Error::other("Linux desktop launch declined"));
            }
            let _guard = lock(chat);
            let latest = workstation()?;
            crate::ui_effects::run(db, turn, call, &scope, || {
                let epoch = latest.session.running(true, host.cancel)?.epoch;
                latest.session.operation("launch", &epoch, &[app], host.cancel, 4096)?;
                Ok(json!({"status":"ok","provider":latest.provider(),"app":app,"service_epoch":epoch}))
            })?
        }
        Some("computer_execute") => {
            if d.user || !d.access {
                return Err(io::Error::other("Agent control is disabled on this Linux desktop; use the Computer panel to enable it or return control."));
            }
            let frame = args["observation_id"].as_str().unwrap_or("");
            let method = args["method"].as_str().unwrap_or("");
            let action_args = normalize_desktop_step(method, &args["args"], args)?;
            let scope = json!({"provider": d.provider(), "session": d.name, "observation_id": frame, "action": action_args});
            drop(guard);
            if !crate::ui_approvals::require(db, chat, turn, "computer_execute", "Send input to the observed Linux desktop", &scope, host.cancel)? {
                return Err(io::Error::other("Linux desktop input declined"));
            }
            let _guard = lock(chat);
            let latest = workstation()?;
            crate::ui_effects::run(db, turn, call, &scope, || {
                let mut result = input(db, chat, &latest, turn, frame, &action_args, host.cancel)?;
                result["receipt"] = json!({"state":"verified","request_id":call["id"],"action":"computer_input","provider":latest.provider(),"target":latest.name,"observation_id":frame});
                Ok(result)
            })?
        }
        Some("computer_execute_batch") => {
            if d.user || !d.access {
                return Err(io::Error::other("Agent control is disabled on this Linux desktop; use the Computer panel to enable it or return control."));
            }
            let frame = args["observation_id"].as_str().unwrap_or("");
            let steps = args["steps"].as_array().filter(|s| !s.is_empty() && s.len() <= 20)
                .ok_or_else(|| io::Error::other("steps must be a non-empty array of up to 20 actions"))?;
            let normalized: Vec<Value> = steps
                .iter()
                .map(|step| normalize_desktop_step(step["method"].as_str().unwrap_or(""), &step["args"], step))
                .collect::<io::Result<Vec<_>>>()?;
            let scope = json!({"provider": d.provider(), "session": d.name, "observation_id": frame, "steps": normalized});
            drop(guard);
            if !crate::ui_approvals::require(db, chat, turn, "computer_execute_batch", "Send input batch to the observed Linux desktop", &scope, host.cancel)? {
                return Err(io::Error::other("Linux desktop input declined"));
            }
            let _guard = lock(chat);
            let latest = workstation()?;
            crate::ui_effects::run(db, turn, call, &scope, || {
                let parts: Vec<_> = frame.splitn(6, ':').collect();
                if parts.len() != 6 || parts[4] != turn
                    || (crate::ui_store::now() as u64).saturating_sub(parts[1].parse().unwrap_or(0)) > 30
                    || parts[5] != latest.generation(host.cancel)?
                {
                    return Err(io::Error::other("Observe the Linux desktop again before input"));
                }
                let n = database(db).execute("UPDATE ui_x11_desktops SET user_frame=NULL,agent_frame=NULL WHERE chat=? AND name=? AND agent_frame=?", params![chat, latest.name, frame]).map_err(io::Error::other)?;
                if n != 1 { return Err(io::Error::other("The desktop frame changed or was already used. Observe again.")); }
                let (width, height) = (parts[2].parse().unwrap_or(0), parts[3].parse().unwrap_or(0));
                for step_args in &normalized {
                    let cmd = action(&latest, step_args, width, height, parts[5], host.cancel)?;
                    record_pointer(chat, parts[5], width, height, step_args, &cmd);
                }
                Ok(json!({"status":"ok","provider":latest.provider(),"steps_executed":normalized.len(),"receipt":{"state":"verified","request_id":call["id"],"action":"computer_input_batch","provider":latest.provider(),"target":latest.name,"observation_id":frame}}))
            })?
        }
        _ => return Err(io::Error::other("The Computer panel is using the Linux desktop. Use computer_observe, computer_launch_app, or computer_execute.")),
    };
    Ok(result.to_string())
}
