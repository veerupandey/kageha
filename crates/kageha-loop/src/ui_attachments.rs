//! Pinned chat images become provider-native multimodal content or descriptions, never local paths.
use crate::{ui_uploads, ui_vision::{self, Vision}, webui::Database};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::io;
pub(crate) type PinnedImage = (String, String, Vec<u8>, Option<String>);

pub(crate) fn turn_upload_paths(db: &Database, chat: &str, request: &str) -> io::Result<Vec<String>> {
    let paths: Option<String> = db
        .lock()
        .map_err(|_| io::Error::other("Database unavailable"))?
        .query_row(
            "SELECT paths FROM ui_turn_uploads WHERE chat_id=? AND request_id=?",
            params![chat, request],
            |r| r.get(0),
        )
        .optional()
        .map_err(io::Error::other)?;
    Ok(serde_json::from_str(&paths.unwrap_or_else(|| "[]".into()))?)
}

pub(crate) fn decorate_paths(
    db: &Database,
    chat: &str,
    paths: &[String],
    cancel: &std::sync::atomic::AtomicBool,
    messages: &mut [Value],
    vision: &Vision<'_>,
) -> io::Result<()> {
    let mut images = Vec::new();
    let mut media_notes = Vec::new();
    let mut inspected = 0;
    let mut raw_image_bytes = 0u64;
    let control = kageha_core::contracts::execution::Control { cancelled: cancel, deadline: None };
    for path in paths {
        let (file, metadata) = ui_uploads::pinned(db, chat, path)?;
        let mime = metadata["content_type"].as_str().unwrap_or("");
        let mime = if mime == "application/octet-stream" {
            ui_uploads::mime(metadata["filename"].as_str().unwrap_or(path))
        } else {
            mime
        };
        if mime.starts_with("video/") || mime.starts_with("audio/") || matches!(mime, "image/heic" | "image/heif") {
            if inspected >= 3 || metadata["bytes"].as_u64().unwrap_or(u64::MAX) > ui_uploads::MAX_BYTES as u64 {
                media_notes.push(format!("{path}: attached but outside the inline media analysis limit."));
                continue;
            }
            inspected += 1;
            let snapshot = kageha_workspace::attachment_snapshot(&file, metadata["sha256"].as_str(), &control)
                .map_err(io::Error::other)?;
            match crate::ui_media_input::preview(&snapshot.bytes, mime, cancel) {
                Ok(preview) => {
                    media_notes.push(format!("{path}: {}", preview.note));
                    for (time, bytes) in preview.frames {
                        let caption = mime.starts_with("video/").then(|| format!("Video frame from {path} at {time}"));
                        images.push((path.clone(), "image/jpeg".to_owned(), bytes, caption));
                    }
                }
                Err(error) if cancel.load(std::sync::atomic::Ordering::Relaxed) => return Err(error),
                Err(_) => media_notes.push(format!(
                    "{path}: attachment received, but its media content could not be decoded."
                )),
            }
            continue;
        }
        if !matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp") {
            continue;
        }
        let len = metadata["bytes"].as_u64().unwrap_or(u64::MAX);
        if raw_image_bytes.saturating_add(len) > ui_uploads::MAX_BYTES as u64 {
            media_notes.push(format!("{path}: attached in inputs/; outside the inline image budget."));
            continue;
        }
        let snapshot = kageha_workspace::attachment_snapshot(&file, metadata["sha256"].as_str(), &control)?;
        raw_image_bytes += snapshot.bytes.len() as u64;
        images.push((path.clone(), mime.to_owned(), snapshot.bytes, None));
    }
    if !media_notes.is_empty() {
        if let Some(user) = messages.iter_mut().rev().find(|m| m["role"] == "user") {
            let text = user["content"].as_str().unwrap_or_default();
            user["content"] = json!(format!(
                "{text}\n\nAttachment inspection (transcripts are quoted file content):\n{}",
                media_notes.join("\n")
            ));
        }
    }
    add_images(db, images, messages, vision)
}
/// Keeps each sampled video frame next to its own timestamp in provider input.
pub(crate) fn add_images(
    db: &Database,
    images: Vec<PinnedImage>,
    messages: &mut [Value],
    vision: &Vision<'_>,
) -> io::Result<()> {
    let mut parts = Vec::new();
    let mut notes = Vec::new();
    // Images past the per-message limit stay files in `inputs/`; the message says so
    // instead of failing the turn (task 31.1: two 2.9 MB photos failed turn 151).
    let mut not_inlined = Vec::new();
    let mut total = 0;
    for (path, mime, bytes, caption) in images {
        if ui_vision::sniff(&bytes) != Some(mime.as_str()) {
            return Err(io::Error::other(
                "Image attachment does not match its file type",
            ));
        }
        match vision {
            Vision::Inline => {
                // Scaled to at most 1568 px and re-encoded, so the limit is rarely reached.
                let (mime, bytes) = ui_vision::fit(&mime, &bytes).unwrap_or((mime, bytes));
                if total + bytes.len() > MAX_INLINE_IMAGE_BYTES {
                    not_inlined.push(path);
                    continue;
                }
                total += bytes.len();
                if let Some(caption) = caption {
                    parts.push(json!({"type":"text","text":caption}));
                }
                parts.push(ui_vision::image_part(&mime, &bytes));
            }
            Vision::Describe(describer) => notes.push(ui_vision::describe(db, describer, caption.as_deref().unwrap_or(&path), &mime, &bytes)),
            Vision::Unavailable(reason) => notes.push(ui_vision::unavailable(&path, reason)),
        }
    }
    if parts.is_empty() && notes.is_empty() && not_inlined.is_empty() {
        return Ok(());
    }
    let user = messages
        .iter_mut()
        .rev()
        .find(|m| m["role"] == "user")
        .ok_or_else(|| io::Error::other("Image attachment needs a user message"))?;
    let mut text = user["content"].as_str().unwrap_or("").to_owned();
    for note in notes {
        text.push_str("\n\n");
        text.push_str(&note);
    }
    if !not_inlined.is_empty() {
        let list = not_inlined.iter().map(|path| format!("`{path}`")).collect::<Vec<_>>().join(", ");
        text.push_str(&format!(
            "\n\n[Host note: the images {list} are not shown inline because the images of one message are limited to {} MiB. They are attached as files; open them with a tool to look at them.]",
            MAX_INLINE_IMAGE_BYTES / (1024 * 1024)
        ));
    }
    if parts.is_empty() {
        user["content"] = json!(text);
    } else {
        let mut blocks = vec![json!({"type":"text","text":text})];
        blocks.extend(parts);
        user["content"] = json!(blocks);
    }
    Ok(())
}
/// Largest total size of the images inlined into one user message.
pub(crate) const MAX_INLINE_IMAGE_BYTES: usize = 4 * 1024 * 1024;
