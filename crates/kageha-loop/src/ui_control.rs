//! Lightweight workspace UI control tool (`ui`) for the main local agent.
//! Advisory UI directives only: never grants authority or proves task outcomes.
use crate::{ui_canvas::valid_id, webui};
use serde_json::{json, Map, Value};
use std::io;

const ACTIONS: &[&str] = &["open", "close", "focus", "layout", "toast"];
const SURFACES: &[&str] = &["preview", "browser", "computer", "docker", "files", "canvas", "subagents"];
const PANEL_SIZES: &[&str] = &["compact", "default", "wide", "fullscreen"];
const SIDEBAR_STATES: &[&str] = &["open", "collapse"];
const TOAST_TONES: &[&str] = &["info", "success", "warning"];
const ALLOWED_KEYS: &[&str] = &[
    "action", "surface", "path", "line", "block_id", "preview_dir", "preview_port",
    "preview_job_id", "preview_title", "panel_size", "sidebar", "message", "tone",
];

pub(crate) const DESCRIPTION: &str = "Control the workspace UI directly: open/close/focus right-panel surfaces (preview, canvas, files, browser, computer, docker, subagents), preview a built static web app directory (`preview_dir`, e.g. 'outputs/app/dist') or live loopback dev server (`preview_port` + optional `preview_job_id`), jump to a file and optional line number in Files, focus a Canvas block, resize the right panel (compact/default/wide/fullscreen) or collapse the sidebar for visual room, or show a brief status toast.";

pub(crate) fn properties() -> Value {
    json!({
        "action": { "type": "string", "enum": ACTIONS },
        "surface": { "type": "string", "enum": SURFACES, "description": "Right-panel surface to open or focus." },
        "path": { "type": "string", "maxLength": 512, "description": "Relative session/workspace file path when opening surface='files'." },
        "line": { "type": "integer", "minimum": 1, "maximum": 1_000_000, "description": "Optional 1-based line number to highlight in Files." },
        "block_id": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$", "description": "Canvas block id to scroll into view when focusing surface='canvas'." },
        "preview_dir": { "type": "string", "maxLength": 512, "description": "Relative workspace directory (e.g. 'outputs/my-app/dist') to serve interactively in surface='preview'." },
        "preview_port": { "type": "integer", "minimum": 1024, "maximum": 65535, "description": "Loopback port of a running local server (avoid 5173/8788) to proxy interactively in surface='preview'." },
        "preview_job_id": { "type": "string", "maxLength": 64, "description": "Optional background shell_job id backing preview_port so the UI can stop it." },
        "preview_title": { "type": "string", "maxLength": 120, "description": "Optional display title for the Preview toolbar." },
        "panel_size": { "type": "string", "enum": PANEL_SIZES, "description": "Resize or expand the right workspace panel." },
        "sidebar": { "type": "string", "enum": SIDEBAR_STATES, "description": "Optional left sidebar visibility." },
        "message": { "type": "string", "maxLength": 160, "description": "Short toast text when action='toast'." },
        "tone": { "type": "string", "enum": TOAST_TONES, "description": "Toast tone (default 'info')." }
    })
}

fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && !path.contains(['\\', '\0', '?', '#'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|seg| !matches!(seg, "" | "." | ".."))
}

pub(crate) fn validate(args: &Value) -> io::Result<Value> {
    let invalid = |msg: String| io::Error::new(io::ErrorKind::InvalidInput, msg);
    let map = args.as_object().ok_or_else(|| invalid("ui arguments must be an object".into()))?;
    if let Some(unknown) = map.keys().find(|k| !ALLOWED_KEYS.contains(&k.as_str())) {
        return Err(invalid(format!("ui has unknown key \"{unknown}\"")));
    }
    let action = map
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| ACTIONS.contains(a))
        .ok_or_else(|| invalid(format!("action must be one of {}", ACTIONS.join("|"))))?;

    let mut out = Map::new();
    out.insert("action".into(), json!(action));

    for (key, allowed) in [
        ("surface", SURFACES),
        ("panel_size", PANEL_SIZES),
        ("sidebar", SIDEBAR_STATES),
        ("tone", TOAST_TONES),
    ] {
        if let Some(val) = map.get(key).filter(|v| !v.is_null()) {
            let s = val
                .as_str()
                .filter(|v| allowed.contains(v))
                .ok_or_else(|| invalid(format!("{key} must be one of {}", allowed.join("|"))))?;
            out.insert(key.into(), json!(s));
        }
    }

    for (key, noun) in [("path", "file"), ("preview_dir", "directory")] {
        if let Some(raw) = map.get(key).filter(|v| !v.is_null()) {
            let p = raw
                .as_str()
                .map(str::trim)
                .filter(|s| safe_relative_path(s))
                .ok_or_else(|| invalid(format!("{key} must be a safe relative {noun} path")))?;
            out.insert(key.into(), json!(p));
        }
    }

    if let Some(raw_line) = map.get("line").filter(|v| !v.is_null()) {
        let line = raw_line
            .as_u64()
            .filter(|n| (1..=1_000_000).contains(n))
            .ok_or_else(|| invalid("line must be an integer from 1 to 1000000".into()))?;
        out.insert("line".into(), json!(line));
    }

    if let Some(raw_block) = map.get("block_id").filter(|v| !v.is_null()) {
        let id = raw_block
            .as_str()
            .filter(|s| valid_id(s))
            .ok_or_else(|| invalid("block_id must match [A-Za-z0-9_-]{1,64}".into()))?;
        out.insert("block_id".into(), json!(id));
    }

    if let Some(raw_port) = map.get("preview_port").filter(|v| !v.is_null()) {
        let port = raw_port
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| invalid("preview_port must be an integer between 1024 and 65535".into()))?;
        crate::ui_preview::validate_preview_port(port)?;
        out.insert("preview_port".into(), json!(port));
    }

    if out.contains_key("preview_dir") && out.contains_key("preview_port") {
        return Err(invalid("Provide either preview_dir or preview_port, not both".into()));
    }

    for (key, max, err) in [
        ("preview_job_id", 64, "preview_job_id must be a valid background job id"),
        ("preview_title", 120, "preview_title must be 1..=120 printable characters"),
        ("message", 160, "message must be 1..=160 printable characters"),
    ] {
        if let Some(raw) = map.get(key).filter(|v| !v.is_null()) {
            let s = raw
                .as_str()
                .map(str::trim)
                .filter(|s| {
                    let len = if key == "preview_job_id" { s.len() } else { s.chars().count() };
                    !s.is_empty() && len <= max && !s.chars().any(char::is_control)
                })
                .ok_or_else(|| invalid(err.into()))?;
            out.insert(key.into(), json!(s));
        }
    }

    match action {
        "open" | "focus" if !out.contains_key("surface") => {
            let inferred = if out.contains_key("preview_dir") || out.contains_key("preview_port") {
                "preview"
            } else if out.contains_key("path") {
                "files"
            } else if out.contains_key("block_id") {
                "canvas"
            } else {
                return Err(invalid(format!(
                    "{action} requires surface, path, block_id, preview_dir, or preview_port"
                )));
            };
            out.insert("surface".into(), json!(inferred));
        }
        "layout" if !out.contains_key("panel_size") && !out.contains_key("sidebar") => {
            return Err(invalid("layout requires panel_size or sidebar".into()));
        }
        "toast" if !out.contains_key("message") => {
            return Err(invalid("toast requires message".into()));
        }
        "open" | "focus" | "layout" | "toast" | "close" => {}
        _ => unreachable!(),
    }

    Ok(Value::Object(out))
}

pub(crate) fn apply(db: &webui::Database, chat: &str, turn: &str, args: &Value) -> io::Result<Value> {
    let mut command = validate(args)?;
    let preview = if matches!(command["action"].as_str(), Some("open" | "focus")) {
        let title = command["preview_title"].as_str();
        if let Some(dir) = command["preview_dir"].as_str() {
            Some(crate::ui_preview::register_static(db, chat, dir, title)?)
        } else if let Some(port) = command["preview_port"].as_u64().and_then(|n| u16::try_from(n).ok()) {
            Some(crate::ui_preview::register_proxy(db, chat, port, command["preview_job_id"].as_str(), title)?)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(desc) = &preview {
        command["preview"] = desc.clone();
        if command.get("panel_size").is_none() {
            command["panel_size"] = json!("wide");
        }
    }
    webui::emit(db, chat, turn, "event", json!({ "kind": "ui_command", "payload": command }))?;
    crate::ui_session_events::notify();
    let mut out = json!({ "ok": true, "applied": command });
    if let Some(desc) = preview {
        out["preview"] = desc;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_workspace_commands_and_rejects_traversal() {
        let open_file = validate(&json!({"action": "open", "path": "src/main.rs", "line": 42})).unwrap();
        assert_eq!(open_file["surface"], "files");
        assert_eq!(open_file["line"], 42);

        let wide = validate(&json!({"action": "layout", "panel_size": "wide", "sidebar": "collapse"})).unwrap();
        assert_eq!(wide["panel_size"], "wide");

        let toast = validate(&json!({"action": "toast", "message": "Dashboard ready", "tone": "success"})).unwrap();
        assert_eq!(toast["message"], "Dashboard ready");

        assert!(validate(&json!({"action": "open", "path": "../etc/passwd"})).is_err());
        assert!(validate(&json!({"action": "open", "path": "/abs/path.rs"})).is_err());
        assert!(validate(&json!({"action": "layout"})).is_err());
        assert!(validate(&json!({"action": "toast"})).is_err());
        assert!(validate(&json!({"action": "open", "surface": "canvas", "extra": 1})).is_err());
    }
}
