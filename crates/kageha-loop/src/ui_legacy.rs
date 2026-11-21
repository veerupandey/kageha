//! Storage and readback for imported conversations and their attachments.
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{io, path::PathBuf};
pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS ui_legacy_messages(chat_id TEXT NOT NULL,ordinal INTEGER NOT NULL,record TEXT NOT NULL,PRIMARY KEY(chat_id,ordinal));
 CREATE TABLE IF NOT EXISTS ui_legacy_imports(source TEXT PRIMARY KEY,chat_id TEXT NOT NULL,records INTEGER NOT NULL);
 CREATE TABLE IF NOT EXISTS ui_legacy_files(chat_id TEXT NOT NULL,path TEXT NOT NULL,source TEXT NOT NULL,sha256 TEXT NOT NULL,PRIMARY KEY(chat_id,path));")
}
pub(crate) fn records(db: &Connection, chat: &str) -> rusqlite::Result<Vec<Value>> {
    let mut q =
        db.prepare("SELECT record FROM ui_legacy_messages WHERE chat_id=? ORDER BY ordinal")?;
    let rows = q
        .query_map([chat], |r| r.get::<_, String>(0))?
        .map(|r| r.map(|text| serde_json::from_str(&text).unwrap_or(json!({}))))
        .collect();
    rows
}

pub(crate) fn pinned_file(
    db: &crate::webui::Database,
    chat: &str,
    path: &str,
) -> io::Result<(PathBuf, Value)> {
    use rusqlite::OptionalExtension;
    let record: Option<(String, String)> = db
        .lock()
        .map_err(|_| io::Error::other("database unavailable"))?
        .query_row(
            "SELECT source,sha256 FROM ui_legacy_files WHERE chat_id=? AND path=?",
            params![chat, path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(io::Error::other)?;
    let (source, hash) =
        record.ok_or_else(|| io::Error::other("File is not owned by this chat"))?;
    let source = PathBuf::from(source);
    let metadata = std::fs::symlink_metadata(&source)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > 16 * 1024 * 1024
    {
        return Err(io::Error::other("Legacy attachment is unavailable"));
    }
    let snapshot = kageha_workspace::file_snapshot(
        &source,
        Some(&hash),
        &kageha_core::contracts::execution::Control {
            cancelled: &std::sync::atomic::AtomicBool::new(false),
            deadline: None,
        },
    )
    .map_err(|_| io::Error::other("Legacy attachment changed after import"))?;
    let bytes = snapshot.bytes;
    let name = source.file_name().unwrap().to_string_lossy();
    Ok((
        source.clone(),
        json!({"path":path,"filename":name,"sha256":hash,"bytes":bytes.len(),"content_type":crate::ui_uploads::mime(&name)}),
    ))
}
