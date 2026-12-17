//! Agent canvas: a bento board of typed blocks the agent pins in the right panel.
//!
//! The `canvas` tool validates every block strictly (closed key sets, bounded
//! sizes, safe URLs) and stores one board per chat in `ui_canvas_boards`. After
//! each mutation it emits a small `canvas_card` event ({op, version, changed,
//! focus}); the WebUI fetches the stored board when the version is newer, so the
//! event log never holds board contents. The model receives only a receipt (ids,
//! counts, per-block rejection reasons); block contents are never echoed back.
use crate::webui;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_BLOCKS_PER_CALL: usize = 50;
const MAX_BOARD_BLOCKS: usize = 200;
const MAX_BOARD_BYTES: usize = 4 * 1024 * 1024;
const MAX_INLINE_BLOCKS: usize = 6;
const MAX_INLINE_BYTES: usize = 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_LOCAL_IMAGE_PATH_BYTES: usize = 512;
/// Declared html block actions; the action route accepts nothing else.
const MAX_HTML_ACTIONS: usize = 12;
const MAX_HTML_ASSETS: usize = 12;
const MAX_ACTION_PAYLOAD_BYTES: usize = 4096;
/// Per-chat canvas action rate: one a second and twenty a minute.
const ACTION_MIN_GAP: Duration = Duration::from_secs(1);
const ACTION_WINDOW: Duration = Duration::from_secs(60);
const ACTION_WINDOW_LIMIT: usize = 20;
const ACTIONS: &[&str] = &["set", "upsert", "patch", "remove", "clear", "focus"];
const SURFACES: &[&str] = &["panel", "inline"];
const PANEL_SIZES: &[&str] = &["compact", "default", "wide", "fullscreen"];
const LAYOUT_MODES: &[&str] = &["bento", "stack", "grid", "stage"];
const BLOCK_KEYS: &[&str] = &[
    "id", "type", "title", "subtitle", "size", "aspect", "priority", "group", "tone", "emphasis", "icon", "placement", "data",
];
const PLACEMENT_KEYS: &[&str] = &["col", "row", "colSpan", "rowSpan", "x", "y", "w", "h", "z"];
const SIZES: &[&str] = &["xs", "sm", "md", "lg", "xl", "full"];
const ASPECTS: &[&str] = &["auto", "square", "wide", "tall", "16:9", "4:3"];
const TONES: &[&str] = &["neutral", "accent", "success", "warning", "danger"];
const EMPHASES: &[&str] = &["hero", "normal", "subtle"];
const ICONS: &[&str] = &["chart", "table", "list", "note", "link", "check", "alert", "clock", "star", "user", "globe", "code"];
pub(crate) const BLOCK_TYPES: &[&str] = &[
    "markdown", "kpi", "table", "chart", "image", "code", "callout", "actions", "html", "controls",
];
// Retained for stored boards and patches from older clients.
const LEGACY_BLOCK_TYPES: &[&str] = &["list", "steps", "timeline", "kv", "link-card", "svg"];

pub(crate) const DESCRIPTION: &str = "Live-generate interactive UI components, sketches/SVG/Canvas diagrams, charts, KPIs, tables, forms, and custom HTML/JS widgets in Kageha's right Canvas panel or inline (`surface`: panel|inline, layouts: bento/stack/grid/stage). Works in both chat and Live sessions.";

type Rejection = (String, String);

/// The tool's JSON-schema properties.
pub(crate) fn properties() -> Value {
    let id = json!({"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"});
    json!({
        "action":{"type":"string","enum":ACTIONS},
        "surface":{"type":"string","enum":SURFACES},
        "panel":{"type":"object","additionalProperties":false,"properties":{"open":{"type":"boolean"},"size":{"type":"string","enum":PANEL_SIZES}}},
        "title":{"type":"string","maxLength":120},
        "branch":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,40}$","description":"Optional parallel branch name (e.g. option-a, option-b) for side-by-side comparison."},
        "layout":{"type":"object","additionalProperties":false,"properties":{
            "mode":{"type":"string","enum":LAYOUT_MODES},"gap":{"type":"string","enum":["sm","md","lg"]},"density":{"type":"string","enum":["comfortable","compact"]}
        }},
        "blocks":{"type":"array","maxItems":MAX_BLOCKS_PER_CALL,
            "items":{"type":"object","properties":{
                "id":id,"type":{"type":"string","enum":BLOCK_TYPES},
                "title":{"type":"string","maxLength":120},"subtitle":{"type":"string","maxLength":200},
                "size":{"type":"string","enum":SIZES},"aspect":{"type":"string","enum":ASPECTS},
                "priority":{"type":"integer","minimum":-1000,"maximum":1000},"group":{"type":"string","maxLength":40},
                "tone":{"type":"string","enum":TONES},"emphasis":{"type":"string","enum":EMPHASES},"icon":{"type":"string","enum":ICONS},
                "placement":{"type":"object","additionalProperties":false,"properties":{
                    "col":{"type":"integer","minimum":1,"maximum":12},"row":{"type":"integer","minimum":1,"maximum":200},
                    "colSpan":{"type":"integer","minimum":1,"maximum":12},"rowSpan":{"type":"integer","minimum":1,"maximum":12}
                }},
                "data":{"type":"object","description":"markdown{text}|kpi{label,value,delta?,trend?,sparkline?}|table{columns,rows,maxRows?}|chart{kind,series,xLabel?,yLabel?}|image{src,alt,fit?}|code{language,text}|callout{text,tone?}|actions{buttons}|controls{actionId,submitLabel?,fields}|html{html,height?,maxHeight?,autoHeight?,actions?,assets?}"}
            },"required":["id"]}},
        "ids":{"type":"array","maxItems":MAX_BLOCKS_PER_CALL,"items":id}
    })
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_canvas_boards(chat TEXT PRIMARY KEY, board TEXT NOT NULL, version INTEGER NOT NULL, updated_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS ui_inline_widgets(chat TEXT NOT NULL, turn_id TEXT NOT NULL, board TEXT NOT NULL, version INTEGER NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY (chat, turn_id));",
    )
}

fn table_exists(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [name],
        |row| row.get(0),
    )
}

fn parse_stored_board(raw: Option<String>) -> Value {
    raw.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or(Value::Null)
}

/// The stored board for a chat, or `null` when the agent never drew one.
pub(crate) fn stored(db: &Connection, chat: &str) -> rusqlite::Result<Value> {
    if !table_exists(db, "ui_canvas_boards")? { return Ok(Value::Null); }
    Ok(parse_stored_board(
        db.query_row("SELECT board FROM ui_canvas_boards WHERE chat=?", [chat], |row| row.get(0)).optional()?,
    ))
}

/// The stored inline widget board for one turn, or `null`.
pub(crate) fn stored_inline(db: &Connection, chat: &str, turn_id: &str) -> rusqlite::Result<Value> {
    if !table_exists(db, "ui_inline_widgets")? { return Ok(Value::Null); }
    Ok(parse_stored_board(
        db.query_row("SELECT board FROM ui_inline_widgets WHERE chat=? AND turn_id=?", params![chat, turn_id], |row| row.get(0)).optional()?,
    ))
}

/// All stored inline widget boards for a chat, keyed by `turn_id`.
pub(crate) fn stored_inline_for_chat(db: &Connection, chat: &str) -> rusqlite::Result<HashMap<String, Value>> {
    if !table_exists(db, "ui_inline_widgets")? {
        return Ok(HashMap::new());
    }
    let mut query = db.prepare("SELECT turn_id, board FROM ui_inline_widgets WHERE chat=?")?;
    let rows = query.query_map([chat], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    let mut out = HashMap::new();
    for row in rows {
        let (turn_id, raw) = row?;
        if let Ok(board) = serde_json::from_str::<Value>(&raw) {
            out.insert(turn_id, board);
        }
    }
    Ok(out)
}

fn empty_board() -> Value {
    json!({"version":0,"layout":{},"blocks":[]})
}

pub(crate) fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn object<'a>(value: &'a Value, allowed: &[&str], what: &str) -> Result<&'a Map<String, Value>, String> {
    let map = value.as_object().ok_or_else(|| format!("{what} must be an object"))?;
    if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("{what} has unknown key \"{}\"", truncate(key, 40)));
    }
    Ok(map)
}

fn truncate(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn text<'a>(map: &'a Map<String, Value>, key: &str, max: usize, required: bool) -> Result<Option<&'a str>, String> {
    match map.get(key) {
        None | Some(Value::Null) if !required => Ok(None),
        None | Some(Value::Null) => Err(format!("{key} is required")),
        Some(Value::String(value)) if value.chars().count() <= max => Ok(Some(value)),
        Some(Value::String(_)) => Err(format!("{key} is longer than {max} characters")),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn choice(map: &Map<String, Value>, key: &str, options: &[&str], required: bool) -> Result<(), String> {
    match map.get(key) {
        None | Some(Value::Null) if !required => Ok(()),
        Some(Value::String(value)) if options.contains(&value.as_str()) => Ok(()),
        _ => Err(format!("{key} must be one of {}", options.join("|"))),
    }
}

fn int_range(map: &Map<String, Value>, key: &str, min: i64, max: i64, prefix: &str) -> Result<Option<i64>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().filter(|n| (min..=max).contains(n)).map(Some).ok_or_else(|| {
            if prefix.is_empty() {
                format!("{key} must be an integer from {min} to {max}")
            } else {
                format!("{prefix}.{key} must be an integer from {min} to {max}")
            }
        }),
    }
}

fn opt_bool(map: &Map<String, Value>, key: &str, label: &str) -> Result<(), String> {
    match map.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(_)) => Ok(()),
        Some(_) => Err(format!("{label} must be a boolean")),
    }
}

fn validate_frame_height(map: &Map<String, Value>) -> Result<(), String> {
    int_range(map, "height", 80, 1600, "")?;
    int_range(map, "maxHeight", 120, 2400, "")?;
    Ok(())
}

fn require_id<'a>(map: &'a Map<String, Value>, key: &str, label: &str) -> Result<&'a str, String> {
    let val = text(map, key, 64, true)?.unwrap_or("");
    valid_id(val).then_some(val).ok_or_else(|| format!("{label} must match [A-Za-z0-9_-]{{1,64}}"))
}

fn non_null_object(map: &Map<String, Value>) -> Value {
    Value::Object(map.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect())
}

fn validate_action_buttons(
    map: &Map<String, Value>,
    key: &str,
    max: usize,
    required: bool,
    what: &str,
    non_empty_label: bool,
) -> Result<(), String> {
    let items = array(map, key, max, required)?;
    if required && items.is_empty() {
        return Err(format!("actions needs at least one {what}"));
    }
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let item = object(item, &["id", "label", "style"], what)?;
        let id = require_id(item, "id", &format!("{what} id"))?;
        if !seen.insert(id.to_owned()) {
            return Err(format!("{what} ids must be unique"));
        }
        if text(item, "label", 40, true)?.is_some_and(|l| non_empty_label && l.trim().is_empty()) {
            return Err(format!("{what} label is required"));
        }
        choice(item, "style", &["primary", "secondary", "danger"], false)?;
    }
    Ok(())
}

fn check_bounded_json(val: &Value, max_depth: usize, max_bytes: usize, what: &str) -> Result<String, String> {
    if json_depth(val) > max_depth {
        return Err(format!("{what} exceeds maximum nesting depth"));
    }
    let encoded = serde_json::to_string(val).map_err(|_| format!("Invalid {what}"))?;
    if encoded.len() > max_bytes {
        return Err(format!("{what} exceeds {}KB limit", max_bytes / 1024));
    }
    Ok(encoded)
}

fn array<'a>(map: &'a Map<String, Value>, key: &str, max: usize, required: bool) -> Result<&'a [Value], String> {
    match map.get(key) {
        None | Some(Value::Null) if !required => Ok(&[]),
        None | Some(Value::Null) => Err(format!("{key} is required")),
        Some(Value::Array(items)) if items.len() <= max => Ok(items),
        Some(Value::Array(_)) => Err(format!("{key} has more than {max} items")),
        Some(_) => Err(format!("{key} must be an array")),
    }
}

fn http_url(value: &str, mailto: bool) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    let scheme_ok = lower.starts_with("https://") || lower.starts_with("http://") || (mailto && lower.starts_with("mailto:"));
    scheme_ok && value.len() <= 2048 && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn safe_relative_image_path(path: &str) -> bool {
    path.len() <= MAX_LOCAL_IMAGE_PATH_BYTES
        // Keep URL parsing from changing the path or decoding traversal segments.
        && !path.contains(['\\', ':', '%', '?', '#'])
        && !path.chars().any(|c| c.is_control() || c.is_whitespace())
        && path.split('/').all(|segment| !matches!(segment, "" | "." | ".."))
        && path.rsplit_once('.').is_some_and(|(_, extension)| {
            ["png", "jpg", "jpeg", "webp", "gif", "avif"]
                .iter()
                .any(|allowed| extension.eq_ignore_ascii_case(allowed))
        })
}

fn is_session_image_path(path: &str, chat: &str) -> bool {
    let local_path = if path.starts_with('/') {
        path.strip_prefix("/api/sessions/")
            .and_then(|rest| rest.split_once('/'))
            .filter(|(owner, _)| *owner == chat)
            .and_then(|(_, rest)| rest.strip_prefix("files/"))
    } else {
        Some(path)
    };
    local_path.is_some_and(safe_relative_image_path)
}

fn image_src(value: &str, chat: &str) -> Result<(), String> {
    if value.len() > MAX_IMAGE_BYTES {
        return Err("image src is larger than 2MB".into());
    }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
            Err("image src is not a valid URL".into())
        } else {
            Ok(())
        };
    }
    for kind in ["png", "jpeg", "webp", "gif"] {
        if let Some(rest) = lower.strip_prefix(&format!("data:image/{kind};base64,")) {
            return if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')) {
                Ok(())
            } else {
                Err("image data is not base64".into())
            };
        }
    }
    if is_session_image_path(value, chat) {
        return Ok(());
    }
    Err("image src must be an HTTPS URL, a png/jpeg/webp/gif data URL, or a raster image path in this session".into())
}

fn data_for(kind: &str, data: &Value, chat: &str) -> Result<(), String> {
    let d = |allowed: &[&str]| object(data, allowed, "data");
    match kind {
        "markdown" => {
            text(d(&["text"])?, "text", 65_536, true)?;
        }
        "kpi" => {
            let m = d(&["label", "value", "delta", "trend", "sparkline"])?;
            text(m, "label", 60, true)?;
            match m.get("value") {
                Some(Value::String(v)) if v.chars().count() <= 40 => {}
                Some(Value::Number(_)) => {}
                Some(Value::String(_)) => return Err("value is longer than 40 characters".into()),
                _ => return Err("value must be a string or number".into()),
            }
            text(m, "delta", 20, false)?;
            choice(m, "trend", &["up", "down", "flat"], false)?;
            if array(m, "sparkline", 200, false)?.iter().any(|v| !v.is_number()) {
                return Err("sparkline must contain numbers".into());
            }
        }
        "list" => {
            let m = d(&["items"])?;
            for item in array(m, "items", 200, true)? {
                let item = object(item, &["title", "meta", "href", "badge"], "list item")?;
                text(item, "title", 200, true)?;
                text(item, "meta", 200, false)?;
                text(item, "badge", 24, false)?;
                if let Some(href) = text(item, "href", 2048, false)? {
                    if !http_url(href, true) {
                        return Err("list href must be http, https or mailto".into());
                    }
                }
            }
        }
        "table" => {
            let m = d(&["columns", "rows", "maxRows"])?;
            let columns = array(m, "columns", 20, true)?;
            if columns.is_empty() {
                return Err("table needs at least one column".into());
            }
            for column in columns {
                let column = object(column, &["key", "label", "align"], "column")?;
                text(column, "key", 40, true)?;
                text(column, "label", 60, true)?;
                choice(column, "align", &["left", "right", "center"], false)?;
            }
            for row in array(m, "rows", 5000, true)? {
                let row = row.as_object().ok_or("table rows must be objects")?;
                if row.len() > 64 {
                    return Err("table row has too many cells".into());
                }
                for (key, cell) in row {
                    if key.chars().count() > 40 {
                        return Err("table cell key is too long".into());
                    }
                    match cell {
                        Value::String(v) if v.chars().count() > 500 => return Err("table cell is longer than 500 characters".into()),
                        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => {}
                        _ => return Err("table cells must be strings, numbers, booleans or null".into()),
                    }
                }
            }
            int_range(m, "maxRows", 1, 5000, "")?;
        }
        "chart" => {
            let m = d(&["kind", "series", "xLabel", "yLabel"])?;
            choice(m, "kind", &["line", "bar", "area", "pie", "scatter"], true)?;
            text(m, "xLabel", 60, false)?;
            text(m, "yLabel", 60, false)?;
            let series = array(m, "series", 50, true)?;
            if series.is_empty() {
                return Err("chart needs at least one series".into());
            }
            let mut total = 0usize;
            for one in series {
                let one = object(one, &["name", "points"], "series")?;
                text(one, "name", 60, true)?;
                let points = array(one, "points", 10_000, true)?;
                total += points.len();
                if total > 10_000 {
                    return Err("chart has more than 10000 points".into());
                }
                for point in points {
                    let pair = point.as_array().filter(|p| p.len() == 2).ok_or("points must be [x, y] pairs")?;
                    let x_ok = pair[0].is_number() || pair[0].as_str().is_some_and(|x| x.chars().count() <= 60);
                    if !x_ok || !pair[1].is_number() {
                        return Err("points need x as a number or short string and y as a number".into());
                    }
                }
            }
        }
        "image" => {
            let m = d(&["src", "alt", "fit"])?;
            match m.get("src") {
                Some(Value::String(src)) => image_src(src, chat)?,
                _ => return Err("src is required".into()),
            }
            if text(m, "alt", 300, true)?.is_some_and(|alt| alt.trim().is_empty()) {
                return Err("alt is required".into());
            }
            choice(m, "fit", &["cover", "contain"], false)?;
        }
        "code" => {
            let m = d(&["language", "text"])?;
            text(m, "language", 24, false)?;
            text(m, "text", 65_536, true)?;
        }
        "callout" => {
            let m = d(&["text", "tone"])?;
            text(m, "text", 4000, true)?;
            choice(m, "tone", TONES, false)?;
        }
        "steps" => {
            for step in array(d(&["steps"])?, "steps", 50, true)? {
                let step = object(step, &["label", "status"], "step")?;
                text(step, "label", 120, true)?;
                choice(step, "status", &["todo", "doing", "done", "failed"], true)?;
            }
        }
        "timeline" => {
            for event in array(d(&["events"])?, "events", 200, true)? {
                let event = object(event, &["time", "label", "detail"], "event")?;
                text(event, "time", 40, true)?;
                text(event, "label", 120, true)?;
                text(event, "detail", 500, false)?;
            }
        }
        "kv" => {
            for pair in array(d(&["pairs"])?, "pairs", 100, true)? {
                let pair = object(pair, &["k", "v"], "pair")?;
                text(pair, "k", 60, true)?;
                text(pair, "v", 500, true)?;
            }
        }
        "link-card" => {
            let m = d(&["url", "title", "description"])?;
            if !text(m, "url", 2048, true)?.is_some_and(|url| http_url(url, false)) {
                return Err("url must be http or https".into());
            }
            text(m, "title", 120, true)?;
            text(m, "description", 300, false)?;
        }
        "actions" => validate_action_buttons(d(&["buttons"])?, "buttons", 6, true, "button", false)?,
        "svg" => {
            let m = d(&["svg", "alt", "height", "maxHeight"])?;
            if !text(m, "svg", 200_000, true)?.unwrap_or("").to_ascii_lowercase().contains("<svg") {
                return Err("svg must contain an <svg> element".into());
            }
            text(m, "alt", 300, false)?;
            validate_frame_height(m)?;
        }
        "controls" => {
            let m = d(&["fields", "submitLabel", "actionId"])?;
            require_id(m, "actionId", "actionId")?;
            text(m, "submitLabel", 40, false)?;
            let fields = array(m, "fields", 12, true)?;
            if fields.is_empty() {
                return Err("controls needs at least one field".into());
            }
            let mut seen = std::collections::HashSet::new();
            for field in fields {
                let field = object(
                    field,
                    &["id", "type", "label", "value", "options", "min", "max", "step", "placeholder"],
                    "control field",
                )?;
                let id = require_id(field, "id", "field id")?;
                if !seen.insert(id.to_owned()) {
                    return Err("field ids must be unique".into());
                }
                choice(field, "type", &["select", "toggle", "range", "text", "segmented"], true)?;
                let ftype = field["type"].as_str().unwrap_or("");
                text(field, "label", 80, true)?;
                text(field, "placeholder", 120, false)?;
                if let Some(val) = field.get("value").filter(|v| !v.is_null()) {
                    match val {
                        Value::String(s) if s.chars().count() <= 200 => {}
                        Value::Number(_) | Value::Bool(_) => {}
                        Value::String(_) => return Err("field value is longer than 200 characters".into()),
                        _ => return Err("field value must be a scalar".into()),
                    }
                }
                for num_key in ["min", "max", "step"] {
                    if field.get(num_key).filter(|v| !v.is_null()).is_some_and(|n| !n.as_f64().is_some_and(f64::is_finite)) {
                        return Err(format!("field {num_key} must be a finite number"));
                    }
                }
                let needs_options = matches!(ftype, "select" | "segmented");
                let opts = array(field, "options", 30, needs_options)?;
                if needs_options && opts.is_empty() {
                    return Err("select and segmented fields require non-empty options".into());
                }
                for opt in opts {
                    match opt {
                        Value::String(s) if !s.trim().is_empty() && s.chars().count() <= 80 => {}
                        Value::Object(_) => {
                            let om = object(opt, &["value", "label"], "option")?;
                            text(om, "value", 64, true)?;
                            text(om, "label", 80, true)?;
                        }
                        _ => return Err("options must be short strings or {value, label} objects".into()),
                    }
                }
            }
        }
        "html" => {
            let m = d(&["html", "height", "maxHeight", "autoHeight", "actions", "assets", "state"])?;
            text(m, "html", 200_000, true)?;
            if let Some(state_val) = m.get("state").filter(|v| !v.is_null()) {
                check_bounded_json(state_val, 6, 32 * 1024, "html state")?;
            }
            validate_action_buttons(m, "actions", MAX_HTML_ACTIONS, false, "html action", true)?;
            let mut seen_assets = std::collections::HashSet::new();
            for asset in array(m, "assets", MAX_HTML_ASSETS, false)? {
                let asset = object(asset, &["key", "path"], "html asset")?;
                let key = require_id(asset, "key", "asset key")?;
                if !seen_assets.insert(key.to_owned()) {
                    return Err("asset keys must be unique".into());
                }
                let path = text(asset, "path", MAX_LOCAL_IMAGE_PATH_BYTES, true)?.unwrap_or("");
                if !is_session_image_path(path, chat) {
                    return Err("asset path must be a raster image path in this session".into());
                }
            }
            validate_frame_height(m)?;
            opt_bool(m, "autoHeight", "autoHeight")?;
        }
        other => return Err(format!("unknown block type \"{}\"", truncate(other, 24))),
    }
    Ok(())
}

fn validate_placement(raw: &Value) -> Result<Value, String> {
    let map = object(raw, PLACEMENT_KEYS, "placement")?;
    let mut out = Map::new();
    for (key, min, max) in [
        ("col", 1, 12), ("row", 1, 200), ("colSpan", 1, 12), ("rowSpan", 1, 12),
        ("x", -4000, 4000), ("y", -4000, 4000), ("w", 120, 2400), ("h", 80, 2000), ("z", 0, 100),
    ] {
        if let Some(val) = int_range(map, key, min, max, "placement")? {
            out.insert(key.into(), json!(val));
        }
    }
    Ok(Value::Object(out))
}

fn validate_panel(raw: &Value) -> Result<Value, String> {
    let map = object(raw, &["open", "size"], "panel")?;
    opt_bool(map, "open", "panel.open")?;
    choice(map, "size", PANEL_SIZES, false)?;
    Ok(non_null_object(map))
}

/// Validate one block (without `seq`) and return it normalized.
fn validate_block(raw: &Value, chat: &str) -> Result<Value, String> {
    let mut owned = None;
    if let Some(obj) = raw.as_object().filter(|m| !m.contains_key("data")) {
        let keys: &[&str] = match obj.get("type").and_then(Value::as_str) {
            Some("html") if obj.contains_key("html") => &["html", "height", "maxHeight", "autoHeight", "actions", "assets"],
            Some("markdown" | "callout") if obj.contains_key("text") => &["text"],
            _ => &[],
        };
        if !keys.is_empty() {
            let mut copy = obj.clone();
            let data: Map<_, _> = keys.iter().filter_map(|k| copy.remove(*k).map(|v| ((*k).into(), v))).collect();
            copy.insert("data".into(), Value::Object(data));
            owned = Some(Value::Object(copy));
        }
    }
    let map = object(owned.as_ref().unwrap_or(raw), BLOCK_KEYS, "block")?;
    let id = map.get("id").and_then(Value::as_str).filter(|id| valid_id(id)).ok_or("id must match [A-Za-z0-9_-]{1,64}")?;
    let kind = map.get("type").and_then(Value::as_str).ok_or("type is required")?;
    if !BLOCK_TYPES.contains(&kind) && !LEGACY_BLOCK_TYPES.contains(&kind) {
        return Err(format!("unknown block type \"{}\"", truncate(kind, 24)));
    }
    for (key, max) in [("title", 120), ("subtitle", 200), ("group", 40)] {
        text(map, key, max, false)?;
    }
    for (key, opts) in [("size", SIZES), ("aspect", ASPECTS), ("tone", TONES), ("emphasis", EMPHASES), ("icon", ICONS)] {
        choice(map, key, opts, false)?;
    }
    int_range(map, "priority", -1000, 1000, "")?;
    let placement = map.get("placement").filter(|v| !v.is_null()).map(validate_placement).transpose()?;
    let data = map.get("data").ok_or("data is required")?;
    data_for(kind, data, chat)?;
    let mut block = Map::new();
    block.insert("id".into(), json!(id));
    block.insert("type".into(), json!(kind));
    for key in ["title", "subtitle", "group", "tone", "icon", "priority"] {
        if let Some(value) = map.get(key).filter(|v| !v.is_null()) {
            block.insert(key.into(), value.clone());
        }
    }
    if let Some(p) = placement.filter(|p| p.as_object().is_some_and(|o| !o.is_empty())) {
        block.insert("placement".into(), p);
    }
    for (key, default) in [("size", "md"), ("aspect", "auto"), ("emphasis", "normal")] {
        block.insert(key.into(), map.get(key).filter(|v| !v.is_null()).cloned().unwrap_or(json!(default)));
    }
    block.insert("data".into(), data.clone());
    Ok(Value::Object(block))
}

fn validate_layout(raw: &Value) -> Result<Value, String> {
    let map = object(raw, &["mode", "gap", "density", "width", "height"], "layout")?;
    let mut normalized = map.clone();
    if normalized.get("mode").and_then(Value::as_str) == Some("freeform") {
        normalized.insert("mode".into(), json!("grid"));
    }
    choice(&normalized, "mode", LAYOUT_MODES, false)?;
    choice(map, "gap", &["sm", "md", "lg"], false)?;
    choice(map, "density", &["comfortable", "compact"], false)?;
    int_range(map, "width", 400, 4000, "layout")?;
    int_range(map, "height", 300, 4000, "layout")?;
    normalized.remove("width");
    normalized.remove("height");
    Ok(non_null_object(&normalized))
}

/// RFC 7386 JSON merge-patch.
pub(crate) fn merge_patch(target: &mut Value, patch: &Value) {
    let Some(patch) = patch.as_object() else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    let target = target.as_object_mut().expect("object");
    for (key, value) in patch {
        if value.is_null() {
            target.remove(key);
        } else {
            merge_patch(target.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

struct Board {
    title: Option<String>,
    layout: Value,
    blocks: Vec<Value>,
    version: i64,
    /// Running estimate of the serialized block bytes.
    bytes: usize,
    /// Caps for panel vs inline surfaces.
    max_blocks: usize,
    max_bytes: usize,
    /// The turn drawing this change; stamped on each written block.
    turn: Option<String>,
}

impl Board {
    fn from(value: &Value, max_blocks: usize, max_bytes: usize) -> Self {
        let blocks: Vec<Value> = value["blocks"].as_array().cloned().unwrap_or_default();
        let bytes = blocks.iter().map(block_bytes).sum();
        Board {
            title: value["title"].as_str().map(str::to_owned),
            layout: if value["layout"].is_object() { value["layout"].clone() } else { json!({}) },
            blocks,
            version: value["version"].as_i64().unwrap_or(0),
            bytes,
            max_blocks,
            max_bytes,
            turn: None,
        }
    }
    fn to_value(&self) -> Value {
        let mut board = json!({"version":self.version,"layout":self.layout,"blocks":self.blocks});
        if let Some(title) = &self.title {
            board["title"] = json!(title);
        }
        board
    }
    fn position(&self, id: &str) -> Option<usize> {
        self.blocks.iter().position(|block| block["id"] == id)
    }
    fn next_seq(&self) -> i64 {
        self.blocks.iter().filter_map(|block| block["seq"].as_i64()).max().map_or(1, |seq| seq + 1)
    }
    fn remove(&mut self, index: usize) {
        let block = self.blocks.remove(index);
        self.bytes -= block_bytes(&block);
    }
    fn clear(&mut self) {
        self.blocks.clear();
        self.bytes = 0;
        self.title = None;
        self.layout = json!({});
    }
    /// Put a validated block in place (keeping seq when replacing).
    fn write(&mut self, mut block: Value, rejected: &mut Vec<Rejection>) -> bool {
        let id = block["id"].as_str().unwrap_or("").to_owned();
        let existing = self.position(&id);
        if existing.is_none() && self.blocks.len() >= self.max_blocks {
            rejected.push((id, format!("the board already holds {} blocks", self.max_blocks)));
            return false;
        }
        let seq = existing.and_then(|index| self.blocks[index]["seq"].as_i64()).unwrap_or_else(|| self.next_seq());
        block["seq"] = json!(seq);
        // The board version this write produces: a click is valid on any board
        // version from here on, until the block itself changes again.
        block["rev"] = json!(self.version + 1);
        // Stamp the drawing turn before measuring, so the stored board stays
        // within the cap.
        if let Some(turn) = &self.turn {
            block["turn"] = json!(turn);
        }
        let size = block_bytes(&block);
        let old = existing.map_or(0, |index| block_bytes(&self.blocks[index]));
        if self.bytes - old + size + 1024 > self.max_bytes {
            let mb = (self.max_bytes / (1024 * 1024)).max(1);
            rejected.push((id, format!("the board would exceed {mb}MB")));
            return false;
        }
        self.bytes = self.bytes - old + size;
        match existing {
            Some(index) => self.blocks[index] = block,
            None => self.blocks.push(block),
        }
        true
    }
    /// Keep hero emphasis on at most one block: `latest` when given, else the highest seq.
    fn demote_heroes(&mut self, latest: Option<&str>) {
        let keep = latest.map(str::to_owned).or_else(|| {
            self.blocks.iter().filter(|b| b["emphasis"] == "hero").max_by_key(|b| b["seq"].as_i64().unwrap_or(0))
                .and_then(|b| b["id"].as_str().map(str::to_owned))
        });
        for block in &mut self.blocks {
            if block["emphasis"] == "hero" && keep.as_deref() != block["id"].as_str() {
                block["emphasis"] = json!("normal");
            }
        }
    }
}

fn block_bytes(block: &Value) -> usize {
    serde_json::to_vec(block).map_or(0, |bytes| bytes.len() + 1)
}

fn label(raw: &Value, index: usize) -> String {
    raw["id"].as_str().filter(|id| valid_id(id)).map(str::to_owned).unwrap_or_else(|| format!("#{index}"))
}

type Transformed = (Value, Vec<String>, Option<String>, Vec<Rejection>, bool);

/// Apply one `canvas` call to a board value, stamping each written block with `turn` when supplied.
fn transform_for_turn(current: &Value, args: &Value, chat: &str, turn: Option<&str>) -> io::Result<Transformed> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    let top = object(args, &["action", "surface", "panel", "title", "layout", "blocks", "ids", "branch"], "arguments").map_err(invalid)?;
    choice(top, "action", ACTIONS, true).map_err(invalid)?;
    let action = top["action"].as_str().unwrap_or("");
    choice(top, "surface", SURFACES, false).map_err(invalid)?;
    let is_inline = top.get("surface").and_then(Value::as_str) == Some("inline");
    if let Some(raw_branch) = top.get("branch").filter(|v| !v.is_null()) {
        if is_inline {
            return Err(invalid("branch is only supported on the panel canvas".into()));
        }
        let b = raw_branch.as_str().map(str::trim).unwrap_or("");
        if b.is_empty() || b.len() > 40 || !b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
            return Err(invalid("branch must match [A-Za-z0-9_-]{1,40}".into()));
        }
    }
    if let Some(raw_panel) = top.get("panel").filter(|v| !v.is_null()) {
        validate_panel(raw_panel).map_err(invalid)?;
    }
    let title = text(top, "title", 120, false).map_err(invalid)?.map(str::to_owned);
    let layout = top.get("layout").filter(|v| !v.is_null()).map(validate_layout).transpose().map_err(invalid)?;
    let blocks = array(top, "blocks", MAX_BLOCKS_PER_CALL, false).map_err(invalid)?;
    let ids: Vec<String> = array(top, "ids", MAX_BLOCKS_PER_CALL, false).map_err(invalid)?
        .iter().map(|id| id.as_str().filter(|id| valid_id(id)).map(str::to_owned)
            .ok_or_else(|| invalid("ids must match [A-Za-z0-9_-]{1,64}".into())))
        .collect::<io::Result<_>>()?;

    let mut board = Board::from(
        current,
        if is_inline { MAX_INLINE_BLOCKS } else { MAX_BOARD_BLOCKS },
        if is_inline { MAX_INLINE_BYTES } else { MAX_BOARD_BYTES },
    );
    board.turn = turn.map(str::to_owned);
    if action == "set" {
        // A set whose every block is rejected leaves the old board in place.
        if !blocks.is_empty() && !blocks.iter().any(|raw| validate_block(raw, chat).is_ok()) {
            let rejected = blocks.iter().enumerate().map(|(index, raw)| {
                (label(raw, index), validate_block(raw, chat).err().unwrap_or_default())
            }).collect();
            return Ok((current.clone(), Vec::new(), None, rejected, false));
        }
        board.clear();
    }
    let mut changed: Vec<String> = Vec::new();
    let mut rejected: Vec<Rejection> = Vec::new();
    let mut focus = None;
    let mut latest_hero: Option<String> = None;
    let mut mutated = matches!(action, "set" | "clear");
    let header_before = (board.title.clone(), board.layout.clone());
    if let Some(title) = title {
        board.title = (!title.trim().is_empty()).then_some(title);
    }
    if let Some(layout) = layout {
        board.layout = layout;
    }
    let mut commit = |board: &mut Board, rejected: &mut Vec<Rejection>, id: String, candidate: &Value, explicit_hero: Option<bool>| {
        match validate_block(candidate, chat) {
            Ok(block) => {
                let hero = explicit_hero.unwrap_or_else(|| block["emphasis"] == "hero");
                if board.write(block, rejected) {
                    if hero { latest_hero = Some(id.clone()); }
                    changed.retain(|c| c != &id);
                    changed.push(id);
                }
            }
            Err(reason) => rejected.push((id, reason)),
        }
    };
    match action {
        "set" | "upsert" => {
            let mut seen = std::collections::HashSet::new();
            for (index, raw) in blocks.iter().enumerate() {
                let id = label(raw, index);
                if action == "set" && !seen.insert(id.clone()) {
                    rejected.push((id, "duplicate id".into()));
                    continue;
                }
                commit(&mut board, &mut rejected, id, raw, None);
            }
        }
        "patch" => {
            for (index, raw) in blocks.iter().enumerate() {
                let id = label(raw, index);
                let Some(position) = board.position(&id).filter(|_| raw["id"].is_string()) else {
                    rejected.push((id, "unknown id".into()));
                    continue;
                };
                if !raw.is_object() {
                    rejected.push((id, "patch must be an object".into()));
                    continue;
                }
                let mut merged = board.blocks[position].clone();
                let kind = merged["type"].clone();
                if raw.get("type").is_some_and(|t| *t != kind) {
                    rejected.push((id, "type cannot change via patch".into()));
                    continue;
                }
                if let Some(key) = ["seq", "turn", "rev"].into_iter().find(|key| raw.get(*key).is_some()) {
                    rejected.push((id, format!("block has unknown key \"{key}\"")));
                    continue;
                }
                let obj = merged.as_object_mut().expect("block");
                for k in ["seq", "turn", "rev"] { obj.remove(k); }
                merge_patch(&mut merged, raw);
                merged["id"] = json!(id);
                merged["type"] = kind;
                let hero = raw.get("emphasis").is_some_and(|e| e == "hero");
                commit(&mut board, &mut rejected, id, &merged, Some(hero));
            }
        }
        "remove" => {
            if ids.is_empty() {
                return Err(invalid("remove needs ids".into()));
            }
            for id in ids {
                match board.position(&id) {
                    Some(index) => { board.remove(index); changed.push(id); }
                    None => rejected.push((id, "unknown id".into())),
                }
            }
        }
        "clear" => {
            changed = board.blocks.iter().filter_map(|b| b["id"].as_str().map(str::to_owned)).collect();
            board.clear();
        }
        "focus" => {
            let id = ids.first().ok_or_else(|| invalid("focus needs ids".into()))?;
            if board.position(id).is_none() {
                return Err(invalid(format!("unknown id \"{id}\"")));
            }
            focus = Some(id.clone());
            // Focus changes no block, but the board version still advances so
            // clients that ignore stale versions apply the focus event.
            mutated = true;
        }
        _ => unreachable!(),
    }
    if !changed.is_empty() || (board.title.clone(), board.layout.clone()) != header_before {
        mutated = true;
    }
    board.demote_heroes(latest_hero.as_deref());
    if mutated {
        board.version += 1;
    }
    Ok((board.to_value(), changed, focus, rejected, mutated))
}

/// Run the `canvas` tool: validate, persist, emit `canvas_card` or `inline_widget`, return a receipt.
pub(crate) fn apply(db: &webui::Database, chat: &str, turn: &str, args: &Value) -> io::Result<Value> {
    let is_live = turn.starts_with("live-");
    let is_inline = !is_live && args.get("surface").and_then(Value::as_str) == Some("inline");
    if is_inline && args["action"] == "focus" {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "focus is only supported on the panel canvas; inline widgets stay in the conversation"));
    }
    let promoted = (is_live && args["surface"] == "inline").then(|| {
        let mut cloned = args.clone();
        if let Some(obj) = cloned.as_object_mut() { obj.insert("surface".into(), json!("panel")); }
        cloned
    });
    let args = promoted.as_ref().unwrap_or(args);
    let requested_branch = (!is_inline)
        .then(|| args.get("branch").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
        .flatten();
    let (board, changed, focus, rejected, mutated, target_branch) = {
        let connection = db.lock().map_err(|_| io::Error::other("Canvas state unavailable"))?;
        initialize(&connection).map_err(io::Error::other)?;
        if !is_inline {
            let _ = crate::ui_surfaces::initialize(&connection);
        }
        let active_branch = if is_inline {
            "main".to_owned()
        } else {
            crate::ui_surfaces::canvas_active_branch(&connection, chat)
        };
        let target_branch = requested_branch.unwrap_or_else(|| active_branch.clone());
        let (current, parent_rev) = if is_inline {
            (stored_inline(&connection, chat, turn).map_err(io::Error::other)?, None)
        } else if target_branch == active_branch {
            let cur = stored(&connection, chat).map_err(io::Error::other)?;
            let prev = cur["version"].as_i64().filter(|v| *v > 0);
            (cur, prev)
        } else if let Ok(Some((prev, br_board))) = crate::ui_surfaces::canvas_branch_head(&connection, chat, &target_branch) {
            (br_board, Some(prev))
        } else {
            let cur = stored(&connection, chat).map_err(io::Error::other)?;
            let prev = cur["version"].as_i64().filter(|v| *v > 0);
            (cur, prev)
        };
        let current = if current.is_object() { current } else { empty_board() };
        // Each written block names the turn that drew it, so a click names it.
        let mut result = transform_for_turn(&current, args, chat, Some(turn))?;
        if result.4 {
            let ts = webui::now().to_string();
            if is_inline {
                let (body, ver) = (result.0.to_string(), result.0["version"].as_i64().unwrap_or(0));
                connection.execute(
                    "INSERT INTO ui_inline_widgets(chat,turn_id,board,version,updated_at) VALUES (?,?,?,?,?)
                     ON CONFLICT(chat,turn_id) DO UPDATE SET board=excluded.board,version=excluded.version,updated_at=excluded.updated_at",
                    params![chat, turn, body, ver, ts],
                ).map_err(io::Error::other)?;
            } else {
                let action_name = args["action"].as_str().unwrap_or("update");
                let ver = crate::ui_surfaces::record_canvas_revision(
                    &connection,
                    chat,
                    &target_branch,
                    parent_rev,
                    &mut result.0,
                    action_name,
                    &result.1,
                    Some(turn),
                ).map_err(io::Error::other)?;
                if target_branch == active_branch {
                    let body = result.0.to_string();
                    connection.execute(
                        "INSERT INTO ui_canvas_boards(chat,board,version,updated_at) VALUES (?,?,?,?)
                         ON CONFLICT(chat) DO UPDATE SET board=excluded.board,version=excluded.version,updated_at=excluded.updated_at",
                        params![chat, body, ver, ts],
                    ).map_err(io::Error::other)?;
                }
            }
        }
        (result.0, result.1, result.2, result.3, result.4, target_branch)
    };
    let action = args["action"].as_str().unwrap_or("");
    if mutated {
        if is_inline {
            webui::emit(db, chat, turn, "event", json!({"kind":"inline_widget","payload":{
                "turn_id":turn,"op":action,"version":board["version"],"changed":changed}}))?;
        } else {
            // Only the version and ids reach ui_events: the board itself (up to 4MB)
            // lives in ui_canvas_boards and clients fetch it when the version is newer.
            let mut payload = json!({"op":action,"version":board["version"],"changed":changed,"focus":focus,"branch":target_branch});
            let mut panel: Map<String, Value> = args.get("panel").and_then(Value::as_object)
                .map(|m| m.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            if is_live && !panel.contains_key("open") {
                panel.insert("open".into(), json!(true));
            }
            if !panel.is_empty() {
                payload["panel"] = Value::Object(panel);
            }
            webui::emit(db, chat, turn, "event", json!({"kind":"canvas_card","payload":payload}))?;
        }
    }
    Ok(json!({
        "ok": rejected.is_empty(),
        "applied": mutated,
        "surface": if is_inline { "inline" } else { "panel" },
        "branch": target_branch,
        "version": board["version"],
        "blocks": board["blocks"].as_array().map_or(0, Vec::len),
        "changed": changed,
        "rejected": rejected.into_iter().map(|(id, reason)| json!({"id":id,"reason":reason})).collect::<Vec<_>>(),
    }))
}

fn json_depth(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(json_depth).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(json_depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// Validate a canvas or inline-widget action click and return the steering note for the agent.
///
/// The body is `{blockId, actionId, version}` plus optional `{payload, turnId}`:
/// `version` is the board version the user saw. The click is refused only when
/// the clicked block itself changed after that version (`rev`).
pub(crate) fn action_note(db: &Connection, chat: &str, payload: &Value) -> crate::ui_store::ApiResult<String> {
    let map = object(payload, &["blockId", "actionId", "version", "payload", "turnId"], "action")
        .map_err(|e| (400, e))?;
    if !["blockId", "actionId", "version"].iter().all(|k| map.contains_key(*k)) {
        return Err((400, "Expected {blockId, actionId, version} with optional payload/turnId".into()));
    }
    let block_id = map["blockId"].as_str().filter(|id| valid_id(id)).ok_or((400, "Invalid blockId".to_owned()))?;
    let action_id = map["actionId"].as_str().filter(|id| valid_id(id)).ok_or((400, "Invalid actionId".to_owned()))?;
    let version = map["version"].as_i64().filter(|v| *v >= 0).ok_or((400, "Invalid version".to_owned()))?;
    let turn_id = match map.get("turnId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= 128 => Some(s.as_str()),
        _ => return Err((400, "Invalid turnId".into())),
    };
    let action_payload = map.get("payload").filter(|v| !v.is_null())
        .map(|val| check_bounded_json(val, 4, MAX_ACTION_PAYLOAD_BYTES, "Action payload").map_err(|e| (400, e)))
        .transpose()?;
    let board = match turn_id {
        Some(tid) => stored_inline(db, chat, tid),
        None => stored(db, chat),
    }.map_err(crate::ui_store::db_error)?;
    let block = board["blocks"].as_array().and_then(|blocks| blocks.iter().find(|b| b["id"] == block_id))
        .ok_or((404, "Unknown canvas block".to_owned()))?;
    let declared = |list: &Value| list.as_array().and_then(|items| items.iter().find(|item| item["id"] == action_id))
        .and_then(|item| item["label"].as_str()).map(str::to_owned);
    let (label, html) = match block["type"].as_str() {
        Some("actions") => (declared(&block["data"]["buttons"]), false),
        Some("controls") => (
            (block["data"]["actionId"].as_str() == Some(action_id))
                .then(|| block["data"]["submitLabel"].as_str().unwrap_or("Apply").to_owned()),
            false,
        ),
        // Sandboxed html blocks may only send the action ids they declared.
        Some("html") => (declared(&block["data"]["actions"]), true),
        _ => (None, false),
    };
    let label = label.ok_or((404, "Unknown canvas action".to_owned()))?;
    let current = board["version"].as_i64().unwrap_or(0);
    // Boards stored before blocks carried `rev` keep the whole-board check.
    let since = block["rev"].as_i64().unwrap_or(current);
    if version < since || version > current {
        return Err((409, "Board changed: this block was updated after it was shown. Try again on the current board.".into()));
    }
    let quoted = |value: &str| Value::String(value.to_owned()).to_string();
    let place = match (html, turn_id.is_some()) {
        (true, true) => "inline HTML widget",
        (true, false) => "agent-drawn HTML block",
        (false, true) => "inline widget",
        (false, false) => "canvas block",
    };
    let drawn = block["turn"].as_str().map(|turn| format!(", drawn in turn {}", quoted(turn))).unwrap_or_default();
    let payload_suffix = action_payload.map(|encoded| format!(" with payload {encoded}")).unwrap_or_default();
    Ok(format!("User clicked {} (action {}) in {place} {} (board version {version}{drawn}){payload_suffix}",
        quoted(&label), quoted(action_id), quoted(block_id)))
}

fn rate_limited(chat: &str, now: Instant) -> bool {
    static RECENT: OnceLock<Mutex<HashMap<String, VecDeque<Instant>>>> = OnceLock::new();
    let mut recent = RECENT.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    recent.retain(|_, times| times.back().is_some_and(|last| now.duration_since(*last) < ACTION_WINDOW));
    let times = recent.entry(chat.to_owned()).or_default();
    while times.front().is_some_and(|first| now.duration_since(*first) >= ACTION_WINDOW) {
        times.pop_front();
    }
    if times.back().is_some_and(|last| now.duration_since(*last) < ACTION_MIN_GAP) || times.len() >= ACTION_WINDOW_LIMIT {
        return true;
    }
    times.push_back(now);
    false
}

/// Queue a validated canvas action to the chat's active turn as a user steering note.
/// With no active turn the note comes back unqueued (`idle`), and the WebUI starts
/// the next turn with it through normal admission on a path that never touches the
/// composer (draft, staged files, chips); the transcript shows it as a canvas chip.
pub(crate) fn queue_action(db: &webui::Database, chat: &str, payload: &Value) -> crate::ui_store::ApiResult<Value> {
    let message = {
        let connection = db.lock().map_err(crate::ui_store::db_error)?;
        action_note(&connection, chat, payload)?
    };
    if rate_limited(chat, Instant::now()) {
        return Err((429, "Too many canvas actions; wait a moment and try again".into()));
    }
    let runtime = crate::runtime_host::get(db)?;
    let Some(run) = runtime.supervisor.store.active().map_err(|e| (500, e.message))?
        .into_iter()
        .find(|r| r.spec.session == chat && !r.state.terminal())
    else {
        return Ok(json!({"ok":true,"queued":false,"idle":true,"message":message}));
    };
    crate::runtime_host::enqueue_steering(db, &run, uuid::Uuid::new_v4().to_string(), &message, Vec::new())
}

/// Erase a deleted chat's boards (they may hold page text, html and images).
pub(crate) fn erase_chat(tx: &Connection, chat: &str) -> rusqlite::Result<()> {
    for table in ["ui_canvas_boards", "ui_inline_widgets"] {
        if table_exists(tx, table)? {
            tx.execute(&format!("DELETE FROM {table} WHERE chat=?"), [chat])?;
        }
    }
    if table_exists(tx, "ui_surface_revisions")? {
        tx.execute("DELETE FROM ui_surface_revisions WHERE surface_id=?", [format!("canvas:{chat}")])?;
    }
    if table_exists(tx, "ui_surfaces")? {
        tx.execute("DELETE FROM ui_surfaces WHERE id=?", [format!("canvas-meta:{chat}")])?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "ui_canvas_tests.rs"]
mod tests;

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::audited_session_tests::{Fixture, CHAT};

    #[test]
    fn accepts_relative_session_images() {
        let max_length_path = format!("{}.png", "x".repeat(MAX_LOCAL_IMAGE_PATH_BYTES - 4));
        for src in [
            "artifacts/foo.png",
            "workspace/outputs/bar.jpg",
            "outputs/bar.webp",
            "inputs/ref.png",
            "artifacts/preview.AVIF",
            &max_length_path,
        ] {
            assert!(image_src(src, CHAT).is_ok(), "rejected {src}");
        }
    }

    #[test]
    fn rejects_unsafe_session_image_paths() {
        let traversal_api_path = format!("/api/sessions/{CHAT}/files/artifacts/../x.png");
        let different_chat_prefix = format!("/api/sessions/{CHAT}-other/files/artifacts/x.png");
        let overlength_path = format!("{}.png", "x".repeat(MAX_LOCAL_IMAGE_PATH_BYTES - 3));
        for src in [
            "/api/sessions/other-chat/files/artifacts/x.png",
            &different_chat_prefix,
            &traversal_api_path,
            "../x.png",
            "artifacts/../x.png",
            "artifacts/./x.png",
            "artifacts/%2e%2e/x.png",
            "artifacts/x.html",
            "artifacts/x.svg",
            "javascript:x.png",
            "file:///x.png",
            "/artifacts/x.png",
            "//example.com/x.png",
            "artifacts\\x.png",
            "artifacts/x y.png",
            "artifacts/x\u{0007}.png",
            "artifacts/x.html?name=x.png",
            "artifacts/x.html#x.png",
            &overlength_path,
        ] {
            assert!(image_src(src, CHAT).is_err(), "accepted {src}");
        }
    }

    #[test]
    fn applies_same_chat_image_and_emits_no_event_for_rejected_changes() {
        let fixture = Fixture::new();
        let image = |src: &str| json!({"id":"image","type":"image","data":{"src":src,"alt":"Chart"}});
        let same_chat = format!("/api/sessions/{CHAT}/files/workspace/outputs/chart.jpg");
        let result = apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","blocks":[image(&same_chat)]})).unwrap();
        assert_eq!(result["applied"], true);
        assert_eq!(result["changed"], json!(["image"]));

        let cross_chat = "/api/sessions/other-chat/files/workspace/outputs/chart.jpg";
        for args in [
            json!({"action":"set","blocks":[image(cross_chat)]}),
            json!({"action":"upsert","blocks":[image(cross_chat)]}),
            json!({"action":"patch","blocks":[{"id":"image","data":{"src":cross_chat}}]}),
        ] {
            let result = apply(&fixture.db, CHAT, &fixture.turn, &args).unwrap();
            assert_eq!(result["ok"], false);
            assert_eq!(result["applied"], false);
            assert_eq!(result["changed"], json!([]));
            assert_eq!(result["rejected"][0]["id"], "image");
        }

        let connection = fixture.db.lock().unwrap();
        let board = stored(&connection, CHAT).unwrap();
        assert_eq!(board["version"], 1);
        assert_eq!(board["blocks"][0]["data"]["src"], same_chat);
        let event_count: i64 = connection.query_row(
            "SELECT COUNT(*) FROM ui_events WHERE chat_id=? AND event='event' AND json_extract(payload, '$.kind')='canvas_card'",
            [CHAT],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(event_count, 1, "only the successful set emits a canvas_card event");
    }

    #[test]
    fn inline_focus_returns_a_clear_error_without_mutating_the_board() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        super::initialize(&conn).unwrap();
        let db = crate::agent_host::DatabaseState::open(conn).unwrap();
        let error = super::apply(&db, "chat", "turn", &serde_json::json!({"surface":"inline","action":"focus","ids":["block"]})).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("focus is only supported on the panel"));
        assert!(super::stored_inline(&db.lock().unwrap(), "chat", "turn").unwrap().is_null());
    }

    #[test]
    fn live_turns_promote_inline_widgets_to_live_panel_with_open() {
        let f = crate::audited_session_tests::Fixture::new();
        let receipt = super::apply(&f.db, crate::audited_session_tests::CHAT, "live-1", &serde_json::json!({
            "action": "set", "surface": "inline",
            "blocks": [{"id": "sketch1", "type": "html", "title": "Live Sketch", "html": "<svg></svg>"}]
        })).unwrap();
        assert_eq!(receipt["ok"], true);
        assert_eq!(receipt["surface"], "panel");
        assert_eq!(receipt["blocks"], 1);
    }

}
