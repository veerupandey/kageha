//! Lightweight workspace UI control tool (`ui`) for the main local agent.
//! Advisory UI directives only: never grants authority or proves task outcomes.
use crate::{ui_canvas::valid_id, webui};
use serde_json::{json, Map, Value};
use std::{io, path::Path};

const ACTIONS: &[&str] = &["open", "close", "focus", "layout", "toast"];
const SURFACES: &[&str] = &["preview", "browser", "computer", "docker", "files", "canvas", "subagents"];
const PANEL_SIZES: &[&str] = &["compact", "default", "wide", "fullscreen"];
const SIDEBAR_STATES: &[&str] = &["open", "collapse"];
const TOAST_TONES: &[&str] = &["info", "success", "warning"];
const ALLOWED_KEYS: &[&str] = &[
    "action", "surface", "path", "line", "block_id", "preview_dir", "preview_port",
    "preview_job_id", "preview_title", "panel_size", "sidebar", "message", "tone",
];
const SESSION_PREFIXES: &[&str] = &["outputs/", "workspace/", "inputs/", "artifacts/"];

pub(crate) const DESCRIPTION: &str = "Control the Kageha workspace UI: open generated images, GIFs, videos, audio, PDFs, HTML, or source files via `path` (+ optional `line`, opens Files viewer), open live web apps via `preview_dir`/`preview_port` (Preview tab), focus `browser`/`computer`/`files`/`canvas`/`docker`/`subagents`, resize `panel_size`, toggle `sidebar`, or show a `toast`.";

pub(crate) fn properties() -> Value {
    json!({
        "action": { "type": "string", "enum": ACTIONS }, "surface": { "type": "string", "enum": SURFACES },
        "path": { "type": "string", "maxLength": 512 }, "line": { "type": "integer", "minimum": 1, "maximum": 1_000_000 },
        "block_id": { "type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$" },
        "preview_dir": { "type": "string", "maxLength": 512 }, "preview_port": { "type": "integer", "minimum": 1024, "maximum": 65535 },
        "preview_job_id": { "type": "string", "maxLength": 64 }, "preview_title": { "type": "string", "maxLength": 120 },
        "panel_size": { "type": "string", "enum": PANEL_SIZES }, "sidebar": { "type": "string", "enum": SIDEBAR_STATES },
        "message": { "type": "string", "maxLength": 160 }, "tone": { "type": "string", "enum": TOAST_TONES }
    })
}

fn safe_relative_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 512 && !path.starts_with('/') && !path.contains(['\\', '\0', '?', '#'])
        && !path.chars().any(char::is_control) && path.split('/').all(|seg| !matches!(seg, "" | "." | ".."))
}

pub(crate) fn validate(args: &Value) -> io::Result<Value> {
    let invalid = |msg: String| io::Error::new(io::ErrorKind::InvalidInput, msg);
    let map = args.as_object().ok_or_else(|| invalid("ui arguments must be an object".into()))?;
    if let Some(unknown) = map.keys().find(|k| !ALLOWED_KEYS.contains(&k.as_str())) {
        return Err(invalid(format!("ui has unknown key \"{unknown}\"")));
    }
    let action = map.get("action").and_then(Value::as_str).filter(|a| ACTIONS.contains(a))
        .ok_or_else(|| invalid(format!("action must be one of {}", ACTIONS.join("|"))))?;
    let mut out = Map::from_iter([("action".into(), json!(action))]);

    for (key, allowed) in [("surface", SURFACES), ("panel_size", PANEL_SIZES), ("sidebar", SIDEBAR_STATES), ("tone", TOAST_TONES)] {
        if let Some(raw) = map.get(key).filter(|v| !v.is_null()) {
            let s = raw.as_str().filter(|v| allowed.contains(v))
                .ok_or_else(|| invalid(format!("{key} must be one of {}", allowed.join("|"))))?;
            out.insert(key.into(), json!(s));
        }
    }
    for (key, noun) in [("path", "file"), ("preview_dir", "directory")] {
        if let Some(raw) = map.get(key).filter(|v| !v.is_null()) {
            let p = raw.as_str().map(str::trim).filter(|s| safe_relative_path(s))
                .ok_or_else(|| invalid(format!("{key} must be a safe relative {noun} path")))?;
            out.insert(key.into(), json!(p));
        }
    }
    if let Some(raw) = map.get("line").filter(|v| !v.is_null()) {
        let line = raw.as_u64().filter(|n| (1..=1_000_000).contains(n))
            .ok_or_else(|| invalid("line must be an integer from 1 to 1000000".into()))?;
        out.insert("line".into(), json!(line));
    }
    if let Some(raw) = map.get("block_id").filter(|v| !v.is_null()) {
        let id = raw.as_str().filter(|s| valid_id(s))
            .ok_or_else(|| invalid("block_id must match [A-Za-z0-9_-]{1,64}".into()))?;
        out.insert("block_id".into(), json!(id));
    }
    if let Some(raw) = map.get("preview_port").filter(|v| !v.is_null()) {
        let port = raw.as_u64().and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| invalid("preview_port must be an integer between 1024 and 65535".into()))?;
        crate::ui_preview::validate_preview_port(port)?;
        out.insert("preview_port".into(), json!(port));
    }
    for (key, max, err) in [
        ("preview_job_id", 64, "preview_job_id must be a valid background job id"),
        ("preview_title", 120, "preview_title must be 1..=120 printable characters"),
        ("message", 160, "message must be 1..=160 printable characters"),
    ] {
        if let Some(raw) = map.get(key).filter(|v| !v.is_null()) {
            let s = raw.as_str().map(str::trim).filter(|s| {
                let len = if key == "preview_job_id" { s.len() } else { s.chars().count() };
                !s.is_empty() && len <= max && !s.chars().any(char::is_control)
            }).ok_or_else(|| invalid(err.into()))?;
            out.insert(key.into(), json!(s));
        }
    }

    let (has_path, has_block) = (out.contains_key("path"), out.contains_key("block_id"));
    let has_preview = out.contains_key("preview_dir") || out.contains_key("preview_port");
    if out.contains_key("preview_dir") && out.contains_key("preview_port") {
        return Err(invalid("Provide either preview_dir or preview_port, not both".into()));
    }
    if out.contains_key("line") && !has_path {
        return Err(invalid("line requires path".into()));
    }
    if out.contains_key("preview_job_id") && !out.contains_key("preview_port") {
        return Err(invalid("preview_job_id requires preview_port".into()));
    }
    if usize::from(has_path) + usize::from(has_preview) + usize::from(has_block) > 1 {
        return Err(invalid("Combine only one target: path, block_id, or preview_dir/preview_port".into()));
    }
    if let Some(surface) = out.get("surface").and_then(Value::as_str) {
        if has_path && surface == "preview" {
            return Err(invalid("surface=\"preview\" opens web apps (preview_dir/preview_port). To open a file, GIF, image, or video, call ui with action=\"open\" and path=\"outputs/...\" (without surface=\"preview\").".into()));
        }
        if (has_path && surface != "files") || (has_preview && surface != "preview") || (has_block && surface != "canvas") {
            return Err(invalid(format!("surface=\"{surface}\" does not match the provided target argument")));
        }
    }

    match action {
        "open" | "focus" if !out.contains_key("surface") => {
            let inferred = if has_preview { "preview" } else if has_path { "files" } else if has_block { "canvas" } else {
                return Err(invalid(format!("{action} requires surface, path, block_id, preview_dir, or preview_port")));
            };
            out.insert("surface".into(), json!(inferred));
        }
        "layout" if !out.contains_key("panel_size") && !out.contains_key("sidebar") => {
            return Err(invalid("layout requires panel_size or sidebar".into()));
        }
        "toast" if !out.contains_key("message") => return Err(invalid("toast requires message".into())),
        _ => {}
    }
    Ok(Value::Object(out))
}

fn project_file_exists(root: &Path, rel: &str) -> bool {
    if rel.split('/').any(|s| s == ".env" || s.starts_with(".env.")) { return false; }
    let Ok(base) = root.canonicalize() else { return false; };
    let candidate = root.join(rel);
    std::fs::symlink_metadata(&candidate).ok().is_some_and(|m| !m.file_type().is_symlink() && m.is_file())
        && candidate.canonicalize().ok().is_some_and(|p| p.starts_with(&base))
}

fn resolve_open_path(db: &webui::Database, chat: &str, turn: &str, path: &str, project_root: Option<&Path>) -> io::Result<String> {
    if let Ok((_, meta)) = crate::ui_uploads::pinned(db, chat, path) {
        return Ok(meta["path"].as_str().unwrap_or(path).to_owned());
    }
    let rel = path.strip_prefix("workspace/").unwrap_or(path);
    if let Ok(ws) = crate::ui_workspace::open_for_chat(db, chat) {
        if project_file_exists(ws.root(), rel) {
            if let Ok(changes) = ws.scan_changes() { let _ = crate::ui_workspace::register_changes(db, chat, turn, &changes); }
            if let Ok((_, meta)) = crate::ui_uploads::pinned(db, chat, path) {
                return Ok(meta["path"].as_str().unwrap_or(path).to_owned());
            }
        }
    }
    if !SESSION_PREFIXES.iter().any(|p| path.starts_with(p)) && project_root.is_some_and(|root| project_file_exists(root, path)) {
        return Ok(path.to_owned());
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("File '{path}' is not in this session's workspace. Save deliverables under \"$KAGEHA_WORKSPACE/outputs/\" and retry."),
    ))
}

pub(crate) fn apply(db: &webui::Database, chat: &str, turn: &str, args: &Value, project_root: Option<&Path>) -> io::Result<Value> {
    let mut command = validate(args)?;
    let mut preview = None;
    if matches!(command["action"].as_str(), Some("open" | "focus")) {
        if let Some(path) = command["path"].as_str().map(str::to_owned) {
            command["path"] = json!(resolve_open_path(db, chat, turn, &path, project_root)?);
        }
        let title = command["preview_title"].as_str();
        preview = if let Some(dir) = command["preview_dir"].as_str() {
            Some(crate::ui_preview::register_static(db, chat, dir, title)?)
        } else if let Some(port) = command["preview_port"].as_u64().and_then(|n| u16::try_from(n).ok()) {
            Some(crate::ui_preview::register_proxy(db, chat, port, command["preview_job_id"].as_str(), title)?)
        } else { None };
    }
    if let Some(desc) = &preview {
        command["preview"] = desc.clone();
        command.as_object_mut().unwrap().entry("panel_size").or_insert_with(|| json!("wide"));
    }
    webui::emit(db, chat, turn, "event", json!({ "kind": "ui_command", "payload": command }))?;
    crate::ui_session_events::notify();
    let mut out = json!({ "ok": true, "applied": command });
    if let Some(desc) = preview { out["preview"] = desc; }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_workspace_commands_and_rejects_mismatched_targets() {
        let open_file = validate(&json!({"action": "open", "path": "src/main.rs", "line": 42})).unwrap();
        assert_eq!((&open_file["surface"], &open_file["line"]), (&json!("files"), &json!(42)));
        assert_eq!(validate(&json!({"action": "layout", "panel_size": "wide", "sidebar": "collapse"})).unwrap()["panel_size"], "wide");
        assert_eq!(validate(&json!({"action": "toast", "message": "Dashboard ready", "tone": "success"})).unwrap()["message"], "Dashboard ready");
        for bad in [
            json!({"action": "open", "path": "../etc/passwd"}),
            json!({"action": "open", "path": "/abs/path.rs"}),
            json!({"action": "open", "surface": "preview", "path": "outputs/clip.gif"}),
            json!({"action": "open", "surface": "canvas", "path": "outputs/clip.gif"}),
            json!({"action": "open", "path": "outputs/clip.gif", "preview_dir": "outputs/app"}),
            json!({"action": "open", "surface": "files", "line": 10}),
            json!({"action": "open", "surface": "preview", "preview_job_id": "job-1"}),
            json!({"action": "layout"}),
            json!({"action": "toast"}),
        ] { assert!(validate(&bad).is_err(), "should reject {bad}"); }
        let err = validate(&json!({"action": "open", "surface": "preview", "path": "outputs/clip.gif"})).unwrap_err();
        assert!(err.to_string().contains("without surface=\"preview\""));
    }

    #[test]
    fn apply_requires_available_session_or_project_file_and_canonicalizes() {
        let f = crate::audited_session_tests::Fixture::for_chat("chat1");
        let ws = crate::ui_workspace::open_for_chat(&f.db, "chat1").unwrap();
        let change = ws.write("outputs/clip.gif", b"GIF89a").unwrap();
        crate::ui_workspace::register_changes(&f.db, "chat1", &f.turn, &[change]).unwrap();
        std::fs::write(f.project.join("README.md"), "hi").unwrap();
        std::fs::create_dir_all(f.project.join("outputs")).unwrap();
        std::fs::write(f.project.join("outputs/wrong.gif"), b"GIF89a").unwrap();

        let missing = apply(&f.db, "chat1", &f.turn, &json!({"action":"open","path":"outputs/wrong.gif"}), Some(&f.project)).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert!(missing.to_string().contains("$KAGEHA_WORKSPACE/outputs/"));
        assert_eq!(f.db.lock().unwrap().query_row("SELECT count(*) FROM ui_events WHERE json_extract(payload,'$.kind')='ui_command'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);

        let opened = apply(&f.db, "chat1", &f.turn, &json!({"action":"open","path":"outputs/clip.gif"}), Some(&f.project)).unwrap();
        assert_eq!(opened["applied"]["path"], "workspace/outputs/clip.gif");
        let src = apply(&f.db, "chat1", &f.turn, &json!({"action":"open","path":"README.md","line":1}), Some(&f.project)).unwrap();
        assert_eq!(src["applied"]["path"], "README.md");
    }
}
