use crate::{ui_uploads, webui::Database};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::io;

fn receipt(db: &Database, chat: &str, tool: &str, digest: &str, path: Option<&str>)
    -> io::Result<Option<(String, String, Value)>>
{
    // The server writes tool cards. File contents and model-written outcome descriptions
    // cannot provide a receipt. Guard nested JSON because old previews can be truncated.
    let db = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let saved = db.query_row(r#"
        SELECT turn_id, json_extract(payload,'$.id'), preview FROM (
            SELECT turn_id, sequence, payload,
                CASE WHEN json_valid(json_extract(payload,'$.result_preview'))
                      THEN json_extract(payload,'$.result_preview') ELSE '{}' END AS preview
            FROM ui_events WHERE chat_id=?1 AND event='tool_card'
                AND json_extract(payload,'$.name')=?2 AND json_extract(payload,'$.status')='done'
        ) WHERE json_extract(preview,'$.sha256')=?3
            AND (?4 IS NULL OR json_extract(preview,'$.path')=?4)
        ORDER BY sequence DESC LIMIT 1"#,
        params![chat, tool, digest, path],
        |row| Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?, row.get::<_,String>(2)?)),
    ).optional().map_err(io::Error::other)?;
    saved.map(|(turn, call, raw)| Ok((turn, call, serde_json::from_str(&raw)?))).transpose()
}

pub(crate) fn source(db: &Database, chat: &str, path: &str, digest: &str) -> io::Result<Option<Value>> {
    if let Some((_, _, saved)) = receipt(db, chat, "retrieve_storefront_image", digest, Some(path))? {
        let page = saved["provenance"]["product_page"].as_str().and_then(|value| url::Url::parse(value).ok());
        if let Some(page) = page.filter(|page| page.scheme() == "https" && page.username().is_empty()
            && page.password().is_none() && page.host_str().is_some()) {
            if saved["provenance"]["sha256"] == digest {
                return Ok(Some(json!({"kind":"official_storefront","path":path,"sha256":digest,"product_page":page.as_str()})));
            }
        }
    }
    // The gateway separately checks that an upload was received from this owner for
    // this edit. The native input location alone does not establish who supplied it.
    Ok(path.starts_with("inputs/").then(|| json!({"kind":"registered_upload","path":path,"sha256":digest})))
}

pub(crate) fn rendered_cutout(db: &Database, chat: &str, turn: &str, path: &str, digest: &str)
    -> io::Result<Option<Value>>
{
    Ok(receipt(db, chat, "place_image", digest, Some(path))?
        .filter(|(origin, _, result)| origin == turn && result["cutout"]["version"] == 1)
        .map(|(_, _, result)| result["cutout"].clone()))
}

fn legacy_arguments(db: &Database, turn: &str, call: &str) -> io::Result<Option<Value>> {
    let db = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
    let raw: Option<String> = db.query_row(
        "SELECT messages FROM ui_turn_checkpoints WHERE turn_id=? AND length(messages)<=8388608",
        [turn], |row| row.get(0),
    ).optional().map_err(io::Error::other)?;
    let Some(raw) = raw else { return Ok(None) };
    let parsed: Vec<Value> = serde_json::from_str(&raw)?;
    Ok(parsed.iter().flat_map(|message| message["tool_calls"].as_array().into_iter().flatten())
        .find(|tool| tool["id"] == call && tool["name"] == "place_image")
        .map(|tool| tool["arguments"].clone()))
}

pub(crate) fn previous_placement(db: &Database, chat: &str, digest: &str) -> io::Result<Option<Value>> {
    let Some((turn, call, saved)) = receipt(db, chat, "place_image", digest, None)? else {
        return Ok(None);
    };
    let modern = &saved["cutout"];
    let (area, photo, clean) = if modern["version"] == 1 {
        (modern["area"].clone(), modern["source"]["path"].clone(), modern["clean_base"].clone())
    } else {
        let Some(args) = legacy_arguments(db, &turn, &call)? else { return Ok(None) };
        (json!([args["x"], args["y"], args["width"], args["height"]]), args["photo"].clone(), args["base"].clone())
    };
    let Some(bounds) = area.as_array().filter(|bounds| bounds.len() == 4 && bounds.iter().all(|n| n.as_u64().is_some())) else {
        return Ok(None);
    };
    if bounds[2] == 0 || bounds[3] == 0 { return Ok(None); }
    let photo_info = photo.as_str().and_then(|path| ui_uploads::pinned(db, chat, path).ok());
    let photo_digest = photo_info.as_ref().and_then(|(_, meta)| meta["sha256"].as_str());
    let photo_source = match (photo.as_str(), photo_digest) {
        (Some(path), Some(sha)) => source(db, chat, path, sha)?,
        _ => None,
    };
    let clean_info = clean.as_str().and_then(|path| ui_uploads::pinned(db, chat, path).ok());
    let clean_digest = clean_info.as_ref().and_then(|(_, meta)| meta["sha256"].as_str());
    let photo_size = photo_info.and_then(|(path, _)| image::image_dimensions(path).ok());
    Ok(Some(json!({"area":area,"photo":photo_source.as_ref().map(|src| &src["path"]),
        "photo_sha256":photo_source.as_ref().map(|src| &src["sha256"]),
        "clean_base":clean_info.as_ref().and_then(|_| clean.as_str()),"clean_sha256":clean_digest,"photo_size":photo_size})))
}
