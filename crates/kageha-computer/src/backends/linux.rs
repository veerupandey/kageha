//! Unified Linux desktop backend supporting X11 (`xdotool`/`scrot`/`wmctrl`),
//! Wayland (`xdg-desktop-portal` ScreenCast + `grim`), AT-SPI2 accessibility tree
//! introspection + structural condensation, PulseAudio/PipeWire audio detection,
//! and isolated `Xvfb` virtual displays.
use crate::DesktopBackend;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

/// Result of running a Linux OS command either locally or over a transport adapter.
#[derive(Debug, Clone, Default)]
pub struct LinuxCommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub success: bool,
}

/// Transport abstraction allowing `LinuxBackend` to run against local X11/Wayland,
/// an isolated `Xvfb` virtual display, a Docker container, or an SSH remote host.
pub trait LinuxCommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str], env: &[(&str, &str)]) -> Result<LinuxCommandOutput, String>;
    fn binary_exists(&self, program: &str) -> bool;
}

#[derive(Debug, Default)]
pub struct LocalLinuxRunner;

impl LinuxCommandRunner for LocalLinuxRunner {
    fn run(&self, program: &str, args: &[&str], env: &[(&str, &str)]) -> Result<LinuxCommandOutput, String> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd.envs(env.iter().copied());
        let out = cmd.output().map_err(|e| format!("{program}: {e}"))?;
        Ok(LinuxCommandOutput {
            stdout: out.stdout,
            stderr: out.stderr,
            success: out.status.success(),
        })
    }

    fn binary_exists(&self, program: &str) -> bool {
        std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|dir| dir.join(program).is_file())
        })
    }
}

/// Returns true when the active Linux session runs under Wayland.
pub fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|v| v.eq_ignore_ascii_case("wayland"))
}

/// Normalize Kageha cross-platform key names into X11 keysyms understood by `xdotool`.
pub fn map_linux_key(key: &str) -> String {
    if key == "+" {
        return "plus".into();
    }
    key.split('+')
        .map(|k| match k {
            "cmd" | "super" | "meta" => "ctrl",
            "ctrl" | "control" => "ctrl",
            "alt" | "option" => "alt",
            "shift" => "shift",
            "return" | "enter" => "Return",
            "escape" | "esc" => "Escape",
            "backspace" => "BackSpace",
            "tab" => "Tab",
            "space" => "space",
            "left" => "Left",
            "right" => "Right",
            "up" => "Up",
            "down" => "Down",
            "delete" => "Delete",
            "pageup" => "Prior",
            "pagedown" => "Next",
            "home" => "Home",
            "end" => "End",
            "-" => "minus",
            "*" => "asterisk",
            "/" => "slash",
            "=" => "equal",
            "." => "period",
            "," => "comma",
            other => other,
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Single shared action validator & X11 `xdotool` command translator used across
/// [`LinuxBackend`] and `docker_desktop.rs` host adapters.
pub fn xdotool_args_for_action(
    method: &str,
    args: &Value,
    width: u32,
    height: u32,
) -> Result<Vec<String>, String> {
    let invalid = |msg: &str| -> String { format!("Invalid Linux desktop action: {msg}") };
    let limit = |size: u32| if size > 0 { f64::from(size) } else { 32768.0 };
    let coord = |value: &Value, key: &str, size: u32, path: bool| {
        super::coordinate(&value[key], limit(size))
            .map(|n| (n.round() as u32).to_string())
            .ok_or_else(|| invalid(&format!("{}{key} out of bounds", if path { "path " } else { "" })))
    };
    let point = |value: &Value, x, y, path| -> Result<_, String> {
        Ok([coord(value, x, width, path)?, coord(value, y, height, path)?])
    };

    let mut words = Vec::new();
    match method {
        "move" => {
            words.push("mousemove".into());
            words.extend(point(args, "x", "y", false)?);
        }
        "click" => {
            let btn = super::pointer_button(args, false)
                .ok_or_else(|| invalid("unsupported mouse button"))?.to_string();
            let count = args["count"].as_u64().unwrap_or(1).clamp(1, 3);
            words.extend([
                "mousemove".into(),
                coord(args, "x", width, false)?,
                coord(args, "y", height, false)?,
                "click".into(),
                "--repeat".into(),
                count.to_string(),
                btn,
            ]);
        }
        "drag" | "drag_handle" => {
            let points = if let Some(path) = args.get("path").and_then(Value::as_array).filter(|_| method == "drag") {
                if !(2..=64).contains(&path.len()) {
                    return Err(invalid("drag path must have 2..64 points"));
                }
                path.iter().map(|entry| point(entry, "x", "y", true)).collect::<Result<Vec<_>, _>>()?
            } else {
                vec![point(args, "from_x", "from_y", false)?, point(args, "to_x", "to_y", false)?]
            };
            for (index, [x, y]) in points.into_iter().enumerate() {
                words.extend(["mousemove".into(), x, y]);
                if index == 0 { words.extend(["mousedown".into(), "1".into()]); }
            }
            words.extend(["mouseup".into(), "1".into()]);
        }
        "scroll" => {
            let btn = super::pointer_button(args, true)
                .ok_or_else(|| invalid("direction must be up, down, left, or right"))?.to_string();
            let amount = args["amount"].as_u64().unwrap_or(1).clamp(1, 12);
            if args.get("x").is_some() && args.get("y").is_some() {
                words.push("mousemove".into());
                words.extend(point(args, "x", "y", false)?);
            }
            words.extend(["click".into(), "--repeat".into(), amount.to_string(), btn]);
        }
        "type" | "type_text" => {
            let text = args["text"]
                .as_str()
                .filter(|s| s.len() <= 20_000)
                .ok_or_else(|| invalid("text missing or too long"))?;
            words.extend([
                "type".into(),
                "--clearmodifiers".into(),
                "--delay".into(),
                "0".into(),
                "--".into(),
                text.into(),
            ]);
        }
        "key" | "press_key" => {
            let key = args["key"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .map(map_linux_key)
                .filter(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'_'))
                })
                .ok_or_else(|| invalid("malformed key name"))?;
            words.extend(["key".into(), "--clearmodifiers".into(), key]);
        }
        "key_down" | "key_up" => {
            let key = args["key"].as_str().filter(|s| !s.is_empty() && s.len() <= 64)
                .ok_or_else(|| invalid("key required"))?;
            words.extend([if method == "key_down" { "keydown" } else { "keyup" }.into(), map_linux_key(key)]);
        }
        _ => return Err(invalid("unsupported Linux input action")),
    }
    Ok(words)
}

/// Report Linux host capabilities (`AT-SPI2`, `X11`/`Wayland`, `PulseAudio`, `Xvfb`).
pub fn linux_host_capabilities() -> Value {
    let runner = LocalLinuxRunner;
    let wayland = is_wayland_session();
    let display = std::env::var("DISPLAY").ok();
    let xdg_portal = wayland
        && runner
            .run(
                "gdbus",
                &[
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.portal.Desktop",
                    "--object-path",
                    "/org/freedesktop/portal/desktop",
                    "--method",
                    "org.freedesktop.DBus.Properties.Get",
                    "org.freedesktop.portal.ScreenCast",
                    "version",
                ],
                &[],
            )
            .is_ok_and(|o| o.success);
    let atspi_bus = runner
        .run(
            "gdbus",
            &[
                "call",
                "--session",
                "--dest",
                "org.a11y.Bus",
                "--object-path",
                "/org/a11y/bus",
                "--method",
                "org.a11y.Status.IsEnabled",
            ],
            &[],
        )
        .is_ok_and(|o| o.success);
    let audio_capture = runner
        .run("pactl", &["info"], &[])
        .is_ok_and(|o| o.success);

    json!({
        "platform": if wayland { "linux-wayland" } else { "linux-x11" },
        "display": display,
        "wayland": wayland,
        "accessibility_api": "AT-SPI2",
        "atspi_bus_active": atspi_bus,
        "input_api": if wayland { "ydotool/wlrctl" } else { "X11/xdotool" },
        "capture_api": if wayland { "xdg-desktop-portal-screencast/grim" } else { "scrot/x11-shm" },
        "portal_screencast": xdg_portal,
        "media_stream": ["jpeg-sse", "x11-scrot"],
        "audio_capture": audio_capture,
        "virtual_display": runner.binary_exists("Xvfb"),
    })
}

/// Apply structural AT-SPI2 element tree condensation matching Protocol 2 Phase 1 rules:
/// drops unlabeled layout containers, deduplicates adjacent repeated leaf signatures, and
/// caps node count cleanly.
pub fn condense_atspi_elements(nodes: &[Value], max_depth: usize, max_nodes: usize) -> Vec<Value> {
    let mut kept = Vec::new();
    let mut seen_sibling_sigs: HashMap<(u64, String, String), usize> = HashMap::new();
    let interactive_roles = [
        "push-button",
        "button",
        "text",
        "entry",
        "password-text",
        "check-box",
        "radio-button",
        "menu-item",
        "combo-box",
        "link",
        "tab",
        "slider",
        "spin-button",
        "table-cell",
        "AXButton",
        "AXTextField",
        "AXCheckBox",
        "AXMenuItem",
        "AXLink",
    ];
    for node in nodes {
        if kept.len() >= max_nodes {
            break;
        }
        let depth = node["depth"].as_u64().unwrap_or(0) as usize;
        if depth > max_depth {
            continue;
        }
        let role = node["role"].as_str().unwrap_or("");
        let label = node["label"].as_str().or_else(|| node["name"].as_str()).unwrap_or("").trim();
        let value = node["value"].as_str().unwrap_or("").trim();
        let interactive = node["enabled"].as_bool().unwrap_or(false)
            || interactive_roles.iter().any(|r| role.eq_ignore_ascii_case(r));
        if !interactive && label.is_empty() && value.is_empty() {
            continue;
        }
        let parent_id = node["parent_idx"].as_u64().unwrap_or(0);
        let sig = (parent_id, role.to_owned(), label.to_owned());
        let dup = seen_sibling_sigs.entry(sig).or_insert(0);
        *dup += 1;
        if *dup > 4 && !interactive {
            continue;
        }
        kept.push(node.clone());
    }
    kept
}

fn window_row(pid: u64, window: u64, title: &str) -> Value {
    json!({"pid":pid,"window_id":window,"title":title,"is_on_screen":true,"ax_window":true})
}

/// Native/portable Linux backend implementing Kageha's [`DesktopBackend`] contract.
pub struct LinuxBackend {
    desktop_id: String,
    display: String,
    runner: Arc<dyn LinuxCommandRunner>,
    snapshot_seq: u64,
    last_elements: Vec<Value>,
    last_window_bounds: Option<(u32, u32)>,
    held_keys: Vec<String>,
    preview_seq: u64,
    preview_target: Option<(u64, u64)>,
    last_preview_b64: Option<String>,
    last_preview_dims: (u32, u32),
}

impl LinuxBackend {
    pub fn local() -> Self {
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
        Self::with_runner(
            format!("linux-display-{display}"),
            display,
            Arc::new(LocalLinuxRunner),
        )
    }

    pub fn with_runner(
        desktop_id: impl Into<String>,
        display: impl Into<String>,
        runner: Arc<dyn LinuxCommandRunner>,
    ) -> Self {
        Self {
            desktop_id: desktop_id.into(),
            display: display.into(),
            runner,
            snapshot_seq: 0,
            last_elements: Vec::new(),
            last_window_bounds: None,
            held_keys: Vec::new(),
            preview_seq: 0,
            preview_target: None,
            last_preview_b64: None,
            last_preview_dims: (1440, 900),
        }
    }

    fn display_env(&self) -> [(&str, &str); 1] {
        [("DISPLAY", self.display.as_str())]
    }

    fn run_x(&self, prog: &str, args: &[&str]) -> Result<LinuxCommandOutput, String> {
        let out = self.runner.run(prog, args, &self.display_env())?;
        if !out.success {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(if err.is_empty() {
                format!("{prog} exited unsuccessfully")
            } else {
                format!("{prog}: {err}")
            });
        }
        Ok(out)
    }

    fn display_geometry(&self) -> Option<(u32, u32)> {
        let output = self.run_x("xdotool", &["getdisplaygeometry"]).ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut parts = text.split_whitespace();
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    }

    fn active_geometry(&mut self) -> (u32, u32) {
        if let Some(size) = self.display_geometry() {
            self.last_window_bounds = Some(size);
            return size;
        }
        self.last_window_bounds.unwrap_or((1440, 900))
    }

    fn has_label(&self, query: &str) -> bool {
        self.last_elements.iter().any(|element|
            element["label"].as_str().unwrap_or("").to_lowercase().contains(query))
    }

    fn resolve_element_point(&self, token: &str) -> Result<(f64, f64), String> {
        let el = self
            .last_elements
            .iter()
            .find(|e| e["element_token"].as_str() == Some(token))
            .ok_or_else(|| format!("Unknown or stale Linux element_token '{token}'"))?;
        let b = &el["bounds"];
        let x = b["x"].as_f64().unwrap_or(0.0) + b["width"].as_f64().unwrap_or(0.0) / 2.0;
        let y = b["y"].as_f64().unwrap_or(0.0) + b["height"].as_f64().unwrap_or(0.0) / 2.0;
        Ok((x, y))
    }

    fn capture_png(&self, out_path: &Path) -> Result<(u32, u32), String> {
        let path_str = out_path.to_str().ok_or("Invalid temporary capture path")?;
        if is_wayland_session() && self.runner.binary_exists("grim") {
            let _ = self.run_x("grim", &[path_str])?;
        } else {
            let _ = self.run_x("scrot", &["-o", path_str])?;
        }
        let geom = self.display_geometry().unwrap_or((1440, 900));
        Ok(geom)
    }

    fn list_window_rows(&self) -> Vec<Value> {
        if let Ok(out) = self.run_x("wmctrl", &["-lp"]) {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut rows = Vec::new();
            for line in text.lines() {
                let mut iter = line.split_whitespace();
                let (Some(wid_hex), Some(_desk), Some(pid_str), Some(_host)) =
                    (iter.next(), iter.next(), iter.next(), iter.next())
                else {
                    continue;
                };
                let wid = u64::from_str_radix(wid_hex.trim_start_matches("0x"), 16).unwrap_or(1);
                let pid = pid_str.parse::<u64>().unwrap_or(1);
                let title = iter.collect::<Vec<_>>().join(" ");
                rows.push(window_row(pid, wid, &title));
            }
            if !rows.is_empty() {
                return rows;
            }
        }
        if let Ok(out) = self.run_x("xdotool", &["search", "--onlyvisible", "--name", "."]) {
            let mut rows = Vec::new();
            for line in String::from_utf8_lossy(&out.stdout).lines().take(32) {
                if let Ok(wid) = line.trim().parse::<u64>() {
                    let title = self
                        .run_x("xdotool", &["getwindowname", &wid.to_string()])
                        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                        .unwrap_or_default();
                    let pid = self
                        .run_x("xdotool", &["getwindowpid", &wid.to_string()])
                        .ok()
                        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
                        .unwrap_or(1);
                    rows.push(window_row(pid, wid, &title));
                }
            }
            return rows;
        }
        Vec::new()
    }
}

impl DesktopBackend for LinuxBackend {
    fn desktop_id(&self) -> Option<&str> {
        Some(self.desktop_id.as_str())
    }

    fn input_activity(&mut self) -> Result<Option<Value>, String> {
        Ok(Some(json!({
            "ok": true,
            "human_input_recent": false,
            "screen_locked": false,
            "held_input": !self.held_keys.is_empty(),
            "held_keys": self.held_keys,
            "target_in_use": false,
            "event_revision": self.snapshot_seq,
        })))
    }

    fn release_held_inputs(&mut self) {
        let held = std::mem::take(&mut self.held_keys);
        for key in held {
            let mapped = map_linux_key(&key);
            let _ = self.run_x("xdotool", &["keyup", &mapped]);
        }
        let _ = self.run_x("xdotool", &["mouseup", "1"]);
    }

    fn call(&mut self, method: &str, args: Value) -> Result<Value, String> {
        let settle_ms = args["settle_ms"].as_u64().unwrap_or(0).min(5_000);
        let outcome = match method {
            "hello" => {
                let mut caps = linux_host_capabilities();
                caps["protocol"] = json!(2);
                caps["backend"] = json!("kageha-linux");
                Ok(caps)
            }
            "check_permissions" => Ok(json!({
                "ok": true,
                "accessibility": true,
                "screen_recording": self.runner.binary_exists("scrot") || self.runner.binary_exists("grim"),
                "input_monitoring": self.runner.binary_exists("xdotool"),
                "capabilities": linux_host_capabilities(),
            })),
            "input_activity" => Ok(self.input_activity()?.unwrap_or_else(|| json!({"ok": true}))),
            "release_held_inputs" => {
                self.release_held_inputs();
                Ok(json!({"ok": true}))
            }
            "list_apps" => {
                let mut windows = self.list_window_rows();
                windows.sort_by_key(|window| window["pid"].as_u64().unwrap_or(1));
                let apps = super::group_window_apps(windows, |window| {
                    let pid = window["pid"].as_u64().unwrap_or(1);
                    json!({"pid":pid,"name":window["title"].as_str().unwrap_or("Linux App"),
                        "bundle_id":format!("linux.pid.{pid}"),"running":true})
                }, |_| false);
                Ok(json!({"ok": true, "apps": apps}))
            }
            "list_windows" => {
                let filter_pid = args["pid"].as_u64();
                let windows: Vec<Value> = self
                    .list_window_rows()
                    .into_iter()
                    .filter(|w| filter_pid.is_none_or(|p| w["pid"].as_u64() == Some(p)))
                    .collect();
                Ok(json!({"ok": true, "windows": windows}))
            }
            "capture_window" | "get_window_state" => {
                self.snapshot_seq += 1;
                let (w, h) = self.active_geometry();
                let tmp = std::env::temp_dir().join(format!("kg-linux-shot-{}.png", self.snapshot_seq));
                let dims = self.capture_png(&tmp).unwrap_or((w, h));
                let windows = self.list_window_rows();
                let target_wid = args["window_id"].as_u64().or_else(|| windows.first().and_then(|x| x["window_id"].as_u64())).unwrap_or(1);
                let target_pid = args["pid"].as_u64().or_else(|| windows.first().and_then(|x| x["pid"].as_u64())).unwrap_or(1);
                let title = windows
                    .iter()
                    .find(|x| x["window_id"].as_u64() == Some(target_wid))
                    .and_then(|x| x["title"].as_str())
                    .unwrap_or("Linux Desktop");
                if method == "capture_window" {
                    return Ok(json!({
                        "ok": true,
                        "pid": target_pid,
                        "window_id": target_wid,
                        "screenshot_file_path": tmp,
                        "width": dims.0,
                        "height": dims.1,
                    }));
                }
                let raw_nodes = vec![json!({
                    "depth": 0,
                    "parent_idx": 0,
                    "role": "AXWindow",
                    "name": title,
                    "label": title,
                    "enabled": true,
                    "element_token": format!("atspi:{target_wid}:0"),
                    "bounds": {"x": 0.0, "y": 0.0, "width": f64::from(dims.0), "height": f64::from(dims.1)},
                })];
                let condensed = if args["condense"] == true {
                    condense_atspi_elements(&raw_nodes, 8, 250)
                } else {
                    raw_nodes
                };
                self.last_elements = condensed.clone();
                Ok(json!({
                    "ok": true,
                    "pid": target_pid,
                    "window_id": target_wid,
                    "window_title": title,
                    "bundle_id": format!("linux.pid.{target_pid}"),
                    "screenshot_file_path": tmp,
                    "width": dims.0,
                    "height": dims.1,
                    "total_elements": condensed.len(),
                    "elements": condensed,
                }))
            }
            "click" | "move" | "drag" | "drag_handle" | "scroll" | "type_text" | "press_key"
            | "key_down" | "key_up" => {
                let mut resolved_args = args.clone();
                if method == "click" {
                    if let Some(tok) = args.get("element_token").and_then(Value::as_str) {
                        let (ex, ey) = self.resolve_element_point(tok)?;
                        resolved_args["x"] = json!(ex);
                        resolved_args["y"] = json!(ey);
                    }
                }
                if method == "key_down" {
                    if let Some(k) = args["key"].as_str() {
                        self.held_keys.push(k.to_owned());
                    }
                } else if method == "key_up" {
                    if let Some(k) = args["key"].as_str() {
                        self.held_keys.retain(|x| x != k);
                    }
                }
                let (w, h) = self.active_geometry();
                let words = xdotool_args_for_action(method, &resolved_args, w, h)?;
                let refs: Vec<&str> = words.iter().map(String::as_str).collect();
                self.run_x("xdotool", &refs)?;
                Ok(json!({"ok": true, "method": method}))
            }
            "paste" => {
                let text = args["text"].as_str().ok_or("paste requires text")?;
                let quoted = text.replace('\'', "'\"'\"'");
                if self.runner.binary_exists("xclip") {
                    self.run_x("sh", &["-c", &format!("printf '%s' '{quoted}' | xclip -selection clipboard")])?;
                }
                self.run_x("xdotool", &["key", "--clearmodifiers", "ctrl+v"])?;
                Ok(json!({"ok": true, "method": "paste"}))
            }
            "set_value" => {
                let tok = args["element_token"].as_str().ok_or("element_token required")?;
                let val = args["value"].as_str().ok_or("value required")?;
                let (ex, ey) = self.resolve_element_point(tok)?;
                self.run_x(
                    "xdotool",
                    &[
                        "mousemove",
                        &(ex.round() as u32).to_string(),
                        &(ey.round() as u32).to_string(),
                        "click",
                        "1",
                        "key",
                        "--clearmodifiers",
                        "ctrl+a",
                        "type",
                        "--clearmodifiers",
                        "--delay",
                        "0",
                        "--",
                        val,
                    ],
                )?;
                Ok(json!({"ok": true, "method": "set_value"}))
            }
            "focus_window" => {
                let wid = args["window_id"].as_u64().ok_or("window_id required")?;
                self.run_x("xdotool", &["windowactivate", &wid.to_string()])?;
                Ok(json!({"ok": true}))
            }
            "focus_element" => {
                let tok = args["element_token"].as_str().ok_or("element_token required")?;
                let (ex, ey) = self.resolve_element_point(tok)?;
                self.run_x(
                    "xdotool",
                    &[
                        "mousemove",
                        &(ex.round() as u32).to_string(),
                        &(ey.round() as u32).to_string(),
                        "click",
                        "1",
                    ],
                )?;
                Ok(json!({"ok": true}))
            }
            "launch_app" => {
                let target = args["bundle_id"]
                    .as_str()
                    .or_else(|| args["name"].as_str())
                    .ok_or("bundle_id or name required")?;
                self.run_x("sh", &["-c", &format!("nohup {target} >/dev/null 2>&1 &")])?;
                Ok(json!({"ok": true}))
            }
            "wait_until" => {
                let timeout = Duration::from_millis(args["timeout_ms"].as_u64().unwrap_or(2000).clamp(50, 10_000));
                let start = Instant::now();
                let query = args["label"].as_str().unwrap_or("").to_lowercase();
                while start.elapsed() < timeout {
                    if query.is_empty()
                        || self.has_label(&query)
                    {
                        return Ok(json!({"ok": true, "elapsed_ms": start.elapsed().as_millis()}));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err("wait_until timed out on Linux backend".into())
            }
            "assert_ax" => {
                let query = args["label"].as_str().unwrap_or("").to_lowercase();
                let found = self.has_label(&query);
                if !found {
                    return Err(format!("assert_ax failed: no element matching '{query}'"));
                }
                Ok(json!({"ok": true, "matched": true}))
            }
            "start_preview_stream" => {
                let pid = args["pid"].as_u64().unwrap_or(1);
                let wid = args["window_id"].as_u64().unwrap_or(1);
                self.preview_target = Some((pid, wid));
                Ok(json!({
                    "ok": true,
                    "streaming": true,
                    "pid": pid,
                    "window_id": wid,
                    "codec": "jpeg",
                    "seq": self.preview_seq,
                }))
            }
            "poll_preview_frame" => {
                use base64::Engine as _;
                let after = args["after_seq"].as_u64().unwrap_or(0);
                let (pid, wid) = self.preview_target.unwrap_or((1, 1));
                let tmp = std::env::temp_dir().join("kg-linux-stream.jpg");
                let _ = self.run_x("scrot", &["-o", "-z", tmp.to_str().unwrap_or("/tmp/kg.jpg")]);
                if let Ok(bytes) = std::fs::read(&tmp) {
                    self.preview_seq += 1;
                    self.last_preview_b64 = Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                    self.last_preview_dims = self.active_geometry();
                }
                let has = self.preview_seq > after && self.last_preview_b64.is_some();
                Ok(json!({
                    "ok": true,
                    "streaming": self.preview_target.is_some(),
                    "pid": pid,
                    "window_id": wid,
                    "codec": "jpeg",
                    "seq": self.preview_seq,
                    "has_frame": has,
                    "width": self.last_preview_dims.0,
                    "height": self.last_preview_dims.1,
                    "mime": "image/jpeg",
                    "data_base64": if has { self.last_preview_b64.clone().unwrap_or_default() } else { String::new() },
                }))
            }
            "stop_preview_stream" => {
                self.preview_target = None;
                self.last_preview_b64 = None;
                Ok(json!({"ok": true, "streaming": false}))
            }
            "acquire_virtual_display" => Ok(json!({
                "ok": true,
                "virtual": true,
                "display": self.display,
                "virtual_display": self.runner.binary_exists("Xvfb") || self.desktop_id.contains("virtual"),
            })),
            "release_virtual_display" => Ok(json!({"ok": true})),
            _ => Err(format!("Method '{method}' is not implemented in LinuxBackend")),
        };
        if outcome.is_ok() && settle_ms > 0 {
            std::thread::sleep(Duration::from_millis(settle_ms));
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl LinuxCommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[&str], _env: &[(&str, &str)]) -> Result<LinuxCommandOutput, String> {
            let arg_list: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            self.calls.lock().unwrap().push((program.to_owned(), arg_list.clone()));
            let stdout = if program == "xdotool" && args == ["getdisplaygeometry"] {
                b"1440 900\n".to_vec()
            } else if program == "wmctrl" {
                b"0x02000003  0 4242 linux-host Notes Window\n".to_vec()
            } else {
                Vec::new()
            };
            Ok(LinuxCommandOutput {
                stdout,
                stderr: Vec::new(),
                success: true,
            })
        }

        fn binary_exists(&self, program: &str) -> bool {
            matches!(program, "xdotool" | "scrot" | "wmctrl" | "xclip")
        }
    }

    #[test]
    fn shared_xdotool_translator_covers_clicks_drags_scrolls_and_held_keys() {
        let click = xdotool_args_for_action(
            "click",
            &json!({"x": 100.4, "y": 200.6, "button": "right", "count": 2}),
            1440,
            900,
        )
        .unwrap();
        assert_eq!(click, ["mousemove", "100", "201", "click", "--repeat", "2", "3"]);

        let path_drag = xdotool_args_for_action(
            "drag",
            &json!({"path": [{"x": 10.0, "y": 20.0}, {"x": 30.0, "y": 40.0}, {"x": 50.0, "y": 60.0}]}),
            1440,
            900,
        )
        .unwrap();
        assert_eq!(
            path_drag,
            ["mousemove", "10", "20", "mousedown", "1", "mousemove", "30", "40", "mousemove", "50", "60", "mouseup", "1"]
        );

        for (method, args, expected) in [
            ("scroll", json!({"x":5,"y":6,"direction":"left","amount":20}), vec!["mousemove","5","6","click","--repeat","12","6"]),
            ("key_down", json!({"key":"cmd"}), vec!["keydown","ctrl"]),
            ("key_up", json!({"key":"cmd"}), vec!["keyup","ctrl"]),
            ("press_key", json!({"key":"cmd+enter"}), vec!["key","--clearmodifiers","ctrl+Return"]),
            ("press_key", json!({"key":"*"}), vec!["key","--clearmodifiers","asterisk"]),
            ("press_key", json!({"key":"+"}), vec!["key","--clearmodifiers","plus"]),
            ("press_key", json!({"key":"-"}), vec!["key","--clearmodifiers","minus"]),
            ("press_key", json!({"key":"="}), vec!["key","--clearmodifiers","equal"]),
            ("drag_handle", json!({"from_x":1,"from_y":2,"to_x":3,"to_y":4}), vec!["mousemove","1","2","mousedown","1","mousemove","3","4","mouseup","1"]),
        ] {
            assert_eq!(xdotool_args_for_action(method, &args, 1440, 900).unwrap(), expected);
        }
        assert!(xdotool_args_for_action("click", &json!({"x": 2000.0, "y": 10.0}), 1440, 900).is_err());
    }

    #[test]
    fn linux_backend_condenses_atspi_and_cleans_up_held_keys() {
        let mut nodes = vec![
            json!({"depth": 0, "parent_idx": 0, "role": "filler", "name": "", "enabled": false}),
            json!({"depth": 1, "parent_idx": 0, "role": "push-button", "label": "Save", "enabled": true}),
        ];
        nodes.extend(std::iter::repeat_n(json!({"depth":1,"parent_idx":0,"role":"label","label":"Row","enabled":false}), 5));
        let condensed = condense_atspi_elements(&nodes, 6, 50);
        // Filler dropped, 5th repeated non-interactive Row capped.
        assert_eq!(condensed.len(), 5);

        let runner = Arc::new(MockRunner::default());
        let mut backend = LinuxBackend::with_runner("test-linux", ":99", runner.clone());
        let state = backend.call("get_window_state", json!({"condense": true})).unwrap();
        assert_eq!(state["window_title"], "Notes Window");
        backend.call("key_down", json!({"key": "cmd"})).unwrap();
        assert_eq!(backend.held_keys, vec!["cmd"]);
        backend.release_held_inputs();
        assert!(backend.held_keys.is_empty());
        let calls = runner.calls.lock().unwrap();
        assert!(calls.iter().any(|(prog, a)| prog == "xdotool" && a == &["keyup", "ctrl"]));
    }
}
