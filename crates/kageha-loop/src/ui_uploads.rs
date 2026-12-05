//! Chat-owned upload storage using the existing multipart upload contract.
use crate::{browser_client, server, webui::Database};
use kageha_contracts::execution::Control;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use tiny_http::{Header, Method, Request, Response};

pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;

#[cfg(feature = "zvec")]
mod media_recall;

pub(crate) fn initialize(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_uploads(chat_id TEXT NOT NULL,path TEXT NOT NULL,
        filename TEXT NOT NULL,mime TEXT NOT NULL,sha256 TEXT NOT NULL,size INTEGER NOT NULL,
        PRIMARY KEY(chat_id,path));
        CREATE TABLE IF NOT EXISTS ui_turn_uploads(chat_id TEXT NOT NULL,request_id TEXT NOT NULL,
            paths TEXT NOT NULL,PRIMARY KEY(chat_id,request_id));
        CREATE TABLE IF NOT EXISTS ui_reused_files(
            chat_id TEXT NOT NULL, sha256 TEXT NOT NULL, path TEXT NOT NULL,
            source_chat TEXT NOT NULL, source_path TEXT NOT NULL,
            PRIMARY KEY(chat_id,sha256));",
    )
}

pub(crate) fn root(db: &Database, chat: &str) -> io::Result<PathBuf> {
    let path = root_path(db, chat)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    browser_client::private(&path)?;
    path.canonicalize()
}

/// The chat's private root, as [`root`] returns it, without creating it.
pub(crate) fn root_path(db: &Database, chat: &str) -> io::Result<PathBuf> {
    if !server::identifier(chat) {
        return Err(io::Error::other("invalid session"));
    }
    let connection = db
        .lock()
        .map_err(|_| io::Error::other("database unavailable"))?;
    let exists: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_sessions WHERE id=?)",
            [chat],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    if !exists {
        return Err(io::Error::other("unknown session"));
    }
    let state = Path::new(
        connection
            .path()
            .ok_or_else(|| io::Error::other("persistent database required"))?,
    )
    .parent()
    .unwrap()
    .join("sessions");
    Ok(state.join(chat))
}

fn value(header: &str, name: &str) -> Option<String> {
    header
        .split(';')
        .skip(1)
        .filter_map(|part| part.trim().split_once('='))
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().trim_matches('"').to_owned())
}

fn find(bytes: &[u8], pattern: &[u8]) -> Option<usize> {
    bytes
        .windows(pattern.len())
        .position(|window| window == pattern)
}

pub(crate) fn mime(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" | "md" | "csv" => "text/plain",
        "json" => "application/json",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "mov" => "video/quicktime",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "aif" | "aiff" => "audio/aiff",
        "caf" => "audio/x-caf",
        "amr" => "audio/amr",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

pub(crate) fn pinned(db: &Database, chat: &str, path: &str) -> io::Result<(PathBuf, Value)> {
    let owned = root(db, chat)?;
    let record = db
        .lock()
        .map_err(|_| io::Error::other("database unavailable"))?
        .query_row(
            "SELECT sha256,filename,mime FROM ui_uploads WHERE chat_id=? AND path=?",
            params![chat, path],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(io::Error::other)?;
    let Some(record) = record else {
        return crate::ui_legacy::pinned_file(db, chat, path);
    };
    if let Some(relative) = path.strip_prefix(WORKSPACE_PREFIX) {
        // A delegated worker's workspace is not under its chat root (`ui_workspace`).
        let root = crate::ui_workspace::existing_root(db, chat)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "upload file is unavailable"))?;
        return pinned_workspace(&root, relative, path, record);
    }
    let source = owned.join(path);
    let info = std::fs::symlink_metadata(&source)?;
    if !info.is_file() || info.file_type().is_symlink() || info.len() > MAX_BYTES as u64 {
        return Err(io::Error::other("upload file is unavailable"));
    }
    let canonical = source.canonicalize()?;
    if !canonical.starts_with(&owned) {
        return Err(io::Error::other("upload is outside this chat"));
    }
    let snapshot = kageha_workspace::file_snapshot(
        &canonical,
        Some(&record.0),
        &kageha_contracts::execution::Control {
            cancelled: &std::sync::atomic::AtomicBool::new(false),
            deadline: None,
        },
    )
    .map_err(|_| io::Error::other("upload bytes changed"))?;
    let bytes = snapshot.bytes;
    let hash = snapshot.sha256;
    Ok((
        canonical,
        json!({"path":path,"sha256":hash,"filename":record.1,"content_type":record.2,"bytes":bytes.len()}),
    ))
}

/// Resolve the file references returned to agents by the chat and workspace tools.
pub(crate) fn pinned_for_browser(db: &Database, chat: &str, path: &str) -> io::Result<(PathBuf, Value)> {
    let lookup = |path| match pinned(db, chat, path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.to_string() == "File is not owned by this chat" => Ok(None),
        Err(error) => Err(read_failure(error)),
    };
    if let Some(file) = lookup(path)? {
        return Ok(file);
    }

    let missing = || io::Error::new(io::ErrorKind::NotFound, json!({
        "error_code":"browser_upload_reference_required", "input_dispatched":false, "retryable":false,
        "summary":"No file was sent. Use an exact path from list_workspace_files.chat_files or an input path returned by attach_past_files. If the file is still missing, import the named host file or find the authorized earlier attachment."
    }).to_string());
    let relative = path.strip_prefix(WORKSPACE_PREFIX).unwrap_or(path);
    let artifact = crate::ui_workspace::artifact_path(relative).ok_or_else(missing)?;
    if artifact != path {
        if let Some(file) = lookup(&artifact)? {
            return Ok(file);
        }
    }
    if !relative.starts_with("inputs/") || crate::ui_workspace::existing_root(db, chat)?.is_none() {
        return Err(missing());
    }
    let workspace = crate::ui_workspace::open_for_chat(db, chat)?;
    let input = workspace.inputs()?.into_iter().find(|input| input.path == relative).ok_or_else(missing)?;
    let (source, file) = lookup(&input.key)?.ok_or_else(missing)?;
    // A workspace copy may have been edited. Verify it still represents the
    // approved original before resolving the alias to that original's bytes.
    if file["sha256"] != input.sha256 {
        return Err(read_failure(io::Error::other("upload bytes changed")));
    }
    pinned_workspace(workspace.root(), relative, path, (
        input.sha256, file["filename"].as_str().unwrap_or_default().to_owned(),
        file["content_type"].as_str().unwrap_or_default().to_owned(),
    )).map_err(read_failure)?;
    Ok((source, file))
}

/// Chat-root relative prefix of Task_Workspace artifacts (see `ui_workspace`).
const WORKSPACE_PREFIX: &str = "workspace/";

/// Verifies a registered Task_Workspace artifact by streaming its bytes through SHA-256.
/// Workspace artifacts have no size limit (Requirement 3.6), so unlike uploads the file is
/// never buffered and the 16 MiB upload cap does not apply. `root` is the chat's workspace
/// root and `relative` the artifact `path` without its `workspace/` prefix.
fn pinned_workspace(
    root: &Path,
    relative: &str,
    path: &str,
    (sha256, filename, mime): (String, String, String),
) -> io::Result<(PathBuf, Value)> {
    use std::os::unix::fs::MetadataExt;
    let root = root.canonicalize()?;
    let source = root.join(relative);
    let info = std::fs::symlink_metadata(&source)?;
    if !info.is_file() || info.file_type().is_symlink() {
        return Err(io::Error::other("upload file is unavailable"));
    }
    let canonical = source.canonicalize()?;
    if !canonical.starts_with(&root) {
        return Err(io::Error::other("upload is outside this chat"));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&canonical)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(io::Error::other("upload file is unavailable"));
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        size += n as u64;
    }
    let after = file.metadata()?;
    let identity = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec());
    let hash = format!("{:x}", hasher.finalize());
    if identity(&before) != identity(&after) || size != after.len() || hash != sha256 {
        return Err(io::Error::other("upload bytes changed"));
    }
    Ok((
        canonical,
        json!({"path":path,"sha256":hash,"filename":filename,"content_type":mime,"bytes":size}),
    ))
}

pub(crate) fn read_upload(request: &mut Request) -> io::Result<(String, Vec<u8>)> {
    let content_type = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Content-Type"))
        .map(|h| h.value.as_str())
        .unwrap_or("")
        .to_owned();
    let boundary = value(&content_type, "boundary")
        .filter(|b| {
            !b.is_empty() && b.len() <= 70 && b.bytes().all(|byte| byte >= 33 && byte < 127)
        })
        .ok_or_else(|| io::Error::other("expected multipart/form-data with a valid boundary"))?;
    if !content_type
        .to_lowercase()
        .starts_with("multipart/form-data;")
    {
        return Err(io::Error::other("expected multipart/form-data"));
    }
    let mut body = Vec::new();
    request
        .as_reader()
        .take((MAX_BYTES + 16385) as u64)
        .read_to_end(&mut body)?;
    if body.len() > MAX_BYTES + 16384 {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "Upload exceeds 16 MiB",
        ));
    }
    let (name, file_bytes) = multipart_file(&body, &boundary)?;
    let name = safe_filename(&name);
    let bytes = file_bytes.as_slice();
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Err(io::Error::other("Upload must contain 1 byte to 16 MiB"));
    }
    Ok((name, file_bytes))
}

pub(crate) fn safe_filename(name: &str) -> String {
    let name = name
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("upload.bin")
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect::<String>();
    if name.trim_matches('.').is_empty() {
        "upload.bin".into()
    } else {
        name
    }
}

pub(crate) fn upload(request: &mut Request, db: &Database, chat: &str) -> io::Result<Value> {
    let expected = crate::webui::query(request.url(), "sha256");
    let (name, file_bytes) = read_upload(request)?;
    let origin = if expected.is_empty() {
        UploadOrigin::New
    } else {
        UploadOrigin::Checked(&expected)
    };
    save(db, chat, &name, &file_bytes, origin)
}

pub(crate) fn email_input(db: &Database, chat: &str, name: &str, bytes: &[u8]) -> io::Result<String> {
    let digest = format!("{:x}", Sha256::digest(bytes));
    let saved = save(db, chat, &safe_filename(name), bytes, UploadOrigin::Checked(&digest))?;
    saved["path"].as_str().map(str::to_owned).ok_or_else(|| io::Error::other("Upload path missing"))
}

#[derive(Clone, Copy)]
enum UploadOrigin<'a> {
    New,
    Checked(&'a str),
    PastFile(&'a str, &'a str, bool),
}

fn save(
    db: &Database,
    chat: &str,
    name: &str,
    bytes: &[u8],
    origin: UploadOrigin<'_>,
) -> io::Result<Value> {
    save_files(db, chat, &[Upload { name, bytes, origin }]).map(|mut files| files.remove(0))
}

struct Upload<'a> {
    name: &'a str,
    bytes: &'a [u8],
    origin: UploadOrigin<'a>,
}

fn save_files(db: &Database, chat: &str, files: &[Upload<'_>]) -> io::Result<Vec<Value>> {
    if files.iter().any(|file| file.bytes.is_empty() || file.bytes.len() > MAX_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "Attachment must contain 1 byte to 16 MiB",
        ));
    }
    let owned = root(db, chat)?;
    let inputs = owned.join("inputs");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&inputs)
        .or_else(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                Ok(())
            } else {
                Err(error)
            }
        })?;
    browser_client::private(&inputs)?;
    let workspace = if files.iter().any(|file| matches!(file.origin, UploadOrigin::Checked(_)))
        && crate::ui_workspace::existing_root(db, chat)?.is_some()
    {
        Some(crate::ui_workspace::open_for_chat(db, chat)?)
    } else {
        None
    };
    let mut connection = db
        .lock()
        .map_err(|_| io::Error::other("database unavailable"))?;
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    let mut created = Vec::new();
    let saved = (|| {
        let results = files.iter().map(|file|
            save_upload(&tx, chat, &inputs, workspace.as_ref(), file, &mut created)
        ).collect::<io::Result<Vec<_>>>()?;
        tx.commit().map_err(io::Error::other)?;
        Ok(results)
    })();
    if saved.is_err() {
        for file in created {
            let _ = std::fs::remove_file(file);
        }
    }
    saved
}

fn save_upload(
    tx: &rusqlite::Transaction<'_>,
    chat: &str,
    inputs: &Path,
    workspace: Option<&kageha_workspace::task::TaskWorkspace>,
    upload: &Upload<'_>,
    created: &mut Vec<PathBuf>,
) -> io::Result<Value> {
    let Upload { name, bytes, origin } = *upload;
    let hash = format!("{:x}", Sha256::digest(bytes));
    if let UploadOrigin::Checked(expected) = origin {
        if expected != hash {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Attachment hash does not match"));
        }
    }
    if matches!(origin, UploadOrigin::Checked(_)) {
        // The response may be lost after a save. Reuse the checked copy for
        // the same name and content when it can still be placed in the editor.
        let existing: Option<(String, usize)> = tx.query_row(
            "SELECT path,size FROM ui_uploads
             WHERE chat_id=? AND filename=? AND sha256=? AND path LIKE 'inputs/%'
             ORDER BY rowid DESC LIMIT 1",
            params![chat, name, hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(io::Error::other)?;
        if let Some((path, size)) = existing {
            if let Some(stored) = path.strip_prefix("inputs/").filter(|name| !name.contains('/')) {
                let file = inputs.join(stored);
                let source = kageha_workspace::task::InputSource {
                    key: &path, name, fallback: stored, file: &file, sha256: &hash,
                };
                if kageha_workspace::file_snapshot(&file, Some(&hash), &kageha_contracts::execution::Control {
                    cancelled: &std::sync::atomic::AtomicBool::new(false),
                    deadline: None,
                }).is_ok() && workspace.is_none_or(|workspace|
                    workspace.place_input(&source).is_ok_and(|input| input.is_some()))
                {
                    return Ok(upload_result(chat, &path, name, size));
                }
            }
        }
    }
    if let UploadOrigin::PastFile(source_chat, source_path, agent) = origin {
        check_source_scope(tx, chat, source_chat, agent)?;
        let still_indexed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_uploads WHERE chat_id=?1 AND path=?2 AND sha256=?3
                 UNION ALL SELECT 1 FROM ui_legacy_files WHERE chat_id=?1 AND path=?2 AND sha256=?3)",
            params![source_chat, source_path, hash], |row| row.get(0),
        ).map_err(io::Error::other)?;
        if !still_indexed {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Source attachment is unavailable",
            ));
        }
        let existing = tx.query_row(
            "SELECT u.path,u.filename,u.size FROM ui_reused_files r JOIN ui_uploads u
             ON u.chat_id=r.chat_id AND u.path=r.path WHERE r.chat_id=? AND r.sha256=?",
            params![chat, hash],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, usize>(2)?)),
        ).optional().map_err(io::Error::other)?;
        if let Some((path, filename, size)) = existing {
            let valid = path.strip_prefix("inputs/").filter(|name| !name.contains('/')).is_some_and(|name|
                kageha_workspace::file_snapshot(&inputs.join(name), Some(&hash), &kageha_contracts::execution::Control {
                    cancelled: &std::sync::atomic::AtomicBool::new(false),
                    deadline: None,
                }).is_ok());
            if valid {
                return Ok(upload_result(chat, &path, &filename, size));
            }
            tx.execute("DELETE FROM ui_reused_files WHERE chat_id=? AND sha256=?", params![chat, hash])
                .map_err(io::Error::other)?;
        }
    }
    let stored = format!("{}-{}", browser_client::unique_id(), name);
    let relative = format!("inputs/{stored}");
    let destination = inputs.join(stored);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&destination)?;
    created.push(destination);
    file.write_all(bytes)?;
    file.sync_all()?;
    tx.execute(
        "INSERT INTO ui_uploads(chat_id,path,filename,mime,sha256,size) VALUES (?,?,?,?,?,?)",
        params![chat, relative, name, mime(name), hash, bytes.len()],
    ).map_err(io::Error::other)?;
    if let UploadOrigin::PastFile(source_chat, source_path, _) = origin {
        tx.execute(
            "INSERT INTO ui_reused_files VALUES (?,?,?,?,?)",
            params![chat, hash, relative, source_chat, source_path],
        ).map_err(io::Error::other)?;
    }
    Ok(upload_result(chat, &relative, name, bytes.len()))
}

fn upload_result(chat: &str, relative: &str, name: &str, size: usize) -> Value {
    json!({"session_id":chat,"path":relative,"filename":name,
            "bytes":size,"content_type":mime(name),"kind":file_kind(name)})
}

fn file_kind(name: &str) -> &'static str {
    if mime(name).starts_with("image/") {
        "image"
    } else if mime(name).starts_with("video/") {
        "video"
    } else if mime(name).starts_with("audio/") {
        "audio"
    } else {
        "file"
    }
}

pub(crate) fn read_failure(error: io::Error) -> io::Error {
    let (code, summary) = match error.to_string().as_str() {
        "File is not owned by this chat" => (
            "file_attachment_required",
            "Attach the file to this chat before reading it.",
        ),
        "expected a file inside the workspace" | "upload is outside this chat" => (
            "file_outside_workspace",
            "Use an exact path from this chat's workspace inventory or use an authorized attachment source.",
        ),
        "Legacy attachment changed after import" | "upload bytes changed" => (
            "file_changed",
            "The file differs from its saved copy. Attach the current version.",
        ),
        _ if error.kind() == io::ErrorKind::NotFound => (
            "file_missing",
            "The file is missing from this workspace. List the current workspace and use an exact owned path or an authorized attachment source.",
        ),
        "Expected a UTF-8 workspace file" => ("not_utf8",
            "This file is binary. For a generated PDF or Office document, use its registered workspace/outputs/ artifact path."),
        _ => return error,
    };
    io::Error::new(
        error.kind(),
        json!({"error_code":code,"summary":summary,"retryable":false}).to_string(),
    )
}

fn visible(db: &rusqlite::Connection, chat: &str) -> io::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_sessions WHERE id=?1
         AND NOT EXISTS(SELECT 1 FROM ui_internal_sessions WHERE id=?1))",
        [chat],
        |row| row.get(0),
    )
    .map_err(io::Error::other)
}

fn agent_source(db: &rusqlite::Connection, source: &str, project: &Value) -> io::Result<bool> {
    let persona = crate::ui_store::get(db, "session-persona", source).map_err(io::Error::other)?;
    Ok(persona.as_ref().and_then(|p| p["id"].as_str()).unwrap_or("main") == "main"
        && crate::ui_projects::projection(db, source)?["project_id"] == *project)
}

fn check_source_scope(db: &rusqlite::Connection, chat: &str, source: &str, agent: bool) -> io::Result<()> {
    if !visible(db, chat)? || !visible(db, source)? {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Source chat or destination chat is unavailable"));
    }
    if agent && !agent_source(db, source, &crate::ui_projects::projection(db, chat)?["project_id"])? {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "This file is outside the current chat's past-file search scope"));
    }
    Ok(())
}

pub(crate) fn past_files(db: &Database, chat: &str, query: &str, agent: bool) -> io::Result<Value> {
    let result = search_files(db, chat, query, FileSearch { agent, ..FileSearch::default() })?;
    if agent {
        return Ok(agent_file_results(result, chat));
    }
    Ok(result)
}

pub(crate) fn media_references(db: &Database, chat: &str, query: &str, kind: &str) -> io::Result<Value> {
    let result = agent_file_results(search_files(db, chat, query, FileSearch {agent:true, kind:Some(kind), version:None})?, chat);
    #[cfg(feature = "zvec")]
    if kind == "image" && result["files"].as_array().is_some_and(Vec::is_empty) {
        if let Some(recalled) = media_recall::find(db, chat, query) {
            return Ok(recalled);
        }
    }
    Ok(result)
}

// Only a direct instruction to copy a named file authorizes this metadata lookup.
// In particular, extra conditions such as "ask before searching" do not match.
fn requested_past_media(message: &str, question: &str) -> Option<String> {
    static REQUEST: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r#"(?ix)
        \A\s*(?:(?:can|could|would)\s+you\s+)?(?:please\s+)?
        (?:bring\s+in|attach|import|copy|reuse|use)\s+(?:(?:the|my)\s+)?
        (?:(?:video|clip|file|image|photo)\s+(?:named|called)\s+)?
        [`'"“‘]?([\p{L}\p{N}][\p{L}\p{N}_\.\x20()\-]{0,140}\.(?:mov|mp4|m4v|webm|png|jpe?g|gif|webp|heic|heif))[`'"”’]?
        \s+(?:i\s+(?:sent|shared|uploaded)(?:\s+(?:you|here))?\s+(?:earlier|before)
        |from\s+(?:my|our|a|an|another|the)\s+(?:(?:earlier|previous|old|other)\s+)?(?:chat|conversation))
        (?:\s+into\s+this\s+chat)?[.?!]?
        (?:\s+(?:please\s+)?ask(?:\s+me)?\s+(?:first|before\s+(?:bringing|copying|importing|attaching)
        \s+(?:it|the\s+file)(?:\s+into\s+this\s+chat)?)[.?!]?)?\s*\z
        "#).expect("valid named-media request matcher"));
    static SEARCH_ASK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"(?ix)
        \A\s*(?:(?:may|can|could)\s+i|would\s+you\s+like\s+me\s+to)\s+
        (?:search|scan|check|look\s+(?:up|through|in|for))\b.*\b(?:earlier|prior|previous|past|older|other)\s+(?:chats?|conversations?)\b
        ").expect("valid media search permission matcher"));
    if message.len() > 2048 || question.len() > 1024 || !SEARCH_ASK.is_match(question) {
        return None;
    }
    let filename = REQUEST.captures(message)?.get(1)?.as_str();
    let question = question.to_lowercase();
    let filename_lower = filename.to_lowercase();
    let filename_character = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/' | '\\');
    question.match_indices(&filename_lower).any(|(start, name)| {
        !question[..start].chars().next_back().is_some_and(|ch| ch == '.' || filename_character(ch))
            && !question[start + name.len()..].chars().next().is_some_and(filename_character)
            && !question[start + name.len()..].strip_prefix('.').and_then(|suffix| suffix.chars().next()).is_some_and(filename_character)
    }).then(|| filename.to_owned())
}

pub(crate) fn named_media_search_question(db: &Database, chat: &str, turn: &str, question: &str) -> io::Result<Option<Value>> {
    let filename = {
        let connection = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
        let mut statement = connection.prepare("SELECT request_id,message FROM native_chat_turns WHERE chat_id=? AND status='running'")
            .map_err(io::Error::other)?;
        let mut rows = statement.query([chat]).map_err(io::Error::other)?;
        let mut filename = None;
        while let Some(row) = rows.next().map_err(io::Error::other)? {
            let request: String = row.get(0).map_err(io::Error::other)?;
            if crate::webui::turn_id(chat, &request) == turn {
                let message: String = row.get(1).map_err(io::Error::other)?;
                filename = requested_past_media(&message, question);
                break;
            }
        }
        filename
    };
    let Some(filename) = filename else { return Ok(None) };
    let mut metadata = media_references(db, chat, &filename, file_kind(&filename))?;
    let exact = metadata["files"].as_array_mut().expect("media file list");
    exact.retain(|file| file["match"] == "exact_filename");
    if exact.is_empty() {
        metadata["clarification_question"] = json!(format!(
            "I couldn’t find {filename} in the chats I can search. Which chat was it in, or can you attach it here?"
        ));
    }
    Ok(Some(metadata))
}

fn agent_file_results(mut result: Value, chat: &str) -> Value {
    let files = result["files"].as_array_mut().unwrap();
    for file in files.iter_mut() {
        let sources = file["sources"].as_array().unwrap();
        let source = sources.iter().find(|source| source["chat_id"] == chat).unwrap_or(&sources[0]);
        let filename = source["filename"].as_str().unwrap_or("");
        let current = source["chat_id"] == chat;
        let mut summary = json!({
            "filename":filename,"version":source["sha256"],"kind":file_kind(filename),
            "latest_chat":source["title"],"updated_at":source["updated_at"],"match":source["match"],
            "scope":if current {"current"} else {"past"}
        });
        if current {
            summary["path"] = source["path"].clone();
        }
        if let Some(origin) = source.get("origin") {
            summary["origin"] = origin.clone();
        }
        if let Some(caption) = source.get("caption") {
            summary["caption"] = caption.clone();
        }
        *file = summary;
    }
    let exact = files.iter().filter(|file| file["match"] == "exact_filename").take(5).collect::<Vec<_>>();
    let clarification = (exact.len() > 1).then(|| {
        let filename = exact[0]["filename"].as_str().unwrap_or("reference");
        let options = exact.iter().map(|file| {
            let title = file["latest_chat"].as_str().filter(|title| !title.trim().is_empty()).unwrap_or("Earlier chat");
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect::<String>();
            let version = file["version"].as_str().unwrap_or("").chars().take(8).collect::<String>();
            format!("{title} (version {version})")
        }).collect::<Vec<_>>();
        format!("Which version of {filename} should I use? {}", options.join(" or "))
    });
    result["next_step"] = if clarification.is_some() {
        json!("If the owner has not identified the exact chat or version, use clarification_question in one ask_human call so the owner sees the named choices. Wait for the selection before requesting file access.")
    } else if files.is_empty() {
        json!("Try a distinctive topic term or exact filename. If the requested reference still cannot be identified, ask one focused question.")
    } else {
        json!("Use a confirmed current-chat file directly. For earlier chats, pass the exact filenames and versions of the entire needed set to attach_past_files in one call. A title match is a lead. Resolve ambiguous references before requesting access.")
    };
    if let Some(question) = clarification {
        result["clarification_question"] = json!(question);
    }
    result
}

#[derive(Default)]
struct FileSearch<'a> {
    agent: bool,
    kind: Option<&'a str>,
    version: Option<&'a str>,
}

fn media_search_patterns(query: &str) -> Vec<String> {
    let mut words: Vec<_> = query.split(|ch: char| !ch.is_alphanumeric()).filter(|word| {
        word.chars().count() > 1 && !matches!(*word,
            "the" | "and" | "for" | "with" | "this" | "that" | "from" | "into" | "use" |
            "earlier" | "previous" | "already" | "sent" | "reference" | "references" |
            "clip" | "clips" | "video" | "videos" | "photo" | "photos" | "image" | "images" |
            "picture" | "pictures" | "footage" | "file" | "files" |
            "mp4" | "mov" | "m4v" | "webm" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "heif")
    }).collect();
    words.sort_unstable();
    words.dedup();
    words.into_iter().map(|word| format!("*[^a-z0-9]{word}[^a-z0-9]*")).collect()
}

fn search_files(db: &Database, chat: &str, query: &str, options: FileSearch<'_>) -> io::Result<Value> {
    let FileSearch { agent, kind, version } = options;
    let query = query.trim().to_lowercase();
    if query.chars().count() > 256 || (agent && kind.is_none() && query.is_empty()) {
        return Err(io::Error::other("Provide a filename or distinctive search term"));
    }
    let extensions = match kind {
        Some("video") => json!(["mp4","mov","m4v","webm"]),
        Some("image") => json!(["png","jpg","jpeg","gif","webp","heic","heif"]),
        None => json!([]),
        Some(_) => return Err(io::Error::other("Reference kind must be video or image")),
    };
    let media_patterns = kind.map_or_else(Vec::new, |_| media_search_patterns(&query));
    let db = db
        .lock()
        .map_err(|_| io::Error::other("database unavailable"))?;
    if !visible(&db, chat)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Chat is unavailable",
        ));
    }
    let project = crate::ui_projects::projection(&db, chat)?["project_id"].clone();
    let mut stmt = db
        .prepare(
            "WITH files AS (
             SELECT chat_id,path,filename,sha256,mime,size FROM ui_uploads
                WHERE path LIKE 'inputs/%' OR path LIKE 'artifacts/%'
                   OR (?3 AND (path LIKE 'workspace/outputs/%' OR path LIKE 'workspace/artifacts/%'))
             UNION ALL SELECT chat_id,path,NULL,sha256,NULL,NULL FROM ui_legacy_files
                WHERE path LIKE 'inputs/%' OR path LIKE 'artifacts/%'
         ), candidates AS (
             SELECT chat_id,path,filename,sha256,title,updated_at,size,
                CASE WHEN ?4 IS NOT NULL AND path LIKE 'inputs/%' THEN (
                    SELECT json_group_array(message) FROM (
                        SELECT t.message FROM ui_turn_uploads u
                        JOIN native_chat_turns t ON t.chat_id=u.chat_id AND t.request_id=u.request_id
                        JOIN json_each(u.paths) ON value=files.path
                        WHERE u.chat_id=files.chat_id
                        ORDER BY u.rowid DESC
                    )
                ) ELSE '[]' END AS captions
             FROM files JOIN ui_sessions ON id=chat_id
             WHERE ((chat_id<>?1 AND (?4 IS NULL OR ?2<>'')) OR (chat_id=?1 AND ?4 IS NOT NULL))
               AND NOT EXISTS(SELECT 1 FROM ui_internal_sessions WHERE id=chat_id)
               AND (?4 IS NULL OR mime LIKE (?4 || '/%') OR (mime IS NULL AND EXISTS(
                   SELECT 1 FROM json_each(?5) WHERE lower(path) GLOB ('*.' || value))))
               AND (?6 IS NULL OR sha256=?6)
         ), matches AS (
             SELECT *, CASE WHEN ?4 IS NOT NULL AND ?2='' THEN 2
                     WHEN lower(filename)=?2 THEN 5
                     WHEN instr(lower(coalesce(filename,path)),?2)>0
                       OR (?4 IS NOT NULL AND instr(replace(replace(lower(coalesce(filename,path)),'_',' '),'-',' '),?2)>0) THEN 4
                     WHEN ?4 IS NOT NULL AND EXISTS(
                         SELECT 1 FROM json_each(captions) WHERE instr(lower(value),?2)>0
                     ) THEN 3
                     WHEN ?4 IS NOT NULL AND instr(lower(title),?2)>0 THEN 2
                     WHEN ?4 IS NOT NULL AND ?7<>'[]' AND NOT EXISTS(
                         SELECT 1 FROM json_each(?7) AS term
                         WHERE (' ' || lower(coalesce(filename,path) || ' ' || coalesce(title,'')) || ' ') NOT GLOB term.value
                           AND NOT EXISTS(SELECT 1 FROM json_each(captions) AS caption
                               WHERE (' ' || lower(caption.value) || ' ') GLOB term.value)
                     ) THEN 1
                     ELSE 0 END AS relevance
             FROM candidates
         )
         SELECT chat_id,path,filename,sha256,title,updated_at,size,relevance,
             CASE WHEN ?4 IS NULL THEN NULL
                  WHEN path NOT LIKE 'inputs/%' THEN 'saved_output'
                  WHEN EXISTS(SELECT 1 FROM ui_reused_files r WHERE r.chat_id=matches.chat_id AND r.sha256=matches.sha256 AND r.path=matches.path) THEN 'earlier_copy'
                  WHEN captions<>'[]' THEN 'message_attachment'
                  ELSE 'chat_upload' END,
             CASE WHEN ?4 IS NOT NULL AND ?2<>'' THEN (
                 SELECT substr(caption.value,1,240) FROM json_each(captions) AS caption
                 WHERE length(trim(caption.value))>0
                 ORDER BY (instr(lower(caption.value),?2)>0) DESC,
                     (SELECT count(*) FROM json_each(?7) AS term WHERE (' ' || lower(caption.value) || ' ') GLOB term.value) DESC,
                     caption.key LIMIT 1
             ) END
         FROM matches
         WHERE relevance>0
         ORDER BY CASE WHEN ?4 IS NOT NULL AND relevance=5 THEN 2
                       WHEN ?4 IS NOT NULL AND chat_id=?1 AND relevance>=3 THEN 1
                       ELSE 0 END DESC,
             (CASE WHEN ?3 THEN relevance ELSE 0 END) DESC,
             (CASE WHEN relevance=1 THEN (
                 SELECT count(*) FROM json_each(?7) AS term
                 WHERE (' ' || lower(coalesce(filename,path)) || ' ') GLOB term.value
                    OR EXISTS(SELECT 1 FROM json_each(captions) AS caption
                        WHERE (' ' || lower(caption.value) || ' ') GLOB term.value)
             ) ELSE 0 END) DESC,
             (?4 IS NOT NULL AND chat_id=?1) DESC, updated_at DESC,chat_id,path LIMIT 501",
        )
        .map_err(io::Error::other)?;
    let rows = stmt
        .query_map(params![chat, query, agent, kind, extensions.to_string(), version, json!(media_patterns).to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, f64>(5)?,
                row.get::<_, Option<u64>>(6)?,
                row.get::<_, u8>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<String>>(9)?,
            ))
        })
        .map_err(io::Error::other)?;
    let mut groups = Vec::<Value>::new();
    let mut index = std::collections::HashMap::new();
    let mut truncated = false;
    let mut eligible = std::collections::HashMap::new();
    for (offset, row) in rows.enumerate() {
        if offset == 500 {
            truncated = true;
            break;
        }
        let (id, path, filename, hash, title, date, size, relevance, origin, caption) = row.map_err(io::Error::other)?;
        if agent {
            let allowed = match eligible.entry(id.clone()) {
                std::collections::hash_map::Entry::Occupied(value) => *value.get(),
                std::collections::hash_map::Entry::Vacant(entry) => *entry.insert(agent_source(&db, &id, &project)?),
            };
            if !allowed { continue; }
        }
        let filename = filename
            .as_deref()
            .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path));
        let mut source = json!({"chat_id":id,"title":title,"updated_at":date,"path":path,"filename":filename,"sha256":hash});
        if agent {
            source["size"] = json!(size);
            source["match"] = json!(match relevance {
                5 => "exact_filename", 4 => "filename", 3 => "attachment_message", 1 => "media_terms",
                _ if query.is_empty() => "current_chat",
                _ => "chat_title",
            });
            if let Some(origin) = origin { source["origin"] = json!(origin); }
            if let Some(caption) = caption { source["caption"] = json!(caption); }
        }
        if let Some(&position) = index.get(&hash) {
            let group: &mut Value = &mut groups[position];
            group["sources"].as_array_mut().unwrap().push(source);
        } else if groups.len() < 30 {
            index.insert(hash, groups.len());
            groups.push(json!({"filename":filename,"sources":[source]}));
        } else {
            truncated = true;
        }
    }
    Ok(json!({"files":groups,"truncated":truncated}))
}

pub(crate) const MAX_PAST_FILES: usize = 8;
const MAX_PAST_BATCH_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) struct PastFile {
    pub(crate) filename: String,
    pub(crate) version: String,
    sources: Vec<Value>,
}

fn validate_past_file_selection<'a>(selection: &'a Value, control: &Control<'_>) -> io::Result<&'a [Value]> {
    let files = selection.as_array().filter(|files| (1..=MAX_PAST_FILES).contains(&files.len()))
        .ok_or_else(|| io::Error::other(format!("Select one to {MAX_PAST_FILES} exact file versions")))?;
    let mut versions = std::collections::HashSet::new();
    let mut name_chars = 0;
    for file in files {
        control.check()?;
        let filename = file["filename"].as_str().unwrap_or("");
        let version = file["version"].as_str().unwrap_or("");
        let name_len = filename.chars().count();
        if name_len == 0 || name_len > 256 ||
            filename.chars().any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
        {
            return Err(io::Error::other("Use the exact filename returned by find_past_files"));
        }
        if version.len() != 64 || !version.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(io::Error::other("Use the exact version returned by find_past_files"));
        }
        if !versions.insert(version) {
            return Err(io::Error::other("Select each file version only once"));
        }
        name_chars += name_len;
        if name_chars > 900 {
            return Err(io::Error::other("These filenames are too long to list in one approval"));
        }
    }
    Ok(files)
}

/// Check exact native input rows in the destination chat before asking for any copy.
/// Keep the receipt positions aligned with the validated selection, including misses.
pub(crate) fn current_past_file_receipts<'a>(
    db: &Database,
    chat: &str,
    selection: &'a Value,
    control: &Control<'_>,
) -> io::Result<(&'a [Value], Vec<Option<Value>>)> {
    let files = validate_past_file_selection(selection, control)?;
    let matching: Vec<Vec<(String, usize)>> = {
        let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
        if !visible(&connection, chat)? {
            return Err(io::Error::new(io::ErrorKind::NotFound, "Destination chat is unavailable"));
        }
        let mut query = connection.prepare(
            "SELECT path,size FROM ui_uploads WHERE chat_id=? AND filename=? AND sha256=?
             AND path GLOB 'inputs/*' ORDER BY rowid DESC",
        ).map_err(io::Error::other)?;
        files.iter().map(|file| {
            let rows = query.query_map(
                params![chat, file["filename"].as_str(), file["version"].as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).map_err(io::Error::other)?;
            rows.collect::<rusqlite::Result<_>>().map_err(io::Error::other)
        }).collect::<io::Result<_>>()?
    };
    let mut receipts = vec![None; files.len()];
    if matching.iter().all(Vec::is_empty) {
        return Ok((files, receipts));
    }
    let owned = root_path(db, chat)?;
    if browser_client::private(&owned).is_err() {
        return Ok((files, receipts));
    }
    let inputs = owned.canonicalize()?.join("inputs");
    if browser_client::private(&inputs).is_err() || !inputs.is_dir() {
        return Ok((files, receipts));
    }
    let workspace = crate::ui_workspace::existing_root(db, chat).ok().flatten()
        .filter(|root| *root == owned.join("workspace"))
        .and_then(|_| crate::ui_workspace::open_for_chat(db, chat).ok());
    for ((requested, paths), receipt) in files.iter().zip(matching).zip(&mut receipts) {
        let name = requested["filename"].as_str().unwrap();
        let version = requested["version"].as_str().unwrap();
        for (path, size) in paths {
            control.check()?;
            let Some(stored) = path.strip_prefix("inputs/").filter(|name|
                !name.is_empty() && !name.contains('/') && !matches!(*name, "." | "..")) else { continue };
            if !(1..=MAX_BYTES).contains(&size) {
                continue;
            }
            let file = inputs.join(stored);
            if file.canonicalize().ok().as_ref() != Some(&file) {
                continue;
            }
            match kageha_workspace::file_snapshot(&file, Some(version), control) {
                Ok(snapshot) if snapshot.bytes.len() == size => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                _ => continue,
            }
            let mut found = upload_result(chat, &path, name, size);
            if let Some(workspace) = &workspace {
                let source = kageha_workspace::task::InputSource {
                    key: &path, name, fallback: stored, file: &file, sha256: version,
                };
                if let Ok(Some(input)) = workspace.place_input(&source) {
                    found["workspace_path"] = json!(input.path);
                }
            }
            *receipt = Some(found);
            break;
        }
    }
    control.check()?;
    Ok((files, receipts))
}

/// Validate availability and scope without copying or exposing content to the agent.
pub(crate) fn preflight_past_files(db: &Database, chat: &str, selection: &Value,
    control: &Control<'_>) -> io::Result<Vec<PastFile>>
{
    let files = validate_past_file_selection(selection, control)?;
    let mut total_bytes = 0;
    files.iter().map(|file| {
        control.check()?;
        let filename = file["filename"].as_str().unwrap();
        let version = file["version"].as_str().unwrap();
        let candidates = search_files(db, chat, filename, FileSearch {agent:true, kind:None, version:Some(version)})?;
        let sources: Vec<_> = candidates["files"].as_array().unwrap().iter()
            .flat_map(|file| file["sources"].as_array().unwrap())
            .filter(|source| source["filename"] == filename)
            .cloned().collect();
        let file = PastFile {filename:filename.to_owned(), version:version.to_owned(), sources};
        let (_, metadata) = with_past_source(&file, control, |source|
            checked_source(db, chat, source, true).map(|(_, metadata)| metadata))?;
        total_bytes += metadata["bytes"].as_u64().unwrap_or_default();
        if total_bytes > MAX_PAST_BATCH_BYTES {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "The file set exceeds 64 MiB"));
        }
        Ok(file)
    }).collect()
}

/// Revalidate the approved versions and commit every attachment in one transaction.
pub(crate) fn attach_past_files(
    db: &Database, chat: &str, files: &[PastFile], control: &Control<'_>,
) -> io::Result<Vec<Value>> {
    let mut total_bytes = 0;
    let snapshots = files.iter().map(|file| {
        let (source, (name, bytes)) = with_past_source(file, control, |source|
            source_snapshot(db, chat, source, true, control))?;
        total_bytes += bytes.len() as u64;
        if total_bytes > MAX_PAST_BATCH_BYTES {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "The file set exceeds 64 MiB"));
        }
        Ok((source,name,bytes))
    }).collect::<io::Result<Vec<_>>>()?;
    control.check()?;
    let uploads: Vec<_> = snapshots.iter().map(|(source,name,bytes)| Upload {
        name, bytes,
        origin: UploadOrigin::PastFile(source["chat_id"].as_str().unwrap(), source["path"].as_str().unwrap(), true),
    }).collect();
    let mut attachments = save_files(db, chat, &uploads)?;
    if let Ok(placed) = crate::ui_workspace::place_inputs(db, chat) {
        for (attachment, file) in attachments.iter_mut().zip(files) {
            if let Some(input) = placed.iter().find(|input|
                attachment["path"] == input.key && input.sha256 == file.version)
            {
                attachment["workspace_path"] = json!(input.path);
            }
        }
    }
    Ok(attachments)
}

fn with_past_source<'a, T>(
    file: &'a PastFile, control: &Control<'_>, mut read: impl FnMut(&'a Value) -> io::Result<T>,
) -> io::Result<(&'a Value, T)> {
    let mut too_large = false;
    for source in &file.sources {
        control.check()?;
        match read(source) {
            Ok(value) => return Ok((source,value)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(error) if error.kind() == io::ErrorKind::FileTooLarge => too_large = true,
            Err(_) => {}
        }
    }
    if too_large {
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, format!("{} exceeds the 16 MiB import limit", file.filename)));
    }
    Err(io::Error::new(io::ErrorKind::NotFound,
        format!("The selected version of {} is unavailable in this project", file.filename)))
}

fn checked_source(db: &Database, chat: &str, payload: &Value, agent: bool) -> io::Result<(PathBuf, Value)> {
    let source = payload["chat_id"]
        .as_str()
        .filter(|id| *id != chat && server::identifier(id))
        .ok_or_else(|| io::Error::other("Select a source chat"))?;
    let path = payload["path"]
        .as_str()
        .filter(|path| path.starts_with("inputs/") || path.starts_with("artifacts/")
            || (agent && (path.starts_with("workspace/outputs/") || path.starts_with("workspace/artifacts/"))))
        .ok_or_else(|| io::Error::other("Select a source attachment"))?;
    {
        let connection = db
            .lock()
            .map_err(|_| io::Error::other("database unavailable"))?;
        check_source_scope(&connection, chat, source, agent)?;
    }
    if payload["size"].as_u64().is_some_and(|size| size > MAX_BYTES as u64) {
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Attachment exceeds the 16 MiB import limit"));
    }
    let (file, metadata) = pinned(db, source, path).map_err(read_failure)?;
    if payload["sha256"].as_str() != metadata["sha256"].as_str() {
        return Err(io::Error::other(
            "The source version changed. Search again and select the current file.",
        ));
    }
    if !matches!(metadata["bytes"].as_u64(), Some(size) if (1..=MAX_BYTES as u64).contains(&size)) {
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Attachment must contain 1 byte to 16 MiB"));
    }
    Ok((file, metadata))
}

fn source_snapshot(db: &Database, chat: &str, payload: &Value, agent: bool, control: &Control<'_>)
    -> io::Result<(String, Vec<u8>)>
{
    let (file, metadata) = checked_source(db, chat, payload, agent)?;
    let snapshot = kageha_workspace::file_snapshot(&file, metadata["sha256"].as_str(), control)?;
    let name = safe_filename(metadata["filename"].as_str().unwrap_or("attachment"));
    Ok((name, snapshot.bytes))
}

fn reuse(db: &Database, chat: &str, payload: &Value, agent: bool) -> io::Result<Value> {
    let (name, bytes) = source_snapshot(db, chat, payload, agent, &Control {
        cancelled: &std::sync::atomic::AtomicBool::new(false), deadline: None,
    })?;
    save(db, chat, &name, &bytes,
        UploadOrigin::PastFile(payload["chat_id"].as_str().unwrap(), payload["path"].as_str().unwrap(), agent))
}

pub(crate) fn handle(
    mut request: Request,
    db: &Database,
    chat: &str,
    operation: &str,
) -> io::Result<()> {
    if operation == "files/from-past-chats" {
        let result = match *request.method() {
            Method::Get => crate::webui::form_decode(&crate::webui::query(request.url(), "q"))
                .ok_or_else(|| io::Error::other("Invalid filename query"))
                .and_then(|query| past_files(db, chat, &query, false)),
            Method::Post => crate::webui::body(&mut request)
                .and_then(|payload| reuse(db, chat, &payload, false))
                .inspect(|_| crate::ui_workspace::place_new_inputs(db, chat)),
            _ => {
                server::response(
                    request,
                    405,
                    json!({"error":"Use GET to search or POST to attach"}),
                );
                return Ok(());
            }
        };
        match result {
            Ok(value) => server::response(request, 200, value),
            Err(error) => {
                let status = match error.kind() {
                    io::ErrorKind::NotFound => 404,
                    io::ErrorKind::FileTooLarge => 413,
                    _ => 400,
                };
                server::response(request, status, json!({"error":error.to_string()}));
            }
        }
        return Ok(());
    }
    if operation == "upload" && request.method() == &Method::Post {
        match upload(&mut request, db, chat) {
            Ok(value) => {
                // A running turn can read it in `workspace/inputs/` (Requirement 20.1).
                crate::ui_workspace::place_new_inputs(db, chat);
                server::response(request, 200, value)
            }
            Err(error) => server::response(
                request,
                if error.kind() == io::ErrorKind::FileTooLarge {
                    413
                } else {
                    400
                },
                json!({"error":error.to_string()}),
            ),
        }
        return Ok(());
    }
    if let Some(path) = operation.strip_prefix("files/") {
        if request.method() != &Method::Get {
            return Err(io::Error::other("file reads require GET"));
        }
        let (path, metadata) = match pinned(db, chat, path) {
            Ok(file) => file,
            Err(_) => {
                server::response(request, 404, json!({"error":"Upload is unavailable"}));
                return Ok(());
            }
        };
        let expected = crate::webui::query(request.url(), "sha256");
        if !expected.is_empty() {
            let snapshot = (metadata["sha256"].as_str() == Some(expected.as_str())).then(|| {
                kageha_workspace::file_snapshot(&path, Some(&expected), &Control {
                    cancelled: &std::sync::atomic::AtomicBool::new(false), deadline: None,
                })
            }).and_then(Result::ok);
            let Some(snapshot) = snapshot else {
                server::response(request, 409, json!({"error":"This saved file version is unavailable"}));
                return Ok(());
            };
            let content_type = metadata["content_type"].as_str().unwrap_or("application/octet-stream");
            let response = Response::from_data(snapshot.bytes)
                .with_header(Header::from_bytes("Content-Type", content_type).unwrap())
                .with_header(Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap())
                .with_header(Header::from_bytes("Content-Security-Policy", "sandbox").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "private, no-store").unwrap());
            let _ = request.respond(response);
            return Ok(());
        }
        let response = Response::from_file(std::fs::File::open(path)?)
            .with_header(
                Header::from_bytes("Content-Type", metadata["content_type"].as_str().unwrap())
                    .unwrap(),
            )
            .with_header(Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap());
        let _ = request.respond(response);
        return Ok(());
    }
    Err(io::Error::other("unsupported upload operation"))
}

fn multipart_file(body: &[u8], boundary: &str) -> io::Result<(String, Vec<u8>)> {
    let opening = format!("--{boundary}\r\n");
    let delimiter = format!("\r\n--{boundary}");
    if !body.starts_with(opening.as_bytes()) {
        return Err(io::Error::other("Invalid multipart opening"));
    }
    let mut at = opening.len();
    let mut file = None;
    for _ in 0..16 {
        let end = find(&body[at..], b"\r\n\r\n")
            .filter(|n| *n < 8192)
            .ok_or_else(|| io::Error::other("Invalid multipart headers"))?
            + at;
        let headers = std::str::from_utf8(&body[at..end]).map_err(io::Error::other)?;
        let disposition = headers
            .lines()
            .find(|h| h.to_ascii_lowercase().starts_with("content-disposition:"))
            .ok_or_else(|| io::Error::other("Multipart disposition missing"))?;
        let start = end + 4;
        let stop = find(&body[start..], delimiter.as_bytes())
            .ok_or_else(|| io::Error::other("Incomplete multipart file"))?
            + start;
        if let Some(name) = value(disposition, "filename") {
            if file.is_some() {
                return Err(io::Error::other("Upload one file per request"));
            }
            file = Some((name, body[start..stop].to_vec()));
        } else if stop - start > 4096 {
            return Err(io::Error::other("Multipart field exceeds limit"));
        }
        at = stop + delimiter.len();
        if body[at..].starts_with(b"--") {
            let tail = &body[at + 2..];
            if !tail.is_empty() && tail != b"\r\n" {
                return Err(io::Error::other("Invalid multipart trailer"));
            }
            return file.ok_or_else(|| io::Error::other("Multipart file missing"));
        }
        if !body[at..].starts_with(b"\r\n") {
            return Err(io::Error::other("Invalid multipart boundary"));
        }
        at += 2;
    }
    Err(io::Error::other("Too many multipart fields"))
}
#[cfg(test)]
mod multipart_tests {
    use super::*;

    fn control() -> Control<'static> {
        static CANCELLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        Control { cancelled: &CANCELLED, deadline: None }
    }

    fn attach_past_file(db: &Database, chat: &str, filename: &str, version: &str) -> io::Result<Value> {
        let files = preflight_past_files(db, chat, &json!([{"filename":filename,"version":version}]), &control())?;
        attach_past_files(db, chat, &files, &control()).map(|mut files| files.remove(0))
    }

    #[test]
    fn checked_uploads_retry_safely_and_restore_a_released_editor_input() {
        use crate::audited_session_tests::Fixture;

        let chat = "saved-image-input";
        let fixture = Fixture::for_chat(chat);
        let workspace = crate::ui_workspace::open_for_chat(&fixture.db, chat).unwrap();
        let bytes = b"Saved artwork";
        let hash = format!("{:x}", Sha256::digest(bytes));
        let checked = UploadOrigin::Checked(&hash);
        let upload = || save(&fixture.db, chat, "artwork.png", bytes, checked).unwrap();
        assert!(save(&fixture.db, chat, "artwork.png", b"incorrect", checked).is_err());
        let first = std::thread::scope(|scope| {
            let simultaneous = scope.spawn(upload);
            let first = upload();
            assert_eq!(simultaneous.join().unwrap(), first);
            first
        });
        assert_eq!(upload(), first);
        let other = save(&fixture.db, chat, "other.png", bytes, checked).unwrap();
        assert_ne!(other["path"], first["path"]);
        workspace.write("inputs/artwork.png", b"editor scratch").unwrap();
        let restored = upload();
        assert_ne!(restored["path"], first["path"]);
        assert_eq!(upload(), restored);
        let inputs = crate::ui_workspace::place_inputs(&fixture.db, chat).unwrap();
        let key = restored["path"].as_str().unwrap();
        let source = inputs.iter().find(|input| input.key == key).unwrap();
        assert_eq!(std::fs::read(workspace.root().join(&source.path)).unwrap(), bytes);
        assert_eq!(std::fs::read(workspace.root().join("inputs/artwork.png")).unwrap(), b"editor scratch");
    }

    fn past_file_db(directory: &Path) -> Database {
        let db = crate::agent_host::DatabaseState::open(
            rusqlite::Connection::open(directory.join("chats.sqlite")).unwrap(),
        )
        .unwrap();
        {
            let connection = db.lock().unwrap();
            initialize(&connection).unwrap();
            crate::ui_legacy::initialize(&connection).unwrap();
            crate::native_media::initialize(&connection).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE ui_sessions(id TEXT PRIMARY KEY,title TEXT,created_at REAL,updated_at REAL);
                 CREATE TABLE native_chat_turns(chat_id TEXT,request_id TEXT,message TEXT,PRIMARY KEY(chat_id,request_id));
                 INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES
                 ('source','Source',1,2),('other','Other',1,3),('target','Target',1,4),
                 ('hidden','Hidden',1,5);
                 INSERT INTO ui_internal_sessions(id) VALUES ('hidden');",
                )
                .unwrap();
        }
        db
    }

    #[test]
    fn browser_upload_pins_workspace_inputs_and_registered_outputs() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let workspace = crate::ui_workspace::open_for_chat(&db, "target").unwrap();
        let upload = save(&db, "target", "resume.pdf", b"the original", UploadOrigin::New).unwrap();
        crate::ui_workspace::place_inputs(&db, "target").unwrap();
        let key = upload["path"].as_str().unwrap();
        let original = pinned_for_browser(&db, "target", key).unwrap();
        assert_eq!(pinned_for_browser(&db, "target", "inputs/resume.pdf").unwrap(), original);
        assert_eq!(pinned_for_browser(&db, "target", "workspace/inputs/resume.pdf").unwrap(), original);
        assert!(pinned_for_browser(&db, "other", key).is_err());

        let change = workspace.write("outputs/tailored.pdf", b"the tailored version").unwrap();
        assert!(pinned_for_browser(&db, "target", "outputs/tailored.pdf").is_err());
        crate::ui_workspace::register_changes(&db, "target", "turn", &[change]).unwrap();
        let (_, artifact) = pinned_for_browser(&db, "target", "outputs/tailored.pdf").unwrap();
        assert_eq!(artifact["path"], "workspace/outputs/tailored.pdf");
        assert!(pinned_for_browser(&db, "target", "../outputs/tailored.pdf").is_err());

        std::fs::write(workspace.root().join("inputs/resume.pdf"), b"changed without registration").unwrap();
        let error = pinned_for_browser(&db, "target", "inputs/resume.pdf").unwrap_err();
        assert_eq!(serde_json::from_str::<Value>(&error.to_string()).unwrap()["error_code"], "file_changed");
        assert_eq!(pinned_for_browser(&db, "target", key).unwrap(), original);
    }

    #[test]
    fn exact_current_inputs_reuse_verified_bytes_in_selection_order() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let workspace = crate::ui_workspace::open_for_chat(&db, "target").unwrap();
        let tin = b"the exact current tin";
        let tin_hash = format!("{:x}", Sha256::digest(tin));
        let remote_hash = format!("{:x}", Sha256::digest(b"only in the earlier chat"));
        let upload = save(&db, "target", "tin.png", tin, UploadOrigin::New).unwrap();
        save(&db, "source", "whisk.png", b"only in the earlier chat", UploadOrigin::New).unwrap();
        let selection = json!([
            {"filename":"whisk.png","version":remote_hash},
            {"filename":"tin.png","version":tin_hash},
        ]);
        let (validated, found) = current_past_file_receipts(&db, "target", &selection, &control()).unwrap();
        assert_eq!(validated, selection.as_array().unwrap());
        assert_eq!(found[0], None);
        let mut expected = upload.clone();
        expected["workspace_path"] = json!("inputs/tin.png");
        assert_eq!(found[1], Some(expected));
        assert_eq!(std::fs::read(workspace.root().join("inputs/tin.png")).unwrap(), tin);
        let different_name = json!([{"filename":"different.png","version":tin_hash}]);
        assert_eq!(current_past_file_receipts(&db, "target", &different_name, &control()).unwrap().1, [None]);
        let duplicate = json!([selection[1].clone(), selection[1].clone()]);
        assert!(current_past_file_receipts(&db, "target", &duplicate, &control()).is_err());
        assert_eq!(db.lock().unwrap().query_row("SELECT count(*) FROM ui_reused_files", [],
            |row| row.get::<_, i64>(0)).unwrap(), 0);
        let path = root(&db, "target").unwrap().join(upload["path"].as_str().unwrap());
        std::fs::write(&path, b"the altered evidence").unwrap();
        assert_eq!(current_past_file_receipts(&db, "target", &selection, &control()).unwrap().1, [None, None]);
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(workspace.root().join("inputs/tin.png"), &path).unwrap();
        assert_eq!(current_past_file_receipts(&db, "target", &selection, &control()).unwrap().1, [None, None]);
    }

    #[test]
    fn past_file_reuse_preserves_scope_versions_and_content() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let original = save(&db, "source", "resume.txt", b"first", UploadOrigin::New).unwrap();
        let duplicate = save(&db, "other", "resume.txt", b"first", UploadOrigin::New).unwrap();
        let changed = save(&db, "other", "resume.txt", b"second", UploadOrigin::New).unwrap();
        let hidden = save(&db, "hidden", "resume.txt", b"hidden", UploadOrigin::New).unwrap();
        let found = past_files(&db, "target", "resume", false).unwrap();
        assert_eq!(found["files"].as_array().unwrap().len(), 2);
        assert!(found["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["sources"].as_array().unwrap().len() == 2));
        let matches = past_files(&db, "target", "resume", true).unwrap();
        let versions = matches["files"].as_array().unwrap();
        assert_eq!(versions.len(), 2);
        assert!(versions.iter().all(|v| v["sources"].is_null() && v["version"].as_str().unwrap().len() == 64));
        let version = format!("{:x}", Sha256::digest(b"first"));
        let matching = versions.iter().find(|v| v["version"] == version).unwrap();
        // The most recent source disappeared after indexing. Reuse the
        // identical checked copy, without substituting the other version.
        let (missing, _) = pinned(&db, "other", duplicate["path"].as_str().unwrap()).unwrap();
        std::fs::remove_file(missing).unwrap();
        let attached_by_agent = attach_past_file(&db, "target", matching["filename"].as_str().unwrap(), &version).unwrap();
        assert_eq!(attach_past_file(&db, "target", "resume.txt", &version).unwrap(), attached_by_agent);
        assert!(attach_past_file(&db, "target", "resume.txt", &format!("{:x}", Sha256::digest(b"hidden"))).is_err());
        assert!(attach_past_file(&db, "target", "resume.txt", "../source").is_err());
        let path = original["path"].as_str().unwrap();
        assert!(pinned(&db, "target", path).is_err());
        assert!(reuse(
            &db,
            "target",
            &json!({"chat_id":"hidden","path":hidden["path"]}), false
        )
        .is_err());
        let selection = json!({"chat_id":"source","path":path,"sha256":format!("{:x}", Sha256::digest(b"first"))});
        let attached = reuse(&db, "target", &selection, false).unwrap();
        assert_eq!(reuse(&db, "target", &selection, false).unwrap(), attached);
        let (copy, _) = pinned(&db, "target", attached["path"].as_str().unwrap()).unwrap();
        let (source, _) = pinned(&db, "source", path).unwrap();
        assert_ne!(copy, source);
        assert_eq!(std::fs::read(&source).unwrap(), b"first");
        assert_eq!(std::fs::read(&copy).unwrap(), b"first");
        let (modified, _) = pinned(&db, "other", changed["path"].as_str().unwrap()).unwrap();
        let selection = json!({"chat_id":"other","path":changed["path"],"sha256":format!("{:x}", Sha256::digest(b"second"))});
        std::fs::write(&modified, b"edited").unwrap();
        assert!(reuse(&db, "target", &selection, false).is_err());
        std::fs::remove_file(modified).unwrap();
        assert!(reuse(&db, "target", &selection, false).is_err());
        {
            let connection = db.lock().unwrap();
            crate::ui_store::put(&connection, "session-persona", "other", json!({"id":"specialist"})).unwrap();
            crate::ui_projects::assign(&connection, "source", "Other project").unwrap();
        }
        assert!(past_files(&db, "target", "resume", true).unwrap()["files"].as_array().unwrap().is_empty());
        assert!(attach_past_file(&db, "target", "resume.txt", &version).is_err());

    }

    #[test]
    fn media_recall_distinguishes_a_video_caption_from_newer_slides() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let clip = save(&db, "source", "IMG_1430.mov", b"bowl reference", UploadOrigin::New).unwrap();
        save(&db, "source", "IMG_1431.mov", b"unrelated", UploadOrigin::New).unwrap();
        save(&db, "other", "matcha-bowl-slides.png", b"carousel", UploadOrigin::New).unwrap();
        save(&db, "hidden", "matcha-bowl.mp4", b"internal video", UploadOrigin::New).unwrap();
        {
            let conn = db.lock().unwrap();
            conn.execute("INSERT INTO native_chat_turns VALUES ('source','ref','Reuse this matcha bowl earlier clip')", []).unwrap();
            conn.execute("INSERT INTO ui_turn_uploads VALUES ('source','ref',?)", [json!([clip["path"]]).to_string()]).unwrap();
        }
        let found = media_references(&db, "target", "matcha bowl", "video").unwrap();
        let refs = found["files"].as_array().unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0]["filename"], "IMG_1430.mov");
        assert_eq!(refs[0]["match"], "attachment_message");
        assert_eq!(refs[0]["scope"], "past");
        assert!(refs[0].get("path").is_none());
        let current = save(&db, "target", "current-clip.mp4", b"current video", UploadOrigin::New).unwrap();
        let listed = media_references(&db, "target", "", "video").unwrap();
        assert_eq!(listed["files"].as_array().unwrap().len(), 1);
        assert_eq!(listed["files"][0]["path"], current["path"]);
        assert_eq!(listed["files"][0]["scope"], "current");
    }

    #[test]
    fn named_media_metadata_needs_the_current_owner_request_and_exact_permission_question() {
        const REQUEST: &str = "Bring in the reference.mov I sent earlier. Ask first.";
        const QUESTION: &str = "May I search your earlier chats for the video named reference.mov and request access to bring it into this chat?";
        assert_eq!(requested_past_media(REQUEST, QUESTION).as_deref(), Some("reference.mov"));
        assert_eq!(requested_past_media("Could you attach the video called “Board Review.mov” from my previous conversation? Please ask before copying it.",
            "Can I look through prior conversations for Board Review.mov?").as_deref(), Some("Board Review.mov"));
        assert!(requested_past_media("Bring in reference.mov I sent earlier. Ask before searching.", QUESTION).is_none());
        assert!(requested_past_media("Bring in reference.mov I sent earlier. Ask before doing anything.", QUESTION).is_none());
        assert!(requested_past_media("Here is an example: Bring in reference.mov I sent earlier. Ask first.", QUESTION).is_none());
        assert!(requested_past_media(REQUEST, "May I copy reference.mov from your earlier chats?").is_none());
        assert!(requested_past_media(REQUEST, "May I search your earlier chats for wrong-reference.mov?").is_none());
        assert!(requested_past_media(REQUEST, "May I search your earlier chats for preview.reference.mov?").is_none());
        assert!(requested_past_media(REQUEST, "May I search your earlier chats for reference.mov.png?").is_none());

        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        db.lock().unwrap().execute_batch("ALTER TABLE native_chat_turns ADD COLUMN status TEXT;").unwrap();
        db.lock().unwrap().execute("INSERT INTO native_chat_turns VALUES ('target','one',?,'running')", [REQUEST]).unwrap();
        let turn = crate::webui::turn_id("target", "one");
        assert!(named_media_search_question(&db, "target", "unrelated-turn", QUESTION).unwrap().is_none());
        let missing = named_media_search_question(&db, "target", &turn, QUESTION).unwrap().unwrap();
        assert!(missing["files"].as_array().unwrap().is_empty());
        assert!(missing["clarification_question"].as_str().unwrap().contains("couldn’t find reference.mov"));

        save(&db, "source", "reference.mov", b"authorized lookup has no copied bytes", UploadOrigin::New).unwrap();
        let unique = named_media_search_question(&db, "target", &turn, QUESTION).unwrap().unwrap();
        assert_eq!(unique["files"][0]["latest_chat"], "Source");
        assert!(unique["files"][0].get("path").is_none());
        assert!(unique.get("clarification_question").is_none());
        save(&db, "other", "reference.mov", b"different attachment version", UploadOrigin::New).unwrap();
        let ambiguous = named_media_search_question(&db, "target", &turn, QUESTION).unwrap().unwrap();
        let question = ambiguous["clarification_question"].as_str().unwrap();
        assert!(question.contains("Source") && question.contains("Other"));
        let copies: u32 = db.lock().unwrap().query_row("SELECT count(*) FROM ui_reused_files WHERE chat_id='target'", [], |row| row.get(0)).unwrap();
        assert_eq!(copies, 0);
    }

    #[test]
    fn media_recall_prioritizes_an_active_attachment_over_a_past_partial_filename() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let current = save(&db, "target", "preview.png", b"approved preview", UploadOrigin::New).unwrap();
        save(&db, "source", "ivory-bowl.png", b"older reference", UploadOrigin::New).unwrap();
        let prior_version = format!("{:x}", Sha256::digest(b"older reference"));
        {
            let conn = db.lock().unwrap();
            conn.execute("INSERT INTO native_chat_turns VALUES ('target','ref','This is the approved ivory bowl preview. Old ivory-bowl.png differs.')", []).unwrap();
            conn.execute("INSERT INTO ui_turn_uploads VALUES ('target','ref',?)", [json!([current["path"]]).to_string()]).unwrap();
        }
        let found = media_references(&db, "target", "ivory bowl", "image").unwrap();
        assert_eq!(found["files"][0]["scope"], "current");
        assert_eq!(found["files"][0]["match"], "attachment_message");
        assert_eq!(found["files"][0]["path"], current["path"]);
        assert_eq!(found["files"][1]["scope"], "past");
        assert_eq!(found["files"][1]["version"], prior_version);
        let exact = media_references(&db, "target", "ivory-bowl.png", "image").unwrap();
        assert_eq!(exact["files"][0]["match"], "exact_filename");
        assert_eq!(exact["files"][0]["version"], prior_version);
    }

    #[test]
    fn media_recall_matches_the_owners_motion_and_packaging_descriptions() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let clip = save(&db, "source", "IMG_2334.mov", b"bowl motion", UploadOrigin::New).unwrap();
        save(&db, "source", "IMG_2335.mov", b"second angle", UploadOrigin::New).unwrap();
        save(&db, "other", "signature-tin.png", b"ceremonial tin", UploadOrigin::New).unwrap();
        save(&db, "other", "signature-martini.png", b"different subject", UploadOrigin::New).unwrap();
        save(&db, "target", "matcha-slide-01.png", b"newer carousel", UploadOrigin::New).unwrap();
        {
            let conn = db.lock().unwrap();
            conn.execute_batch("UPDATE ui_sessions SET title='Matcha bowl video' WHERE id='source';
                UPDATE ui_sessions SET title='Packaging reference' WHERE id='other';
                UPDATE ui_sessions SET title='Newer matcha carousel' WHERE id='target';
                INSERT INTO native_chat_turns VALUES ('source','motion','This overhead bowl clip is the motion reference.');").unwrap();
            conn.execute("INSERT INTO ui_turn_uploads VALUES ('source','motion',?)", [json!([clip["path"]]).to_string()]).unwrap();
        }
        let motion = media_references(&db, "target", "matcha bowl clip", "video").unwrap();
        assert_eq!(motion["files"][0]["filename"], "IMG_2334.mov");
        assert_eq!(motion["files"][0]["caption"], "This overhead bowl clip is the motion reference.");
        assert_eq!(motion["files"][0]["match"], "media_terms");
        assert_eq!(motion["files"][0]["origin"], "message_attachment");
        assert!(motion["files"][0].get("path").is_none());
        let mixed_fields = media_references(&db, "target", "matcha bowl motion reference", "video").unwrap();
        assert_eq!(mixed_fields["files"].as_array().unwrap().len(), 1);
        assert_eq!(mixed_fields["files"][0]["filename"], "IMG_2334.mov");
        let packaging = media_references(&db, "target", "signature tin photo", "image").unwrap();
        assert_eq!(packaging["files"].as_array().unwrap().len(), 1);
        assert_eq!(packaging["files"][0]["filename"], "signature-tin.png");
        assert_eq!(packaging["files"][0]["origin"], "chat_upload");
        assert!(media_references(&db, "target", "photo", "image").unwrap()["files"].as_array().unwrap().is_empty());
    }

    #[test]
    fn media_recall_exposes_both_exact_versions_of_an_ambiguous_filename() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let overhead = save(&db, "source", "reference.mov", b"overhead green", UploadOrigin::New).unwrap();
        save(&db, "other", "reference.mov", b"side pink", UploadOrigin::New).unwrap();
        save(&db, "hidden", "reference.mov", b"private internal", UploadOrigin::New).unwrap();
        {
            let conn = db.lock().unwrap();
            conn.execute_batch("UPDATE ui_sessions SET title='Overhead shoot' WHERE id='source';
                UPDATE ui_sessions SET title='Side shoot' WHERE id='other';
                INSERT INTO native_chat_turns VALUES ('source','overhead','Overhead with green backdrop.');").unwrap();
            conn.execute("INSERT INTO ui_turn_uploads VALUES ('source','overhead',?)", [json!([overhead["path"]]).to_string()]).unwrap();
        }
        let lookup = media_references(&db, "target", "reference.mov", "video").unwrap();
        let matches = lookup["files"].as_array().unwrap();
        assert_eq!(matches.len(), 2);
        let clarification = lookup["clarification_question"].as_str().unwrap();
        assert!(clarification.contains("Overhead shoot") && clarification.contains("Side shoot"));
        assert!(matches.iter().all(|item| item["match"] == "exact_filename" && item.get("path").is_none()));
        let overhead = matches.iter().find(|item| item["latest_chat"] == "Overhead shoot").unwrap();
        let side = matches.iter().find(|item| item["latest_chat"] == "Side shoot").unwrap();
        assert_eq!(overhead["caption"], "Overhead with green backdrop.");
        assert_ne!(overhead["version"], side["version"]);
    }

    #[test]
    fn import_is_atomic_after_source_changes_or_a_database_failure() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let workspace = crate::ui_workspace::open_for_chat(&db, "source").unwrap();
        let output = workspace.write("artifacts/video/bowl-motion.mp4", b"clip").unwrap();
        crate::ui_workspace::register_changes(&db, "source", "turn", &[output]).unwrap();
        let image = save(&db, "other", "signature-tin.png", b"official", UploadOrigin::New).unwrap();
        save(&db, "other", "signature-tin.png", b"other version", UploadOrigin::New).unwrap();
        let media = media_references(&db, "target", "bowl motion", "video").unwrap();
        assert_eq!(media["files"][0]["origin"], "saved_output");
        let selection = json!([
            {"filename":"bowl-motion.mp4","version":media["files"][0]["version"]},
            {"filename":"signature-tin.png","version":format!("{:x}", Sha256::digest(b"official"))}
        ]);
        let files = preflight_past_files(&db, "target", &selection, &control()).unwrap();
        let (image_path, _) = pinned(&db, "other", image["path"].as_str().unwrap()).unwrap();
        std::fs::remove_file(&image_path).unwrap();
        assert!(preflight_past_files(&db, "target", &selection, &control()).is_err());
        assert!(attach_past_files(&db, "target", &files, &control()).is_err());
        let rows = || db.lock().unwrap().query_row("SELECT count(*) FROM ui_reused_files WHERE chat_id='target'",
            [], |row| row.get::<_,u32>(0)).unwrap();
        assert_eq!(rows(), 0);
        std::fs::write(&image_path, b"official").unwrap();
        db.lock().unwrap().execute_batch(
            "CREATE TRIGGER reject_upload BEFORE INSERT ON ui_uploads
             WHEN NEW.chat_id='target' AND NEW.filename='signature-tin.png'
             BEGIN SELECT RAISE(ABORT,'fixture import failure'); END;"
        ).unwrap();
        assert!(attach_past_files(&db, "target", &files, &control()).is_err());
        assert_eq!(rows(), 0);
        assert_eq!(std::fs::read_dir(root(&db, "target").unwrap().join("inputs")).unwrap().count(), 0);
        db.lock().unwrap().execute_batch("DROP TRIGGER reject_upload").unwrap();
        let attachments = attach_past_files(&db, "target", &files, &control()).unwrap();
        assert_eq!(attachments.len(), 2);
        for (asset, expected) in attachments.iter().zip([b"clip".as_slice(), b"official"]) {
            let (copy, _) = pinned(&db, "target", asset["path"].as_str().unwrap()).unwrap();
            assert_eq!(std::fs::read(copy).unwrap(), expected);
            assert!(asset["workspace_path"].as_str().is_some());
        }
        assert_eq!(attach_past_files(&db, "target", &files, &control()).unwrap(), attachments);
        assert_eq!(rows(), 2);
        let current = media_references(&db, "target", "", "video").unwrap();
        assert_eq!(current["files"][0]["origin"], "earlier_copy");
    }

    #[test]
    fn one_backend_approval_covers_a_validated_file_set() {
        use crate::audited_session_tests::{Fixture, CHAT, REQUEST};
        use crate::native_chat::ToolHost;
        use kageha_contracts::policy::PermissionProfile;
        use std::time::{Duration, Instant};

        let fixture = Fixture::new();
        {
            let conn = fixture.db.lock().unwrap();
            conn.execute("INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES ('source','Reference',0,0)", []).unwrap();
            conn.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,'Use both references','running')", [CHAT, REQUEST]).unwrap();
            crate::ui_approvals::owned(&conn).unwrap().set_profile(CHAT, PermissionProfile::Ask).unwrap();
        }
        let files = [("bowl.mov", b"clip".as_slice()),("tin.png", b"photo")].map(|(filename,bytes)| {
            save(&fixture.db, "source", filename, bytes, UploadOrigin::New).unwrap();
            json!({"filename":filename,"version":format!("{:x}", Sha256::digest(bytes))})
        });
        let tools = fixture.tools(json!({"id":"main"}));
        let mut wrong = files.clone();
        wrong[1]["version"] = json!("0".repeat(64));
        let invalid = json!({"id":"invalid-reference-batch","name":"attach_past_files","arguments":{"files":wrong}});
        assert!(tools.invoke(&invalid).is_err());
        assert!(fixture.events("approval_required").is_empty());
        let call = json!({"id":"reference-batch","name":"attach_past_files","arguments":{"files":files}});
        let deadline = Instant::now() + Duration::from_secs(5);
        std::thread::scope(|scope| {
            let result = scope.spawn(|| tools.invoke_with_search(&call, &Control {
                deadline: Some(deadline), ..control()
            }, None));
            let pending = loop {
                // The journal row can become visible before the prompt is published.
                // Wait for the same prompt a user sees before answering it.
                if let Some(prompt) = fixture.events("approval_required").first() {
                    let pending = crate::ui_approvals::pending(&fixture.db.lock().unwrap(), CHAT)
                        .unwrap().expect("Published file-set approval is pending");
                    assert_eq!(pending["approval_id"], prompt["payload"]["approval_id"]);
                    break pending;
                }
                assert!(!result.is_finished() && Instant::now() < deadline, "Expected one approval prompt for the file set");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(pending["action"], "attach_past_files");
            assert_eq!(pending["risk_class"], "host_files");
            assert_eq!(pending["detail"], "Copy these files from earlier chats into this chat\n- bowl.mov\n- tin.png");
            let approved = crate::ui_approvals::decide(&fixture.db, &json!({
                "approval_id":pending["approval_id"],"approved":true,"scope":"full"
            })).unwrap();
            assert_eq!(approved["approved"], true);
            assert_eq!(approved["scope"], "once");
            let output: Value = serde_json::from_str(&result.join().unwrap().unwrap()).unwrap();
            assert_eq!(output["files"].as_array().unwrap().len(), 2);
        });
        assert_eq!(fixture.events("approval_required").len(), 1);
    }

    #[test]
    fn fields_do_not_enter_the_file() {
        let body=b"--b\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nen\r\n--b\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"clip.wav\"\r\n\r\nWAV\r\n--b--\r\n";
        assert_eq!(
            multipart_file(body, "b").unwrap(),
            ("clip.wav".into(), b"WAV".to_vec())
        );
        assert!(multipart_file(&body[..body.len() - 5], "b").is_err());
    }
}
