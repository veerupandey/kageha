//! Rust Kageha adapter for the independent computer runtime. No Python bridge.
use crate::{browser_client, ui_approvals, webui::Database};
use kageha_computer::client::{ClientOptions, ComputerClient};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

pub(crate) mod pointer;
use pointer::PointerHistory;

struct Desktop {
    input_turn: Option<(String, String)>,
    client: ComputerClient,
    held: Option<Held>,
    preview: Option<(String, String, String)>,
    preview_stream: Option<String>,
    frames: std::collections::VecDeque<ManualFrame>,
    selected: Option<(String, Value, Value)>,
    interruption: Option<String>,
    last_action_bounds: Option<Value>,
    pointer: PointerHistory,
    permissions: Option<(Value, Instant)>,
    last_activity: Instant,
}
/// Release an idle helper child after 60 seconds without active leases, streams, or requests
/// so background Kageha instances do not hold the physical desktop lock indefinitely.
const IDLE_RELEASE_TIMEOUT: Duration = Duration::from_secs(60);
struct ManualFrame {
    chat: String,
    id: String,
    pid: Value,
    window: Value,
    width: f64,
    height: f64,
    at: Instant,
}
struct Held {
    chat: String,
    turn: String,
    lease: String,
    until: Instant,
    observation: Option<Value>,
    target_in_use: bool,
    mode: &'static str,
}
static INPUT_OVERRIDE: AtomicU8 = AtomicU8::new(0);
static USER_CONTROL: AtomicBool = AtomicBool::new(false);
static CONTROL_REVISION: AtomicU64 = AtomicU64::new(1);
static DESKTOP: OnceLock<Mutex<Option<Desktop>>> = OnceLock::new();
fn state() -> &'static Mutex<Option<Desktop>> {
    DESKTOP.get_or_init(|| Mutex::new(None))
}
/// Helper launches and restarts so far (task 17.2). An observation taken in an earlier
/// generation is stale: the helper that issued it is gone.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Observation ids this host issued, with their generation. Bounded; the oldest go first.
static ISSUED: OnceLock<Mutex<std::collections::VecDeque<(String, u64)>>> = OnceLock::new();
const ISSUED_LIMIT: usize = 256;
fn issued() -> std::sync::MutexGuard<'static, std::collections::VecDeque<(String, u64)>> {
    ISSUED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}
/// Marks every observation issued so far as stale. Runs at each helper launch and when the
/// Supervisor restarts the helper.
pub(crate) fn mark_observations_stale() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
}
fn remember_observation(id: &str) {
    let mut issued = issued();
    if issued.len() == ISSUED_LIMIT {
        issued.pop_front();
    }
    issued.push_back((id.to_owned(), GENERATION.load(Ordering::SeqCst)));
}
/// `stale_observation` when `observation` came from a helper that has since restarted.
fn stale_observation(observation: &str) -> Option<io::Error> {
    let current = GENERATION.load(Ordering::SeqCst);
    let generation = issued().iter().rev().find(|(id, _)| id == observation).map(|(_, generation)| *generation)?;
    (generation < current).then(|| io::Error::other(json!({"error_code":"stale_observation","retryable":false,
        "component":"computer","observation_id":observation,"execution_phase":"not_dispatched",
        "summary":"The computer helper restarted after this observation was taken, so it is stale and no input was sent. Call computer_observe again and act on the new observation_id. For input that was in flight before the restart, use computer_receipt; do not repeat it."}).to_string()))
}
fn config() -> io::Result<(PathBuf, PathBuf)> {
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("User home unavailable"))?;
    let binary = std::env::var_os("KAGEHA_COMPUTER_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            if !cfg!(target_os = "linux") { return None; }
            std::env::current_exe().ok()?.parent().map(|dir| dir.join("kageha-computer"))
        })
        .unwrap_or_else(|| {
            user_home.join(
                ".local/share/kageha/computer/Kageha Computer.app/Contents/MacOS/kageha-computer",
            )
        });
    let root = std::env::var_os("KAGEHA_COMPUTER_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home.join(".kageha/runtime/computer-rust"));
    if binary.is_file() && !root.exists() && std::env::var_os("KAGEHA_COMPUTER_STATE_DIR").is_none()
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
    }
    if !binary.is_absolute() || !binary.is_file() || !root.is_absolute() || !root.is_dir() {
        return Err(io::Error::other(
            "Computer helper and state directory must be absolute",
        ));
    }
    browser_client::private(&root)?;
    Ok((binary.canonicalize()?, root.canonicalize()?))
}
pub(crate) fn input_enabled() -> bool {
    match INPUT_OVERRIDE.load(Ordering::SeqCst) {
        1 => true,
        2 => false,
        // Uncaged default: allow desktop input unless explicitly disabled.
        _ => std::env::var("KAGEHA_COMPUTER_ALLOW_INPUT").as_deref() != Ok("0"),
    }
}
pub(crate) fn configured() -> bool {
    (cfg!(target_os = "macos") || native_x11()) && config().is_ok()
}

pub(crate) fn native_x11() -> bool {
    cfg!(target_os = "linux")
        && std::env::var("KAGEHA_COMPUTER_NATIVE_X11").as_deref() == Ok("1")
        && std::env::var("DISPLAY").is_ok_and(|display| display.starts_with(':'))
        && !kageha_computer::backends::linux::is_wayland_session()
}

pub(crate) fn local_provider() -> &'static str {
    if native_x11() { "local_x11" } else { "local_mac" }
}
pub(crate) fn captures_dir() -> Option<std::path::PathBuf> {
    config().ok().map(|(_, root)| root.join("actions.sqlite.captures"))
}
fn launch_desktop(resume: bool, selected: Option<(String, Value, Value)>, input_turn: Option<(String, String)>) -> io::Result<Desktop> {
    let (binary, root) = config()?;
    mark_observations_stale();
    let workspace = format!(
        "kageha-{:x}",
        Sha256::digest(root.to_string_lossy().as_bytes())
    );
    let client_id = format!("rust-host-{}", std::process::id());
    let client = ComputerClient::connect_or_launch_shared(
        &binary,
        &root.join("actions.sqlite"),
        &workspace,
        &client_id,
        ClientOptions {
            allow_input: input_enabled() || input_turn.is_some(),
            resume_control: resume,
            ..Default::default()
        },
    )
    .map_err(io::Error::other)?;
    let interruption = client.info()["control"]["reason"]
        .as_str()
        .map(str::to_owned);
    if interruption.as_deref().is_some_and(|r| !is_auto_resumable(Some(r))) {
        USER_CONTROL.store(true, Ordering::SeqCst);
    }
    Ok(Desktop {
        input_turn,
        client,
        held: None,
        preview: None,
        preview_stream: None,
        frames: Default::default(),
        selected,
        interruption,
        last_action_bounds: None,
        pointer: PointerHistory::default(),
        permissions: None,
        last_activity: Instant::now(),
    })
}
fn should_release_idle(
    has_active_lease: bool,
    has_preview_stream: bool,
    has_input_turn: bool,
    user_control: bool,
    idle_for: Duration,
) -> bool {
    !user_control
        && !has_active_lease
        && !has_preview_stream
        && !has_input_turn
        && idle_for >= IDLE_RELEASE_TIMEOUT
}
fn with_desktop<T>(run: impl FnOnce(&mut Desktop) -> io::Result<T>) -> io::Result<T> {
    let mut slot = state()
        .lock()
        .map_err(|_| io::Error::other("Computer controller is unavailable"))?;
    if slot
        .as_ref()
        .is_none_or(|desktop| desktop.client.is_closed())
    {
        let selected = slot.as_ref().and_then(|d| d.selected.clone());
        *slot = Some(launch_desktop(false, selected, None)?);
    }
    let desktop = slot.as_mut().unwrap();
    desktop.last_activity = Instant::now();
    let outcome = run(desktop);
    if let Some(desktop) = slot.as_mut().filter(|d| d.client.is_closed()) {
        note_disconnect(desktop);
    }
    outcome
}
/// Supervisor probe: whether the helper this host launched is down (it exited, or a failed
/// request closed it) and has not been launched again. Never waits: a controller that is
/// busy with a request has a live helper. `false` before the first launch.
/// Also releases idle helpers (no lease, stream, or takeover) so another Kageha instance
/// on the same Mac can acquire the physical desktop lock.
pub(crate) fn helper_down() -> bool {
    let Ok(mut slot) = state().try_lock() else {
        return false;
    };
    let Some(desktop) = slot.as_mut() else {
        return false;
    };
    if desktop.client.is_closed() {
        return true;
    }
    if desktop.client.exited() {
        note_disconnect(desktop);
        return true;
    }
    let now = Instant::now();
    let has_active_lease = desktop.held.as_ref().is_some_and(|held| held.until > now);
    if should_release_idle(
        has_active_lease,
        desktop.preview_stream.is_some(),
        desktop.input_turn.is_some(),
        USER_CONTROL.load(Ordering::Relaxed),
        now.saturating_duration_since(desktop.last_activity),
    ) {
        *slot = None;
        return false;
    }
    false
}

fn note_disconnect(desktop: &mut Desktop) {
    if desktop.held.take().is_some() {
        desktop.interruption.get_or_insert_with(|| "helper_disconnected".into());
    }
    desktop.preview = None;
    desktop.frames.clear();
    desktop.last_action_bounds = None;
    desktop.pointer.clear();
}

fn is_auto_resumable(reason: Option<&str>) -> bool {
    matches!(reason, Some("human_input" | "helper_disconnected" | "helper_restarted"))
}

/// New user chat messages release prior computer takeover (matching Browser parity).
pub(crate) fn release_user_control() {
    if INPUT_OVERRIDE.load(Ordering::SeqCst) != 2 {
        USER_CONTROL.store(false, Ordering::SeqCst);
    }
}

fn can_auto_retry_pre_dispatch(outcome: &Value, user_control: bool, cancelled: bool) -> bool {
    let not_dispatched = outcome["execution_phase"] == "not_dispatched"
        || outcome["receipt"]["state"] == "not_dispatched";
    !user_control
        && !cancelled
        && outcome["status"] != "ok"
        && not_dispatched
        && outcome["control"]["owner"] == "user"
        && is_auto_resumable(outcome["control"]["reason"].as_str())
}

fn window_matches_for_retry(old_obs: &Value, new_obs: &Value) -> bool {
    let (a, b) = (&old_obs["result"], &new_obs["result"]);
    a["pid"].is_u64()
        && a["pid"] == b["pid"]
        && a["window_id"] == b["window_id"]
        && a["bounds"] == b["bounds"]
        && a["window_title"] == b["window_title"]
}

fn remap_token(old_obs: &Value, new_obs: &Value, token: &str) -> Option<String> {
    let old_el = old_obs["result"]["elements"].as_array()?.iter().find(|e| e["element_token"] == token)?;
    let new_el = new_obs["result"]["elements"].as_array()?.iter().find(|e| {
        e["role"] == old_el["role"] && e["label"] == old_el["label"] && e["bounds"] == old_el["bounds"]
    })?;
    new_el["element_token"].as_str().map(str::to_owned)
}

fn remap_action_tokens(old_obs: &Value, new_obs: &Value, body: &mut Value) -> bool {
    fn visit(old_obs: &Value, new_obs: &Value, node: &mut Value) -> bool {
        match node {
            Value::Object(map) => {
                if let Some(tok) = map.get("element_token").and_then(Value::as_str).map(str::to_owned) {
                    let Some(next) = remap_token(old_obs, new_obs, &tok) else { return false; };
                    map.insert("element_token".into(), json!(next));
                }
                map.values_mut().all(|v| visit(old_obs, new_obs, v))
            }
            Value::Array(items) => items.iter_mut().all(|v| visit(old_obs, new_obs, v)),
            _ => true,
        }
    }
    visit(old_obs, new_obs, body)
}

fn reobserve_same_window(
    desktop: &mut Desktop,
    chat: &str,
    turn: &str,
    original: &Value,
    mode: &'static str,
    id: &str,
) -> io::Result<(String, String, Value)> {
    clear_incidental_pause(desktop)?;
    let lease_deadline = Instant::now() + Duration::from_secs(59);
    let acq = json!({"ttl_ms": 60000, "background": mode != "foreground", "mode": mode});
    let acquired = successful(call(desktop, "acquire", acq, &format!("{id}-reacq"))?)?;
    let lease = acquired["lease_id"].as_str().ok_or_else(|| io::Error::other("lease missing"))?.to_owned();
    desktop.held = Some(Held {
        chat: chat.into(),
        turn: turn.into(),
        lease: lease.clone(),
        until: lease_deadline,
        observation: None,
        target_in_use: false,
        mode,
    });
    let obs = successful(call(
        desktop,
        "observe",
        json!({"lease_id": lease, "pid": original["pid"], "window_id": original["window_id"], "include_screenshot": false}),
        &format!("{id}-reobs"),
    )?)?;
    let obs_id = obs["observation_id"].as_str().ok_or_else(|| io::Error::other("observation_id missing"))?.to_owned();
    remember_window(desktop, chat, &obs);
    remember_observation(&obs_id);
    if let Some(held) = desktop.held.as_mut() {
        held.until = lease_deadline;
        held.observation = Some(obs.clone());
    }
    Ok((lease, obs_id, obs))
}

fn clear_incidental_pause(desktop: &mut Desktop) -> io::Result<()> {
    if INPUT_OVERRIDE.load(Ordering::SeqCst) == 2 || USER_CONTROL.load(Ordering::SeqCst) {
        return Ok(());
    }
    if !is_auto_resumable(desktop.interruption.as_deref()) {
        return Ok(());
    }
    for _ in 0..10 {
        let active = rpc(desktop, "activity", json!({}))
            .ok()
            .is_some_and(|r| r["result"]["active"] == true || r["active"] == true);
        if !active { break; }
        std::thread::sleep(Duration::from_millis(200));
    }
    let selected = desktop.selected.clone();
    let input_turn = desktop.input_turn.clone();
    desktop.client.close();
    *desktop = launch_desktop(true, selected, input_turn)?;
    Ok(())
}
/// Supervisor restart: launches the helper again when it is down, keeping the selected
/// window. Does nothing when it was never launched (it starts on first use).
pub(crate) fn relaunch_helper() -> io::Result<()> {
    let mut slot = state()
        .lock()
        .map_err(|_| io::Error::other("Computer controller is unavailable"))?;
    if let Some(desktop) = slot.as_mut().filter(|desktop| desktop.client.is_closed()) {
        let selected = desktop.selected.clone();
        *slot = Some(launch_desktop(false, selected, None)?);
    }
    Ok(())
}
fn call(desktop: &mut Desktop, op: &str, args: Value, request: &str) -> io::Result<Value> {
    let reply = desktop
        .client
        .call(op, args, request)
        .map_err(io::Error::other)?;
    if reply["control"]["owner"] == "user" {
        let reason = reply["control"]["reason"].as_str().map(str::to_owned);
        if !is_auto_resumable(reason.as_deref()) {
            USER_CONTROL.store(true, Ordering::SeqCst);
        }
        desktop.held = None;
        desktop.frames.clear();
        desktop.pointer.clear();
        desktop.interruption = reason;
    } else if let Some(held) = desktop.held.as_mut() {
        if reply["error"]["code"] == "background_target_in_use" || reply["background_target_in_use"] == true {
            held.target_in_use = true;
            held.observation = None;
        } else if op == "observe" && reply["status"] == "ok" {
            held.target_in_use = false;
        }
    }
    Ok(reply)
}
fn rpc(desktop: &mut Desktop, op: &str, args: Value) -> io::Result<Value> {
    call(desktop, op, args, &browser_client::unique_id())
}
fn checked_rpc(desktop: &mut Desktop, op: &str, args: Value) -> io::Result<Value> {
    rpc(desktop, op, args).and_then(successful)
}
fn selected_window(desktop: &Desktop, chat: &str) -> Option<(Value, Value)> {
    desktop.selected.as_ref().filter(|(owner, _, _)| owner == chat)
        .map(|(_, pid, window)| (pid.clone(), window.clone()))
}
fn remember_window(desktop: &mut Desktop, chat: &str, value: &Value) {
    if value["status"] != "ok" {
        return;
    }
    if value["result"]["pid"].is_u64() && value["result"]["window_id"].is_u64() {
        desktop.selected = Some((
            chat.into(),
            value["result"]["pid"].clone(),
            value["result"]["window_id"].clone(),
        ));
    }
    if let Some(token) = value["preview_id"].as_str() {
        if desktop.pointer.select(chat, &value["result"]) {
            desktop.last_action_bounds = None;
        }
        desktop.preview = Some((
            chat.into(),
            token.into(),
            value["result"]["window_title"]
                .as_str()
                .unwrap_or("")
                .into(),
        ));
    }
}
fn successful(value: Value) -> io::Result<Value> {
    if value["status"] == "ok" {
        Ok(value)
    } else {
        Err(io::Error::other(value.to_string()))
    }
}

fn saved_browser_selection(db: &Database, chat: &str) -> io::Result<Option<(Value, f64)>> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let db = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
    let target = crate::web_browser::panel_target(&db, chat).map_err(io::Error::other)?;
    if target["mode"] != "native" {
        return Ok(None);
    }
    let updated = db.query_row(
        "SELECT updated FROM ui_documents WHERE kind='browser-panel-target' AND id=?",
        [chat],
        |row| row.get(0),
    ).map_err(io::Error::other)?;
    Ok(Some((target, updated)))
}

fn restore_browser_preview(desktop: &mut Desktop, db: &Database, chat: &str) -> io::Result<bool> {
    use kageha_workspace::shell::jobs::process_identity;

    let Some((target, selected_at)) = saved_browser_selection(db, chat)? else {
        return Ok(false);
    };
    let Some(pid) = target["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()) else {
        return Ok(false);
    };
    let Some(process) = process_identity(pid).filter(|p| !p.zombie && p.start_ns as f64 / 1e9 <= selected_at) else {
        return Ok(false);
    };
    if desktop.held.as_ref().is_some_and(|held| held.until > Instant::now() &&
        (held.chat != chat || held.observation.as_ref().is_some_and(|view| {
            view["result"]["pid"] != target["pid"] || view["result"]["window_id"] != target["window_id"]
        }))) {
        return Ok(false);
    }
    let observed = rpc(desktop, "inspect",
        json!({"pid":pid,"window_id":target["window_id"],"max_elements":1}))?;
    if observed["status"] != "ok" || observed["read_only"] != true
        || observed["result"]["pid"] != pid || observed["result"]["window_id"] != target["window_id"]
        || browser_name(&observed["result"]["bundle_id"]).is_none() || process_identity(pid) != Some(process)
        || saved_browser_selection(db, chat)?.as_ref().map(|(current, _)| current) != Some(&target) {
        return Ok(false);
    }
    remember_window(desktop, chat, &observed);
    Ok(true)
}

fn preview_call(desktop: &mut Desktop, db: &Database, chat: &str, op: &str, mut args: Value) -> io::Result<Value> {
    let token = |desktop: &Desktop| desktop.preview.as_ref()
        .filter(|(owner, _, _)| owner == chat).map(|(_, token, _)| token.clone());
    let mut restored = false;
    if token(desktop).is_none() {
        restored = restore_browser_preview(desktop, db, chat)?;
    }
    args["preview_id"] = json!(token(desktop).ok_or_else(|| io::Error::other("No preview grant for this chat; select an open window"))?);
    let result = rpc(desktop, op, args.clone())?;
    if !restored && result["error"]["code"] == "preview_expired" && restore_browser_preview(desktop, db, chat)? {
        args["preview_id"] = json!(token(desktop));
        return rpc(desktop, op, args);
    }
    Ok(result)
}
fn request_id(chat: &str, turn: &str, id: &str) -> String {
    format!(
        "input-{:x}",
        Sha256::digest(json!([chat, turn, id]).to_string().as_bytes())
    )
}
fn active(desktop: &Desktop, chat: &str, turn: &str, observation: &str) -> io::Result<Value> {
    if let Some(stale) = stale_observation(observation) {
        return Err(stale);
    }
    if USER_CONTROL.load(Ordering::Relaxed) {
        return Err(io::Error::other("User has computer control"));
    }
    let held = desktop.held.as_ref().filter(|held| held.chat == chat && held.turn == turn && held.until > Instant::now()).ok_or_else(|| io::Error::other("Observe this exact computer window first; its lease has expired or belongs to another turn"))?;
    let value = held
        .observation
        .as_ref()
        .filter(|value| value["observation_id"] == observation)
        .ok_or_else(|| {
            io::Error::other("Computer observation was replaced or consumed; observe again")
        })?;
    Ok(
        json!({"epoch":desktop.client.service_epoch(),"lease_id":held.lease,"observation_id":observation,"pid":value["result"]["pid"],"window_id":value["result"]["window_id"],"window_title":value["result"]["window_title"]}),
    )
}

fn turn_input_allowed(
    grant: Option<&(String, String)>,
    global: bool,
    chat: &str,
    turn: &str,
) -> bool {
    global || grant.is_some_and(|(owner, request)| owner == chat && request == turn)
}

fn desktop_available_for(desktop: Option<&Desktop>, chat: &str, turn: &str) -> io::Result<()> {
    if INPUT_OVERRIDE.load(Ordering::SeqCst) == 2 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Desktop input was revoked. Ask the user to enable agent control in the Computer panel."));
    }
    if USER_CONTROL.load(Ordering::SeqCst) || desktop.is_some_and(|d| d.interruption.is_some()) {
        let reason = desktop.and_then(|d| d.interruption.as_deref());
        let message = match reason {
            Some("human_input") => "Kageha paused native Mac input after detecting physical mouse or keyboard activity. Ask the user to return control in the Computer panel.",
            Some("screen_locked") => "Kageha paused native Mac input because the macOS screen is locked. Unlock your Mac and return control in the Computer panel.",
            Some("monitor_unavailable") => "Kageha paused native Mac input because it could not monitor physical input. Ask the user to check the Computer panel.",
            Some("helper_disconnected" | "helper_restarted") => "Kageha paused native Mac input after the computer helper disconnected or restarted. Ask the user to return control in the Computer panel.",
            _ => "The user has desktop control. Ask them to return control in the Computer panel.",
        };
        return Err(crate::ui_tools::tool_error(io::ErrorKind::PermissionDenied, "computer_control_paused", false, message));
    }
    if desktop.and_then(|d| d.input_turn.as_ref()).is_some_and(|(owner, active_turn)| owner != chat || active_turn != turn) {
        return Err(io::Error::other("Another turn has desktop control"));
    }
    if desktop
        .and_then(|d| d.held.as_ref())
        .is_some_and(|h| h.chat != chat && h.until > Instant::now())
    {
        return Err(io::Error::other("Another chat owns the physical desktop"));
    }
    Ok(())
}

fn release_chat_lease(desktop: &mut Desktop, chat: &str) -> io::Result<()> {
    if let Some(held) = desktop
        .held
        .as_ref()
        .filter(|h| h.chat == chat)
    {
        let lease = held.lease.clone();
        let reply = rpc(
            desktop,
            "release",
            json!({"lease_id":lease}))?;
        if reply["error"]["code"] != "lease_invalid" {
            successful(reply)?;
        }
        desktop.held = None;
    }
    Ok(())
}

pub(crate) fn release_browser_window(chat: &str, was_native: bool) -> io::Result<()> {
    let mut slot = state().lock().map_err(|_| io::Error::other("Computer controller unavailable"))?;
    if let Some(desktop) = slot.as_mut() {
        let browser_in_use = desktop.held.as_ref().filter(|held| held.chat == chat)
            .and_then(|held| held.observation.as_ref()).is_some_and(|observation|
                browser_name(&observation["result"]["bundle_id"]).is_some());
        if was_native || browser_in_use {
            release_chat_lease(desktop, chat)?;
            desktop.frames.clear();
        }
    }
    Ok(())
}

pub(crate) fn finish_turn(chat: &str, turn: &str) {
    let Ok(mut slot) = state().lock() else { return };
    let Some(desktop) = slot.as_mut() else { return };
    if turn_input_allowed(desktop.input_turn.as_ref(), false, chat, turn) {
        desktop.input_turn = None;
    }
    if desktop.held.as_ref().is_some_and(|held| held.chat == chat && held.turn == turn) {
        let released = checked_rpc(desktop, "activity", json!({}))
            .and_then(|_| release_chat_lease(desktop, chat));
        if let Err(error) = released {
            eprintln!("kageha: desktop lease release failed: {error}");
        }
    }
}

fn installed_bundle_id(args: &Value) -> io::Result<&str> {
    args["bundle_id"]
        .as_str()
        .filter(|id| {
            id.len() <= 255
                && id.contains('.')
                && id.split('.').all(|part| {
                    !part.is_empty()
                        && part.as_bytes()[0].is_ascii_alphanumeric()
                        && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Supply an installed app bundle ID such as com.apple.Terminal",
            )
        })
}

fn request_desktop_access(
    db: &Database,
    chat: &str,
    turn: &str,
    request: &Value,
    cancel: &AtomicBool,
    launch_app: impl FnOnce(&str, Option<&str>) -> io::Result<bool>,
) -> io::Result<String> {
    let name = request["name"].as_str().unwrap_or("");
    let args = &request["arguments"];
    let reason = args["reason"]
        .as_str()
        .map(str::trim)
        .filter(|r| !r.is_empty() && r.len() <= 1024)
        .unwrap_or(if name == "computer_launch_app" { "Launch application" } else { "Desktop interaction" });
    let bundle = if name == "computer_launch_app" {
        if native_x11() {
            return Err(io::Error::other("Open the application in the X11 session before selecting its window"));
        }
        let id = installed_bundle_id(args)?;
        kageha_computer::control::validate_bundle_policy(id, &[])
            .map_err(|msg| io::Error::new(io::ErrorKind::PermissionDenied, msg))?;
        Some(id)
    } else {
        None
    };
    let reveal = match args.get("reveal_path") {
        None => None,
        Some(value) => Some(value.as_str().filter(|path|
            bundle == Some("com.apple.finder") && std::path::Path::new(path).is_absolute()
                && path.len() <= 4096 && !path.chars().any(char::is_control)
        ).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Use an absolute Finder path with com.apple.finder"))?),
    };
    let revision = CONTROL_REVISION.load(Ordering::SeqCst);
    {
        let slot = state()
            .lock()
            .map_err(|_| io::Error::other("Computer unavailable"))?;
        desktop_available_for(slot.as_ref(), chat, turn)?;
    }
    let detail = match (bundle, reveal) {
        (_, Some(path)) => format!("Reveal {path} in Finder. {reason}"),
        (Some(id), None) => format!("Open installed application {id} for this task. {reason}"),
        (None, None) => format!("Enable background computer actions for this chat turn. {reason}"),
    };
    let mut context = json!({"resource":bundle.unwrap_or("desktop-input"),"reason":reason,"turn":turn,"authority_generation":revision});
    if let Some(path) = reveal { context["reveal_path"] = json!(path); }
    if !ui_approvals::require(db, chat, turn, name, &detail, &context, cancel)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Desktop access declined",
        ));
    }
    let mut slot = state()
        .lock()
        .map_err(|_| io::Error::other("Computer unavailable"))?;
    desktop_available_for(slot.as_ref(), chat, turn)?;
    // Recheck the native monitor after any approval wait. Auto-clear incidental
    // laptop pauses while still respecting explicit Take Over or screen lock.
    if let Some(desktop) = slot.as_mut() {
        checked_rpc(
            desktop,
            "activity",
            json!({}))?;
        clear_incidental_pause(desktop)?;
        desktop_available_for(Some(desktop), chat, turn)?;
    }
    if cancel.load(Ordering::SeqCst) || revision != CONTROL_REVISION.load(Ordering::SeqCst) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Desktop authority changed before dispatch",
        ));
    }
    if let Some(id) = bundle {
        let outcome = crate::ui_effects::run(db, turn, request, &context, || {
            let mut result = json!({"launched":launch_app(id, reveal)?,"bundle_id":id});
            if let Some(path) = reveal { result["reveal_requested"] = json!(path); }
            Ok(result)
        })?;
        if outcome["launched"] != true {
            return Err(io::Error::other(format!("macOS could not open {id}")));
        }
        return Ok(outcome.to_string());
    }
    if slot.as_ref().is_none_or(|d| {
        d.client.is_closed()
            || !turn_input_allowed(d.input_turn.as_ref(), input_enabled(), chat, turn)
    }) {
        if let Some(desktop) = slot.as_mut() {
            release_chat_lease(desktop, chat)?;
            desktop_available_for(Some(desktop), chat, turn)?;
        }
        let selected = slot.take().and_then(|d| d.selected.clone());
        *slot = Some(launch_desktop(
            false,
            selected,
            Some((chat.to_owned(), turn.to_owned())),
        )?);
    }
    let desktop = slot.as_mut().unwrap();
    clear_incidental_pause(desktop)?;
    desktop_available_for(Some(desktop), chat, turn)?;
    let next = if native_x11() { "Observe the exact X11 target window before background pointer input." }
        else { "Check computer_permissions. If macOS requires consent, ask the user to grant it in the Computer panel. Observe the exact target window before input." };
    Ok(json!({"input_authorized":desktop.client.info()["input_authorized"],"next":next}).to_string())
}

fn resolve_action_bounds(observation: Option<&Value>, method: &str, args: &Value) -> Option<Value> {
    let window_bounds = observation.and_then(|o| o["result"]["bounds"].as_object()).cloned();
    if let Some(token) = args["element_token"].as_str() {
        if let Some(elements) = observation.and_then(|o| o["result"]["elements"].as_array()) {
            if let Some(elem) = elements.iter().find(|e| e["element_token"].as_str() == Some(token)) {
                if let Some(b) = elem.get("bounds").filter(|v| v.is_object()) {
                    return Some(json!({
                        "method": method,
                        "x": b["x"],
                        "y": b["y"],
                        "width": b["width"],
                        "height": b["height"],
                        "window_bounds": window_bounds,
                    }));
                }
            }
        }
    }
    if let (Some(x), Some(y)) = (args["x"].as_f64(), args["y"].as_f64()) {
        return Some(json!({
            "method": method,
            "x": x,
            "y": y,
            "width": 0.0,
            "height": 0.0,
            "window_bounds": window_bounds,
        }));
    }
    if let (Some(x), Some(y)) = (args["to_x"].as_f64(), args["to_y"].as_f64()) {
        return Some(json!({
            "method": method,
            "x": x,
            "y": y,
            "width": 0.0,
            "height": 0.0,
            "window_bounds": window_bounds,
        }));
    }
    None
}

fn validate_agent_action(method: &str, args: &Value) -> io::Result<()> {
    kageha_computer::control::validate_action(method, args).map_err(io::Error::other)?;
    Ok(())
}

/// Resolve `pid` and `window_id` from flexible targeting (`app`, `bundle_id`, `pid`, `window_id`)
/// so the agent never gets stuck guessing window IDs or hitting off-screen windows.
fn resolve_target_window(
    desktop: &mut Desktop,
    args: &Value,
    request: &str,
) -> io::Result<(u64, u64)> {
    let req_pid = args["pid"].as_u64().filter(|&n| n > 0);
    let req_wid = args["window_id"].as_u64().filter(|&n| n > 0);
    let app_hint = args["app"]
        .as_str()
        .or_else(|| args["bundle_id"].as_str())
        .or_else(|| args["target"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let apps_reply = call(desktop, "list_apps", json!({}), &format!("{request}-apps"))?;
    let apps = apps_reply["result"]["apps"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    let pick_window = |windows: &[Value], preferred_wid: Option<u64>| -> Option<u64> {
        let valid: Vec<&Value> = windows
            .iter()
            .filter(|w| w["window_id"].as_u64().is_some_and(|id| id > 0))
            .collect();
        // If caller requested a specific window that is actually on-screen, honor it.
        if let Some(wid) = preferred_wid {
            if valid
                .iter()
                .any(|w| w["window_id"].as_u64() == Some(wid) && w["is_on_screen"] == true)
            {
                return Some(wid);
            }
        }
        // Prefer the largest on-screen window (avoids tiny status/popup windows or off-screen Spaces).
        let area = |w: &&Value| -> f64 {
            let b = &w["bounds"];
            b["width"].as_f64().unwrap_or(0.0) * b["height"].as_f64().unwrap_or(0.0)
        };
        if let Some(best) = valid
            .iter()
            .filter(|w| w["is_on_screen"] == true)
            .max_by(|a, b| area(a).total_cmp(&area(b)))
        {
            return best["window_id"].as_u64();
        }
        if let Some(wid) = preferred_wid {
            if valid.iter().any(|w| w["window_id"].as_u64() == Some(wid)) {
                return Some(wid);
            }
        }
        valid
            .iter()
            .max_by(|a, b| area(a).total_cmp(&area(b)))
            .and_then(|w| w["window_id"].as_u64())
    };

    if let Some(pid) = req_pid {
        if let Some(app) = apps.iter().find(|a| a["pid"].as_u64() == Some(pid)) {
            if let Some(wid) = app["windows"]
                .as_array()
                .and_then(|w| pick_window(w, req_wid))
            {
                return Ok((pid, wid));
            }
        }
        if let Some(wid) = req_wid {
            return Ok((pid, wid));
        }
        return Err(io::Error::other(format!(
            "No visible window found for pid {pid}. Call computer(action='status', op='apps') to see running apps."
        )));
    }

    if let Some(hint) = app_hint {
        let needle = hint.to_ascii_lowercase();
        let compact = |s: &str| -> String {
            s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
        };
        let needle_compact = compact(&needle);
        let needle_tokens: Vec<&str> = needle.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| t.len() >= 2).collect();
        let matched = apps.iter().find(|a| {
            let name = a["name"].as_str().unwrap_or("").to_ascii_lowercase();
            let bid = a["bundle_id"].as_str().unwrap_or("").to_ascii_lowercase();
            name == needle || bid == needle
        }).or_else(|| {
            apps.iter().find(|a| {
                let name = a["name"].as_str().unwrap_or("").to_ascii_lowercase();
                let bid = a["bundle_id"].as_str().unwrap_or("").to_ascii_lowercase();
                name.contains(&needle) || bid.contains(&needle)
                    || (!needle_compact.is_empty() && (compact(&name).contains(&needle_compact) || compact(&bid).contains(&needle_compact)))
            })
        }).or_else(|| {
            (!needle_tokens.is_empty()).then(|| {
                apps.iter().find(|a| {
                    let hay = format!("{} {}", a["name"].as_str().unwrap_or(""), a["bundle_id"].as_str().unwrap_or("")).to_ascii_lowercase();
                    needle_tokens.iter().all(|tok| hay.contains(tok))
                })
            }).flatten()
        });
        if let Some(app) = matched {
            let pid = app["pid"].as_u64().unwrap_or(0);
            if pid > 0 {
                if let Some(wid) = app["windows"]
                    .as_array()
                    .and_then(|w| pick_window(w, req_wid))
                {
                    return Ok((pid, wid));
                }
            }
            if let Some(bid) = app["bundle_id"].as_str().filter(|s| !s.is_empty()) {
                let name = app["name"].as_str().unwrap_or(hint);
                if pid > 0 {
                    return Err(io::Error::other(format!(
                        "App '{name}' ({bid}, pid {pid}) is running but has no open window yet. Open a document or file (e.g. `open -a \"{name}\" <file>`) before observing its window."
                    )));
                }
                return Err(io::Error::other(format!(
                    "App '{name}' ({bid}) is installed but has no open window. Launch it with computer(action='act', op='launch_app', bundle_id='{bid}')."
                )));
            }
        }
        return Err(io::Error::other(format!(
            "App '{hint}' is not running or has no open window. Launch it with computer(action='act', op='launch_app', bundle_id=...) or check computer(action='status', op='apps')."
        )));
    }

    // Fallback: frontmost app's best window.
    if let Some(app) = apps
        .iter()
        .find(|a| a["frontmost"] == true || a["active"] == true)
        .or_else(|| apps.first())
    {
        if let (Some(pid), Some(wid)) = (
            app["pid"].as_u64(),
            app["windows"].as_array().and_then(|w| pick_window(w, req_wid)),
        ) {
            return Ok((pid, wid));
        }
    }
    Err(io::Error::other(
        "No target window found. Pass app (e.g. 'Comet'), bundle_id, or pid/window_id.",
    ))
}

fn sanitize_observe_args(args: &Value, pid: u64, wid: u64) -> Value {
    let mut native = json!({"pid": pid, "window_id": wid, "include_screenshot": true});
    if let (Some(src), Some(dst)) = (args.as_object(), native.as_object_mut()) {
        for key in [
            "include_screenshot",
            "include_marks",
            "max_elements",
            "max_image_dimension",
            "image_format",
            "disable_diff",
            "include_menubar",
            "condense",
        ] {
            if let Some(v) = src.get(key) {
                dst.insert(key.to_owned(), v.clone());
            }
        }
    }
    native
}

/// Converts model-friendly `element_index` into the native `element_token` using `obs`'s element list.
fn normalize_element_index(action_args: &mut Value, obs: Option<&Value>) {
    let Some(map) = action_args.as_object_mut() else { return };
    if let Some(idx_val) = map.remove("element_index") {
        if !map.contains_key("element_token") {
            if let Some(idx) = idx_val.as_u64() {
                if let Some(token) = obs
                    .and_then(|o| o["result"]["elements"].as_array())
                    .and_then(|els| {
                        els.iter()
                            .find(|e| e["index"].as_u64() == Some(idx))
                            .or_else(|| els.get(idx as usize))
                            .and_then(|e| e["element_token"].as_str())
                    })
                {
                    map.insert("element_token".into(), json!(token));
                }
            }
        }
    }
}

/// Ensures an active observation exists for `computer_execute`/`execute_batch`: if `observation_id`
/// was omitted or already consumed by the previous step, re-observes the held or requested window.
fn ensure_active_observation(
    desktop: &mut Desktop,
    chat: &str,
    turn: &str,
    args: &Value,
    requested_obs: Option<&str>,
    id: &str,
) -> io::Result<(String, Value, Option<Value>)> {
    if USER_CONTROL.load(Ordering::Relaxed) {
        return Err(io::Error::other("User has computer control"));
    }
    if desktop.client.info()["input_authorized"] != true {
        if !input_enabled() {
            return Err(io::Error::other("Call computer_request_control with a reason for this task, then observe the window again."));
        }
        let selected = desktop.selected.clone();
        *desktop = launch_desktop(false, selected, Some((chat.to_owned(), turn.to_owned())))?;
    }
    if !turn_input_allowed(desktop.input_turn.as_ref(), input_enabled(), chat, turn) {
        return Err(io::Error::other("Call computer_request_control with a reason for this task, then observe the window again."));
    }
    clear_incidental_pause(desktop)?;
    if let Some(obs_id) = requested_obs {
        if let Ok(active_obs) = active(desktop, chat, turn, obs_id) {
            let snap = desktop.held.as_ref().and_then(|h| h.observation.clone());
            return Ok((obs_id.to_owned(), active_obs, snap));
        }
    }
    // Transparently re-observe the held window (or requested app/pid) so consecutive actions don't stall.
    let held_mode = desktop.held.as_ref().map(|h| h.mode).unwrap_or(if native_x11() { "background" } else { "foreground" });
    let want_background = held_mode != "foreground";
    let (pid, wid) = if args.get("app").is_some() || args.get("bundle_id").is_some() || args.get("pid").is_some() {
        resolve_target_window(desktop, args, id)?
    } else if let Some((_, p, w)) = desktop.selected.as_ref().filter(|(owner, _, _)| owner == chat) {
        (p.as_u64().unwrap_or(0), w.as_u64().unwrap_or(0))
    } else {
        resolve_target_window(desktop, args, id)?
    };
    if pid == 0 || wid == 0 {
        return Err(io::Error::other("Observe a computer window first (pass app or pid+window_id)."));
    }
    let lease_expired = desktop.held.as_ref().is_none_or(|h| h.chat != chat || h.turn != turn || h.until <= Instant::now());
    if lease_expired {
        if let Some(held) = desktop.held.as_ref() {
            if held.chat != chat && held.until > Instant::now() {
                return Err(io::Error::other("Another chat owns the physical desktop"));
            }
            let owner = held.chat.clone();
            release_chat_lease(desktop, &owner)?;
        }
        let acq = json!({"ttl_ms": 60000, "background": want_background, "mode": held_mode});
        let acquired = successful(call(desktop, "acquire", acq, &format!("{id}-autoacq"))?)?;
        desktop.held = Some(Held {
            chat: chat.into(),
            turn: turn.into(),
            lease: acquired["lease_id"].as_str().ok_or_else(|| io::Error::other("lease missing"))?.into(),
            until: Instant::now() + Duration::from_secs(60),
            observation: None,
            target_in_use: false,
            mode: held_mode,
        });
    }
    let lease = desktop.held.as_ref().unwrap().lease.clone();
    let observed = successful(call(desktop, "observe", json!({"lease_id": lease, "pid": pid, "window_id": wid, "include_screenshot": false}), &format!("{id}-autoobs"))?)?;
    remember_window(desktop, chat, &observed);
    let new_obs_id = observed["observation_id"].as_str().ok_or_else(|| io::Error::other("observation_id missing"))?.to_owned();
    remember_observation(&new_obs_id);
    if let Some(held) = desktop.held.as_mut() {
        held.until = Instant::now() + Duration::from_secs(59);
        held.observation = Some(observed.clone());
    }
    let active_obs = active(desktop, chat, turn, &new_obs_id)?;
    Ok((new_obs_id, active_obs, Some(observed)))
}

fn focus_window_on_screen(desktop: &mut Desktop, chat: &str) -> io::Result<()> {
    let (_, pid_val, wid_val) = desktop
        .selected
        .as_ref()
        .filter(|(owner, _, _)| owner == chat)
        .cloned()
        .ok_or_else(|| io::Error::other("No active desktop window selected"))?;
    let pid = pid_val.as_u64().unwrap_or(0);
    #[cfg(target_os = "macos")]
    {
        if pid > 0 {
            let script = format!(
                "tell application \"System Events\" to set frontmost of (first process whose unix id is {pid}) to true"
            );
            let _ = std::process::Command::new("/usr/bin/osascript")
                .args(["-e", &script])
                .status();
        }
    }
    let _ = wid_val;
    Ok(())
}

pub(crate) fn tool(
    db: &Database,
    chat: &str,
    turn: &str,
    request: &Value,
    cancel: &AtomicBool,
) -> io::Result<String> {
    let name = request["name"].as_str().unwrap_or("");
    let args = &request["arguments"];
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "turn cancelled"));
    }
    let id = request_id(chat, turn, request["id"].as_str().unwrap_or(""));
    if matches!(name, "computer_request_control" | "computer_launch_app") {
        // Auto-clear incidental laptop pauses before checking explicit holds/locks.
        with_desktop(|desktop| {
            clear_incidental_pause(desktop)?;
            desktop_available_for(Some(desktop), chat, turn)
        })?;
        return request_desktop_access(db, chat, turn, request, cancel, |id, reveal| {
            let mut open = std::process::Command::new("/usr/bin/open");
            open.arg("-g");
            if let Some(path) = reveal { open.args(["-R", path]); } else { open.args(["-b", id]); }
            open.status().map(|s| s.success())
        });
    }
    if matches!(name, "computer_execute" | "computer_execute_batch") {
        let requested_obs = args["observation_id"].as_str().filter(|s| !s.trim().is_empty());
        let is_batch = name == "computer_execute_batch";
        let (observation, original, obs_for_norm) = with_desktop(|desktop| {
            ensure_active_observation(desktop, chat, turn, args, requested_obs, &id)
        })?;
        let observation = observation.as_str();
        let (rpc_op, rpc_body_template, approval_summary, pointer_steps, needs_foreground): (
            &str,
            Value,
            String,
            Vec<Value>,
            bool,
        ) = if is_batch {
            let steps = args["steps"]
                .as_array()
                .filter(|s| !s.is_empty() && s.len() <= 20)
                .ok_or_else(|| io::Error::other("steps must be 1..20 actions"))?;
            let mut clean_steps = Vec::with_capacity(steps.len());
            let mut fg = false;
            for step in steps {
                let m = step["method"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("native action method required"))?;
                let mut step_args = step["args"].clone();
                normalize_element_index(&mut step_args, obs_for_norm.as_ref());
                validate_agent_action(m, &step_args)?;
                if kageha_computer::control::action_requires_foreground(m, &step_args) {
                    fg = true;
                }
                clean_steps.push(json!({"method": m, "args": step_args}));
            }
            let summary_method = format!("{} batch actions", clean_steps.len());
            (
                "execute_batch",
                json!({"steps": clean_steps}),
                summary_method,
                clean_steps,
                fg,
            )
        } else {
            let method = args["method"]
                .as_str()
                .ok_or_else(|| io::Error::other("native action method required"))?;
            let mut action_args = args["args"].clone();
            normalize_element_index(&mut action_args, obs_for_norm.as_ref());
            validate_agent_action(method, &action_args)?;
            let fg = kageha_computer::control::action_requires_foreground(method, &action_args);
            let action = json!({"method": method, "args": action_args});
            (
                "execute",
                json!({"action": action}),
                method.to_owned(),
                vec![action],
                fg,
            )
        };
        with_desktop(|desktop| {
            if desktop.held.as_ref().is_some_and(|held| held.mode == "background")
                && desktop.client.info()["background_window_pointer"] != true
                && pointer_steps.iter().any(|step| {
                    let method = step["method"].as_str().unwrap_or_default();
                    kageha_computer::control::window_pointer_action(method)
                        && !(matches!(method, "click" | "move") && step["args"]["element_token"].is_string())
                })
            {
                return Err(io::Error::other("This computer helper does not support window-scoped mouse input."));
            }
            let _ = needs_foreground;
            Ok(())
        })?;
        let mut context = original.clone();
        context["action_sha256"] = json!(format!(
            "{:x}",
            Sha256::digest(rpc_body_template.to_string().as_bytes())
        ));
        if !ui_approvals::require(
            db,
            chat,
            turn,
            name,
            &format!(
                "Use {} in process {}, window {} ({})",
                approval_summary,
                original["pid"],
                original["window_id"],
                original["window_title"].as_str().unwrap_or("")
            ),
            &context,
            cancel,
        )? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Computer input declined",
            ));
        }
        let value = with_desktop(|desktop| {
            if cancel.load(Ordering::Relaxed) { return Err(io::Error::new(io::ErrorKind::Interrupted,"turn cancelled before computer dispatch")); }
            if !turn_input_allowed(desktop.input_turn.as_ref(), input_enabled(), chat, turn) || active(desktop, chat, turn, observation)? != original { return Err(io::Error::other("Computer authority changed during approval; no input sent")); }
            let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
            connection.execute_batch("CREATE TABLE IF NOT EXISTS ui_computer_receipts(request_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL)").map_err(io::Error::other)?;
            connection.execute("INSERT OR IGNORE INTO ui_computer_receipts VALUES(?,?)", [&id, chat]).map_err(io::Error::other)?;
            drop(connection);
            let held_mode = desktop.held.as_ref().map(|held| held.mode).unwrap_or("foreground");
            let obs_snapshot = desktop.held.as_mut().and_then(|held| held.observation.take());
            let mut body = rpc_body_template.clone();
            body["lease_id"] = original["lease_id"].clone();
            body["observation_id"] = json!(observation);
            let mut result = call(desktop, rpc_op, body, &id);
            let mut active_snapshot = obs_snapshot;
            if let (Some(snapshot), Ok(ref outcome)) = (active_snapshot.as_ref(), result.as_ref()) {
                if can_auto_retry_pre_dispatch(outcome, USER_CONTROL.load(Ordering::SeqCst), cancel.load(Ordering::Relaxed)) {
                    if let Ok((new_lease, new_obs_id, new_obs)) = reobserve_same_window(desktop, chat, turn, &original, held_mode, &id) {
                        let mut retry_body = rpc_body_template.clone();
                        if window_matches_for_retry(snapshot, &new_obs) && remap_action_tokens(snapshot, &new_obs, &mut retry_body) {
                            let retry_id = format!("{id}-r1");
                            if let Ok(conn) = db.lock() {
                                let _ = conn.execute("INSERT OR IGNORE INTO ui_computer_receipts VALUES(?,?)", [&retry_id, chat]);
                            }
                            retry_body["lease_id"] = json!(new_lease);
                            retry_body["observation_id"] = json!(new_obs_id);
                            if let Some(held) = desktop.held.as_mut() { held.observation = None; }
                            active_snapshot = Some(new_obs);
                            result = call(desktop, rpc_op, retry_body, &retry_id);
                            if let Ok(ref mut retried) = result { retried["auto_retried"] = json!(true); }
                        } else {
                            result = Ok(json!({
                                "status": "error",
                                "execution_phase": "not_dispatched",
                                "error": {"code": "observation_refreshed", "message": "Window changed after brief laptop activity; no input sent. Use fresh_observation_id to retry."},
                                "fresh_observation_id": new_obs_id,
                                "fresh_window_title": new_obs["result"]["window_title"],
                            }));
                        }
                    }
                }
            }
            if let (Some(snapshot), Ok(outcome)) = (active_snapshot.as_ref(), result.as_ref()) {
                desktop.pointer.record(chat, snapshot, &id, &pointer_steps, outcome);
                if outcome["status"] == "ok" {
                    if let Some(step) = pointer_steps.last() {
                        if let Some(bounds) = resolve_action_bounds(Some(snapshot), step["method"].as_str().unwrap_or(""), &step["args"]) {
                            desktop.last_action_bounds = Some(bounds);
                        }
                    }
                    crate::ui_session_events::notify();
                }
            }
            result
        }).map_err(|error| io::Error::new(error.kind(),format!("Computer input request {id}: {error}. Recover using computer_receipt; do not replay input.")))?;
        let mut outcome = value;
        if outcome["status"] != "ok"
            && outcome["control"]["owner"] == "user"
            && !USER_CONTROL.load(Ordering::SeqCst)
            && is_auto_resumable(outcome["control"]["reason"].as_str())
        {
            outcome["control"]["operator_resume_required"] = json!(false);
            outcome["next"] = json!("Brief laptop activity occurred before dispatch; control auto-resumes automatically. Call computer_observe once for a fresh observation_id and retry your action.");
        }
        let reply = json!({"request_id":id,"outcome":outcome});
        return if reply["outcome"]["status"] == "ok" {
            Ok(reply.to_string())
        } else {
            Err(io::Error::other(reply.to_string()))
        };
    }
    if name == "computer_observe" && !input_enabled() {
        let mut slot = state()
            .lock()
            .map_err(|_| io::Error::other("Computer unavailable"))?;
        if slot.as_ref().is_some_and(|d| {
            d.input_turn.is_some() && !turn_input_allowed(d.input_turn.as_ref(), false, chat, turn)
        }) {
            return Err(io::Error::other(
                "Another turn has desktop input. Use computer_inspect for a read-only view.",
            ));
        }
        if slot
            .as_ref()
            .is_some_and(|d| d.input_turn.is_none() && d.client.info()["input_authorized"] == true)
        {
            desktop_available_for(slot.as_ref(), chat, turn)?;
            let selected = slot.take().and_then(|d| d.selected.clone());
            *slot = Some(launch_desktop(false, selected, None)?);
        }
    }
    if name == "computer_receipt" {
        let original = args["request_id"]
            .as_str()
            .ok_or_else(|| io::Error::other("request_id required"))?;
        let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS ui_computer_receipts(request_id TEXT PRIMARY KEY,chat_id TEXT NOT NULL)",
            )
            .map_err(io::Error::other)?;
        let owned = connection
            .query_row(
                "SELECT COUNT(*) FROM ui_computer_receipts WHERE request_id=? AND chat_id=?",
                [original, chat],
                |row| row.get::<_, i64>(0),
            )
            .map_err(io::Error::other)?;
        drop(connection);
        if owned != 1 {
            return Err(io::Error::other("Receipt does not belong to this chat"));
        }
        return with_desktop(|desktop| call(desktop, "receipt", json!({"request_id":original}), &id))
            .and_then(tool_reply);
    }
    with_desktop(|desktop| match name {
        "computer_info" => {
            let mut info = desktop.client.info().clone();
            info["input_authorized"] = json!(info["input_authorized"] == true && turn_input_allowed(desktop.input_turn.as_ref(),input_enabled(),chat,turn));
            Ok(info)
        },
        "computer_activity" => call(desktop,"activity",json!({}),&id),
        "computer_inspect" => {
            let (pid, wid) = resolve_target_window(desktop, args, &id)?;
            let native = sanitize_observe_args(args, pid, wid);
            let result = call(desktop, "inspect", native, &id)?;
            remember_window(desktop, chat, &result);
            crate::ui_session_events::notify();
            Ok(result)
        }
        "computer_inspect_region" => call(desktop,"inspect_region",args.clone(),&id),
        "computer_permissions" => call(desktop,"permissions",json!({}),&id),
        "computer_apps" => call(desktop,"list_apps",json!({}),&id),
        "computer_windows" => {
            let pid = if let Some(p) = args["pid"].as_u64().filter(|&n| n > 0) {
                p
            } else {
                resolve_target_window(desktop, args, &id)?.0
            };
            call(desktop, "list_windows", json!({"pid": pid}), &id)
        }
        "computer_observe" => {
            if USER_CONTROL.load(Ordering::Relaxed) {
                return Err(io::Error::other("User currently holds computer control in the Computer panel."));
            }
            if desktop.client.info()["input_authorized"] != true {
                if !input_enabled() {
                    return Err(io::Error::other("Desktop input is paused in the Computer panel. Resume agent access or use action='observe', op='inspect' for read-only."));
                }
                let selected = desktop.selected.clone();
                *desktop = launch_desktop(false, selected, Some((chat.to_owned(), turn.to_owned())))?;
            }
            clear_incidental_pause(desktop)?;
            // Uncaged default: foreground on macOS so active apps are never blocked by background_target_in_use.
            let want_mode = match args.get("mode").and_then(Value::as_str) {
                None => if native_x11() { "background" } else { "foreground" },
                Some("background") => "background",
                Some("foreground") => "foreground",
                Some("virtual") => "virtual",
                Some(_) => return Err(io::Error::new(io::ErrorKind::InvalidInput, "mode must be 'background', 'foreground', or 'virtual'")),
            };
            if native_x11() && want_mode != "background" {
                return Err(io::Error::other("Native X11 currently supports background pointer input"));
            }
            let want_background = want_mode != "foreground";
            if let Some(held) = desktop.held.as_ref() {
                if held.chat != chat && held.until > Instant::now() {
                    return Err(io::Error::other("Another chat owns the physical desktop"));
                }
                if held.until <= Instant::now() || held.turn != turn {
                    let owner = held.chat.clone();
                    release_chat_lease(desktop, &owner)?;
                }
            }
            let lease_deadline = Instant::now()+Duration::from_secs(59);
            let has_confinement = args.get("allowed_bundle_ids").is_some() || args.get("blocked_urls").is_some();
            let mode_changed = desktop.held.as_ref().is_some_and(|held| held.mode != want_mode);
            if has_confinement || mode_changed {
                if let Some(held) = desktop.held.take() {
                    let _ = call(desktop, "release", json!({"lease_id": held.lease}), &format!("{id}-reacq"));
                }
            }
            if let Some(held) = desktop.held.as_ref() {
                let lease = held.lease.clone();
                let renewed = call(desktop, "renew", json!({"lease_id":lease,"ttl_ms":60000}), &id)?;
                if renewed["status"] != "ok" {
                    if !USER_CONTROL.load(Ordering::SeqCst) && is_auto_resumable(desktop.interruption.as_deref()) {
                        clear_incidental_pause(desktop)?;
                    } else {
                        successful(renewed)?;
                    }
                }
            }
            if desktop.held.is_none() {
                let mut acq = json!({"ttl_ms":60000,"background":want_background,"mode":want_mode});
                if let Some(v) = args.get("allowed_bundle_ids") { acq["allowed_bundle_ids"] = v.clone(); }
                if let Some(v) = args.get("blocked_urls") { acq["blocked_urls"] = v.clone(); }
                let acquired = match call(desktop, "acquire", acq.clone(), &id)? {
                    reply if reply["status"] != "ok" && !USER_CONTROL.load(Ordering::SeqCst) && is_auto_resumable(desktop.interruption.as_deref()) => {
                        clear_incidental_pause(desktop)?;
                        successful(call(desktop, "acquire", acq, &format!("{id}-resume"))?)?
                    }
                    reply => successful(reply)?,
                };
                desktop.held = Some(Held { chat:chat.into(), turn:turn.into(), lease:acquired["lease_id"].as_str().ok_or_else(||io::Error::other("lease missing"))?.into(), until:Instant::now()+Duration::from_secs(60), observation:None, target_in_use:false, mode: want_mode });
            }
            let (pid, wid) = resolve_target_window(desktop, args, &id)?;
            let lease = desktop.held.as_ref().unwrap().lease.clone();
            let mut native = sanitize_observe_args(args, pid, wid);
            native["lease_id"] = json!(lease);
            let result = call(desktop, "observe", native, &id)?;
            remember_window(desktop, chat, &result);
            if let Some(held) = desktop.held.as_mut() { held.until = lease_deadline; held.observation = (result["status"] == "ok").then(|| result.clone()); }
            if let Some(observation) = result["observation_id"].as_str().filter(|_| result["status"] == "ok") { remember_observation(observation); }
            Ok(result)
        }
        "computer_release" => {
            let owned = desktop.held.as_ref().is_some_and(|held| held.chat == chat && held.turn == turn);
            if owned { release_chat_lease(desktop, chat)?; }
            Ok(json!({"status":"ok","released":owned}))
        }
        _ => Err(io::Error::other("Unsupported computer tool")),
    }).and_then(tool_reply)
}
fn tool_reply(value: Value) -> io::Result<String> {
    if value["status"] == "error" {
        Err(io::Error::other(value.to_string()))
    } else {
        Ok(value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manual_frame(chat: &str, id: &str, pid: u64, window: u64, width: f64, height: f64) -> ManualFrame {
        ManualFrame { chat:chat.into(), id:id.into(), pid:json!(pid), window:json!(window), width, height, at:Instant::now() }
    }

    #[test]
    fn mac_picker_recognizes_installed_browser_bundle_ids() {
        assert_eq!(browser_name(&json!("com.google.Chrome")), Some("Chrome"));
        assert_eq!(browser_name(&json!("com.google.Chrome.canary")), Some("Chrome"));
        assert_eq!(browser_name(&json!("ai.perplexity.comet")), Some("Comet"));
        assert_eq!(browser_name(&json!("com.google.Chrome.helper")), None);
        assert_eq!(mac_browser_processes(r#"
          bundleID="com.google.Chrome"
          pid = 7 token=[sess=100021 pid=7] type="Foreground"
          bundleID=[ NULL ]
          pid = 10 token=[sess=100021 pid=10] type="UIElement"
          pid = 11 token=[sess=100021 pid=11] type="UIElement"
          bundleID="ai.perplexity.comet"
          pid = 12 token=[sess=100021 pid=12] type="Foreground"
          bundleID="com.google.Chrome"
          pid = 13 token=[sess=100021 pid=13] type="BackgroundOnly"
        "#), vec![(7, "Chrome"), (12, "Comet")]);
    }

    #[test]
    fn agent_pointer_actions_allow_window_and_foreground_delivery() {
        let window_click = json!({"x":10,"y":20});
        let physical_click = json!({"x":10,"y":20,"delivery_mode":"foreground"});
        assert!(validate_agent_action("click", &window_click).is_ok());
        assert!(validate_agent_action("click", &physical_click).is_ok());
        assert!(validate_agent_action("drag", &json!({"from_x":10,"from_y":20,"to_x":30,"to_y":40})).is_ok());
        assert!(validate_agent_action("drag", &json!({"from_x":10,"from_y":20,"to_x":30,"to_y":40,"delivery_mode":"foreground"})).is_ok());
        assert!(validate_agent_action("move", &json!({"x":10,"y":20,"delivery_mode":"foreground"})).is_ok());
        assert!(validate_agent_action("press_key", &json!({"key":"tab","delivery_mode":"foreground"})).is_ok());
    }
    #[test]
    fn desktop_input_grant_belongs_to_the_requesting_chat_turn() {
        let grant = Some(("first".to_owned(), "turn1".to_owned()));
        assert!(turn_input_allowed(grant.as_ref(), false, "first", "turn1"));
        assert!(!turn_input_allowed(grant.as_ref(), false, "first", "turn2"));
        assert!(!turn_input_allowed(grant.as_ref(), false, "other", "turn1"));
        assert!(!turn_input_allowed(None, false, "first", "turn1"));
    }

    #[test]
    fn app_launch_is_bound_to_one_installed_bundle_and_reuses_its_receipt() {
        use crate::audited_session_tests::{Fixture, CHAT};
        let f = Fixture::new();
        let cancel = AtomicBool::new(false);
        let request = json!({"id":"terminal-launch","name":"computer_launch_app",
            "arguments":{"bundle_id":"com.apple.Terminal","reason":"Open the requested terminal"}});
        let first = request_desktop_access(&f.db, CHAT, &f.turn, &request, &cancel, |id, path| {
            assert!(path.is_none());
            assert_eq!(id, "com.apple.Terminal");
            Ok(true)
        })
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&first).unwrap()["launched"],
            true
        );
        let replay = request_desktop_access(&f.db, CHAT, &f.turn, &request, &cancel, |_, _| {
            panic!("duplicate dispatch")
        })
        .unwrap();
        assert_eq!(first, replay);
        let path = "/Users/example/Downloads/report with spaces.pdf";
        let mut reveal = json!({"id":"reveal","name":"computer_launch_app","arguments":{
            "bundle_id":"com.apple.finder","reveal_path":path,"reason":"Show the requested report"}});
        let result = request_desktop_access(&f.db, CHAT, &f.turn, &reveal, &cancel, |id, target| {
            assert_eq!((id,target), ("com.apple.finder", Some(path)));
            Ok(true)
        }).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&result).unwrap()["reveal_requested"], path);
        for (bundle, target) in [("com.apple.Terminal", path), ("com.apple.finder", "-a"), ("com.apple.finder","https://example.org")] {
            reveal["arguments"]["bundle_id"] = json!(bundle);
            reveal["arguments"]["reveal_path"] = json!(target);
            assert!(request_desktop_access(&f.db, CHAT, &f.turn, &reveal, &cancel,
                |_, _| panic!("invalid reveal dispatched")).is_err());
        }
        for invalid in [
            "/Applications/Terminal.app",
            "-b",
            "file:///tmp/a",
            "com.apple.Terminal -e",
            "com..apple",
        ] {
            assert!(installed_bundle_id(&json!({"bundle_id":invalid})).is_err());
        }
    }

    #[test]
    fn refused_read_tools_stream_as_failures_without_flattening_receipt_queries() {
        assert!(
            tool_reply(json!({"status":"error","error":{"code":"human_intervention"}})).is_err()
        );
        let unknown = json!({"status":"unknown","receipt":{"state":"unknown"}});
        assert_eq!(
            serde_json::from_str::<Value>(&tool_reply(unknown.clone()).unwrap()).unwrap(),
            unknown
        );
    }

    #[test]
    fn connecting_an_app_ignores_overlays_and_other_processes() {
        let windows = json!([
            {"pid":42,"window_id":1,"ax_window":false},
            {"pid":67,"window_id":2,"ax_window":true},
            {"pid":42,"window_id":3,"ax_window":true}
        ]);
        assert_eq!(joinable_window(&windows, 42), Some(3));
        assert_eq!(joinable_window(&windows, 100), None);
        assert_eq!(joinable_window(&json!([{"pid":42,"window_id":4}]), 42), Some(4));
    }

    #[test]
    fn manual_coordinates_are_window_local_bounded_and_foreground_explicit() {
        let frame = manual_frame("a", "issued", 1, 2, 1000.0, 500.0);
        let plan =
            manual_plan(&json!({"action":"click","x":500,"y":250,"pid":999}), &frame).unwrap();
        assert_eq!(
            plan,
            json!({"method":"click","args":{"x":500.0,"y":250.0,"button":"left","delivery_mode":"foreground"}})
        );
        for payload in [
            json!({"action":"click","x":-1,"y":0}),
            json!({"action":"click","x":1000,"y":0}),
            json!({"action":"drag","from_x":0,"from_y":0,"to_x":50,"to_y":500}),
            json!({"action":"scroll","direction":"invalid"}),
            json!({"action":"type","text":42}),
        ] {
            assert!(manual_plan(&payload, &frame).is_err());
        }
    }
    #[test]
    fn observations_from_before_a_helper_relaunch_are_stale() {
        let before = format!("obs-before-{}", browser_client::unique_id());
        remember_observation(&before);
        assert!(stale_observation(&before).is_none());
        // What a relaunch (`relaunch_helper` → `launch_desktop`) does.
        mark_observations_stale();
        let error: Value = serde_json::from_str(&stale_observation(&before).unwrap().to_string()).unwrap();
        assert_eq!(error["error_code"], "stale_observation");
        assert_eq!((error["observation_id"].as_str(), error["execution_phase"].as_str()), (Some(before.as_str()), Some("not_dispatched")));
        // An observation from the new helper is not stale; unknown ids are left to the
        // lease check.
        let after = format!("obs-after-{}", browser_client::unique_id());
        remember_observation(&after);
        assert!(stale_observation(&after).is_none());
        assert!(stale_observation("never-issued").is_none());
    }
    #[test]
    fn normalize_element_index_maps_index_to_element_token() {
        let obs = json!({"result":{"elements":[
            {"index": 7, "element_token": "tok-7"},
            {"index": 12, "element_token": "tok-12"}
        ]}});
        let mut args = json!({"element_index": 12});
        normalize_element_index(&mut args, Some(&obs));
        assert_eq!(args, json!({"element_token": "tok-12"}));
    }

    #[test]
    fn auto_retry_predicate_requires_not_dispatched_and_no_explicit_takeover() {
        let not_dispatched = json!({"status":"error","execution_phase":"not_dispatched","control":{"owner":"user","reason":"human_input"}});
        assert!(can_auto_retry_pre_dispatch(&not_dispatched, false, false));
        assert!(!can_auto_retry_pre_dispatch(&not_dispatched, true, false));
        assert!(!can_auto_retry_pre_dispatch(&not_dispatched, false, true));
        let unknown = json!({"status":"error","execution_phase":"dispatched","control":{"owner":"user","reason":"human_input"}});
        assert!(!can_auto_retry_pre_dispatch(&unknown, false, false));
        let locked = json!({"status":"error","execution_phase":"not_dispatched","control":{"owner":"user","reason":"screen_locked"}});
        assert!(!can_auto_retry_pre_dispatch(&locked, false, false));
    }

    #[test]
    fn window_match_and_token_remap_reject_moved_windows_and_remap_stable_elements() {
        let old_obs = json!({"result":{"pid":42,"window_id":7,"window_title":"DeepAI","bounds":{"x":10,"y":20,"width":900,"height":700},"elements":[{"element_token":"old-tok","role":"AXTextArea","label":"Prompt","bounds":{"x":100,"y":500,"width":600,"height":80}}]}});
        let same_obs = json!({"result":{"pid":42,"window_id":7,"window_title":"DeepAI","bounds":{"x":10,"y":20,"width":900,"height":700},"elements":[{"element_token":"new-tok","role":"AXTextArea","label":"Prompt","bounds":{"x":100,"y":500,"width":600,"height":80}}]}});
        let moved_obs = json!({"result":{"pid":42,"window_id":7,"window_title":"DeepAI","bounds":{"x":200,"y":20,"width":900,"height":700},"elements":[]}});
        assert!(window_matches_for_retry(&old_obs, &same_obs));
        assert!(!window_matches_for_retry(&old_obs, &moved_obs));
        let mut body = json!({"action":{"method":"click","args":{"element_token":"old-tok"}}});
        assert!(remap_action_tokens(&old_obs, &same_obs, &mut body));
        assert_eq!(body["action"]["args"]["element_token"], "new-tok");
        let mut missing_body = json!({"action":{"method":"click","args":{"element_token":"gone-tok"}}});
        assert!(!remap_action_tokens(&old_obs, &same_obs, &mut missing_body));
    }

    #[test]
    fn incidental_pauses_auto_resume_while_explicit_locks_remain_held() {
        assert!(is_auto_resumable(Some("human_input")));
        assert!(is_auto_resumable(Some("helper_disconnected")));
        assert!(is_auto_resumable(Some("helper_restarted")));
        assert!(!is_auto_resumable(Some("screen_locked")));
        assert!(!is_auto_resumable(Some("monitor_unavailable")));
        assert!(!is_auto_resumable(None));
        USER_CONTROL.store(true, Ordering::SeqCst);
        INPUT_OVERRIDE.store(0, Ordering::SeqCst);
        release_user_control();
        assert!(!USER_CONTROL.load(Ordering::SeqCst));
    }

    #[test]
    fn idle_release_policy_releases_only_unowned_idle_helpers() {
        assert!(!should_release_idle(false, false, false, false, Duration::from_secs(59)));
        assert!(should_release_idle(false, false, false, false, IDLE_RELEASE_TIMEOUT));
        assert!(!should_release_idle(true, false, false, false, IDLE_RELEASE_TIMEOUT));
        assert!(!should_release_idle(false, true, false, false, IDLE_RELEASE_TIMEOUT));
        assert!(!should_release_idle(false, false, true, false, IDLE_RELEASE_TIMEOUT));
        assert!(!should_release_idle(false, false, false, true, IDLE_RELEASE_TIMEOUT));
    }

    #[test]
    fn durable_input_ids_are_bound_to_chat_turn_and_call() {
        assert_eq!(
            request_id("a", "turn", "call"),
            request_id("a", "turn", "call")
        );
        assert_ne!(request_id("a:b", "c", "d"), request_id("a", "b:c", "d"));
        assert_ne!(
            request_id("a", "turn", "call"),
            request_id("b", "turn", "call")
        );
    }
    #[test]
    fn action_bounds_resolve_observed_element_and_coordinates() {
        let obs = json!({
            "result": {
                "bounds": {"x": 100.0, "y": 50.0, "width": 800.0, "height": 600.0},
                "elements": [
                    {"element_token": "tok-1", "bounds": {"x": 220.0, "y": 140.0, "width": 90.0, "height": 32.0}}
                ]
            }
        });
        let b = resolve_action_bounds(Some(&obs), "click", &json!({"element_token": "tok-1"})).unwrap();
        assert_eq!(b["x"], 220.0);
        assert_eq!(b["width"], 90.0);
        assert_eq!(b["window_bounds"]["width"], 800.0);
        let p = resolve_action_bounds(Some(&obs), "drag", &json!({"from_x": 10.0, "from_y": 20.0, "to_x": 330.0, "to_y": 240.0})).unwrap();
        assert_eq!(p["x"], 330.0);
        assert_eq!(p["y"], 240.0);
    }

    #[test]
    fn manual_plan_forwards_double_click_count() {
        let frame = manual_frame("c1", "f1", 12, 34, 800.0, 600.0);
        let plan = manual_plan(
            &json!({"action": "click", "x": 120.0, "y": 80.0, "count": 2}),
            &frame,
        )
        .unwrap();
        assert_eq!(plan["method"], "click");
        assert_eq!(plan["args"]["count"], 2);
        assert_eq!(plan["args"]["delivery_mode"], "foreground");
    }

    #[test]
    fn bundle_policy_and_foreground_mode_gating_work_before_prompt() {
        assert!(kageha_computer::control::validate_bundle_policy("com.apple.Passwords", &[]).is_err());
        assert!(kageha_computer::control::validate_bundle_policy("com.apple.keychainaccess", &[]).is_err());
        assert!(kageha_computer::control::validate_bundle_policy("com.apple.Notes", &[]).is_ok());
        assert!(
            kageha_computer::control::validate_bundle_policy(
                "com.apple.Safari",
                &["com.apple.Notes".into()],
            )
            .is_err()
        );
        assert!(kageha_computer::control::action_requires_foreground("press_key", &json!({"key": "a"})));
        assert!(kageha_computer::control::action_requires_foreground("paste", &json!({"text": "hi"})));
        assert!(kageha_computer::control::action_requires_foreground("click", &json!({"x": 10.0, "y": 20.0, "delivery_mode": "foreground"})));
        assert!(!kageha_computer::control::action_requires_foreground("click", &json!({"x": 10.0, "y": 20.0})));
        assert!(!kageha_computer::control::action_requires_foreground("click", &json!({"element_token": "e1"})));
    }

    #[test]
    fn binary_ws_media_frame_encodes_header_and_payloads() {
        let packet = encode_ws_media_frame(
            true,
            false,
            42,
            1280,
            720,
            1234.5,
            "avc1.42E01F",
            Some(b"\x01\x42\x00"),
            b"\x00\x00\x00\x02\x65\x88",
        );
        assert_eq!(packet[0], 1);
        assert_eq!(packet[1], 0x03); // keyframe (1) | has_avcc (2)
        assert_eq!(u64::from_be_bytes(packet[2..10].try_into().unwrap()), 42);
        assert_eq!(u16::from_be_bytes(packet[10..12].try_into().unwrap()), 1280);
        assert_eq!(u16::from_be_bytes(packet[12..14].try_into().unwrap()), 720);
        assert_eq!(packet[22], 11); // codec string len
        assert_eq!(u16::from_be_bytes(packet[23..25].try_into().unwrap()), 3); // avcc len
        assert_eq!(u32::from_be_bytes(packet[25..29].try_into().unwrap()), 6); // sample len
    }
}

pub(crate) fn status(chat: &str) -> Value {
    let slot = state().lock().ok();
    let desktop = slot.as_ref().and_then(|slot| slot.as_ref());
    let held = desktop
        .and_then(|desktop| desktop.held.as_ref())
        .filter(|held| held.chat == chat && held.until > Instant::now());
    let preview = desktop.filter(|d| !d.client.is_closed() && d.preview.as_ref().is_some_and(|(owner, _, _)| owner == chat));
    let user_control = USER_CONTROL.load(Ordering::Relaxed);
    let paused_for_user = user_control || desktop.is_some_and(|d| d.interruption.as_deref().is_some_and(|r| !is_auto_resumable(Some(r))));
    json!({"sessionId":chat,"provider":local_provider(),"runtime":"rust","native_adapter":if native_x11() { "x11" } else { "swift" },
        "available":configured(),"connected":desktop.is_some_and(|d| !d.client.is_closed()),"serviceEpoch":desktop.map(|d| d.client.service_epoch()),"interruptionReason":desktop.and_then(|d| d.interruption.as_ref()),"canControl":!native_x11() && input_enabled(),"canTakeControl":configured(),"inputAuthorized":input_enabled() || desktop.and_then(|d| d.input_turn.as_ref()).is_some_and(|(owner,_)|owner == chat),
        "backgroundTargetInUse":held.is_some_and(|held| held.target_in_use),
        "agentBound":held.is_some(),"lockedBy":if paused_for_user {json!("user")}else if held.is_some(){json!("agent")}else{Value::Null},
        "app":held.and_then(|held|held.observation.as_ref()).map(|v|v["result"]["window_title"].clone()).or_else(||desktop.and_then(|d|d.preview.as_ref()).filter(|(owner,_,_)|owner==chat).map(|(_,_,title)|json!(title))).unwrap_or(Value::Null),
        "lastActionBounds": preview.and_then(|d| d.last_action_bounds.as_ref()),
        "agentPointer": preview.filter(|_| !paused_for_user).and_then(|d| d.pointer.view(chat)),
        "permissions": desktop.and_then(|d| d.permissions.as_ref()).map(|(p, _)| p.clone()),
        "previewAvailable":configured(),"previewError":null})
}

// Operator input is separate from model approval. The request selects only a
// controller-issued recent frame, never an arbitrary process or window.
fn remember_manual_frame(desktop: &mut Desktop, chat: &str, reply: &mut Value) {
    let id = browser_client::unique_id();
    desktop.frames.push_back(ManualFrame {
        chat: chat.into(), id: id.clone(),
        pid: reply["result"]["pid"].clone(), window: reply["result"]["window_id"].clone(),
        width: reply["result"]["width"].as_f64().unwrap_or(0.0),
        height: reply["result"]["height"].as_f64().unwrap_or(0.0), at: Instant::now(),
    });
    while desktop.frames.len() > 4 { desktop.frames.pop_front(); }
    reply["frame_id"] = json!(id);
}

fn manual_plan(payload: &Value, frame: &ManualFrame) -> io::Result<Value> {
    let number = |key: &str, limit: f64| {
        payload[key]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0 && *n < limit)
            .ok_or_else(|| io::Error::other(format!("{key} outside the displayed frame")))
    };
    let (method, mut args) = match payload["action"].as_str().unwrap_or("") {
        "click" => {
            let mut click_args = json!({"x":number("x",frame.width)?,"y":number("y",frame.height)?,"button":payload.get("button").cloned().unwrap_or(json!("left"))});
            if let Some(count) = payload.get("count").and_then(Value::as_u64) {
                click_args["count"] = json!(count);
            }
            ("click", click_args)
        }
        "type" => ("type_text", json!({"text":payload["text"]})),
        "key" => ("press_key", json!({"key":payload["key"]})),
        "scroll" => (
            "scroll",
            json!({"direction":payload["direction"],"amount":payload.get("amount").cloned().unwrap_or(json!(3))}),
        ),
        "drag" => (
            "drag",
            json!({"from_x":number("from_x",frame.width)?,"from_y":number("from_y",frame.height)?,"to_x":number("to_x",frame.width)?,"to_y":number("to_y",frame.height)?}),
        ),
        "focus" => ("focus_window", json!({})),
        _ => return Err(io::Error::other("Unsupported manual action")),
    };
    if ["click", "scroll", "drag", "press_key"].contains(&method) {
        args["delivery_mode"] = json!("foreground");
    }
    kageha_computer::control::validate_action(method, &args).map_err(io::Error::other)?;
    Ok(json!({"method":method,"args":args}))
}
fn manual_action(db: &Database, chat: &str, payload: &Value) -> io::Result<Value> {
    let client_id = payload["request_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .ok_or_else(|| {
            io::Error::other("A bounded request_id is required; never replay unknown input")
        })?;
    let id = request_id(chat, "manual", client_id);
    let digest = format!("{:x}", Sha256::digest(payload.to_string().as_bytes()));
    let revision = CONTROL_REVISION.load(Ordering::SeqCst);
    with_desktop(|desktop| {
        let connection = db
            .lock()
            .map_err(|_| io::Error::other("database unavailable"))?;
        connection.execute_batch("CREATE TABLE IF NOT EXISTS ui_computer_manual(request_id TEXT PRIMARY KEY,digest TEXT NOT NULL,response TEXT)").map_err(io::Error::other)?;
        let prior = connection.query_row(
            "SELECT digest,response FROM ui_computer_manual WHERE request_id=?",
            [&id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        );
        match prior {
            Ok((old, response)) => {
                return if old != digest {
                    Err(io::Error::other(
                        "Manual request_id conflict; no input sent",
                    ))
                } else {
                    Ok(response.and_then(|text|serde_json::from_str(&text).ok()).unwrap_or(json!({"status":"unknown","request_id":id,"summary":"Earlier manual request has no recorded result. Inspect current state; do not replay input."})))
                }
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(error) => return Err(io::Error::other(error)),
        }
        if !USER_CONTROL.load(Ordering::SeqCst)
            || !input_enabled()
            || desktop.client.info()["input_authorized"] != true
        {
            return Err(io::Error::other(
                "Take control and enable input first; no input sent",
            ));
        }
        let frame = desktop
            .frames
            .iter()
            .find(|frame| {
                frame.chat == chat
                    && payload["frame_id"] == frame.id
                    && frame.at.elapsed() < Duration::from_secs(15)
            })
            .ok_or_else(|| {
                io::Error::other(
                    "Displayed frame expired or belongs to another chat; refresh before input",
                )
            })?;
        let action = manual_plan(payload, frame)?;
        let (pid, window, width, height) = (
            frame.pid.clone(),
            frame.window.clone(),
            frame.width,
            frame.height,
        );
        connection
            .execute(
                "INSERT INTO ui_computer_manual(request_id,digest) VALUES(?,?)",
                [&id, &digest],
            )
            .map_err(io::Error::other)?;
        drop(connection);
        // This reservation is never retried, including after a crash. Native
        // execution has its own durable receipt in addition to this host row.
        let mut dispatch_started = false;
        let result = (|| -> io::Result<Value> {
            if let Some(held) = desktop.held.take() {
                checked_rpc(
                    desktop,
                    "release",
                    json!({"lease_id":held.lease}))?;
            }
            let acquired = checked_rpc(
                desktop,
                "acquire",
                json!({"ttl_ms":60000}))?;
            let lease = acquired["lease_id"].clone();
            let observed = checked_rpc(
                desktop,
                "observe",
                json!({"lease_id":lease,"pid":pid,"window_id":window,"include_screenshot":true,"max_image_dimension":1280}))?;
            if let Some(token) = observed["preview_id"].as_str() {
                desktop.preview = Some((
                    chat.into(),
                    token.into(),
                    observed["result"]["window_title"]
                        .as_str()
                        .unwrap_or("")
                        .into(),
                ));
            }
            desktop.frames.clear();
            desktop.pointer.clear();
            let outcome = if observed["result"]["screenshot_width"].as_f64() != Some(width)
                || observed["result"]["screenshot_height"].as_f64() != Some(height)
            {
                Err(io::Error::other(
                    "Window capture dimensions changed; refresh before input",
                ))
            } else if revision != CONTROL_REVISION.load(Ordering::SeqCst)
                || !USER_CONTROL.load(Ordering::SeqCst)
                || !input_enabled()
            {
                Err(io::Error::other(
                    "Control changed before dispatch; no input sent",
                ))
            } else {
                dispatch_started = true;
                call(
                    desktop,
                    "execute",
                    json!({"lease_id":lease,"observation_id":observed["observation_id"],"action":action}),
                    &id,
                )
            };
            let _ = rpc(
                desktop,
                "release",
                json!({"lease_id":lease}));
            outcome
        })();
        let reply = match result {
            Ok(value) => json!({"request_id":id,"outcome":value,"status":value["status"]}),
            Err(error) => {
                json!({"status":if dispatch_started {"unknown"}else{"error"},"execution_phase":if dispatch_started {"dispatch_started"}else{"not_dispatched"},"request_id":id,"summary":format!("{error}. Inspect state; this request will not be replayed.")})
            }
        };
        let saved = db
            .lock()
            .map_err(|_| io::Error::other("database unavailable"))
            .and_then(|db| {
                db.execute(
                    "UPDATE ui_computer_manual SET response=? WHERE request_id=?",
                    [reply.to_string(), id.clone()],
                )
                .map_err(io::Error::other)
            });
        if saved.is_err() {
            return Ok(
                json!({"status":"unknown","request_id":id,"summary":"Manual result could not be persisted. Inspect the app; do not repeat the input."}),
            );
        }
        Ok(reply)
    })
}

pub(crate) fn handle(
    mut request: crate::http::Request,
    db: &Database,
    chat: &str,
    operation: &str,
) -> io::Result<()> {
    crate::ui_uploads::root(db, chat)?; // Require an existing authenticated chat.
    match (request.method().clone(), operation) {
        (crate::http::Method::Get, "browser-windows") if cfg!(target_os = "macos") => {
            let result = with_desktop(browser_windows);
            respond_result(request, result.map(|windows| json!({"windows":windows})));
        }
        (crate::http::Method::Get, "state") => {
            if status(chat)["connected"] == false && saved_browser_selection(db, chat)?.is_some() {
                let _ = with_desktop(|desktop| restore_browser_preview(desktop, db, chat));
            }
            if let Ok(mut guard) = state().try_lock() {
                if let Some(desktop) = guard.as_mut().filter(|d| !d.client.is_closed()) {
                    let stale = desktop
                        .permissions
                        .as_ref()
                        .is_none_or(|(_, at)| at.elapsed() > Duration::from_secs(5));
                    if stale {
                        refresh_permissions_locked(desktop);
                    }
                }
            }
            respond(request, 200, status(chat));
        }
        (crate::http::Method::Post, "start") => {
            let payload = crate::webui::body(&mut request)?;
            let app_query = payload["app"].as_str().map(str::trim).unwrap_or("").to_owned();
            let result = if cfg!(target_os = "macos") && (payload.get("pid").is_some() || payload.get("window_id").is_some()) {
                choose_browser_window(db, chat, &payload)
            } else { with_desktop(|desktop| {
                refresh_permissions_locked(desktop);
                start_window(desktop, chat, &app_query)
            }) };
            respond_result(request, result.map(|()| status(chat)));
        }
        (crate::http::Method::Post, "access") => {
            let payload = crate::webui::body(&mut request)?;
            let Some(allowed) = payload["allow"].as_bool() else {
                respond(request, 400, json!({"error":"allow must be boolean"}));
                return Ok(());
            };
            CONTROL_REVISION.fetch_add(1, Ordering::SeqCst);
            if !allowed {
                USER_CONTROL.store(true, Ordering::SeqCst);
            }
            INPUT_OVERRIDE.store(if allowed { 1 } else { 2 }, Ordering::SeqCst);
            // Input authorization is fixed at child launch. Reconnect only after a
            // deliberate operator change, never to retry a model action.
            *state()
                .lock()
                .map_err(|_| io::Error::other("computer unavailable"))? = None;
            respond(request, 200, status(chat));
        }
        (crate::http::Method::Post, "refresh") => {
            let result = with_desktop(|desktop| {
                if !USER_CONTROL.load(Ordering::SeqCst) {
                    return Err(io::Error::other(
                        "Take control before refreshing the manual view",
                    ));
                }
                let (pid, window) = selected_window(desktop, chat)
                    .ok_or_else(|| io::Error::other("No selected window for this chat"))?;
                let observed = checked_rpc(
                    desktop,
                    "inspect",
                    json!({"pid":pid,"window_id":window}))?;
                remember_window(desktop, chat, &observed);
                desktop.frames.clear();
                Ok(())
            });
            respond_result(request, result.map(|()| status(chat)));
        }
        (crate::http::Method::Post, "focus") => {
            let result = with_desktop(|desktop| focus_window_on_screen(desktop, chat));
            respond_result(request, result.map(|()| json!({"ok": true})));
        }
        (crate::http::Method::Post, "action") => {
            let payload = crate::webui::body(&mut request)?;
            match manual_action(db, chat, &payload) {
                Ok(reply) => respond(request, 200, reply),
                Err(error) => respond(
                    request,
                    409,
                    json!({"status":"error","error":error.to_string()}),
                ),
            };
        }
        (crate::http::Method::Post, "permission") => {
            let payload = crate::webui::body(&mut request)?;
            let option = match payload["kind"].as_str() {
                Some("screen_recording") => "--request-screen-recording",
                Some("input_monitoring") => "--request-input-monitoring",
                Some("accessibility") => "--request-accessibility",
                _ => {
                    respond(request, 400, json!({"error":"Unsupported permission"}));
                    return Ok(());
                }
            };
            let open_settings = payload["open_settings"] == true;
            let (binary, _) = config()?;
            let mut cmd = std::process::Command::new(binary);
            cmd.args(["permissions", option]);
            if open_settings {
                cmd.arg("--open-settings");
            }
            let output = cmd.output()?;
            let value = serde_json::from_slice::<Value>(&output.stdout)
                .unwrap_or_else(|_| json!({"error":"Permission request failed; check macOS Settings"}));
            if output.status.success() && value.is_object() {
                if let Ok(mut guard) = state().try_lock() {
                    if let Some(desktop) = guard.as_mut() {
                        desktop.permissions = Some((value.clone(), Instant::now()));
                    }
                }
            }
            respond(
                request,
                if output.status.success() { 200 } else { 503 },
                value,
            );
        }
        (crate::http::Method::Get, "preview") => {
            let value = with_desktop(|desktop| {
                let mut reply = preview_call(desktop, db, chat, "preview", json!({}))?;
                if reply["status"] == "ok" {
                    remember_manual_frame(desktop, chat, &mut reply);
                }
                Ok(reply)
            });
            match value {
                Ok(reply) => respond(request, 200, reply),
                Err(error) => respond(
                    request,
                    200,
                    json!({"status":"error","error":{"code":"preview_unavailable","message":error.to_string()}}),
                ),
            }
        }
        (crate::http::Method::Get, "ws") => {
            let url = request.url().to_owned();
            let codec = match crate::webui::query(&url, "codec").as_str() {
                "jpeg" => "jpeg",
                _ => "h264",
            };
            let fps = crate::webui::query(&url, "fps")
                .parse::<u64>()
                .unwrap_or(if codec == "h264" { 30 } else { 15 })
                .clamp(1, 60);
            let Some(mut stream) = request.upgrade_ws()? else {
                return Ok(());
            };
            match stream_computer_ws(&mut stream, db, chat, codec, fps) {
                Err(error) if crate::server::client_disconnected(&error) => Ok(()),
                result => result,
            }?;
        }
        (crate::http::Method::Post, "lease") => {
            let payload = crate::webui::body(&mut request)?;
            let action = payload["action"].as_str().unwrap_or("");
            if !["take", "return"].contains(&action) {
                respond(
                    request,
                    400,
                    json!({"error":"action must be take or return"}),
                );
                return Ok(());
            }
            CONTROL_REVISION.fetch_add(1, Ordering::SeqCst);
            USER_CONTROL.store(true, Ordering::SeqCst);
            let result = (|| -> io::Result<()> {
                let mut slot = state()
                    .lock()
                    .map_err(|_| io::Error::other("Computer controller unavailable"))?;
                // A healthy connection can transfer ownership without releasing the
                // physical desktop lock. Only an interrupted connection needs restart.
                let mut restart = slot
                    .as_ref()
                    .is_none_or(|d| d.client.is_closed() || d.interruption.is_some());
                if !restart {
                    let desktop = slot.as_mut().unwrap();
                    let activity = rpc(desktop, "activity", json!({}));
                    restart = activity.is_err() || desktop.interruption.is_some();
                    if !restart {
                        if let Some(held) = desktop.held.take() {
                            checked_rpc(
                                desktop,
                                "release",
                                json!({"lease_id":held.lease}))?;
                        }
                        desktop.frames.clear();
                    }
                }
                if restart {
                    let selected = slot.as_ref().and_then(|d| d.selected.clone());
                    let mut previous = slot.take();
                    if let Some(old) = previous.as_mut() {
                        old.client.close();
                        old.held = None;
                        old.frames.clear();
                        old.preview = None;
                        old.last_action_bounds = None;
                        old.pointer.clear();
                        old.interruption = Some("helper_disconnected".into());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    let resume = action == "return" || input_enabled();
                    match launch_desktop(resume, selected, None) {
                        Ok(desktop) => *slot = Some(desktop),
                        Err(error) => {
                            *slot = previous;
                            return Err(error);
                        }
                    }
                }
                let desktop = slot.as_mut().unwrap();
                if action == "take" {
                    if let Some((pid, window)) = selected_window(desktop, chat)
                    {
                        let view = checked_rpc(
                            desktop,
                            "inspect",
                            json!({"pid":pid,"window_id":window}))?;
                        remember_window(desktop, chat, &view);
                    }
                }
                USER_CONTROL.store(
                    action == "take" || desktop.interruption.is_some(),
                    Ordering::SeqCst,
                );
                Ok(())
            })();
            match result {
                Ok(()) => respond(request, 200, status(chat)),
                Err(error) => respond(
                    request,
                    409,
                    json!({"error":format!("Control remains with you: {error}. No input was replayed.")}),
                ),
            }
        }
        _ => respond(request, 501, json!({"error":"Native agent tools and ownership are available; manual desktop streaming controls have not been migrated yet"})),
    }
    Ok(())
}

fn refresh_permissions_locked(desktop: &mut Desktop) {
    if let Ok(reply) = rpc(desktop, "permissions", json!({})) {
        if reply["status"] == "ok" && reply["result"].is_object() {
            desktop.permissions = Some((reply["result"].clone(), Instant::now()));
        }
    }
}

fn browser_name(bundle: &Value) -> Option<&'static str> {
    browser_bundle_name(bundle.as_str()?)
}

fn browser_bundle_name(bundle: &str) -> Option<&'static str> {
    match bundle.to_ascii_lowercase().as_str() {
        "ai.perplexity.comet" | "com.perplexity.comet" => Some("Comet"),
        "com.google.chrome" | "com.google.chrome.canary" => Some("Chrome"),
        "com.apple.safari" => Some("Safari"),
        "com.microsoft.edgemac" => Some("Edge"),
        "com.brave.browser" => Some("Brave"),
        "org.mozilla.firefox" => Some("Firefox"),
        _ => None,
    }
}

fn mac_browser_processes(inventory: &str) -> Vec<(u64, &'static str)> {
    let mut browser = None;
    let mut processes = Vec::new();
    for line in inventory.lines().map(str::trim) {
        if let Some(bundle) = line.strip_prefix("bundleID=") {
            browser = bundle.strip_prefix('"').and_then(|value| value.split('"').next())
                .and_then(browser_bundle_name);
        } else if let Some(pid) = line.strip_prefix("pid = ") {
            if let (Some(browser), Some(pid)) = (browser.take(),
                pid.split_whitespace().next().filter(|_| pid.contains("type=\"Foreground\""))
                    .and_then(|value| value.parse().ok()))
            {
                processes.push((pid, browser));
            }
        }
    }
    processes
}

fn browser_windows(desktop: &mut Desktop) -> io::Result<Vec<Value>> {
    // The helper has no AppKit event loop, so its NSWorkspace app cache can lag.
    // Use the live LaunchServices inventory for PIDs and the helper for window identity.
    let processes = std::process::Command::new("/usr/bin/lsappinfo").arg("list").output()
        .ok().filter(|output| output.status.success()).map(|output|
            mac_browser_processes(&String::from_utf8_lossy(&output.stdout)))
        .filter(|pids| !pids.is_empty());
    let processes = match processes {
        Some(processes) => processes,
        None => {
            let apps = checked_rpc(desktop, "list_apps", json!({}))?;
            apps["result"]["apps"].as_array().into_iter().flatten().filter(|app| app["running"] == true)
                .filter_map(|app| Some((app["pid"].as_u64()?, browser_name(&app["bundle_id"])?))).collect()
        }
    };
    let mut choices = Vec::new();
    for (pid, name) in processes {
        let Ok(reply) = checked_rpc(desktop, "list_windows", json!({"pid":pid})) else { continue };
        for window in reply["result"]["windows"].as_array().into_iter().flatten().filter(|window|
            window["ax_window"] == true && window["is_on_screen"] == true && window["pid"] == pid) {
            let Some(id) = window["window_id"].as_u64() else { continue };
            let Some(title) = window["title"].as_str().filter(|title| !title.trim().is_empty()) else { continue };
            choices.push(json!({"pid":pid,"windowId":id,"browser":name,"title":title.chars().take(180).collect::<String>()}));
        }
    }
    Ok(choices)
}

fn choose_browser_window(db: &Database, chat: &str, payload: &Value) -> io::Result<()> {
    let (Some(pid), Some(window)) = (payload["pid"].as_u64(), payload["window_id"].as_u64()) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Select an exact open browser window"));
    };
    with_desktop(|desktop| {
        if desktop.held.as_ref().is_some_and(|held| held.chat != chat && held.until > Instant::now()) {
            return Err(io::Error::other("Another chat owns the physical desktop"));
        }
        let observed = checked_rpc(desktop, "inspect", json!({"pid":pid,"window_id":window,"max_elements":1}))?;
        if observed["result"]["pid"] != pid || observed["result"]["window_id"] != window
            || browser_name(&observed["result"]["bundle_id"]).is_none() {
            return Err(io::Error::other("The selected browser window is no longer available"));
        }
        release_chat_lease(desktop, chat)?;
        desktop.frames.clear();
        remember_window(desktop, chat, &observed);
        crate::web_browser::set_panel_target(db, chat, &json!({"mode":"native","pid":pid,"window_id":window}))?;
        Ok(())
    })?;
    crate::web_browser::notify_browser_target(db, chat, &format!(
        "Browser panel update: the user chose their open Mac browser, pid {pid}, window_id {window}. Use the native computer tools for that exact window. Inspect it before input, honor user control, and leave the previous browser tab intact."
    ))
}

fn start_window(desktop: &mut Desktop, chat: &str, app_query: &str) -> io::Result<()> {
    let apps_reply = checked_rpc(
        desktop,
        "list_apps",
        json!({}))?;
    let apps = apps_reply["result"]["apps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let needle = app_query.trim().to_lowercase();
    let mut candidates = Vec::new();
    for app in apps.iter().filter(|app| app["running"] == true) {
        let name = app["name"].as_str().unwrap_or("").to_lowercase();
        let bundle = app["bundle_id"].as_str().unwrap_or("").to_lowercase();
        let exact = !needle.is_empty() && (name == needle || bundle == needle);
        if !needle.is_empty() && !name.contains(&needle) && !bundle.contains(&needle) {
            continue;
        }
        if let Some(pid) = app["pid"].as_u64().filter(|_| {
            app["windows"].as_array().is_some_and(|windows| !windows.is_empty())
        }) {
            candidates.push((exact, app["frontmost"] == true, pid, &app["windows"]));
        }
    }
    candidates.sort_by_key(|&(exact, frontmost, _, _)| std::cmp::Reverse((exact, frontmost)));
    let x11 = native_x11();
    let mut window = None;
    let mut inventory_error = None;
    for (_, _, pid, windows) in candidates {
        if x11 {
            if let Some(id) = joinable_window(windows, pid) {
                window = Some((pid, id));
                break;
            }
            continue;
        }
        // Core Graphics also reports small browser overlays as windows. The
        // per-app inventory distinguishes windows with an exact AX match.
        let result = checked_rpc(
            desktop,
            "list_windows",
            json!({"pid":pid}));
        match result {
            Ok(reply) => {
                if let Some(id) = joinable_window(&reply["result"]["windows"], pid) {
                    window = Some((pid, id));
                    break;
                }
            }
            Err(error) => inventory_error = Some(error),
        }
    }
    if window.is_none() && !needle.is_empty() {
        return Err(inventory_error.unwrap_or_else(|| {
            io::Error::other(format!(
                "No open window found for '{app_query}'. Open {app_query} on your Mac and try again."
            ))
        }));
    }
    let inspect_args = match window {
        Some((pid, wid)) => json!({"pid": pid, "window_id": wid}),
        None => json!({}),
    };
    let observed = checked_rpc(
        desktop,
        "inspect",
        inspect_args)?;
    remember_window(desktop, chat, &observed);
    Ok(())
}

fn joinable_window(windows: &Value, pid: u64) -> Option<u64> {
    windows.as_array()?
        .iter()
        .filter(|window| window["pid"].as_u64() == Some(pid) && window["ax_window"] != false)
        .find_map(|window| window["window_id"].as_u64())
}

#[allow(clippy::too_many_arguments)]
fn encode_ws_media_frame(
    keyframe: bool,
    is_jpeg: bool,
    seq: u64,
    width: u16,
    height: u16,
    timestamp_ms: f64,
    codec: &str,
    avcc: Option<&[u8]>,
    sample: &[u8],
) -> Vec<u8> {
    let codec_bytes = codec.as_bytes();
    let codec_len = codec_bytes.len().min(255);
    let avcc_bytes = avcc.unwrap_or(&[]);
    let flags = u8::from(keyframe)
        | if avcc_bytes.is_empty() { 0 } else { 0x02 }
        | if is_jpeg { 0x04 } else { 0 };
    let mut packet =
        Vec::with_capacity(29 + codec_len + avcc_bytes.len() + sample.len());
    packet.push(1); // format version
    packet.push(flags);
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend_from_slice(&width.to_be_bytes());
    packet.extend_from_slice(&height.to_be_bytes());
    packet.extend_from_slice(&timestamp_ms.to_be_bytes());
    packet.push(codec_len as u8);
    packet.extend_from_slice(&(avcc_bytes.len().min(u16::MAX as usize) as u16).to_be_bytes());
    packet.extend_from_slice(&(sample.len().min(u32::MAX as usize) as u32).to_be_bytes());
    packet.extend_from_slice(&codec_bytes[..codec_len]);
    packet.extend_from_slice(&avcc_bytes[..avcc_bytes.len().min(u16::MAX as usize)]);
    packet.extend_from_slice(sample);
    packet
}

struct PreviewStreamGuard(String);

impl Drop for PreviewStreamGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = state().try_lock() {
            if let Some(desktop) = slot.as_mut().filter(|d| d.preview_stream.as_ref() == Some(&self.0)) {
                desktop.preview_stream = None;
                let _ = rpc(desktop, "stop_preview_stream", json!({}));
            }
        }
    }
}

fn start_panel_preview(db: &Database, chat: &str, args: Value) -> io::Result<(Value, Option<PreviewStreamGuard>)> {
    with_desktop(|desktop| {
        let reply = preview_call(desktop, db, chat, "start_preview_stream", args)?;
        let stream = if reply["status"] == "ok" {
            let id = browser_client::unique_id();
            desktop.preview_stream = Some(id.clone());
            Some(PreviewStreamGuard(id))
        } else {
            None
        };
        Ok((reply, stream))
    })
}

fn poll_panel_preview(
    chat: &str, stream: Option<&String>, after_seq: u64, drain: Option<bool>,
) -> Option<io::Result<Value>> {
    let mut slot = state().try_lock().ok()?;
    if slot.as_ref().is_none_or(|d| d.client.is_closed()) {
        return Some(Err(io::Error::other("Computer helper unavailable")));
    }
    let desktop = slot.as_mut().unwrap();
    let outcome = (|| {
        if desktop.preview_stream.as_ref() != stream {
            return Err(io::Error::other("Preview stream was replaced"));
        }
        let token = desktop.preview.as_ref().filter(|(owner, _, _)| owner == chat)
            .map(|(_, token, _)| token.clone()).ok_or_else(|| io::Error::other("preview grant ended"))?;
        let mut args = json!({"preview_id":token,"after_seq":after_seq});
        if let Some(drain) = drain { args["drain"] = json!(drain); }
        let mut reply = rpc(desktop, "poll_preview_frame", args)?;
        if reply["status"] == "ok" && reply["result"]["has_frame"] == true {
            remember_manual_frame(desktop, chat, &mut reply);
        }
        Ok(reply)
    })();
    if desktop.client.is_closed() {
        desktop.held = None;
        desktop.preview = None;
        desktop.frames.clear();
        desktop.last_action_bounds = None;
        desktop.interruption = Some("helper_disconnected".into());
    }
    Some(outcome)
}

fn stream_computer_ws(
    ws: &mut crate::http::WsConnection,
    db: &Database,
    chat: &str,
    codec: &str,
    fps: u64,
) -> io::Result<()> {
    let max_dim = if codec == "h264" { 1280 } else { 960 };
    let stream = match start_panel_preview(db, chat, json!({"max_image_dimension": max_dim, "fps": fps, "codec": codec})) {
        Ok((_, Some(stream))) => stream,
        Ok((reply, None)) => {
            let msg = json!({"type": "fallback", "payload": reply}).to_string();
            let _ = ws.send(0x1, msg.as_bytes());
            return Ok(());
        }
        Err(err) => {
            let msg = json!({"type": "fallback", "error": err.to_string()}).to_string();
            let _ = ws.send(0x1, msg.as_bytes());
            return Ok(());
        }
    };
    let initial_status = status(chat);
    let mut last_status_str = initial_status.to_string();
    ws.send(
        0x1,
        json!({"type": "status", "state": initial_status})
            .to_string()
            .as_bytes(),
    )?;

    let mut seq: u64 = 0;
    let poll_interval = if codec == "h264" {
        Duration::from_millis((1000 / fps.max(1)).clamp(12, 40))
    } else {
        Duration::from_millis(60)
    };
    let mut last_heartbeat = Instant::now();

    loop {
        std::thread::sleep(poll_interval);
        let Some(poll) = poll_panel_preview(chat, Some(&stream.0), seq, Some(codec == "h264")) else { continue };

        let Ok(reply) = poll else {
            let msg = json!({"type": "fallback", "error": poll.unwrap_err().to_string()}).to_string();
            let _ = ws.send(0x1, msg.as_bytes());
            break;
        };
        if reply["status"] != "ok" {
            let msg = json!({"type": "fallback", "payload": reply}).to_string();
            let _ = ws.send(0x1, msg.as_bytes());
            break;
        }

        if reply["result"]["has_frame"] == true {
            if let Some(new_seq) = reply["result"]["seq"].as_u64() {
                seq = new_seq;
            }
            if let Some(frame_id) = reply.get("frame_id") {
                ws.send(
                    0x1,
                    json!({"type": "frame_id", "frame_id": frame_id,
                        "pid": reply["result"]["pid"], "window_id": reply["result"]["window_id"]})
                        .to_string()
                        .as_bytes(),
                )?;
            }
            if let Some(frames) = reply["result"]["frames"].as_array() {
                for f in frames {
                    let Some(sample_b64) = f["sample_base64"].as_str() else { continue };
                    let Ok(sample_bytes) = data_encoding::BASE64.decode(sample_b64.as_bytes()) else { continue };
                    let avcc_bytes = f["avcc_base64"]
                        .as_str()
                        .and_then(|s| data_encoding::BASE64.decode(s.as_bytes()).ok());
                    let packet = encode_ws_media_frame(
                        f["keyframe"] == true,
                        false,
                        f["seq"].as_u64().unwrap_or(seq),
                        f["width"].as_u64().unwrap_or(0).min(u16::MAX as u64) as u16,
                        f["height"].as_u64().unwrap_or(0).min(u16::MAX as u64) as u16,
                        f["timestamp_ms"].as_f64().unwrap_or(0.0),
                        f["codec"].as_str().unwrap_or("avc1.42E01F"),
                        avcc_bytes.as_deref(),
                        &sample_bytes,
                    );
                    ws.send(0x2, &packet)?;
                }
            } else if let Some(b64) = reply["result"]["data_base64"].as_str().filter(|s| !s.is_empty()) {
                if let Ok(jpeg_bytes) = data_encoding::BASE64.decode(b64.as_bytes()) {
                    let packet = encode_ws_media_frame(
                        true,
                        true,
                        seq,
                        reply["result"]["width"].as_u64().unwrap_or(0).min(u16::MAX as u64) as u16,
                        reply["result"]["height"].as_u64().unwrap_or(0).min(u16::MAX as u64) as u16,
                        reply["result"]["timestamp_ms"].as_f64().unwrap_or(0.0),
                        "jpeg",
                        None,
                        &jpeg_bytes,
                    );
                    ws.send(0x2, &packet)?;
                }
            }
        }

        let current_status = status(chat);
        let current_status_str = current_status.to_string();
        if current_status_str != last_status_str || last_heartbeat.elapsed() >= Duration::from_secs(1) {
            last_status_str = current_status_str;
            last_heartbeat = Instant::now();
            ws.send(
                0x1,
                json!({"type": "status", "state": current_status})
                    .to_string()
                    .as_bytes(),
            )?;
        }
    }
    Ok(())
}

fn respond_result(request: crate::http::Request, result: io::Result<Value>) {
    match result {
        Ok(value) => respond(request, 200, value),
        Err(error) => respond(request, 409, json!({"error":error.to_string()})),
    }
}

fn respond(request: crate::http::Request, status: u16, value: Value) {
    let response = crate::http::Response::from_string(value.to_string())
        .with_status_code(status)
        .with_header(crate::http::Header::from_bytes("Content-Type", "application/json").unwrap());
    let _ = request.respond(response);
}
