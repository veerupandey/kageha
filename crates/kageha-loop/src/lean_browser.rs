//! Lean 5-primitive browser router (`browser` tool + `kageha browser` shell CLI).
//!
//! One single Rust handler serves both the `browser` LLM tool and `.kageha/api.sock`
//! (`kageha browser ...`) across all three modes:
//! - `headless`: lazy shared headless Chromium pool with ephemeral incognito `BrowserContext`s
//! - `private`: persistent isolated per-chat Chromium streamed live in `BrowserPanel`
//! - `signed_in` / `<browser_id>`: universal zero-install tiered bridge (CDP -> macOS JXA -> hint/AX)
use crate::{
    browser_client::{self, profiles::{self, DiscoveredBrowser, Transport}, Client},
    macos_browser, ui_store, ui_workspace, web_browser,
    webui::Database,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const MODE_STORE_KIND: &str = "browser-mode";
const DEFAULT_HANDOFF_WAIT_SECS: u64 = 900;
const MAX_HANDOFF_WAIT_SECS: u64 = 1800;

#[derive(Default)]
struct WorkerTabs {
    pinned: HashMap<String, (String, String)>,
    tabs: HashMap<(String, String), (String, String, usize)>,
}

fn worker_tabs() -> &'static Mutex<WorkerTabs> {
    static REG: OnceLock<Mutex<WorkerTabs>> = OnceLock::new();
    REG.get_or_init(Default::default)
}

fn profile_launch_lock(browser_chat: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut map = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 128 { map.retain(|_, l| Arc::strong_count(l) > 1); }
    Arc::clone(map.entry(browser_chat.to_owned()).or_default())
}

fn pinned_worker_tab(worker: &str, browser_chat: &str) -> Option<String> {
    worker_tabs().lock().ok()?.pinned.get(worker).filter(|(bc, _)| bc == browser_chat).map(|(_, t)| t.clone())
}

fn pin_worker_tab(worker: &str, browser_chat: &str, tab: &str, label: &str) {
    if tab.is_empty() { return; }
    if let Ok(mut reg) = worker_tabs().lock() {
        reg.pinned.insert(worker.into(), (browser_chat.into(), tab.into()));
        let entry = reg.tabs.entry((browser_chat.into(), tab.into())).or_insert_with(|| (worker.into(), label.into(), 0));
        entry.0 = worker.into();
        if !label.is_empty() { entry.1 = label.into(); }
    }
}

fn clear_worker_tab(worker: &str, browser_chat: &str, tab: Option<&str>) {
    if let Ok(mut reg) = worker_tabs().lock() {
        if let Some(tid) = tab {
            reg.tabs.remove(&(browser_chat.into(), tid.into()));
            if reg.pinned.get(worker).is_some_and(|(bc, t)| bc == browser_chat && t == tid) { reg.pinned.remove(worker); }
        } else if let Some(key) = reg.pinned.remove(worker) {
            reg.tabs.remove(&key);
        }
    }
}

struct WorkerTabBusyGuard(Option<(String, String)>);
impl WorkerTabBusyGuard {
    fn enter(browser_chat: &str, tab: Option<&str>, worker: &str, label: &str) -> Self {
        let Some(tid) = tab.filter(|t| !t.is_empty()) else { return Self(None); };
        if let Ok(mut reg) = worker_tabs().lock() {
            reg.tabs.entry((browser_chat.into(), tid.into())).or_insert_with(|| (worker.into(), label.into(), 0)).2 += 1;
        }
        crate::ui_session_events::notify();
        Self(Some((browser_chat.into(), tid.into())))
    }
}
impl Drop for WorkerTabBusyGuard {
    fn drop(&mut self) {
        if let Some(key) = self.0.take() {
            if let Ok(mut reg) = worker_tabs().lock() {
                if let Some(meta) = reg.tabs.get_mut(&key) { meta.2 = meta.2.saturating_sub(1); }
            }
            crate::ui_session_events::notify();
        }
    }
}

pub(crate) fn tab_worker_info(browser_chat: &str, tab_handle: &str) -> Option<Value> {
    let reg = worker_tabs().lock().ok()?;
    let (worker_chat, label, active) = reg.tabs.get(&(browser_chat.into(), tab_handle.into()))?;
    Some(json!({"worker_chat": worker_chat, "label": label, "active": *active > 0}))
}

pub(crate) fn resolve_browser_owner(ctx: &Context<'_>) -> (String, bool, String) {
    if ctx.depth == 0 || !ctx.interactive {
        return (ctx.chat.to_owned(), false, String::new());
    }
    let Ok(conn) = ctx.db.lock() else { return (ctx.chat.to_owned(), false, String::new()); };
    let label = conn
        .query_row("SELECT objective, agent_id FROM ui_jobs WHERE child_chat=? LIMIT 1", [ctx.chat], |r| {
            let (obj, agent): (String, String) = (r.get(0)?, r.get(1)?);
            let clean = obj.split_whitespace().collect::<Vec<_>>().join(" ");
            Ok((if clean.is_empty() { agent } else { clean }).chars().take(48).collect::<String>())
        })
        .optional().ok().flatten().unwrap_or_default();
    let mut root = ctx.chat.to_owned();
    for _ in 0..4 {
        match conn.query_row("SELECT parent_chat FROM ui_jobs WHERE child_chat=? LIMIT 1", [&root], |r| r.get::<_, String>(0)).optional().ok().flatten() {
            Some(p) if !p.is_empty() && p != root => root = p,
            _ => break,
        }
    }
    drop(conn);
    let shared = root != ctx.chat && !saved_mode(ctx.db, &root).is_some_and(|v| v["transport"] == "applescript");
    (if shared { root } else { ctx.chat.to_owned() }, shared, label)
}

pub(crate) struct Context<'a> {
    pub db: &'a Database,
    pub chat: &'a str,
    pub turn: &'a str,
    pub cancel: &'a AtomicBool,
    pub interactive: bool,
    pub depth: u32,
}

/// Concise specification for the unified `browser` tool.
pub(crate) fn browser_spec() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "browser",
            "description": "Control private Browser panel, signed-in browsers (chrome/comet/safari/brave/arc/edge), or headless Chromium (omit mode for default). Actions: status, tab, observe (DOM+optional screenshot/console/network), run (js/cdp/viewport/input/wait/dialog/download_dir), handoff (human login/2FA/CAPTCHA; wait=true pauses in-turn). `kageha browser` also works in `shell`.",
            "parameters": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "maxLength": 32, "description": "private|signed_in|<browser_id>|headless" },
                    "action": { "type": "string", "enum": ["status", "tab", "observe", "run", "handoff"] },
                    "tab_op": { "type": "string", "enum": ["open", "navigate", "select", "close", "list", "back", "forward", "reload"] },
                    "url": { "type": "string", "maxLength": 2048 },
                    "tab": { "type": "string", "maxLength": 128 },
                    "frame": { "type": "string", "maxLength": 128 },
                    "screenshot": { "type": "boolean" },
                    "screenshot_name": { "type": "string", "maxLength": 96 },
                    "full_page": { "type": "boolean" },
                    "clip": {
                        "type": "object", "additionalProperties": false, "required": ["x", "y", "width", "height"],
                        "properties": {
                            "x": { "type": "integer", "minimum": 0 }, "y": { "type": "integer", "minimum": 0 },
                            "width": { "type": "integer", "minimum": 1 }, "height": { "type": "integer", "minimum": 1 }
                        }
                    },
                    "console": { "type": "boolean" },
                    "network": { "type": "boolean" },
                    "js": { "type": "string", "maxLength": 24576, "description": "JS expression/IIFE (supports await)." },
                    "cdp": {
                        "type": "object", "additionalProperties": false, "required": ["method"],
                        "properties": { "method": { "type": "string", "maxLength": 128 }, "params": { "type": "object" } }
                    },
                    "viewport": {
                        "type": "object", "additionalProperties": false,
                        "properties": {
                            "width": { "type": "integer", "minimum": 100, "maximum": 3840 },
                            "height": { "type": "integer", "minimum": 100, "maximum": 3840 },
                            "dpr": { "type": "number", "minimum": 1.0, "maximum": 3.0 },
                            "mobile": { "type": "boolean" },
                            "mode": { "type": "string", "enum": ["panel", "desktop", "mobile"] }
                        }
                    },
                    "input": {
                        "type": "object",
                        "description": "click|double_click|right_click|hover|drag({from,to,steps?})|fill({target,text})|type({target?,text,clear?,submit?})|select_option({target,value?,label?,index?})|press|scroll({target?,delta_x?,delta_y?,x?,y?})|upload({target,path|paths})"
                    },
                    "wait": { "description": "run: {selector?,text?,url?,timeout_ms?}; handoff: true to pause until returned." },
                    "dialog": {
                        "type": "object", "additionalProperties": false, "required": ["accept"],
                        "properties": { "accept": { "type": "boolean" }, "prompt_text": { "type": "string", "maxLength": 2048 } }
                    },
                    "download_dir": { "type": "string", "maxLength": 256 },
                    "reason": { "type": "string", "maxLength": 200 }
                },
                "required": ["action"]
            }
        }
    })
}

/// Conditional 2nd tool: only exposed when credential vault or a verification mailbox is configured.
pub(crate) fn browser_secret_spec(mailbox_help: &str) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "browser_secret",
            "description": format!("Fill vault passwords or email verification codes on the active HTTPS tab without exposing secrets to chat. Operations: credential_get, stage_rotation, commit_rotation (vault password reference), fill_credential (fill password field using ref), email_code_start (start OTP window before triggering email), fill_email_code (read unique 4-12 char OTP from connected mailbox and fill field). {mailbox_help}"),
            "parameters": {
                "type": "object",
                "required": ["operation"],
                "properties": {
                    "operation": {
                        "type": "string",
                        "enum": ["credential_get", "stage_rotation", "commit_rotation", "fill_credential", "email_code_start", "fill_email_code"]
                    },
                    "account": { "type": "string", "maxLength": 256 },
                    "credential": { "type": "string", "maxLength": 256 },
                    "target": { "type": "string", "maxLength": 512, "description": "CSS selector or snapshot ref of the password or OTP field." },
                    "sender": { "type": "string", "maxLength": 256 },
                    "recipient": { "type": "string", "maxLength": 256 },
                    "attempt_id": { "type": "string", "maxLength": 128 },
                    "mailbox": { "type": "string", "maxLength": 128, "description": "gmail (default), or mcp:<server>." }
                }
            }
        }
    })
}

/// True only when the credential vault is configured or a connected verification mailbox exists.
pub(crate) fn secret_tool_needed(db: &Database, persona: &Value, protected_mailboxes: &[String]) -> bool {
    if !protected_mailboxes.is_empty() {
        return true;
    }
    let agent = persona["id"].as_str().unwrap_or("main");
    if crate::native_auth::readable(db, agent)
        .iter()
        .any(|id| id == "gmail")
    {
        return true;
    }
    std::env::var_os("KAGEHA_CREDENTIAL_STORE_KEY").is_some()
        || std::env::var_os("KAGEHA_CREDENTIAL_KEY_FILE").is_some()
        || std::env::var_os("KAGEHA_BROWSER_CREDENTIAL_KEY_FILE").is_some()
        || std::env::var_os("KAGEHA_CREDENTIAL_KEYCHAIN").is_some()
        || db
            .lock()
            .ok()
            .and_then(|conn| ui_store::get(&conn, "setting", "credential-vault").ok().flatten())
            .is_some_and(|v| v["configured"] == true || v["enabled"] == true)
}

pub(crate) fn is_read_only(args: &Value) -> bool {
    let action = args["action"].as_str().unwrap_or("");
    matches!(action, "status" | "observe")
        || (action == "tab" && args["tab_op"].as_str().unwrap_or("list") == "list")
}

/// Context-aware default mode when `mode` is omitted on a fresh chat:
/// - Interactive WebUI chat (`depth == 0` and `interactive`) -> `private`
/// - Subagents, scheduled jobs, email/Personal unattended runs -> `headless`
pub(crate) fn default_mode(ctx: &Context<'_>) -> &'static str {
    if ctx.depth == 0 && ctx.interactive {
        "private"
    } else {
        "headless"
    }
}

pub(crate) fn saved_mode(db: &Database, chat: &str) -> Option<Value> {
    db.lock()
        .ok()
        .and_then(|conn| ui_store::get(&conn, MODE_STORE_KIND, chat).ok().flatten())
}

pub(crate) fn store_mode(db: &Database, chat: &str, value: Value) {
    if let Ok(conn) = db.lock() {
        let _ = ui_store::put(&conn, MODE_STORE_KIND, chat, value);
    }
}

fn save_mode(db: &Database, chat: &str, value: Value) {
    store_mode(db, chat, value);
    crate::ui_session_events::notify();
}

/// Picks the best ready signed-in browser from discovered inventory (Tier 1 CDP > running Tier 2 JXA > ready).
fn pick_signed_in<'a>(
    discovered: &'a [DiscoveredBrowser],
    preferred_id: Option<&str>,
) -> Option<&'a DiscoveredBrowser> {
    if let Some(pref) = preferred_id {
        if let Some(found) = discovered.iter().find(|b| b.id == pref && b.ready()) {
            return Some(found);
        }
    }
    discovered
        .iter()
        .find(|b| matches!(b.transport, Transport::Cdp { .. }) && b.running)
        .or_else(|| discovered.iter().find(|b| matches!(b.transport, Transport::Cdp { .. })))
        .or_else(|| {
            discovered
                .iter()
                .find(|b| matches!(b.transport, Transport::AppleScript { .. }) && b.running)
        })
        .or_else(|| discovered.iter().find(|b| b.ready()))
}

fn sanitize_screenshot_name(raw: Option<&str>, ext: &str) -> String {
    let default = format!("shot-{}.{ext}", browser_client::milliseconds());
    let Some(name) = raw.map(str::trim).filter(|s| !s.is_empty() && s.len() <= 96) else {
        return default;
    };
    let clean: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if clean.is_empty() || clean.starts_with('.') || clean.contains("..") {
        return default;
    }
    if clean.ends_with(".png") || clean.ends_with(".jpg") || clean.ends_with(".jpeg") {
        clean
    } else {
        format!("{clean}.{ext}")
    }
}

fn publish_screenshot(
    db: &Database,
    chat: &str,
    turn: &str,
    name: &str,
    bytes: &[u8],
) -> io::Result<String> {
    let rel = format!("artifacts/browser/{name}");
    let workspace = ui_workspace::open_for_chat(db, chat)?;
    let change = workspace.write(&rel, bytes)?;
    ui_workspace::register_changes(db, chat, turn, &[change])?;
    Ok(rel)
}

fn screenshot_format(args: &Value) -> (&'static str, &'static str) {
    if args["screenshot_name"].as_str().is_some_and(|n| n.to_ascii_lowercase().ends_with(".png")) {
        ("png", "png")
    } else {
        ("jpeg", "jpg")
    }
}

fn capture_observation(ctx: &Context<'_>, client: &mut Client, args: &Value, reply: &mut Value, headless: bool) -> io::Result<()> {
    let (format, ext) = screenshot_format(args);
    let name = sanitize_screenshot_name(args["screenshot_name"].as_str(), ext);
    let full_page = args["full_page"] == true;
    let clip = args.get("clip").filter(|v| v.is_object());
    let (_, bytes) = if headless {
        let mut params = json!({"tab":reply["tab_handle"].as_str(), "format":format, "quality":82});
        if full_page { params["full_page"] = json!(true); }
        if let Some(clip) = clip { params["clip"] = clip.clone(); }
        client.headless_capture(params)?
    } else {
        client.capture_with_options(&reply["selection"], format, 82, 0, full_page, clip)?
    };
    reply["screenshot_path"] = json!(publish_screenshot(ctx.db, ctx.chat, ctx.turn, &name, &bytes)?);
    Ok(())
}

fn attach_user_tabs(client: &mut Client, out: &mut Value) {
    if let Ok(user_tabs) = client.call("list_user_tabs", json!({}), None) {
        if let Some(extra) = user_tabs["tabs"].as_array().filter(|a| !a.is_empty()) {
            out["user_tabs"] = json!(extra);
        }
    }
}

fn check_active_user_takeover(
    ctx: &Context<'_>,
    browser_chat: &str,
    epoch: &str,
    selected_tab: Option<&str>,
    target_tab: Option<&str>,
    shared_parent_worker: bool,
) -> io::Result<()> {
    // Non-blocking per-tab takeover: when a background worker operates on a tab other than
    // the one the user is currently viewing/typing in, let it proceed uninterrupted.
    if shared_parent_worker {
        let hits_selected = match (selected_tab.filter(|s| !s.is_empty()), target_tab.filter(|s| !s.is_empty())) {
            (Some(sel), Some(tgt)) => sel == tgt,
            _ => false,
        };
        if !hits_selected {
            return Ok(());
        }
    }
    let blocked = web_browser::control(ctx.db, browser_chat, epoch)?
        .is_some_and(|(owner, _)| owner == "user")
        || web_browser::pending_handoff_for_tab(ctx.db, browser_chat, target_tab.or(selected_tab))?
            .is_some_and(|h| h["state"] == "taken");
    if blocked {
        return Err(crate::ui_tools::tool_error(
            io::ErrorKind::WouldBlock,
            "browser_user_control",
            false,
            "User holds browser control on this tab; read-only status/observe, other tabs, and headless mode remain available.",
        ));
    }
    Ok(())
}

fn attach_user_session_note(db: &Database, chat: &str, out: &mut Value) {
    if let Some(summary) = crate::browser_user_session::take(db, chat) {
        out["user_session"] = summary;
    }
}

fn ensure_daemon_profile(
    ctx: &Context<'_>,
    browser_chat: &str,
    client: &mut Client,
    profile: &str,
    endpoint: Option<&str>,
) -> io::Result<Value> {
    let lock = profile_launch_lock(browser_chat);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let selection = client.selection()?;
    let current = selection["profile"].as_str().unwrap_or("");
    let connected = selection["browser_id"].as_str().is_some_and(|id| !id.is_empty());
    if current == profile && connected {
        return Ok(selection);
    }
    let mut params = json!({
        "profile": profile,
        "binding_id": selection["binding_id"],
    });
    if let Some(ep) = endpoint {
        params["endpoint"] = json!(ep);
        params["consent"] = json!(true);
    }
    let switched = client.call("switch_profile", params, None);
    if let Err(error) = switched {
        // Recover idle private browser capacity automatically if pool is full.
        let detail = serde_json::from_str::<Value>(&error.to_string()).unwrap_or(Value::Null);
        if profile == "private" && detail["error_code"] == "browser_capacity_exceeded" {
            let _ = web_browser::recover_private_capacity_for_chat(
                ctx.db,
                browser_chat,
                ctx.cancel,
                client,
                &selection["binding_id"],
            )?;
        } else {
            return Err(error);
        }
    }
    web_browser::invalidate_selection_cache(browser_chat);
    let _ = web_browser::set_panel_target(
        ctx.db,
        browser_chat,
        &json!({"mode": "managed", "profile": profile}),
    );
    client.selection()
}

fn build_status(ctx: &Context<'_>, requested_mode: Option<&str>) -> io::Result<Value> {
    let (browser_chat, shared_parent_worker, _) = resolve_browser_owner(ctx);
    let discovered = profiles::discover_all();
    let saved = saved_mode(ctx.db, &browser_chat);
    let effective_default = if shared_parent_worker { "private" } else { default_mode(ctx) };
    let active_mode = requested_mode
        .map(str::to_owned)
        .or_else(|| saved.as_ref().and_then(|v| v["mode"].as_str()).map(str::to_owned))
        .unwrap_or_else(|| effective_default.to_owned());

    let mut available = vec![
        json!({"id": "headless", "name": "Headless Chromium", "transport": "headless", "ready": true, "description": "Ephemeral zero-panel background Chromium"}),
        json!({"id": "private", "name": "Private Browser", "transport": "cdp", "ready": browser_client::configured(), "description": "Persistent isolated Chromium shown in Browser panel"}),
    ];
    for browser in &discovered {
        available.push(browser.to_json());
    }

    let mut result = json!({
        "active_mode": active_mode,
        "default_mode": effective_default,
        "available_browsers": available,
        "user_controlling": false,
        "tabs": [],
    });
    if shared_parent_worker {
        if let Some(pinned) = pinned_worker_tab(ctx.chat, &browser_chat) {
            result["worker_tab"] = json!(pinned);
        }
    }

    if active_mode == "headless" {
        if browser_client::configured() {
            if let Ok(mut client) = web_browser::connect(ctx.db, ctx.chat, "agent") {
                if let Ok(status) = client.call("headless_exec", json!({"action": "status"}), None) {
                    result["selected"] = status["selected"].clone();
                    result["tabs"] = status["tabs"].clone();
                }
            }
        }
        return Ok(result);
    }

    if let Some(browser) = discovered.iter().find(|b| b.id == active_mode) {
        if let Transport::AppleScript { app_name, dialect } = &browser.transport {
            result["active_transport"] = json!("applescript");
            if let Ok(jxa) = macos_browser::execute(
                &browser.id,
                app_name,
                *dialect,
                &json!({"action": "status"}),
                ctx.cancel,
            ) {
                result["running"] = jxa["running"].clone();
                result["selected"] = jxa["selected"].clone();
                result["tabs"] = jxa["tabs"].clone();
            }
            return Ok(result);
        }
    }

    if browser_client::configured() {
        if let Ok(mut client) = web_browser::connect(ctx.db, &browser_chat, "agent") {
            let user_ctrl = web_browser::control(ctx.db, &browser_chat, &client.epoch)
                .ok()
                .flatten()
                .is_some_and(|(owner, _)| owner == "user");
            result["user_controlling"] = json!(user_ctrl);
            if let Ok(selection) = client.selection() {
                result["panel_profile"] = selection["profile"].clone();
                result["selected"] = selection["target_id"].clone();
                result["tabs"] = selection["tabs"].clone();
                // For attached external signed-in CDP browsers, also list open user tabs.
                attach_user_tabs(&mut client, &mut result);
            }
        }
    }
    Ok(result)
}

fn is_checkout_url(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) else {
        return false;
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or(host);
    matches!(host, "checkout.stripe.com" | "pay.shopify.com")
        || host.ends_with(".checkout.stripe.com")
        || path.contains("checkout")
        || path.contains("/pay/")
        || path.ends_with("/pay")
        || path.contains("/payment")
        || path.contains("/billing/pay")
}

// A completed JS invocation proves only that the script ran. An asynchronous
// form submission may already have committed even when JS returned nothing.
fn annotate_empty_script_result(args: &Value, reply: &mut Value) {
    if args["action"] == "run" && args["js"].is_string()
        && reply["ok"] == true && reply.get("value") == Some(&Value::Null)
    {
        reply["verification_hint"] = json!("Script returned no value. If it submitted anything, inspect the receipt or page state before continuing. Do not repeat the submission on an unknown outcome.");
    }
}

/// Single entry point for both the `browser` LLM tool and `kageha browser` shell CLI.
pub(crate) fn invoke(ctx: &Context<'_>, args: &Value) -> io::Result<Value> {
    let action = args["action"]
        .as_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "browser requires `action`"))?;

    let raw_mode = args["mode"].as_str().map(|s| s.trim().to_ascii_lowercase());
    let raw_mode = raw_mode.as_deref().filter(|s| !s.is_empty());

    if action == "status" {
        return build_status(ctx, raw_mode);
    }

    if !is_read_only(args) {
        let mut approval_ctx = args.clone();
        let active_url = args["url"].as_str().map(str::to_owned).or_else(|| {
            if !browser_client::configured() { return None; }
            let (owner, _, _) = resolve_browser_owner(ctx);
            let mut client = web_browser::connect(ctx.db, &owner, "agent").ok()?;
            let sel = client.selection().ok()?;
            let target = sel["target_id"].as_str()?;
            sel["tabs"].as_array()?.iter()
                .find(|t| t["target_id"].as_str() == Some(target))
                .and_then(|t| t["url"].as_str())
                .map(str::to_owned)
        });
        let has_input = args.get("input").is_some_and(Value::is_object);
        if has_input && active_url.as_deref().is_some_and(is_checkout_url) {
            approval_ctx["checkout_page"] = json!(true);
        }
        if !crate::ui_approvals::require(
            ctx.db, ctx.chat, ctx.turn, "browser", "Run browser action", &approval_ctx, ctx.cancel,
        )? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Browser action declined"));
        }
    }

    let (browser_chat, shared_parent_worker, worker_label) = resolve_browser_owner(ctx);
    let mut discovered_cache: Option<Vec<profiles::DiscoveredBrowser>> = None;
    let saved = saved_mode(ctx.db, &browser_chat);
    let saved_mode_str = saved
        .as_ref()
        .and_then(|v| v["mode"].as_str())
        .filter(|m| !shared_parent_worker || *m != "headless")
        .map(str::to_owned);
    let effective_default = if shared_parent_worker { "private" } else { default_mode(ctx) };

    // Resolve target mode.
    let target_mode: String = match raw_mode {
        Some("headless") => "headless".into(),
        Some("private") => "private".into(),
        Some("machine") => "machine".into(),
        Some("signed_in" | "signed-in" | "personal") => {
            let discovered = discovered_cache.get_or_insert_with(profiles::discover_all);
            let pref = saved_mode_str
                .as_deref()
                .filter(|m| !matches!(*m, "headless" | "private" | "machine"));
            let chosen = pick_signed_in(discovered, pref).ok_or_else(|| {
                let names: Vec<String> = discovered.iter().map(|b| format!("{} ({})", b.id, b.transport.kind())).collect();
                crate::ui_tools::tool_error(
                    io::ErrorKind::NotConnected,
                    "signed_in_browser_unavailable",
                    false,
                    &format!(
                        "No ready signed-in browser was found (discovered: [{}]). Enable chrome://inspect/#remote-debugging in Chrome/Comet/Brave/Arc/Edge, or open Safari on macOS, or use mode=\"private\".",
                        names.join(", ")
                    ),
                )
            })?;
            chosen.id.clone()
        }
        Some(other) => other.to_owned(),
        None => saved_mode_str.unwrap_or_else(|| effective_default.to_owned()),
    };

    // 1. Headless mode: ephemeral, zero-panel, parallel-safe! Never alters visible BrowserPanel.
    if target_mode == "headless" {
        if action == "handoff" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Handoff requires a visible browser. Open the URL with mode=\"private\" (or a signed-in browser) and request handoff there.",
            ));
        }
        crate::supervisor::require("browser")?;
        let mut client = web_browser::connect(ctx.db, ctx.chat, "agent")?;
        let staged_args = stage_run_args(ctx, args)?;
        let mut reply = client.call("headless_exec", staged_args, None)?;
        if action == "observe" && args["screenshot"] == true {
            capture_observation(ctx, &mut client, args, &mut reply, true)?;
        }
        if raw_mode == Some("headless") {
            // Remember headless as active only when explicitly switched, without clearing panel state.
            save_mode(
                ctx.db,
                ctx.chat,
                json!({"mode": "headless", "transport": "headless", "updated_ms": browser_client::milliseconds()}),
            );
        }
        annotate_empty_script_result(args, &mut reply);
        return Ok(reply);
    }

    // 2. Check if target_mode resolves to a Tier 2 AppleScript/JXA signed-in browser (Safari or non-CDP Chromium).
    if !matches!(target_mode.as_str(), "private" | "machine") {
        let discovered = discovered_cache.get_or_insert_with(profiles::discover_all);
        let Some(browser) = discovered.iter().find(|b| b.id == target_mode) else {
            let available: Vec<String> = discovered.iter().map(|b| b.id.clone()).collect();
            return Err(crate::ui_tools::tool_error(
                io::ErrorKind::NotConnected,
                "browser_not_found",
                false,
                &format!(
                    "Browser '{target_mode}' was not found. Discovered signed-in browsers: [{}]. Call browser(action=\"status\") to inspect available browsers.",
                    available.join(", ")
                ),
            ));
        };
        match &browser.transport {
            Transport::Unavailable { hint } => {
                return Err(crate::ui_tools::tool_error(
                    io::ErrorKind::NotConnected,
                    "browser_unavailable",
                    false,
                    hint,
                ));
            }
            Transport::AppleScript { app_name, dialect } => {
                if action == "handoff" {
                    let reason = args["reason"]
                        .as_str()
                        .unwrap_or("Complete the step in the browser window, then let me know.");
                    return Ok(json!({
                        "mode": browser.id,
                        "transport": "applescript",
                        "handoff": "manual",
                        "message": format!("Please complete this in {app_name}: {reason}"),
                    }));
                }
                let read_only = matches!(action, "status" | "observe")
                    || (action == "tabs" && args["tab_op"].as_str().unwrap_or("list") == "list");
                if !read_only && web_browser::applescript_user_control(ctx.db, ctx.chat) {
                    return Err(crate::ui_tools::tool_error(
                        io::ErrorKind::WouldBlock,
                        "browser_user_control",
                        false,
                        &format!("The user took control of {app_name}. Wait until they click Hand Back before mutating the browser."),
                    ));
                }
                let mut reply =
                    macos_browser::execute(&browser.id, app_name, *dialect, args, ctx.cancel)?;
                let mut screenshot_path = None;
                if action == "observe" && args["screenshot"] == true {
                    let (_, ext) = screenshot_format(args);
                    let name = sanitize_screenshot_name(args["screenshot_name"].as_str(), ext);
                    let temp = tempfile::Builder::new()
                        .suffix(&format!(".{ext}"))
                        .tempfile()?;
                    if macos_browser::capture_window(reply["window_id"].as_str(), temp.path()).is_ok() {
                        if let Ok(bytes) = std::fs::read(temp.path()) {
                            if let Ok(rel) = publish_screenshot(ctx.db, ctx.chat, ctx.turn, &name, &bytes) {
                                reply["screenshot_path"] = json!(rel.clone());
                                screenshot_path = Some(rel);
                            }
                        }
                    }
                }
                let tabs = reply
                    .get("tabs")
                    .cloned()
                    .or_else(|| saved.as_ref().and_then(|v| v.get("tabs").cloned()))
                    .unwrap_or_else(|| json!([]));
                save_mode(
                    ctx.db,
                    ctx.chat,
                    json!({
                        "mode": browser.id,
                        "name": browser.name,
                        "transport": "applescript",
                        "url": reply["url"].as_str().unwrap_or(""),
                        "title": reply["title"].as_str().unwrap_or(""),
                        "tab": reply["tab_handle"].as_str(),
                        "tabs": tabs,
                        "screenshot_path": screenshot_path
                            .or_else(|| saved.as_ref().and_then(|v| v["screenshot_path"].as_str().map(str::to_owned))),
                        "updated_ms": browser_client::milliseconds(),
                    }),
                );
                return Ok(reply);
            }
            Transport::Cdp { .. } => {
                // Handled below via kageha-browser daemon CDP path.
            }
        }
    }

    // 3. Managed Chromium CDP path (`private`, `machine`, or Tier 1 signed-in Chromium CDP).
    crate::supervisor::require("browser")?;
    let mut client = web_browser::connect(ctx.db, &browser_chat, "agent")?;

    let endpoint = discovered_cache
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .find(|b| b.id == target_mode)
        .and_then(|b| b.transport.cdp_endpoint());
    let selection = ensure_daemon_profile(ctx, &browser_chat, &mut client, &target_mode, endpoint)?;

    let explicit_tab = args["tab"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let tab_op = args["tab_op"].as_str().unwrap_or("list");
    let effective_tab = if action == "tab" && tab_op == "open" {
        None
    } else {
        explicit_tab
            .clone()
            .or_else(|| shared_parent_worker.then(|| pinned_worker_tab(ctx.chat, &browser_chat)).flatten())
    };

    let is_mutation = !is_read_only(args) && action != "handoff";
    if is_mutation {
        check_active_user_takeover(
            ctx,
            &browser_chat,
            &client.epoch,
            selection["target_id"].as_str(),
            effective_tab.as_deref(),
            shared_parent_worker,
        )?;
    }

    if action == "handoff" {
        let reason = args["reason"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Complete the step on this tab in the Browser panel, then return control.");
        let mut handoff_selection = selection.clone();
        if let Some(tab) = effective_tab.as_deref() {
            handoff_selection["target_id"] = json!(tab);
            if shared_parent_worker && selection["target_id"].as_str() != Some(tab) {
                handoff_selection["background_tab"] = json!(true);
            }
        }
        let mut handoff = web_browser::open_handoff(
            ctx.db,
            &browser_chat,
            ctx.turn,
            &handoff_selection,
            "session",
            reason,
            None,
            None,
        )?;
        if args["wait"] == true && ctx.interactive && (ctx.depth == 0 || shared_parent_worker) {
            let timeout_s = args["wait_timeout_s"]
                .as_u64()
                .filter(|s| (1..=MAX_HANDOFF_WAIT_SECS).contains(s))
                .unwrap_or(DEFAULT_HANDOFF_WAIT_SECS);
            if let Some(handoff_id) = handoff["id"].as_str().map(str::to_owned) {
                match web_browser::wait_for_handoff(
                    ctx.db,
                    &browser_chat,
                    &handoff_id,
                    ctx.cancel,
                    Duration::from_secs(timeout_s),
                )? {
                    Some((state, generation)) => {
                        handoff["state"] = json!(state);
                        if let Some(gen) = generation {
                            handoff["generation"] = gen;
                        }
                        let mut out = json!({
                            "mode": target_mode,
                            "handoff": handoff,
                            "status": state,
                            "resumed_live": true,
                            "message": if state == "returned" {
                                "User returned browser control. Observe the tab and continue."
                            } else {
                                "User deferred the browser handoff. Continue independent work or explain what remains."
                            },
                        });
                        attach_user_session_note(ctx.db, &browser_chat, &mut out);
                        return Ok(out);
                    }
                    None => {
                        return Ok(json!({
                            "mode": target_mode,
                            "handoff": handoff,
                            "status": "waiting",
                            "parked": true,
                            "message": format!("Handoff still waiting in Browser panel: {reason}"),
                        }));
                    }
                }
            }
        }
        return Ok(json!({
            "mode": target_mode,
            "handoff": handoff,
            "message": format!("Handoff requested in Browser panel: {reason}"),
        }));
    }

    if action == "tab" && tab_op == "list" {
        let mut out = json!({
            "mode": target_mode,
            "transport": "cdp",
            "selected": selection["target_id"],
            "tabs": selection["tabs"],
        });
        if shared_parent_worker {
            if let Some(tab) = effective_tab.as_deref() {
                out["worker_tab"] = json!(tab);
            }
        }
        attach_user_tabs(&mut client, &mut out);
        attach_user_session_note(ctx.db, &browser_chat, &mut out);
        return Ok(out);
    }

    let mut exec_args = if action == "run" {
        stage_run_args(ctx, args)?
    } else {
        args.clone()
    };
    exec_args["profile"] = json!(target_mode);
    exec_args["binding_id"] = selection["binding_id"].clone();
    if shared_parent_worker {
        exec_args["background_tab"] = json!(true);
        if explicit_tab.is_none() {
            if let Some(tab) = effective_tab.as_deref() {
                exec_args["tab"] = json!(tab);
            }
        }
    }
    let _busy_guard = if shared_parent_worker {
        Some(WorkerTabBusyGuard::enter(
            &browser_chat,
            effective_tab.as_deref(),
            ctx.chat,
            &worker_label,
        ))
    } else {
        None
    };
    let mut reply = match client.call("direct_exec", exec_args.clone(), None) {
        Ok(reply) => reply,
        Err(err)
            if shared_parent_worker
                && explicit_tab.is_none()
                && effective_tab.is_some()
                && err.to_string().contains("target_not_owned") =>
        {
            // Stale pinned tab (e.g., closed by user): clear pin and retry once if url can open a new tab.
            clear_worker_tab(ctx.chat, &browser_chat, effective_tab.as_deref());
            if args["url"].as_str().is_some_and(|u| !u.is_empty()) {
                if let Some(map) = exec_args.as_object_mut() {
                    map.remove("tab");
                }
                client.call("direct_exec", exec_args, None)?
            } else {
                return Err(err);
            }
        }
        Err(err) => return Err(err),
    };
    if shared_parent_worker {
        if action == "tab" && tab_op == "close" {
            clear_worker_tab(ctx.chat, &browser_chat, reply["closed"].as_str());
        } else if let Some(tid) = reply["tab_handle"].as_str() {
            pin_worker_tab(ctx.chat, &browser_chat, tid, &worker_label);
        }
        crate::ui_session_events::notify();
    }
    reply["mode"] = json!(target_mode);
    reply["transport"] = json!("cdp");

    if action == "observe" && args["screenshot"] == true {
        capture_observation(ctx, &mut client, args, &mut reply, false)?;
    }

    if !shared_parent_worker || saved.is_none() {
        save_mode(
            ctx.db,
            &browser_chat,
            json!({"mode": target_mode, "transport": "cdp", "updated_ms": browser_client::milliseconds()}),
        );
    }
    attach_user_session_note(ctx.db, &browser_chat, &mut reply);
    annotate_empty_script_result(args, &mut reply);
    Ok(reply)
}

const INPUT_VERBS: [&str; 11] = [
    "click", "double_click", "right_click", "hover", "drag",
    "fill", "type", "select_option", "press", "scroll", "upload",
];

fn normalize_target_alias(obj: &mut serde_json::Map<String, Value>) {
    if !obj.contains_key("target") {
        for alias in ["selector", "ref"] {
            if let Some(v) = obj.remove(alias) {
                obj.insert("target".into(), v);
                break;
            }
        }
    }
}

/// Normalizes forgiving model input shorthands/aliases on `action="run"` and produces an
/// actionable validation error when no run operation was supplied.
pub(crate) fn normalize_run_args(args: &Value) -> io::Result<Value> {
    if args["action"].as_str() != Some("run") {
        return Ok(args.clone());
    }
    let mut out = args.clone();
    let Some(map) = out.as_object_mut() else {
        return Ok(out);
    };
    // Allow top-level shorthand like {"action":"run","fill":{...}} -> {"action":"run","input":{"fill":{...}}}.
    if !map.get("input").is_some_and(Value::is_object) {
        let mut lifted = serde_json::Map::new();
        for verb in INPUT_VERBS {
            if let Some(v) = map.remove(verb) {
                lifted.insert(verb.into(), v);
            }
        }
        if !lifted.is_empty() {
            map.insert("input".into(), Value::Object(lifted));
        }
    }
    if let Some(input) = map.get_mut("input").and_then(Value::as_object_mut) {
        // Canonicalize single-key `{"type":"hello"}` shorthand into `{"type":{"text":"hello"}}`
        // because the browser executor expects `type` to be an object.
        if input.len() == 1 {
            if let Some(text) = input.get("type").and_then(Value::as_str).map(str::to_owned) {
                input.insert("type".into(), json!({ "text": text }));
            }
        }
        // Normalize flat tagged input objects such as
        // `{"type":"fill","target":"#first_name","text":"Ada"}` or
        // `{"action":"click","target":"#submit"}` into verb-keyed `{"fill":{...}}`.
        const STRING_VERBS: &[&str] = &["click", "double_click", "right_click", "hover", "press"];
        let has_verb_key = INPUT_VERBS.iter().any(|v| match input.get(*v) {
            Some(Value::Object(_)) => true,
            Some(Value::String(_)) => STRING_VERBS.contains(v),
            _ => false,
        });
        if !has_verb_key {
            let mut matched: Option<(&str, &str)> = None;
            for tag in ["type", "action", "op", "kind"] {
                if let Some(raw) = input.get(tag).and_then(Value::as_str) {
                    let norm = match raw.trim().to_ascii_lowercase().as_str() {
                        "select" => Some("select_option"),
                        s => INPUT_VERBS.iter().copied().find(|v| *v == s),
                    };
                    if let Some(verb) = norm {
                        matched = Some((tag, verb));
                        break;
                    }
                }
            }
            if let Some((tag, verb)) = matched {
                let mut inner = std::mem::take(input);
                inner.remove(tag);
                input.insert(verb.into(), Value::Object(inner));
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "browser action='run' input must contain a verb key: click, double_click, right_click, hover, drag, fill, type, select_option, press, scroll, or upload (e.g. {\"input\":{\"fill\":{\"target\":\"#email\",\"text\":\"...\"}}}).",
                ));
            }
        }
        if let Some(key) = input
            .get("press")
            .and_then(Value::as_object)
            .and_then(|o| o.get("key").or_else(|| o.get("text")).and_then(Value::as_str))
            .map(str::to_owned)
        {
            input.insert("press".into(), Value::String(key));
        }
        for key in ["fill", "type"] {
            if let Some(obj) = input.get_mut(key).and_then(Value::as_object_mut) {
                normalize_target_alias(obj);
                if !obj.contains_key("text") {
                    if let Some(v) = obj.remove("value") {
                        obj.insert("text".into(), v);
                    }
                }
            }
        }
        if let Some(obj) = input.get_mut("select_option").and_then(Value::as_object_mut) {
            normalize_target_alias(obj);
            if !obj.contains_key("label") && !obj.contains_key("value") && !obj.contains_key("index") {
                for alias in ["option", "text"] {
                    if let Some(v) = obj.remove(alias) {
                        obj.insert("label".into(), v);
                        break;
                    }
                }
            }
        }
        if let Some(obj) = input.get_mut("upload").and_then(Value::as_object_mut) {
            normalize_target_alias(obj);
            if !obj.contains_key("path") && !obj.contains_key("paths") {
                if let Some(v) = obj.remove("file") {
                    obj.insert("path".into(), v);
                } else if let Some(v) = obj.remove("files") {
                    obj.insert("paths".into(), v);
                }
            }
        }
        for key in ["click", "double_click", "right_click", "hover", "scroll"] {
            if let Some(obj) = input.get_mut(key).and_then(Value::as_object_mut) {
                normalize_target_alias(obj);
            }
        }
    }
    let has_op = ["js", "cdp", "input", "wait", "dialog", "viewport", "download_dir"]
        .iter()
        .any(|k| map.get(*k).is_some_and(|v| !v.is_null()));
    if !has_op {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "browser action='run' requires at least one of: input ({click|fill|type|select_option|press|scroll|drag|upload}), js, cdp, wait, dialog, viewport, or download_dir.",
        ));
    }
    Ok(out)
}

fn stage_run_args(ctx: &Context<'_>, args: &Value) -> io::Result<Value> {
    let normalized = normalize_run_args(args)?;
    let needs_upload = normalized["input"].get("upload").is_some_and(Value::is_object);
    let needs_download = normalized.get("download_dir").is_some_and(|v| !v.is_null());
    if !needs_upload && !needs_download {
        return Ok(normalized);
    }
    let workspace = ui_workspace::open_for_chat(ctx.db, ctx.chat)?;
    let staged = stage_upload_for_chat(Some((ctx.db, ctx.chat)), workspace.root(), &normalized)?;
    stage_download_dir_in_workspace(workspace.root(), &staged)
}

fn stage_upload_for_chat(
    chat_db: Option<(&Database, &str)>,
    root: &std::path::Path,
    args: &Value,
) -> io::Result<Value> {
    let mut staged = args.clone();
    let Some(upload) = args["input"].get("upload").filter(|v| v.is_object()) else {
        return Ok(staged);
    };
    upload["target"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "upload requires target CSS selector or ref"))?;
    let canonical_root = root.canonicalize()?;
    let resolve_one = |raw: &str| -> io::Result<String> {
        if let Some((db, chat)) = chat_db {
            if let Ok((pinned_file, _)) = crate::ui_uploads::pinned(db, chat, raw) {
                if let Ok(canonical) = pinned_file.canonicalize() {
                    if canonical.is_file() {
                        return Ok(canonical.to_string_lossy().into_owned());
                    }
                }
            }
        }
        let rel = normalize_upload_path(raw)?;
        let canonical = root.join(rel).canonicalize()?;
        if !canonical.starts_with(&canonical_root) || !canonical.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Upload path escapes workspace or does not exist",
            ));
        }
        Ok(canonical.to_string_lossy().into_owned())
    };
    if let Some(arr) = upload.get("paths").and_then(Value::as_array) {
        if arr.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "upload requires at least one path inside workspace or chat uploads",
            ));
        }
        let mut canonical_paths = Vec::with_capacity(arr.len());
        for entry in arr {
            let raw = entry
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "upload paths entries must be non-empty strings",
                    )
                })?;
            canonical_paths.push(resolve_one(raw)?);
        }
        staged["input"]["upload"]["path"] = json!(canonical_paths[0]);
        staged["input"]["upload"]["paths"] = json!(canonical_paths);
        return Ok(staged);
    }
    let raw = upload["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "upload requires `path` (or `paths`) inside workspace or chat uploads"))?;
    let canonical = resolve_one(raw)?;
    staged["input"]["upload"]["path"] = json!(&canonical);
    staged["input"]["upload"]["paths"] = json!([canonical]);
    Ok(staged)
}

#[cfg(test)]
fn stage_upload_in_workspace(root: &std::path::Path, args: &Value) -> io::Result<Value> {
    stage_upload_for_chat(None, root, args)
}

fn stage_download_dir_in_workspace(root: &std::path::Path, args: &Value) -> io::Result<Value> {
    let mut staged = args.clone();
    let Some(raw_val) = args.get("download_dir").filter(|v| !v.is_null()) else {
        return Ok(staged);
    };
    let raw = raw_val
        .as_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "download_dir must be a relative path string"))?;
    let trimmed = raw.trim().trim_start_matches("./");
    if trimmed.starts_with('/')
        || trimmed.contains(['\\', '\0'])
        || trimmed.chars().any(char::is_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "download_dir must be a relative subdirectory inside outputs/downloads",
        ));
    }
    let rel = trimmed
        .strip_prefix("workspace/")
        .unwrap_or(trimmed);
    let sub = rel
        .strip_prefix("outputs/downloads/")
        .or_else(|| (rel == "outputs/downloads").then_some(""))
        .unwrap_or(rel);
    if !sub.is_empty() && sub.split('/').any(|seg| matches!(seg, "" | "." | "..")) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "download_dir must not contain traversal segments",
        ));
    }
    let base = root.join("outputs").join("downloads");
    std::fs::create_dir_all(&base)?;
    let target_dir = if sub.is_empty() {
        base.clone()
    } else {
        base.join(sub)
    };
    std::fs::create_dir_all(&target_dir)?;
    let canonical_base = base.canonicalize()?;
    let canonical_target = target_dir.canonicalize()?;
    if !canonical_target.starts_with(&canonical_base) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "download_dir escapes outputs/downloads",
        ));
    }
    staged["download_dir"] = json!(canonical_target.to_string_lossy());
    Ok(staged)
}

fn normalize_upload_path(raw: &str) -> io::Result<&str> {
    let trimmed = raw.trim().trim_start_matches("./");
    let rel = trimmed.strip_prefix("workspace/").unwrap_or(trimmed);
    if !(rel.starts_with("inputs/") || rel.starts_with("artifacts/") || rel.starts_with("outputs/"))
        || rel.contains("..")
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Upload path must stay inside inputs/, artifacts/, or outputs/",
        ));
    }
    Ok(rel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kageha_execution::browser_client::profiles::AppleScriptDialect;

    #[test]
    fn default_mode_follows_surface_context() {
        let db = crate::agent_host::DatabaseState::open(
            rusqlite::Connection::open_in_memory().unwrap(),
        )
        .unwrap();
        let cancel = AtomicBool::new(false);

        for (interactive, depth, expected) in [
            (true, 0, "private"),
            (true, 1, "headless"),
            (false, 0, "headless"),
        ] {
            let ctx = Context {
                db: &db, chat: "c1", turn: "t1", cancel: &cancel,
                interactive, depth,
            };
            assert_eq!(default_mode(&ctx), expected);
        }
    }

    #[test]
    fn signed_in_picker_prefers_cdp_then_running_applescript() {
        let browsers = vec![
            DiscoveredBrowser {
                id: "safari".into(),
                name: "Safari".into(),
                transport: Transport::AppleScript {
                    app_name: "Safari".into(),
                    dialect: AppleScriptDialect::Safari,
                },
                running: true,
                cdp_hint: None,
            },
            DiscoveredBrowser {
                id: "brave".into(),
                name: "Brave".into(),
                transport: Transport::Cdp { endpoint: "http://127.0.0.1:9222".into() },
                running: true,
                cdp_hint: None,
            },
        ];
        assert_eq!(pick_signed_in(&browsers, None).unwrap().id, "brave");
        assert_eq!(pick_signed_in(&browsers, Some("safari")).unwrap().id, "safari");
    }

    #[test]
    fn browser_spec_is_compact_and_5_primitives() {
        let spec = browser_spec();
        assert_eq!(spec["function"]["name"], "browser");
        let actions = spec["function"]["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert_eq!(actions.len(), 5);
        assert!(spec["function"]["description"].as_str().unwrap().split_whitespace().count() < 120);
    }

    #[test]
    fn read_only_classification_matches_primitives() {
        assert!(is_read_only(&json!({"action": "status"})));
        assert!(is_read_only(&json!({"action": "observe"})));
        assert!(is_read_only(&json!({"action": "tab", "tab_op": "list"})));
        assert!(!is_read_only(&json!({"action": "tab", "tab_op": "open", "url": "https://a.test"})));
        assert!(!is_read_only(&json!({"action": "run", "js": "1+1"})));
    }

    #[test]
    fn empty_script_result_requires_inspection_before_retry() {
        let args = json!({"action":"run","js":"button.click()"});
        let mut empty = json!({"ok":true,"value":null});
        annotate_empty_script_result(&args, &mut empty);
        assert!(empty["verification_hint"].as_str().unwrap().contains("receipt"));
        for mut reply in [json!({"ok":true,"value":0}),json!({"ok":false,"value":null}),json!({"ok":true})] {
            annotate_empty_script_result(&args, &mut reply);
            assert!(reply.get("verification_hint").is_none());
        }
    }
    #[test]
    fn upload_staging_preserves_frame_and_headless_arguments() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("inputs")).unwrap();
        std::fs::write(dir.path().join("inputs/resume.pdf"), b"resume").unwrap();
        let args = json!({"action":"run", "mode":"headless", "frame":"child", "input":{"upload":{"target":"#resume", "path":"workspace/inputs/resume.pdf"}}});
        let staged = stage_upload_in_workspace(dir.path(), &args).unwrap();
        assert_eq!(staged["frame"], "child");
        assert_eq!(staged["mode"], "headless");
        assert_eq!(staged["input"]["upload"]["path"], dir.path().join("inputs/resume.pdf").canonicalize().unwrap().to_str().unwrap());
        let mut escaped = args.clone();
        escaped["input"]["upload"]["path"] = json!("../secret");
        assert!(stage_upload_in_workspace(dir.path(), &escaped).is_err());
    }

    #[test]
    fn upload_path_accepts_workspace_prefix_and_blocks_escapes() {
        assert_eq!(normalize_upload_path("inputs/resume.pdf").unwrap(), "inputs/resume.pdf");
        assert_eq!(normalize_upload_path("workspace/inputs/resume.pdf").unwrap(), "inputs/resume.pdf");
        assert_eq!(normalize_upload_path("./workspace/outputs/tailored.pdf").unwrap(), "outputs/tailored.pdf");
        assert!(normalize_upload_path("../etc/passwd").is_err());
        assert!(normalize_upload_path("workspace/../secret.txt").is_err());
        assert!(normalize_upload_path("notes.md").is_err());
    }

    #[test]
    fn multi_file_upload_validates_and_canonicalizes_every_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("inputs")).unwrap();
        std::fs::create_dir(dir.path().join("outputs")).unwrap();
        std::fs::write(dir.path().join("inputs/a.pdf"), b"a").unwrap();
        std::fs::write(dir.path().join("outputs/b.png"), b"b").unwrap();

        let args = json!({
            "action": "run",
            "input": {
                "upload": {
                    "target": "input[type=file]",
                    "paths": ["inputs/a.pdf", "workspace/outputs/b.png"]
                }
            }
        });
        let staged = stage_upload_in_workspace(dir.path(), &args).unwrap();
        let expected_a = dir.path().join("inputs/a.pdf").canonicalize().unwrap();
        let expected_b = dir.path().join("outputs/b.png").canonicalize().unwrap();
        assert_eq!(
            staged["input"]["upload"]["paths"],
            json!([expected_a.to_string_lossy(), expected_b.to_string_lossy()])
        );
        assert_eq!(staged["input"]["upload"]["path"], expected_a.to_string_lossy().as_ref());

        // Reject if any secondary path escapes workspace or is missing.
        let escaped = json!({
            "action": "run",
            "input": {
                "upload": {
                    "target": "input[type=file]",
                    "paths": ["inputs/a.pdf", "../secret.txt"]
                }
            }
        });
        assert!(stage_upload_in_workspace(dir.path(), &escaped).is_err());
    }

    #[test]
    fn download_dir_is_confined_to_outputs_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let staged = stage_download_dir_in_workspace(
            dir.path(),
            &json!({"action": "run", "download_dir": "reports/q4"}),
        )
        .unwrap();
        let expected = dir.path().join("outputs/downloads/reports/q4").canonicalize().unwrap();
        assert_eq!(staged["download_dir"], expected.to_string_lossy().as_ref());

        assert!(stage_download_dir_in_workspace(
            dir.path(),
            &json!({"action": "run", "download_dir": "../escape"}),
        )
        .is_err());
        assert!(stage_download_dir_in_workspace(
            dir.path(),
            &json!({"action": "run", "download_dir": "/tmp/escape"}),
        )
        .is_err());
    }

    #[test]
    fn browser_spec_exposes_autonomy_fields_and_model_status_is_clean() {
        let spec = browser_spec();
        let props = &spec["function"]["parameters"]["properties"];
        let tab_ops = props["tab_op"]["enum"].as_array().unwrap();
        for op in ["open", "navigate", "select", "close", "list", "back", "forward", "reload"] {
            assert!(tab_ops.iter().any(|v| v == op), "missing tab_op {op}");
        }
        for key in ["full_page", "clip", "console", "network", "viewport", "wait", "dialog", "download_dir"] {
            assert!(props.get(key).is_some(), "missing property {key}");
        }
        assert_eq!(crate::ui_tools::model_status_detail(false, None), "Thinking…");
        assert_eq!(crate::ui_tools::model_status_detail(true, None), "Switching model…");
        assert_eq!(crate::ui_tools::model_status_detail(false, Some(5)), "Retrying in 5s");
        assert!(!crate::ui_tools::model_status_detail(false, None).contains("gpt"));
    }

    #[test]
    fn normalize_run_args_lifts_shorthand_and_maps_aliases() {
        let lifted = normalize_run_args(&json!({
            "action": "run",
            "fill": {"selector": "#email", "value": "a@b.com"}
        })).unwrap();
        assert_eq!(lifted["input"]["fill"], json!({"target": "#email", "text": "a@b.com"}));

        let uploaded = normalize_run_args(&json!({
            "action": "run",
            "input": {"upload": {"ref": "e14", "file": "inputs/resume.pdf"}}
        })).unwrap();
        assert_eq!(uploaded["input"]["upload"], json!({"target": "e14", "path": "inputs/resume.pdf"}));

        let selected = normalize_run_args(&json!({
            "action": "run",
            "input": {"select_option": {"selector": "#country", "option": "Canada"}}
        })).unwrap();
        assert_eq!(selected["input"]["select_option"], json!({"target": "#country", "label": "Canada"}));

        let tagged_type = normalize_run_args(&json!({
            "action": "run",
            "input": {"type": "fill", "target": "#first_name", "text": "Rakesh"}
        })).unwrap();
        assert_eq!(tagged_type["input"]["fill"], json!({"target": "#first_name", "text": "Rakesh"}));

        let tagged_action = normalize_run_args(&json!({
            "action": "run",
            "input": {"action": "select", "selector": "#country", "option": "Canada"}
        })).unwrap();
        assert_eq!(tagged_action["input"]["select_option"], json!({"target": "#country", "label": "Canada"}));

        let shorthand_click = normalize_run_args(&json!({
            "action": "run",
            "input": {"click": "#submit-btn"}
        })).unwrap();
        assert_eq!(shorthand_click["input"]["click"], json!("#submit-btn"));

        let shorthand_press = normalize_run_args(&json!({
            "action": "run",
            "input": {"press": "Enter"}
        })).unwrap();
        assert_eq!(shorthand_press["input"]["press"], json!("Enter"));

        let tagged_press = normalize_run_args(&json!({
            "action": "run",
            "input": {"action": "press", "key": "Escape"}
        })).unwrap();
        assert_eq!(tagged_press["input"]["press"], json!("Escape"));

        let shorthand_type = normalize_run_args(&json!({
            "action": "run",
            "input": {"type": "hello"}
        })).unwrap();
        assert_eq!(shorthand_type["input"]["type"], json!({"text": "hello"}));

        for invalid in [
            json!({"fill": "hello"}),
            json!({"scroll": "down"}),
            json!({"foo": "bar"}),
        ] {
            let err = normalize_run_args(&json!({"action": "run", "input": invalid})).unwrap_err();
            assert!(err.to_string().contains("must contain a verb key"));
        }

        let err = normalize_run_args(&json!({"action": "run"})).unwrap_err();
        assert!(err.to_string().contains("requires at least one of"));
    }

    #[test]
    fn parallel_worker_inherits_parent_browser_pins_tab_and_respects_per_tab_takeover() {
        let fixture = crate::audited_session_tests::Fixture::new();
        {
            let conn = fixture.db.lock().unwrap();
            conn.execute(
                "INSERT INTO ui_jobs VALUES('j1','parent-1','job-j1','main','Apply AWS Activate','running',1,1.0,NULL,'r1',1)",
                [],
            ).unwrap();
            conn.execute(
                "INSERT INTO ui_browser_control VALUES('parent-1','ep1','user','{\"generation\":9}',?1)",
                [browser_client::milliseconds() + 60_000],
            ).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let ctx = Context { db: &fixture.db, chat: "job-j1", turn: "t-j1", cancel: &cancel, interactive: true, depth: 1 };
        assert_eq!(resolve_browser_owner(&ctx), ("parent-1".into(), true, "Apply AWS Activate".into()));
        assert_eq!(resolve_browser_owner(&Context { interactive: false, ..ctx }).1, false);
        pin_worker_tab("job-j1", "parent-1", "tab-aws", "Apply AWS Activate");
        assert_eq!(pinned_worker_tab("job-j1", "parent-1").as_deref(), Some("tab-aws"));
        assert!(is_checkout_url("https://checkout.stripe.com/c/pay/cs_test"));
        assert!(is_checkout_url("https://shop.example.com/checkout"));
        assert!(is_checkout_url("https://pay.shopify.com/123"));
        assert!(!is_checkout_url("https://shop.example.com/products/serum"));
        assert_eq!(tab_worker_info("parent-1", "tab-aws").unwrap()["label"], "Apply AWS Activate");
        assert!(check_active_user_takeover(&ctx, "parent-1", "ep1", Some("tab-user"), Some("tab-aws"), true).is_ok());
        assert!(check_active_user_takeover(&ctx, "parent-1", "ep1", Some("tab-user"), Some("tab-user"), true).is_err());
        clear_worker_tab("job-j1", "parent-1", Some("tab-aws"));
        assert!(pinned_worker_tab("job-j1", "parent-1").is_none());
    }
}
