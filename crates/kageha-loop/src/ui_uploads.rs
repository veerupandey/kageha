//! Chat-owned upload storage using the existing multipart upload contract.
use crate::{browser_client, server, webui::Database};
use kageha_core::contracts::execution::Control;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use crate::http::{Header, Method, Request, Response};

pub(crate) use kageha_workspace::ATTACHMENT_LIMIT as MAX_BYTES;
static NEVER_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const NO_CANCEL: Control<'static> = Control { cancelled: &NEVER_CANCEL, deadline: None };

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
    let connection = lock_db(db)?;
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

fn lock_db(db: &Database) -> io::Result<std::sync::MutexGuard<'_, rusqlite::Connection>> {
    db.lock().map_err(|_| io::Error::other("database unavailable"))
}

fn attach_file_headers(mut resp: Response, content_type: &str, sandbox: bool) -> Response {
    resp.add_header(Header::from_bytes("Content-Type", content_type).unwrap());
    resp.add_header(Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap());
    if sandbox {
        resp.add_header(Header::from_bytes("Content-Security-Policy", "sandbox").unwrap());
    }
    resp
}

fn find(bytes: &[u8], pattern: &[u8]) -> Option<usize> {
    bytes
        .windows(pattern.len())
        .position(|window| window == pattern)
}

const MIME_TYPES: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
    ("avif", "image/avif"),
    ("ico", "image/x-icon"),
    ("pdf", "application/pdf"),
    ("txt md markdown log rs py ts tsx jsx toml yaml yml sh bash zsh sql ini cfg conf go java c cpp h rb swift", "text/plain; charset=utf-8"),
    ("html htm", "text/html; charset=utf-8"),
    ("css", "text/css; charset=utf-8"),
    ("js mjs cjs", "application/javascript"),
    ("csv", "text/csv; charset=utf-8"),
    ("json map", "application/json"),
    ("xml", "application/xml"),
    ("wasm", "application/wasm"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("ttf", "font/ttf"),
    ("otf", "font/otf"),
    ("glb", "model/gltf-binary"),
    ("gltf", "model/gltf+json"),
    ("zip", "application/zip"),
    ("gz tgz", "application/gzip"),
    ("tar", "application/x-tar"),
    ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
    ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
    ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("mov", "video/quicktime"),
    ("mp4 m4v", "video/mp4"),
    ("webm", "video/webm"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("aac", "audio/aac"),
    ("flac", "audio/flac"),
    ("aif aiff", "audio/aiff"),
    ("caf", "audio/x-caf"),
    ("amr", "audio/amr"),
    ("ogg opus", "audio/ogg"),
    ("wav", "audio/wav"),
];

pub(crate) fn mime(name: &str) -> &'static str {
    let extension = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    MIME_TYPES.iter().find_map(|(aliases, mime)|
        aliases.split_whitespace().any(|alias| alias == extension).then_some(*mime)
    ).unwrap_or("application/octet-stream")
}

pub(crate) fn pinned(db: &Database, chat: &str, path: &str) -> io::Result<(PathBuf, Value)> {
    let owned = root(db, chat)?;
    let query_record = |candidate: &str| -> io::Result<Option<(String, String, String)>> {
        lock_db(db)?
            .query_row(
                "SELECT sha256,filename,mime FROM ui_uploads WHERE chat_id=? AND path=?",
                params![chat, candidate],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
            )
            .optional()
            .map_err(io::Error::other)
    };
    let (resolved_path, record) = match query_record(path)? {
        Some(record) => (path.to_owned(), record),
        None if !path.starts_with(WORKSPACE_PREFIX) && !path.starts_with('/') && !path.contains("..") => {
            let prefixed = format!("{WORKSPACE_PREFIX}{path}");
            let Some(record) = query_record(&prefixed)? else {
                return crate::ui_legacy::pinned_file(db, chat, path);
            };
            (prefixed, record)
        }
        None => return crate::ui_legacy::pinned_file(db, chat, path),
    };
    let (base, relative, reported, limit) = if let Some(rel) = resolved_path.strip_prefix(WORKSPACE_PREFIX) {
        // A delegated worker's workspace is not under its chat root (`ui_workspace`),
        // and workspace artifacts have no upload size cap (Requirement 3.6).
        let root = crate::ui_workspace::existing_root(db, chat)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "upload file is unavailable"))?;
        (root.canonicalize()?, rel, resolved_path.as_str(), None)
    } else {
        (owned, path, path, Some(MAX_BYTES as u64))
    };
    let source = base.join(relative);
    let info = std::fs::symlink_metadata(&source)?;
    if !info.is_file() || info.file_type().is_symlink() {
        return Err(io::Error::other("upload file is unavailable"));
    }
    if limit.is_some_and(|max| info.len() > max) {
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Attachment exceeds 64 MiB"));
    }
    let canonical = source.canonicalize()?;
    if !canonical.starts_with(&base) {
        return Err(io::Error::other("upload is outside this chat"));
    }
    let size = verify_file_sha256(&canonical, limit, &record.0, &NO_CANCEL)?;
    Ok((
        canonical,
        json!({"path":reported,"sha256":record.0,"filename":record.1,"content_type":record.2,"bytes":size}),
    ))
}

/// Chat-root relative prefix of Task_Workspace artifacts (see `ui_workspace`).
const WORKSPACE_PREFIX: &str = "workspace/";

/// Streams a regular file through SHA-256 without buffering it in memory, checking
/// file identity before and after to detect concurrent modification.
fn verify_file_sha256(
    canonical: &Path,
    max_bytes: Option<u64>,
    expected_sha256: &str,
    control: &Control<'_>,
) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    control.check()?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(canonical)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(io::Error::other("upload file is unavailable"));
    }
    if max_bytes.is_some_and(|max| before.len() > max) {
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Attachment exceeds 64 MiB"));
    }
    let (mut hasher, mut buffer, mut size) = (Sha256::new(), vec![0; 64 * 1024], 0u64);
    loop {
        control.check()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if max_bytes.is_some_and(|max| size > max) {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Attachment exceeds 64 MiB"));
        }
        hasher.update(&buffer[..n]);
    }
    let after = file.metadata()?;
    let id = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec());
    if id(&before) != id(&after) || size != after.len() || format!("{:x}", hasher.finalize()) != expected_sha256 {
        return Err(io::Error::other("upload bytes changed"));
    }
    control.check()?;
    Ok(size)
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
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Upload exceeds 64 MiB"));
    }
    let (name, file_bytes) = multipart_file(&body, &boundary)?;
    let name = safe_filename(&name);
    if file_bytes.is_empty() || file_bytes.len() > MAX_BYTES {
        return Err(io::Error::other("Upload must contain 1 byte to 64 MiB"));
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
    save_input(db, chat, name, bytes)?["path"].as_str().map(str::to_owned).ok_or_else(|| io::Error::other("Upload path missing"))
}

pub(crate) fn save_input(db: &Database, chat: &str, name: &str, bytes: &[u8]) -> io::Result<Value> {
    let digest = format!("{:x}", Sha256::digest(bytes));
    save(db, chat, &safe_filename(name), bytes, UploadOrigin::Checked(&digest))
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
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Attachment must contain 1 byte to 64 MiB"));
    }
    let owned = root(db, chat)?;
    let inputs = owned.join("inputs");
    if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(&inputs) {
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(e);
        }
    }
    browser_client::private(&inputs)?;
    let workspace = if files.iter().any(|file| matches!(file.origin, UploadOrigin::Checked(_)))
        && crate::ui_workspace::existing_root(db, chat)?.is_some()
    {
        Some(crate::ui_workspace::open_for_chat(db, chat)?)
    } else {
        None
    };
    let mut connection = lock_db(db)?;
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

fn saved_input_matches(inputs: &Path, path: &str, hash: &str) -> Option<PathBuf> {
    let stored = path.strip_prefix("inputs/").filter(|name| !name.contains('/'))?;
    let file = inputs.join(stored);
    verify_file_sha256(&file, Some(MAX_BYTES as u64), hash, &NO_CANCEL).ok().map(|_| file)
}

fn respond_upload(request: Request, result: io::Result<Value>, missing_status: u16) -> io::Result<()> {
    crate::ui_channel_handoff::respond(request, result.map_err(|error| {
        let status = match error.kind() {
            io::ErrorKind::NotFound => missing_status,
            io::ErrorKind::FileTooLarge => 413,
            _ => 400,
        };
        (status, error.to_string())
    }))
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
            if let Some(file) = saved_input_matches(inputs, &path, &hash) {
                let source = kageha_workspace::task::InputSource {
                    key: &path, name, fallback: path.strip_prefix("inputs/").unwrap(), file: &file, sha256: &hash,
                };
                if workspace.is_none_or(|workspace|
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
            if saved_input_matches(inputs, &path, &hash).is_some() {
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
    match mime(name).split_once('/').map(|(k, _)| k) {
        Some(k @ ("image" | "video" | "audio")) => k,
        _ => "file",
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
    let db = lock_db(db)?;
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
        let connection = lock_db(db)?;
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
            match verify_file_sha256(&file, Some(MAX_BYTES as u64), version, control) {
                Ok(verified) if verified == size as u64 => {}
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
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, format!("{} exceeds the 64 MiB import limit", file.filename)));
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
        let connection = lock_db(db)?;
        check_source_scope(&connection, chat, source, agent)?;
    }
    if payload["size"].as_u64().is_some_and(|size| size > MAX_BYTES as u64) {
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Attachment exceeds the 64 MiB import limit"));
    }
    let (file, metadata) = pinned(db, source, path).map_err(read_failure)?;
    if payload["sha256"].as_str() != metadata["sha256"].as_str() {
        return Err(io::Error::other(
            "The source version changed. Search again and select the current file.",
        ));
    }
    if !matches!(metadata["bytes"].as_u64(), Some(size) if (1..=MAX_BYTES as u64).contains(&size)) {
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "Attachment must contain 1 byte to 64 MiB"));
    }
    Ok((file, metadata))
}

fn source_snapshot(db: &Database, chat: &str, payload: &Value, agent: bool, control: &Control<'_>)
    -> io::Result<(String, Vec<u8>)>
{
    let (file, metadata) = checked_source(db, chat, payload, agent)?;
    let snapshot = kageha_workspace::attachment_snapshot(&file, metadata["sha256"].as_str(), control)?;
    let name = safe_filename(metadata["filename"].as_str().unwrap_or("attachment"));
    Ok((name, snapshot.bytes))
}

fn reuse(db: &Database, chat: &str, payload: &Value, agent: bool) -> io::Result<Value> {
    let (name, bytes) = source_snapshot(db, chat, payload, agent, &NO_CANCEL)?;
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
        return respond_upload(request, result, 404);
    }
    if operation == "upload" {
        if request.method() != &Method::Post {
            server::response(request, 405, json!({"error":"Uploads require POST"}));
            return Ok(());
        }
        let result = upload(&mut request, db, chat).inspect(|_| {
            // A running turn can read it in `workspace/inputs/` (Requirement 20.1).
            crate::ui_workspace::place_new_inputs(db, chat);
        });
        return respond_upload(request, result, 400);
    }
    if let Some(path) = operation.strip_prefix("files/") {
        let is_head = request.method() == &Method::Head;
        if request.method() != &Method::Get && !is_head {
            server::response(request, 405, json!({"error":"File reads require GET or HEAD"}));
            return Ok(());
        }
        let (path, metadata) = match pinned(db, chat, path) {
            Ok(file) => file,
            Err(_) => {
                server::response(request, 404, json!({"error":"Upload is unavailable"}));
                return Ok(());
            }
        };
        let content_type = metadata["content_type"].as_str().unwrap_or("application/octet-stream");
        let active_content = content_type.starts_with("text/html") || content_type == "image/svg+xml";
        if is_head {
            let _ = request.respond(attach_file_headers(
                Response::from_data(Vec::new()).with_status_code(200),
                content_type,
                active_content,
            ));
            return Ok(());
        }
        let expected = crate::webui::query(request.url(), "sha256");
        if !expected.is_empty() {
            let snapshot = (metadata["sha256"].as_str() == Some(expected.as_str()))
                .then(|| kageha_workspace::attachment_snapshot(&path, Some(&expected), &NO_CANCEL))
                .and_then(Result::ok);
            let Some(snapshot) = snapshot else {
                server::response(request, 409, json!({"error":"This saved file version is unavailable"}));
                return Ok(());
            };
            let response = attach_file_headers(Response::from_data(snapshot.bytes), content_type, true)
                .with_header(Header::from_bytes("Cache-Control", "private, no-store").unwrap());
            let _ = request.respond(response);
            return Ok(());
        }
        let range_header = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Range"))
            .map(|h| h.value.as_str().to_owned());
        let mut file = std::fs::File::open(&path)?;
        let total = file.metadata()?.len();
        if let Some((start, end)) = range_header.as_deref().and_then(|raw| parse_byte_range(raw, total)) {
            use std::io::Seek;
            let len = end - start + 1;
            file.seek(io::SeekFrom::Start(start))?;
            let mut buf = Vec::with_capacity((len as usize).min(8 * 1024 * 1024));
            file.take(len).read_to_end(&mut buf)?;
            let response = attach_file_headers(Response::from_data(buf).with_status_code(206), content_type, active_content)
                .with_header(Header::from_bytes("Accept-Ranges", "bytes").unwrap())
                .with_header(Header::from_bytes("Content-Range", format!("bytes {start}-{end}/{total}")).unwrap());
            let _ = request.respond(response);
            return Ok(());
        }
        let response = attach_file_headers(Response::from_file(file), content_type, active_content)
            .with_header(Header::from_bytes("Accept-Ranges", "bytes").unwrap());
        let _ = request.respond(response);
        return Ok(());
    }
    server::response(request, 404, json!({"error":"Unknown upload operation; select a file path"}));
    Ok(())
}

fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let (start, end) = if start_s.is_empty() {
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        (total.saturating_sub(suffix), total - 1)
    } else {
        let start: u64 = start_s.trim().parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if end_s.trim().is_empty() {
            total - 1
        } else {
            end_s.trim().parse::<u64>().ok()?.min(total - 1)
        };
        if end < start {
            return None;
        }
        (start, end)
    };
    Some((start, end))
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
    fn mime_aliases_and_byte_ranges_keep_their_existing_contract() {
        for (aliases, expected) in MIME_TYPES {
            for extension in aliases.split_whitespace() {
                assert_eq!(mime(&format!("file.{extension}")), *expected);
                assert_eq!(mime(&format!("file.{}", extension.to_uppercase())), *expected);
            }
        }
        assert_eq!(mime("file.marKdown"), "text/plain; charset=utf-8");
        assert_eq!(mime("unknown"), "application/octet-stream");
        for (header, total, expected) in [
            ("bytes=1-3", 10, Some((1,3))), ("bytes=8-", 10, Some((8,9))),
            ("bytes=-3", 10, Some((7,9))), ("bytes=0-99", 10, Some((0,9))),
            ("bytes=10-", 10, None), ("bytes=3-1", 10, None), ("bytes=0-1", 0, None),
        ] {
            assert_eq!(parse_byte_range(header, total), expected, "{header}");
        }
        assert_eq!(MAX_BYTES, 64 * 1024 * 1024);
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
            crate::ui_workspace::initialize(&connection).unwrap();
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
        use kageha_core::contracts::policy::PermissionProfile;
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
    fn pinned_resolves_workspace_relative_and_prefixed_paths_while_rejecting_escapes() {
        let directory = tempfile::tempdir().unwrap();
        let db = past_file_db(directory.path());
        let workspace = crate::ui_workspace::open_for_chat(&db, "source").unwrap();
        let output = workspace.write("outputs/chart.png", b"png").unwrap();
        crate::ui_workspace::register_changes(&db, "source", "turn", &[output]).unwrap();

        let (canonical_full, meta_full) = pinned(&db, "source", "workspace/outputs/chart.png").unwrap();
        let (canonical_rel, meta_rel) = pinned(&db, "source", "outputs/chart.png").unwrap();
        assert_eq!(canonical_full, canonical_rel);
        assert_eq!(meta_full["path"], "workspace/outputs/chart.png");
        assert_eq!(meta_rel["path"], "workspace/outputs/chart.png");
        assert!(pinned(&db, "source", "../outputs/chart.png").is_err());
        assert!(pinned(&db, "source", "outputs/missing.png").is_err());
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

    #[test]
    fn uploads_between_16_and_64_mib_pin_retry_and_reuse_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let db = past_file_db(dir.path());
        let bytes = vec![0x42u8; kageha_workspace::DOCUMENT_LIMIT + 1024 * 1024];
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let saved = save(&db, "source", "Birthday-Garden.mov", &bytes, UploadOrigin::Checked(&digest)).unwrap();
        assert_eq!(save(&db, "source", "Birthday-Garden.mov", &bytes, UploadOrigin::Checked(&digest)).unwrap()["path"], saved["path"]);
        let (canonical, meta) = pinned(&db, "source", saved["path"].as_str().unwrap()).unwrap();
        assert_eq!((meta["bytes"].as_u64(), meta["sha256"].as_str()), (Some(bytes.len() as u64), Some(digest.as_str())));
        let (_, receipts) = current_past_file_receipts(&db, "source", &json!([{"filename":"Birthday-Garden.mov","version":digest}]), &control()).unwrap();
        assert_eq!(receipts[0].as_ref().unwrap()["path"], saved["path"]);
        let copied = attach_past_file(&db, "target", "Birthday-Garden.mov", &digest).unwrap();
        assert_eq!(pinned(&db, "target", copied["path"].as_str().unwrap()).unwrap().1["bytes"], bytes.len());
        let mut changed = bytes;
        changed[0] ^= 1;
        std::fs::write(&canonical, changed).unwrap();
        assert!(pinned(&db, "source", saved["path"].as_str().unwrap()).is_err());
    }
}
