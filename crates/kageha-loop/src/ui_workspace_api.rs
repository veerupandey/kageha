//! Read-only Task_Workspace routes for the Activity panel (design section 16, task 27.3,
//! Requirements 3.8 and 18.5). The token check is `server::handle`'s, as for every route.
//!
//! - `GET /api/sessions/<id>/workspace/tree`: the files the workspace manifest records,
//!   `{path, size, sha256, artifact_path}`. Host state (`.kageha/`) is excluded, and so
//!   are delegated workers' nested workspaces, whose files are the workers' own (their
//!   manifest is separate). The route only reads the manifest: scanning the disk here
//!   would record changes the turn has not registered as artifacts yet.
//! - `GET /api/sessions/<id>/workspace/file?path=<rel>[&download=1]`: one workspace file,
//!   streamed without a size cap. The path is confined with [`TaskWorkspace::resolve`],
//!   and `.kageha/` and nested worker workspaces are refused.
//! - `GET /api/sessions/<id>/workspace/plan`: `todo.md` ([`ui_workspace::read_plan`])
//!   with its SHA-256, so the panel can tell when the plan changed.
//!
//! None of the routes create a workspace for a chat that never used one.
use crate::{server, ui_uploads, ui_workspace, webui::Database};
use kageha_workspace::task::{is_nested_root, TaskWorkspace, WorkspaceError, AGENTS_DIR, STATE_DIR, WORKSPACE_DIR};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use crate::http::{Header, Method, Request, Response};

/// Bound on the listing (entries, not file sizes), so a workspace holding a dependency
/// tree can't stall the panel.
const TREE_MAX_FILES: usize = 5000;

/// The operations this module serves under `/api/sessions/<id>/workspace/`.
pub(crate) fn handles(operation: &str) -> bool {
    matches!(operation, "tree" | "file" | "plan" | "context" | "lineage")
}

pub(crate) fn handle(request: Request, db: &Database, chat: &str, operation: &str) -> io::Result<()> {
    let method = request.method().clone();
    if operation == "context" && method == Method::Delete {
        match reset_context(db, chat) {
            Ok(value) => server::response(request, 200, value),
            Err((status, error)) => server::response(request, status, json!({"error":error})),
        }
        return Ok(());
    }
    if method != Method::Get {
        server::response(request, 405, json!({"error":"GET required"}));
        return Ok(());
    }
    let result = match operation {
        "tree" => tree(db, chat),
        "plan" => plan(db, chat),
        "context" => context(db, chat),
        "lineage" => {
            let url = request.url().to_owned();
            lineage_route(&url, db, chat)
        }
        "file" => return file(request, db, chat),
        _ => Err((404, "route_not_found".into())),
    };
    match result {
        Ok(value) => server::response(request, 200, value),
        Err((status, error)) => server::response(request, status, json!({"error":error})),
    }
    Ok(())
}

type Reply<T> = Result<T, (u16, String)>;

/// Maps a lookup failure to a status: unknown chats and missing files are 404, paths
/// outside the workspace or reserved for the Host are 403, invalid paths 400.
fn failure(error: io::Error) -> (u16, String) {
    let message = error.to_string();
    let status = match error.kind() {
        io::ErrorKind::NotFound => 404,
        io::ErrorKind::PermissionDenied => 403,
        io::ErrorKind::InvalidInput => 400,
        _ if message == "unknown session" || message == "invalid session" => 404,
        _ => 500,
    };
    (status, message)
}

/// The chat's workspace, or `None` when it has none yet (nothing is created).
fn existing(db: &Database, chat: &str) -> Reply<Option<TaskWorkspace>> {
    if ui_workspace::existing_root(db, chat).map_err(failure)?.is_none() {
        return Ok(None);
    }
    ui_workspace::open_for_chat(db, chat).map(Some).map_err(failure)
}

fn tree(db: &Database, chat: &str) -> Reply<Value> {
    let Some(workspace) = existing(db, chat)? else {
        return Ok(json!({"root":WORKSPACE_DIR,"exists":false,"files":[],"truncated":false}));
    };
    let entries = workspace.manifest_entries().map_err(|error| failure(error.into()))?;
    let mut files = Vec::new();
    let mut truncated = false;
    for entry in entries {
        // `artifact_path` is `None` for `.kageha/` and non-canonical paths.
        let Some(artifact) = ui_workspace::artifact_path(&entry.path) else { continue };
        if in_nested_worker(&workspace, Path::new(&entry.path))
            || kageha_workspace::task::is_dependency_path(&entry.path)
        {
            continue;
        }
        if files.len() >= TREE_MAX_FILES {
            truncated = true;
            break;
        }
        files.push(json!({"path":entry.path,"size":entry.size,"sha256":entry.sha256,"artifact_path":artifact}));
    }
    Ok(json!({"root":WORKSPACE_DIR,"exists":true,"files":files,"truncated":truncated}))
}

fn plan(db: &Database, chat: &str) -> Reply<Value> {
    use kageha_core::contracts::execution::PLAN_PATH;
    let content = ui_workspace::read_plan(db, chat).map_err(failure)?;
    let sha256 = content.as_ref().map(|text| format!("{:x}", Sha256::digest(text.as_bytes())));
    Ok(json!({"path":PLAN_PATH,"exists":content.is_some(),"content":content.unwrap_or_default(),"sha256":sha256}))
}

fn lineage_route(url: &str, db: &Database, chat: &str) -> Reply<Value> {
    let rel = crate::webui::form_decode(&crate::webui::query(url, "path"))
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| (400, "path required".into()))?;
    ui_workspace::lineage(db, chat, &rel).map_err(failure)
}

const CONTEXT_MAX_ENTRIES: usize = 200;
const CONTEXT_PREVIEW_CHARS: usize = 280;

fn preview_content(value: Option<&Value>) -> (String, usize) {
    let text = match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| item.as_str())
                    .map(str::to_owned)
                    .or_else(|| item.get("type").and_then(Value::as_str).map(|t| format!("[{t}]")))
            })
            .collect::<Vec<_>>()
            .join(" "),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let chars = text.chars().count();
    let trimmed = text.trim();
    let preview = if trimmed.chars().count() > CONTEXT_PREVIEW_CHARS {
        let mut cut: String = trimmed.chars().take(CONTEXT_PREVIEW_CHARS).collect();
        cut.push('…');
        cut
    } else {
        trimmed.to_owned()
    };
    (preview, chars)
}

fn context(db: &Database, chat: &str) -> Reply<Value> {
    let path_label = crate::ui_context_file::RELATIVE_PATH;
    let empty = || {
        json!({
            "path": path_label,
            "exists": false,
            "bytes": 0,
            "estimated_tokens": 0,
            "entry_count": 0,
            "truncated": false,
            "sha256": Value::Null,
            "entries": [],
        })
    };
    let Some(workspace) = existing(db, chat)? else {
        return Ok(empty());
    };
    let file_path = workspace.root().join(path_label);
    let bytes = match std::fs::read(&file_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(empty()),
        Err(error) => return Err(failure(error)),
    };
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    let byte_len = bytes.len();
    let estimated_tokens = byte_len.div_ceil(4);
    let text = String::from_utf8_lossy(&bytes);
    let mut entries = Vec::new();
    let mut total_entries = 0usize;
    let mut truncated = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let index = total_entries;
        total_entries += 1;
        if entries.len() >= CONTEXT_MAX_ENTRIES {
            truncated = true;
            continue;
        }
        if let Ok(obj) = serde_json::from_str::<Value>(trimmed) {
            let role = obj.get("role").and_then(Value::as_str).unwrap_or("unknown");
            let (preview, chars) = preview_content(obj.get("content"));
            let tool_calls: Vec<String> = obj
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|calls| {
                    calls
                        .iter()
                        .filter_map(|call| {
                            call.pointer("/function/name")
                                .and_then(Value::as_str)
                                .or_else(|| call.get("name").and_then(Value::as_str))
                                .map(str::to_owned)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let tool_call_id = obj.get("tool_call_id").and_then(Value::as_str);
            entries.push(json!({
                "index": index,
                "role": role,
                "preview": preview,
                "chars": chars,
                "tool_calls": tool_calls,
                "tool_call_id": tool_call_id,
            }));
        } else {
            let preview: String = trimmed.chars().take(CONTEXT_PREVIEW_CHARS).collect();
            entries.push(json!({
                "index": index,
                "role": "raw",
                "preview": preview,
                "chars": trimmed.chars().count(),
                "tool_calls": [],
                "tool_call_id": Value::Null,
            }));
        }
    }
    Ok(json!({
        "path": path_label,
        "exists": true,
        "bytes": byte_len,
        "estimated_tokens": estimated_tokens,
        "entry_count": total_entries,
        "truncated": truncated,
        "sha256": sha256,
        "entries": entries,
    }))
}

fn reset_context(db: &Database, chat: &str) -> Reply<Value> {
    let Some(workspace) = existing(db, chat)? else {
        return Ok(json!({"ok": true, "cleared": false}));
    };
    let mut cleared = false;
    for rel in [crate::ui_context_file::RELATIVE_PATH, ".kageha/context.jsonl.last_good"] {
        let path = workspace.root().join(rel);
        match std::fs::remove_file(&path) {
            Ok(()) => cleared = true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(failure(error)),
        }
    }
    Ok(json!({"ok": true, "cleared": cleared}))
}

/// Whether `relative` (to the root) is inside a delegated worker's nested workspace.
fn in_nested_worker(workspace: &TaskWorkspace, relative: &Path) -> bool {
    let mut parts = relative.components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(agents)), Some(Component::Normal(name))) if agents == AGENTS_DIR => {
            workspace.state_inside() && is_nested_root(&workspace.root().join(AGENTS_DIR).join(name))
        }
        _ => false,
    }
}

/// Resolves a user-supplied workspace path for reading. The path is confined to the root
/// (no `..` escape, absolute path or outside symlink), and the Host's `.kageha/` and the
/// nested workspaces of delegated workers are refused.
fn resolve(workspace: &TaskWorkspace, rel: &str) -> Result<PathBuf, WorkspaceError> {
    let reserved = || WorkspaceError::ReservedPath { path: rel.into() };
    let resolved = workspace.resolve(rel)?;
    let relative = resolved
        .strip_prefix(workspace.root())
        .map_err(|_| WorkspaceError::PathOutsideWorkspace { path: rel.into() })?;
    if relative.components().next() == Some(Component::Normal(STATE_DIR.as_ref())) {
        return Err(reserved());
    }
    // A workspace with external state keeps it outside the root; refuse it all the same.
    if resolved.starts_with(workspace.state_dir()) || in_nested_worker(workspace, relative) {
        return Err(reserved());
    }
    Ok(resolved)
}

/// `Content-Disposition` with an ASCII fallback name and the RFC 5987 UTF-8 name.
fn disposition(download: bool, name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| if (c.is_ascii_graphic() && c != '"' && c != '\\') || c == ' ' { c } else { '_' })
        .collect();
    let encoded: String = name
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    let kind = if download { "attachment" } else { "inline" };
    format!("{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

fn file(request: Request, db: &Database, chat: &str) -> io::Result<()> {
    let url = request.url().to_owned();
    let refuse = |request: Request, status: u16, error: &str| {
        server::response(request, status, json!({"error":error}));
        Ok(())
    };
    let Some(rel) = crate::webui::form_decode(&crate::webui::query(&url, "path")) else {
        return refuse(request, 400, "Invalid path");
    };
    // The artifact form `workspace/<path>` names the same file.
    let rel = crate::ui_tools::workspace_relative(&rel).to_owned();
    if rel.is_empty() {
        return refuse(request, 400, "path required");
    }
    let download = matches!(crate::webui::query(&url, "download").as_str(), "1" | "true");
    let workspace = match existing(db, chat) {
        Ok(Some(workspace)) => workspace,
        Ok(None) => return refuse(request, 404, "File not found"),
        Err((status, error)) => return refuse(request, status, &error),
    };
    let path = match resolve(&workspace, &rel) {
        Ok(path) => path,
        Err(error) => {
            let status = match &error {
                WorkspaceError::PathOutsideWorkspace { .. } | WorkspaceError::ReservedPath { .. } => 403,
                WorkspaceError::InvalidPath { .. } => 400,
                _ => 404,
            };
            return refuse(request, status, error.code());
        }
    };
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path);
    let file = match opened.and_then(|file| file.metadata().map(|meta| (file, meta))) {
        Ok((file, meta)) if meta.is_file() => (file, meta.len()),
        _ => return refuse(request, 404, "File not found"),
    };
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    // Uploads also support active previews; workspace files stay inert in the app's
    // origin. `nosniff` keeps the browser from guessing an active type.
    let mime = match ui_uploads::mime(&name) {
        "text/html; charset=utf-8" | "image/svg+xml" | "application/xml" | "application/javascript" => "application/octet-stream",
        mime => mime,
    };
    let header = |name: &str, value: &str| Header::from_bytes(name, value).expect("valid header");
    // Streamed from the open file; large files stream in chunks without buffering (Requirement 3.6).
    let response = Response::from_file(file.0)
        .with_header(header("Content-Type", mime))
        .with_header(header("Content-Disposition", &disposition(download, &name)))
        .with_header(header("X-Content-Type-Options", "nosniff"))
        .with_header(header("Cache-Control", "no-store"));
    let _ = request.respond(response);
    Ok(())
}

#[cfg(test)]
#[path = "ui_workspace_api_tests.rs"]
mod tests;
