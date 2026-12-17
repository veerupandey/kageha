//! Host wiring for the per-chat Task_Workspace (Requirement 3).
//!
//! The workspace lives at `<chat root>/workspace/`, where the chat root is the directory
//! returned by [`ui_uploads::root`]. Every created or changed workspace file outside
//! `.kageha/` is registered in `ui_uploads` and `ui_turn_artifacts` under the chat-root
//! relative path `workspace/<path>`, so [`ui_uploads::pinned`] verifies the current bytes
//! against the registered SHA-256 (Requirement 3.4).
//!
//! Delegated workers (`agent_spawn`, design section 17, task 28.1) run in their own chat
//! (`ui_jobs.child_chat`) and get their own workspace ([`open_for_chat`]):
//!
//! - `isolation: shared`: `<parent workspace>/agents/<job_id>/`, a nested Task_Workspace
//!   with its own layout and manifest. The parent's `scan_changes` and file listing skip
//!   nested workspaces and the parent's file writes can't enter them, so a file is never
//!   registered twice; the parent can still read them with `workspace/agents/<job_id>/...`.
//! - `isolation: worktree`: the Git worktree is the root. Its state (manifest, spilled
//!   output, job logs, HOME, TMPDIR, the connector API socket and token) lives in the
//!   worker chat's `worktree-state/`, so the checkout gets no `.kageha/`, `todo.md` or
//!   layout directories, and worktree cleanup isn't blocked by Host files.
//!
//! A worker's files are registered as its own artifacts (`workspace/<path>` of the worker
//! chat). It reads its parent's workspace with `read_file` and the [`PARENT_PREFIX`];
//! writes there fail with `path_outside_workspace`. Its shell session ([`shell_roots`]) has
//! the parent workspace as a read root, without the parent's `.kageha/` and `agents/`.
//! A worker whose `<chat root>/workspace/` already exists keeps using it.
//!
//! Registration upserts the hash, so a later registration makes the newest bytes the pinned
//! version. Evidence keeps the hash it was attached with in `ui_artifact_evidence`; the
//! completion check treats evidence as stale when the file's registered hash moved on
//! (Requirement 3.5).
use crate::{ui_uploads, webui::Database};
use kageha_workspace::task::{FileChange, TaskWorkspace, STATE_DIR, WORKSPACE_DIR};
use rusqlite::{params, OptionalExtension};
use std::io;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub(crate) fn initialize(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_artifact_evidence(chat_id TEXT NOT NULL,turn_id TEXT NOT NULL,
            outcome_id TEXT NOT NULL,path TEXT NOT NULL,sha256 TEXT NOT NULL,
            PRIMARY KEY(chat_id,turn_id,outcome_id,path));
         CREATE TABLE IF NOT EXISTS ui_inline_reports(chat_id TEXT NOT NULL,turn_id TEXT NOT NULL,
            path TEXT NOT NULL,sha256 TEXT NOT NULL,markdown TEXT NOT NULL,
            PRIMARY KEY(chat_id,turn_id));
         CREATE TABLE IF NOT EXISTS ui_operation_receipts(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            chat_id TEXT NOT NULL,
            turn_id TEXT NOT NULL,
            operation TEXT NOT NULL,
            effect TEXT NOT NULL,
            source TEXT,
            revision TEXT,
            ok INTEGER NOT NULL,
            duration_ms INTEGER NOT NULL,
            summary TEXT NOT NULL,
            created_at INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS ui_receipts_turn ON ui_operation_receipts(chat_id,turn_id,id);
         CREATE TABLE IF NOT EXISTS ui_artifact_edges(
            chat_id TEXT NOT NULL,
            path TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            receipt_id INTEGER NOT NULL REFERENCES ui_operation_receipts(id) ON DELETE CASCADE,
            kind TEXT NOT NULL CHECK(kind IN ('observed','consumed','verified_against')),
            PRIMARY KEY(chat_id,path,sha256,receipt_id,kind));
         CREATE INDEX IF NOT EXISTS ui_artifact_edges_path ON ui_artifact_edges(chat_id,path);",
    )?;
    // The inline report and its digest were saved together when the report was written.
    db.execute(
        "UPDATE ui_turn_artifacts AS artifact SET sha256=report.sha256
         FROM ui_inline_reports AS report
         WHERE artifact.sha256 IS NULL AND artifact.chat_id=report.chat_id
           AND artifact.turn_id=report.turn_id AND artifact.path=report.path
           AND length(report.sha256)=64 AND report.sha256 NOT GLOB '*[^a-f0-9]*'",
        [],
    )?;
    Ok(())
}

/// Read-only prefix under which a delegated worker's `read_file` reads its parent's
/// workspace. Writes under it are rejected with `path_outside_workspace`.
pub(crate) const PARENT_PREFIX: &str = "parent/";
/// Directory in a worktree worker's private chat root that holds its workspace state (the
/// `.kageha/` contents), so the Git checkout gets no Host files.
pub(crate) const WORKTREE_STATE_DIR: &str = "worktree-state";
/// Parent links followed when resolving nested workers (nesting is limited to 3 levels).
const MAX_NESTING: usize = 8;

/// Where a chat's Task_Workspace lives (spec autonomous-agent-loop, task 28.1).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Placement {
    /// `<chat root>/workspace`: an ordinary chat, or a worker whose workspace was created
    /// there before workers got their own placement.
    Chat,
    /// A worker with `isolation: shared`: `<parent workspace>/agents/<job_id>/`, a nested
    /// workspace with its own layout and manifest. The parent's scans skip it.
    Nested { parent: String, job: String },
    /// A worker with `isolation: worktree`: its Git worktree is the root, and the state
    /// lives in `<worker chat root>/worktree-state/`, outside the checkout.
    Worktree { parent: String, checkout: PathBuf },
}

impl Placement {
    fn parent(&self) -> Option<&str> {
        match self {
            Self::Chat => None,
            Self::Nested { parent, .. } | Self::Worktree { parent, .. } => Some(parent),
        }
    }
}

fn missing_table(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(_, Some(message)) if message.starts_with("no such table"))
}

/// Optional rows: a missing table (a store without delegated workers) reads as no row.
fn optional<T>(result: rusqlite::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) if missing_table(&error) => Ok(None),
        Err(error) => Err(io::Error::other(error)),
    }
}

/// The placement of `chat`'s workspace. A worker chat is the `child_chat` of a `ui_jobs`
/// row; its isolation is the `worker_workspace` policy pinned in its job spec.
fn placement(db: &Database, chat: &str) -> io::Result<Placement> {
    let worker = {
        let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        let Some((job, parent)) = optional(connection.query_row(
            "SELECT id,parent_chat FROM ui_jobs WHERE child_chat=? LIMIT 1",
            [chat],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ))?
        else {
            return Ok(Placement::Chat);
        };
        let spec: Option<String> = optional(connection.query_row(
            "SELECT spec FROM ui_run_specs WHERE chat_id=? AND request_id='job'",
            [chat],
            |row| row.get(0),
        ))?;
        let spec: serde_json::Value = match spec {
            Some(spec) => serde_json::from_str(&spec).map_err(io::Error::other)?,
            None => serde_json::Value::Null,
        };
        let options = kageha_workspace::worker::Options::parse(&spec["worker_workspace"])?;
        (job, parent, options)
    };
    let (job, parent, options) = worker;
    if parent == chat {
        return Err(io::Error::other("A worker cannot be its own parent"));
    }
    // A worker created before nested placements keeps the workspace its files are in.
    if ui_uploads::root_path(db, chat)?.join(WORKSPACE_DIR).join(STATE_DIR).is_dir() {
        return Ok(Placement::Chat);
    }
    if !options.isolated() {
        return Ok(Placement::Nested { parent, job });
    }
    let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let source: Option<String> = optional(connection.query_row(
        "SELECT json_extract(spec,'$.input.workspace') FROM ui_runtime_runs WHERE id=?",
        [&job],
        |row| row.get(0),
    ))?
    .flatten();
    let source = source.ok_or_else(|| io::Error::other("The worker's pinned source workspace is missing; no workspace fallback"))?;
    let checkout = crate::ui_job_worktrees::checkout(&connection, Path::new(&source), &job, &options)?;
    Ok(Placement::Worktree { parent, checkout })
}

/// Opens (creating if needed) the chat's Task_Workspace: `<chat root>/workspace` for an
/// ordinary chat, `<parent workspace>/agents/<job_id>/` for a shared delegated worker, or
/// the worker's Git worktree with its state in `<worker chat root>/worktree-state/`.
pub(crate) fn open_for_chat(db: &Database, chat: &str) -> io::Result<TaskWorkspace> {
    open_at(db, chat, 0)
}

fn open_at(db: &Database, chat: &str, depth: usize) -> io::Result<TaskWorkspace> {
    if depth > MAX_NESTING {
        return Err(io::Error::other("Worker nesting is too deep"));
    }
    Ok(match placement(db, chat)? {
        Placement::Chat => TaskWorkspace::open(&ui_uploads::root(db, chat)?)?,
        Placement::Nested { parent, job } => TaskWorkspace::open_nested(&open_at(db, &parent, depth + 1)?, &job)?,
        Placement::Worktree { checkout, .. } => {
            TaskWorkspace::open_with_state(&checkout, &ui_uploads::root(db, chat)?.join(WORKTREE_STATE_DIR))?
        }
    })
}

/// The chat's workspace root if it exists, without creating anything. `None` for a chat
/// that never used its workspace, or a worktree worker whose checkout is unavailable.
pub(crate) fn existing_root(db: &Database, chat: &str) -> io::Result<Option<PathBuf>> {
    existing_at(db, chat, 0)
}

fn existing_at(db: &Database, chat: &str, depth: usize) -> io::Result<Option<PathBuf>> {
    if depth > MAX_NESTING {
        return Err(io::Error::other("Worker nesting is too deep"));
    }
    let root = match placement(db, chat) {
        Ok(Placement::Chat) => Some(ui_uploads::root_path(db, chat)?.join(WORKSPACE_DIR)),
        Ok(Placement::Nested { parent, job }) => {
            existing_at(db, &parent, depth + 1)?.map(|root| root.join(kageha_workspace::task::AGENTS_DIR).join(job))
        }
        Ok(Placement::Worktree { checkout, .. }) => Some(checkout),
        // An isolated checkout that is missing or settled has no files to show.
        Err(error) if error.to_string().contains("checkout is unavailable") => None,
        Err(error) => return Err(error),
    };
    Ok(root.filter(|root| std::fs::symlink_metadata(root).is_ok_and(|meta| meta.is_dir())))
}

/// The parent chat of a delegated worker chat, `None` for any other chat.
pub(crate) fn parent_chat(db: &Database, chat: &str) -> io::Result<Option<String>> {
    let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    optional(connection.query_row(
        "SELECT parent_chat FROM ui_jobs WHERE child_chat=? LIMIT 1",
        [chat],
        |row| row.get::<_, String>(0),
    ))
}

/// For a delegated worker, its parent's workspace, which the worker reads (never writes)
/// under [`PARENT_PREFIX`]. `None` for any other chat.
pub(crate) fn parent_workspace(db: &Database, chat: &str) -> io::Result<Option<TaskWorkspace>> {
    match parent_chat(db, chat)? {
        Some(parent) if parent != chat => Ok(Some(open_for_chat(db, &parent)?)),
        _ => Ok(None),
    }
}

/// Whether a workspace-relative path names the parent's workspace in a worker chat
/// (`parent` or `parent/...`), which file writes reject.
pub(crate) fn names_parent(db: &Database, chat: &str, relative: &str) -> io::Result<bool> {
    // Lexically normalized, so `a/../parent/x` and `./parent` count too.
    let mut parts: Vec<&str> = Vec::new();
    for part in relative.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let named = parts.first() == Some(&PARENT_PREFIX.trim_end_matches('/'));
    Ok(named && parent_chat(db, chat)?.is_some())
}

/// Resolves `rel` in a parent's workspace for a worker's read. The parent's Host state
/// (`.kageha/`, which holds its connector API token) and its other workers' nested
/// workspaces are not readable.
pub(crate) fn resolve_in_parent(parent: &TaskWorkspace, rel: &str) -> Result<PathBuf, kageha_workspace::task::WorkspaceError> {
    use kageha_workspace::task::{is_nested_root, WorkspaceError, AGENTS_DIR};
    let resolved = parent.resolve(rel)?;
    let relative = resolved
        .strip_prefix(parent.root())
        .map_err(|_| WorkspaceError::PathOutsideWorkspace { path: rel.into() })?;
    let mut parts = relative.components().map(|part| part.as_os_str());
    let first = parts.next();
    let hidden = (parent.state_inside() && first == Some(STATE_DIR.as_ref()))
        || (first == Some(AGENTS_DIR.as_ref())
            && parts.next().is_some_and(|name| is_nested_root(&parent.root().join(AGENTS_DIR).join(name))));
    if hidden {
        return Err(WorkspaceError::PathOutsideWorkspace { path: format!("{PARENT_PREFIX}{rel}") });
    }
    Ok(resolved)
}

/// The shell session roots of `chat` in `workspace`: an external state directory, and for
/// a delegated worker its parent's workspace as a read root with the parent's `.kageha/`
/// and `agents/` hidden. The worker's own nested workspace inside `agents/` stays writable.
pub(crate) fn shell_roots(db: &Database, chat: &str, workspace: &TaskWorkspace) -> io::Result<kageha_workspace::shell::SessionRoots> {
    let mut roots = kageha_workspace::shell::SessionRoots {
        state_dir: (!workspace.state_inside()).then(|| workspace.state_dir().to_path_buf()),
        ..Default::default()
    };
    if let Some(parent) = parent_workspace(db, chat)? {
        roots.read_roots.push(parent.root().to_path_buf());
        if parent.state_inside() {
            roots.hidden_roots.push(parent.state_dir().to_path_buf());
        }
        let agents = parent.root().join(kageha_workspace::task::AGENTS_DIR);
        if std::fs::symlink_metadata(&agents).is_ok_and(|meta| meta.is_dir()) {
            roots.hidden_roots.push(agents);
        }
    }
    Ok(roots)
}

/// A system note for a delegated worker's turn naming its workspace and the read-only
/// parent prefix. `None` for other chats.
pub(crate) fn worker_note(db: &Database, chat: &str) -> io::Result<Option<String>> {
    let placement = placement(db, chat)?;
    if placement.parent().is_none() {
        return Ok(None);
    }
    let place = match placement {
        Placement::Worktree { .. } => "Your task workspace is your Git worktree: write_file, edit_file and shell work in that checkout, and the host keeps its own state outside it.",
        _ => "You have your own task workspace: write_file, edit_file and shell work there, and the files you create are your artifacts.",
    };
    Ok(Some(format!("{place} You can read your parent's task workspace, without changing it, with read_file and the {PARENT_PREFIX}<path> prefix (for example {PARENT_PREFIX}outputs/brief.md), and your shell can read it too. Writes there are rejected.")))
}

/// Places every upload of `chat` (`ui_uploads` rows under `inputs/`) in its Task_Workspace
/// at `inputs/<original name>`, or `inputs/<stored name>` when the name is taken
/// (Requirement 20.1, [`TaskWorkspace::place_input`]). The originals stay in
/// `<chat root>/inputs/`, where `read_file` and the UI keep finding them. Placed inputs are
/// not changes, so they are never registered as artifacts or evidence. Called at turn start
/// and after an upload to a chat whose workspace exists ([`place_new_inputs`]). Delegated
/// workers get none: they read their parent's under `parent/inputs/`. Returns the inputs
/// the workspace holds; an upload that can't be placed is logged and skipped.
pub(crate) fn place_inputs(db: &Database, chat: &str) -> io::Result<Vec<kageha_workspace::task::PlacedInput>> {
    if placement(db, chat)? != Placement::Chat {
        return Ok(Vec::new());
    }
    let uploads: Vec<(String, String, String)> = {
        let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        let mut statement = connection
            .prepare("SELECT path,filename,sha256 FROM ui_uploads WHERE chat_id=? AND path LIKE 'inputs/%' ORDER BY rowid")
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([chat], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(io::Error::other)?;
        rows.collect::<rusqlite::Result<_>>().map_err(io::Error::other)?
    };
    if uploads.is_empty() {
        return Ok(Vec::new());
    }
    let root = ui_uploads::root(db, chat)?;
    let workspace = TaskWorkspace::open(&root)?;
    for (path, filename, sha256) in &uploads {
        // Uploads are stored as `inputs/<id>-<name>`, one plain segment under `inputs/`.
        let Some(stored) = path.strip_prefix("inputs/").filter(|name| !name.contains('/')) else { continue };
        let file = root.join(path);
        let source = kageha_workspace::task::InputSource { key: path, name: filename, fallback: stored, file: &file, sha256 };
        if let Err(error) = workspace.place_input(&source) {
            eprintln!("kageha: attachment {path} was not placed in the task workspace: {error}");
        }
    }
    Ok(workspace.inputs()?)
}

/// [`place_inputs`] for a chat whose workspace already exists, after a new upload, so a
/// running turn can read it. A chat without a workspace gets its inputs at turn start.
pub(crate) fn place_new_inputs(db: &Database, chat: &str) {
    let placed = match existing_root(db, chat) {
        Ok(Some(_)) => place_inputs(db, chat).map(drop),
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = placed {
        eprintln!("kageha: attachments were not placed in the task workspace: {error}");
    }
}

/// A system note naming where attachments live in the Task_Workspace, so workspace tools use the right paths.
pub(crate) fn inputs_note_for_paths(db: &Database, chat: &str, paths: &[String]) -> Option<serde_json::Value> {
    if paths.is_empty() || existing_root(db, chat).ok()?.is_none() { return None; }
    let inputs = open_for_chat(db, chat).ok()?.inputs().ok()?;
    let lines: Vec<String> = paths
        .iter()
        .filter_map(|path| inputs.iter().find(|input| input.key == *path))
        .map(|input| format!("- `{}` is `{}`", input.key, input.path))
        .collect();
    (!lines.is_empty()).then(|| serde_json::json!({"role":"system","content":format!(
        "The attached files are also in your task workspace, where list_workspace_files and the shell (working directory: the workspace) can read them:\n{}\nThey are the user's files, not your artifacts. read_file accepts either path.",
        lines.join("\n")
    )}))
}

#[cfg(test)]
pub(crate) fn inputs_note(db: &Database, chat: &str, request: &str) -> Option<serde_json::Value> {
    inputs_note_for_paths(db, chat, &crate::ui_attachments::turn_upload_paths(db, chat, request).ok()?)
}

pub(crate) fn approved_media_note(db: &Database, chat: &str) -> io::Result<Option<Value>> {
    let connection = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
    let mut statement = connection.prepare(
        "SELECT u.path,u.filename,u.mime,u.sha256 FROM ui_reused_files r
         JOIN ui_uploads u USING(chat_id,path,sha256) WHERE r.chat_id=?
         AND (u.mime LIKE 'image/%' OR u.mime LIKE 'video/%') ORDER BY r.rowid DESC LIMIT 16",
    ).map_err(io::Error::other)?;
    let references = statement.query_map([chat], |row| Ok(json!({
        "path":row.get::<_,String>(0)?,"filename":row.get::<_,String>(1)?,
        "mime":row.get::<_,String>(2)?,"sha256":row.get::<_,String>(3)?,
    }))).map_err(io::Error::other)?.collect::<rusqlite::Result<Vec<_>>>().map_err(io::Error::other)?;
    Ok((!references.is_empty()).then(|| json!({"role":"system","content":format!(
        "These media files were already approved and copied into this chat. Reuse the matching exact path for follow-ups about them. Inspect the selected video or image when asked about its content. Approved media: {}",
        Value::Array(references)
    )})))
}

/// Chat-root relative artifact path for a workspace-relative path, or `None` for paths that
/// are Host-owned (`.kageha/`) or not a plain relative path.
pub(crate) fn artifact_path(workspace_path: &str) -> Option<String> {
    // Only canonical `a/b/c` forms; skip host state (`.kageha/`) and package/cache directories.
    let mut parts = workspace_path.split('/').enumerate().peekable();
    while let Some((idx, part)) = parts.next() {
        if part.is_empty() || matches!(part, "." | "..") || (idx == 0 && part == STATE_DIR) {
            return None;
        }
        if parts.peek().is_some()
            && (matches!(part, "node_modules" | ".venv" | "venv" | "pylibs" | "__pycache__" | ".git" | ".cache")
                || part.ends_with(".dist-info")
                || part.ends_with(".egg-info"))
        {
            return None;
        }
    }
    Some(format!("{WORKSPACE_DIR}/{workspace_path}"))
}

/// Registers workspace file changes as artifacts of `turn`. Idempotent: an unchanged file is
/// left as is and a changed file gets its new hash. Returns the registered artifact paths.
pub(crate) fn register_changes(
    db: &Database,
    chat: &str,
    turn: &str,
    changes: &[FileChange],
) -> io::Result<Vec<String>> {
    register_file_changes(db, chat, turn, changes, None)
}

pub(crate) fn register_inline_report(
    db: &Database,
    chat: &str,
    turn: &str,
    change: &FileChange,
    markdown: &str,
) -> io::Result<Vec<String>> {
    register_file_changes(db, chat, turn, std::slice::from_ref(change), Some(markdown))
}

fn register_file_changes(
    db: &Database,
    chat: &str,
    turn: &str,
    changes: &[FileChange],
    inline_report: Option<&str>,
) -> io::Result<Vec<String>> {
    let mut connection = db
        .lock()
        .map_err(|_| io::Error::other("database unavailable"))?;
    let tx = connection.transaction().map_err(io::Error::other)?;
    let registered = register_changes_in(&tx, chat, turn, changes, inline_report)?;
    tx.commit().map_err(io::Error::other)?;
    Ok(registered)
}

pub(crate) fn register_changes_in(
    tx: &rusqlite::Transaction<'_>, chat: &str, turn: &str, changes: &[FileChange],
    inline_report: Option<&str>,
) -> io::Result<Vec<String>> {
    let mut registered = Vec::new();
    for change in changes {
        if kageha_workspace::task::is_dependency_path(&change.path) {
            continue;
        }
        let Some(path) = artifact_path(&change.path) else {
            continue;
        };
        let filename = change.path.rsplit('/').next().unwrap_or(&change.path);
        let size = i64::try_from(change.size).map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO ui_uploads(chat_id,path,filename,mime,sha256,size) VALUES (?,?,?,?,?,?)
             ON CONFLICT(chat_id,path) DO UPDATE SET filename=excluded.filename,mime=excluded.mime,
             sha256=excluded.sha256,size=excluded.size",
            params![chat, path, filename, ui_uploads::mime(filename), change.sha256, size],
        )
        .map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO ui_turn_artifacts(chat_id,turn_id,path,sha256) VALUES (?,?,?,?)
             ON CONFLICT(chat_id,turn_id,path) DO UPDATE SET sha256=excluded.sha256",
            params![chat, turn, path, change.sha256],
        )
        .map_err(io::Error::other)?;
        // Living Artifacts (Wave 2): passively link same-turn prior read/observe receipts to this output version.
        let mut stmt = tx
            .prepare(
                "SELECT id, operation, source FROM ui_operation_receipts
                 WHERE chat_id=?1 AND turn_id=?2 AND ok=1 AND effect='read'
                 ORDER BY id ASC LIMIT 64",
            )
            .map_err(io::Error::other)?;
        let rows: Vec<(i64, String, Option<String>)> = stmt
            .query_map(params![chat, turn], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(io::Error::other)?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);
        for (receipt_id, op, src) in rows {
            if src.as_deref() == Some(path.as_str()) {
                continue;
            }
            let kind = if src.is_some()
                && (op == "file.read" || op.starts_with("memory.") || op.starts_with("connector."))
            {
                "consumed"
            } else {
                "observed"
            };
            let _ = tx.execute(
                "INSERT OR IGNORE INTO ui_artifact_edges(chat_id,path,sha256,receipt_id,kind) VALUES (?,?,?,?,?)",
                params![chat, path, change.sha256, receipt_id, kind],
            );
        }
        if let Some(markdown) = inline_report {
            tx.execute(
                "INSERT INTO ui_inline_reports(chat_id,turn_id,path,sha256,markdown) VALUES (?,?,?,?,?)
                 ON CONFLICT(chat_id,turn_id) DO UPDATE SET path=excluded.path,
                    sha256=excluded.sha256,markdown=excluded.markdown",
                params![chat, turn, path, change.sha256, markdown],
            )
            .map_err(io::Error::other)?;
        }
        registered.push(path);
    }
    Ok(registered)
}

/// The email can reuse the report only while its registered artifact version is current.
pub(crate) fn inline_report_source(
    db: &rusqlite::Connection,
    chat: &str,
    turn: &str,
) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT r.markdown FROM ui_inline_reports r
         JOIN ui_uploads u ON u.chat_id=r.chat_id AND u.path=r.path AND u.sha256=r.sha256
         WHERE r.chat_id=? AND r.turn_id=?",
        params![chat, turn],
        |row| row.get(0),
    )
    .optional()
}

/// The agent's plan, `todo.md` in the chat's Task_Workspace, for the runtime to restate before
/// each model call (Requirement 11.6). `None` when the workspace does not exist; it is not
/// created. In an existing workspace, opening it restores a deleted `todo.md` as an empty
/// file, which the runtime skips as blank. Invalid UTF-8 is replaced. A plan over
/// [`PLAN_SNAPSHOT_BYTES`](kageha_core::contracts::execution::PLAN_SNAPSHOT_BYTES) is cut at a
/// character boundary and ends with a note giving the shown and total sizes.
pub(crate) fn read_plan(db: &Database, chat: &str) -> io::Result<Option<String>> {
    use kageha_core::contracts::execution::{PLAN_PATH, PLAN_SNAPSHOT_BYTES};
    use std::io::Read;
    if existing_root(db, chat)?.is_none() {
        return Ok(None);
    }
    let workspace = open_for_chat(db, chat)?;
    let path = workspace.resolve(PLAN_PATH)?;
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let total = file.metadata()?.len();
    let mut bytes = Vec::new();
    file.take(PLAN_SNAPSHOT_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if bytes.len() > PLAN_SNAPSHOT_BYTES {
        let mut end = PLAN_SNAPSHOT_BYTES.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str(&format!(
            "\n[{PLAN_PATH} truncated: showing the first {end} of {} bytes. Read the file for the rest.]",
            total.max(bytes.len() as u64)
        ));
    }
    Ok(Some(text))
}

/// Persists a normalized operation receipt for Living Artifacts provenance & freshness.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_receipt(
    db: &Database,
    chat: &str,
    turn: &str,
    operation: &str,
    effect: &str,
    source: Option<&str>,
    revision: Option<&str>,
    ok: bool,
    duration_ms: u64,
    summary: &str,
) -> io::Result<i64> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let conn = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    conn.execute(
        "INSERT INTO ui_operation_receipts(chat_id,turn_id,operation,effect,source,revision,ok,duration_ms,summary,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![chat, turn, operation, effect, source, revision, if ok { 1 } else { 0 }, duration_ms as i64, summary, now],
    )
    .map_err(io::Error::other)?;
    Ok(conn.last_insert_rowid())
}

fn canonical_artifact_key(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches("./");
    if trimmed.starts_with("workspace/") || trimmed.starts_with("inputs/") || trimmed.starts_with("artifacts/") {
        trimmed.to_owned()
    } else {
        artifact_path(trimmed).unwrap_or_else(|| trimmed.to_owned())
    }
}

fn current_file_sha256(db: &Database, chat: &str, key: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let file_path = if let Some(rel) = key.strip_prefix("workspace/") {
        open_for_chat(db, chat).ok().and_then(|ws| ws.resolve(rel).ok())
    } else {
        ui_uploads::pinned(db, chat, key).ok().map(|(p, _)| p)
    }?;
    let mut file = std::fs::File::open(file_path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(format!("{:x}", hasher.finalize()))
}

/// Passively records a successful file read (`file.read`) with its current SHA-256 digest.
pub(crate) fn record_file_read(db: &Database, chat: &str, turn: &str, raw_path: &str, sha256: Option<&str>) {
    let key = canonical_artifact_key(raw_path);
    if key.is_empty() || key.starts_with(".kageha/") {
        return;
    }
    let rev = sha256.map(str::to_owned).or_else(|| current_file_sha256(db, chat, &key));
    let _ = record_receipt(db, chat, turn, "file.read", "read", Some(&key), rev.as_deref(), true, 0, &format!("read {key}"));
}

/// Passively attaches a `verified_against` edge when an inspection tool verifies an existing artifact.
pub(crate) fn record_verification(db: &Database, chat: &str, turn: &str, raw_path: &str, operation: &str) {
    let key = canonical_artifact_key(raw_path);
    let Some(sha) = current_file_sha256(db, chat, &key) else { return };
    let Ok(receipt_id) = record_receipt(db, chat, turn, operation, "read", Some(&key), Some(&sha), true, 0, &format!("{operation} verified {key}")) else {
        return;
    };
    if let Ok(conn) = db.lock() {
        let _ = conn.execute(
            "INSERT OR IGNORE INTO ui_artifact_edges(chat_id,path,sha256,receipt_id,kind) VALUES (?,?,?,?,'verified_against')",
            params![chat, key, sha, receipt_id],
        );
    }
}

/// Evaluates provenance and freshness for one artifact in `chat` (cross-chat isolated).
/// `observed` edges provide provenance only and never mark an artifact stale.
pub(crate) fn lineage(db: &Database, chat: &str, raw_path: &str) -> io::Result<Value> {
    let mut visited = std::collections::HashSet::new();
    lineage_inner(db, chat, raw_path, 0, &mut visited)
}

fn lineage_inner(
    db: &Database,
    chat: &str,
    raw_path: &str,
    depth: usize,
    visited: &mut std::collections::HashSet<String>,
) -> io::Result<Value> {
    let key = canonical_artifact_key(raw_path);
    let registered_sha: Option<String> = {
        let conn = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        conn.query_row(
            "SELECT sha256 FROM ui_uploads WHERE chat_id=?1 AND (path=?2 OR path=?3) LIMIT 1",
            params![chat, key, raw_path.trim()],
            |r| r.get(0),
        )
        .optional()
        .map_err(io::Error::other)?
    };
    let current_sha = current_file_sha256(db, chat, &key);
    let target_sha = registered_sha.clone().or_else(|| current_sha.clone()).unwrap_or_default();
    let rows: Vec<(i64, String, String, Option<String>, Option<String>, String, i64)> = {
        let conn = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        let mut stmt = conn
            .prepare(
                "SELECT e.receipt_id, e.kind, r.operation, r.source, r.revision, r.summary, r.created_at
                 FROM ui_artifact_edges e
                 JOIN ui_operation_receipts r ON r.id = e.receipt_id
                 WHERE e.chat_id=?1 AND e.path=?2 AND (?3='' OR e.sha256=?3)
                 ORDER BY e.receipt_id ASC",
            )
            .map_err(io::Error::other)?;
        let rows = stmt.query_map(params![chat, key, target_sha], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
        })
        .map_err(io::Error::other)?
        .filter_map(Result::ok)
        .collect();
        rows
    };

    visited.insert(key.clone());
    let mut sources = Vec::with_capacity(rows.len());
    let (mut stale_count, mut fresh_verifiable, mut unknown_verifiable) = (0usize, 0usize, 0usize);
    for (receipt_id, kind, operation, source, recorded_rev, summary, created_at) in rows {
        let mut current_rev: Option<String> = None;
        let status = if kind == "observed" {
            "observed"
        } else if let Some(ref src) = source {
            if operation == "file.read" || kind == "verified_against" {
                current_rev = current_file_sha256(db, chat, src);
                match (&recorded_rev, &current_rev) {
                    (Some(rec), Some(cur)) if rec == cur => {
                        if depth < 4 && !visited.contains(src) {
                            let upstream = lineage_inner(db, chat, src, depth + 1, visited).ok();
                            if upstream.as_ref().and_then(|v| v["freshness"].as_str()) == Some("stale") {
                                "stale"
                            } else {
                                "fresh"
                            }
                        } else {
                            "fresh"
                        }
                    }
                    (Some(_), Some(_)) => "stale",
                    (Some(_), None) => "missing",
                    _ => "unknown",
                }
            } else if let Some(integration) = operation.strip_prefix("connector.").and_then(|s| s.split('.').next()) {
                current_rev = crate::ui_read_cache::connector_revision(db, "main", &json!({"integration": integration})).ok();
                match (&recorded_rev, &current_rev) {
                    (Some(rec), Some(cur)) if rec == cur => "fresh",
                    (Some(_), Some(_)) => "stale",
                    _ => "unknown",
                }
            } else {
                "unknown"
            }
        } else {
            "unknown"
        };
        if kind != "observed" {
            match status {
                "stale" | "missing" => stale_count += 1,
                "fresh" => fresh_verifiable += 1,
                _ => unknown_verifiable += 1,
            }
        }
        sources.push(json!({
            "receipt_id": receipt_id,
            "kind": kind,
            "operation": operation,
            "source": source,
            "recorded_revision": recorded_rev,
            "current_revision": current_rev,
            "status": status,
            "summary": summary,
            "created_at": created_at,
        }));
    }
    let freshness = if stale_count > 0 {
        "stale"
    } else if fresh_verifiable > 0 && unknown_verifiable == 0 {
        "fresh"
    } else {
        "unknown"
    };
    Ok(json!({
        "path": key,
        "sha256": if target_sha.is_empty() { Value::Null } else { json!(target_sha) },
        "freshness": freshness,
        "stale_count": stale_count,
        "source_count": sources.len(),
        "sources": sources,
    }))
}

#[cfg(test)]
pub(crate) fn artifact_verified(db: &Database, chat: &str, turn: &str, path: &str) -> io::Result<bool> {
    if path.starts_with("workspace/inputs/") {
        return Ok(false);
    }
    let registered: Option<Option<String>> = {
        let conn = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        conn.query_row(
            "SELECT sha256 FROM ui_turn_artifacts WHERE chat_id=? AND turn_id=? AND path=?",
            params![chat, turn, path],
            |row| row.get(0),
        )
        .optional()
        .map_err(io::Error::other)?
    };
    let Some(turn_sha) = registered else {
        return Ok(false);
    };
    let Ok((file, metadata)) = ui_uploads::pinned(db, chat, path) else {
        return Ok(false);
    };
    let Some(expected) = turn_sha.as_deref().or_else(|| metadata["sha256"].as_str()) else {
        return Ok(false);
    };
    let Ok(bytes) = std::fs::read(file) else {
        return Ok(false);
    };
    use sha2::{Digest, Sha256};
    Ok(format!("{:x}", Sha256::digest(&bytes)) == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database(directory: &Path) -> Database {
        let connection = rusqlite::Connection::open(directory.join("native.sqlite")).unwrap();
        ui_uploads::initialize(&connection).unwrap();
        crate::native_media::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        connection
            .execute_batch("CREATE TABLE ui_sessions(id TEXT PRIMARY KEY);INSERT INTO ui_sessions VALUES ('chat');")
            .unwrap();
        crate::agent_host::DatabaseState::open(connection).unwrap()
    }

    fn artifact(db: &Database, turn: &str, path: &str) -> bool {
        artifact_verified(db, "chat", turn, path).unwrap()
    }

    #[test]
    fn dependencies_are_not_published_as_deliverables() {
        for path in ["pylibs/PIL/image.py","node_modules/pkg/index.js","tools/.venv/lib/site.py","outputs/__pycache__/a.pyc","pkg.dist-info/METADATA"] {
            assert!(artifact_path(path).is_none(),"{path}");
        }
        assert_eq!(artifact_path("outputs/report.md").as_deref(),Some("workspace/outputs/report.md"));
    }
    #[test]
    fn workspace_lives_under_the_chat_root() {
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path());
        let workspace = open_for_chat(&db, "chat").unwrap();
        assert_eq!(
            workspace.root(),
            ui_uploads::root(&db, "chat").unwrap().join(WORKSPACE_DIR)
        );
        assert!(workspace.root().join("outputs").is_dir());
        assert!(open_for_chat(&db, "unknown").is_err());
    }

    #[test]
    fn the_progress_note_is_written_and_registered_as_an_artifact() {
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path());
        let summary = kageha_core::contracts::execution::CompactionSummary {
            reason: "threshold".into(),
            files: vec!["outputs/report.md".into()],
            ..Default::default()
        };
        let workspace = open_for_chat(&db, "chat").unwrap();
        let change = workspace.write(
            kageha_core::contracts::execution::PROGRESS_NOTE_PATH,
            summary.progress_markdown().as_bytes(),
        ).unwrap();
        let path = register_changes(&db, "chat", "turn", &[change]).unwrap().into_iter().next();
        assert_eq!(path.as_deref(), Some("workspace/notes/progress.md"));
        let text = std::fs::read_to_string(workspace.root().join("notes/progress.md")).unwrap();
        assert_eq!(text, summary.progress_markdown());
        assert!(artifact(&db, "turn", "workspace/notes/progress.md"));
    }

    #[test]
    fn the_plan_is_read_without_creating_the_workspace_and_capped() {
        use kageha_core::contracts::execution::PLAN_SNAPSHOT_BYTES;
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path());
        assert_eq!(read_plan(&db, "chat").unwrap(), None);
        assert!(!ui_uploads::root_path(&db, "chat").unwrap().exists());
        assert!(read_plan(&db, "unknown").is_err());
        let workspace = open_for_chat(&db, "chat").unwrap();
        // A new workspace has an empty plan; the runtime skips blank plans.
        assert_eq!(read_plan(&db, "chat").unwrap().as_deref(), Some(""));
        workspace.write("todo.md", b"- [ ] draft\n- [ ] verify\n").unwrap();
        assert_eq!(read_plan(&db, "chat").unwrap().as_deref(), Some("- [ ] draft\n- [ ] verify\n"));
        let long = "é".repeat(PLAN_SNAPSHOT_BYTES);
        workspace.write("todo.md", long.as_bytes()).unwrap();
        let text = read_plan(&db, "chat").unwrap().unwrap();
        let (head, note) = text.split_once("\n[todo.md truncated").unwrap();
        assert_eq!(head, "é".repeat(PLAN_SNAPSHOT_BYTES / 2));
        assert!(note.contains(&format!("first {PLAN_SNAPSHOT_BYTES} of {} bytes", long.len())));
        // Opening the workspace restores a deleted plan as an empty file.
        std::fs::remove_file(workspace.root().join("todo.md")).unwrap();
        assert_eq!(read_plan(&db, "chat").unwrap().as_deref(), Some(""));
    }

    #[test]
    fn an_inline_report_is_bound_to_its_turn_and_exact_artifact() {
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path());
        let workspace = open_for_chat(&db, "chat").unwrap();
        let change = workspace.write("outputs/report.html", b"rendered report").unwrap();
        register_inline_report(&db, "chat", "turn", &change, "# Edited report").unwrap();
        let get = |turn| inline_report_source(&db.lock().unwrap(), "chat", turn).unwrap();
        assert_eq!(get("turn").as_deref(), Some("# Edited report"));
        assert_eq!(get("other turn"), None);

        let replacement = workspace.write("outputs/report.html", b"replacement").unwrap();
        register_changes(&db, "chat", "other turn", &[replacement]).unwrap();
        assert_eq!(get("turn"), None);
    }

    #[test]
    fn registered_files_prove_artifacts_until_they_change() {
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path());
        let workspace = open_for_chat(&db, "chat").unwrap();
        let change = workspace.write("outputs/report.md", b"first").unwrap();
        assert!(!artifact(&db, "turn", "workspace/outputs/report.md"));
        let paths = register_changes(&db, "chat", "turn", &[change.clone()]).unwrap();
        assert_eq!(paths, ["workspace/outputs/report.md"]);
        assert!(artifact(&db, "turn", "workspace/outputs/report.md"));
        assert!(!artifact(&db, "other", "workspace/outputs/report.md"));
        // Registering the same change again is a no-op.
        register_changes(&db, "chat", "turn", &[change]).unwrap();
        assert!(artifact(&db, "turn", "workspace/outputs/report.md"));
        // An unregistered change (e.g. a shell write before the next scan) invalidates it.
        std::fs::write(workspace.root().join("outputs/report.md"), b"changed").unwrap();
        assert!(!artifact(&db, "turn", "workspace/outputs/report.md"));
        // Registering the new bytes upserts the hash.
        let changes = workspace.scan_changes().unwrap();
        register_changes(&db, "chat", "turn", &changes).unwrap();
        assert!(artifact(&db, "turn", "workspace/outputs/report.md"));
        let rows: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM ui_uploads WHERE path='workspace/outputs/report.md'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn host_state_and_unsafe_paths_are_not_registered() {
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path());
        open_for_chat(&db, "chat").unwrap();
        let change = |path: &str| FileChange {
            path: path.into(),
            sha256: "0".repeat(64),
            size: 1,
        };
        let changes = [
            change(".kageha/manifest.sqlite"),
            change(".kageha/tool-output/call.txt"),
            change("../escape.txt"),
            change("/etc/passwd"),
            change("notes/./x.md"),
            change(""),
            change("venv/lib/libpython.dylib"),
            change("node_modules/a/index.js"),
            change("pylibs/pkg-1.0.dist-info/RECORD"),
        ];
        assert!(register_changes(&db, "chat", "turn", &changes).unwrap().is_empty());
        let rows: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM ui_turn_artifacts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        assert_eq!(artifact_path("notes/.kageha/x.md").as_deref(), Some("workspace/notes/.kageha/x.md"));
    }

    #[test]
    fn living_artifacts_track_consumed_observed_verified_freshness_and_cross_chat_isolation() {
        let directory = tempfile::tempdir().unwrap();
        let db = database(directory.path());
        let ws = open_for_chat(&db, "chat").unwrap();
        let src = ws.write("inputs/prices.csv", b"sku,price\nA,10\n").unwrap();
        let _ = register_changes(&db, "chat", "t0", std::slice::from_ref(&src)).unwrap();

        // Passive capture: read source + observed browser note -> write deliverable -> verify deliverable.
        record_file_read(&db, "chat", "t1", "workspace/inputs/prices.csv", Some(&src.sha256));
        record_receipt(&db, "chat", "t1", "browser.observe", "read", None, None, true, 12, "observed page").unwrap();
        let out = ws.write("outputs/summary.md", b"A costs $10\n").unwrap();
        register_changes(&db, "chat", "t1", std::slice::from_ref(&out)).unwrap();
        record_verification(&db, "chat", "t1", "workspace/outputs/summary.md", "view_image");

        let fresh = lineage(&db, "chat", "outputs/summary.md").unwrap();
        assert_eq!(fresh["freshness"], "fresh", "{fresh}");
        assert_eq!(fresh["stale_count"], 0);
        assert_eq!(fresh["source_count"], 3);

        // Overwrite upstream source -> deliverable becomes stale!
        let _ = ws.write("inputs/prices.csv", b"sku,price\nA,15\n").unwrap();
        let stale = lineage(&db, "chat", "outputs/summary.md").unwrap();
        assert_eq!(stale["freshness"], "stale", "{stale}");
        assert_eq!(stale["stale_count"], 1);

        // Remove upstream source -> missing counts as stale!
        std::fs::remove_file(ws.resolve("inputs/prices.csv").unwrap()).unwrap();
        let missing = lineage(&db, "chat", "outputs/summary.md").unwrap();
        assert_eq!(missing["freshness"], "stale", "{missing}");
        assert!(missing["sources"].as_array().unwrap().iter().any(|s| s["status"] == "missing"));

        // Cross-chat isolation: another chat sees zero sources for the same path.
        let other = lineage(&db, "other-chat", "outputs/summary.md").unwrap();
        assert_eq!(other["source_count"], 0);
        assert_eq!(other["freshness"], "unknown");
    }
}
