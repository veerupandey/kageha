//! Owner-enrolled, read-only device workers for scheduled app-window captures.
use crate::{
    server,
    ui_store::{db_error, ApiResult},
    webui::{self, Database},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    path::Path,
};
use tiny_http::{Method, Request};

pub(crate) const MAX_IMAGE_BYTES: usize = 3 * 1024 * 1024;
const LEASE_SECONDS: i64 = 60;
const RETRY_SECONDS: i64 = 30;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capture {
    pub app_id: String,
    pub devices: Vec<String>,
    pub window_title: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct App {
    pub id: String,
    pub name: String,
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_capture_devices(
           id TEXT PRIMARY KEY, label TEXT NOT NULL, token_hash TEXT NOT NULL,
           apps TEXT NOT NULL, last_seen INTEGER, revoked INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS ui_scheduled_captures(
           turn TEXT PRIMARY KEY, target TEXT NOT NULL, expires INTEGER NOT NULL,
           device TEXT, lease TEXT, leased_at INTEGER, lease_until INTEGER, captured_at INTEGER);
         CREATE TABLE IF NOT EXISTS ui_capture_attempts(
           turn TEXT NOT NULL, device TEXT NOT NULL, retry_after INTEGER NOT NULL,
           PRIMARY KEY(turn,device));",
    )
}

fn valid_label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

pub(crate) fn valid_bundle(id: &str) -> bool {
    id.len() <= 160
        && id.contains('.')
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
}

fn valid_app(app: &App) -> bool {
    valid_bundle(&app.id) && valid_label(&app.name, 120)
}

pub(crate) fn devices(db: &Connection) -> ApiResult<Value> {
    let mut query = db.prepare("SELECT id,label,apps,last_seen FROM ui_capture_devices WHERE revoked=0 ORDER BY label,id")
        .map_err(db_error)?;
    let rows = query
        .query_map([], |row| {
            let apps: String = row.get(2)?;
            let apps: Value = serde_json::from_str(&apps).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            Ok(
                json!({"id":row.get::<_,String>(0)?,"label":row.get::<_,String>(1)?,
            "apps":apps,"last_seen":row.get::<_,Option<i64>>(3)?}),
            )
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok(json!({"devices": rows}))
}

pub(crate) fn validate(db: &Connection, target: &Capture) -> ApiResult<()> {
    let distinct: std::collections::BTreeSet<_> = target.devices.iter().collect();
    if !valid_bundle(&target.app_id)
        || distinct.is_empty()
        || distinct.len() != target.devices.len()
        || distinct.len() > 12
        || target
            .window_title
            .as_ref()
            .is_some_and(|title| !valid_label(title, 256))
    {
        return Err((400, "Select an app bundle, one to twelve distinct devices, and an optional exact window title".into()));
    }
    for id in &target.devices {
        let apps: Option<String> = db
            .query_row(
                "SELECT apps FROM ui_capture_devices WHERE id=? AND revoked=0",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?;
        let apps: Vec<App> =
            serde_json::from_str(apps.as_deref().unwrap_or("[]")).map_err(db_error)?;
        if !apps.iter().any(|app| app.id == target.app_id) {
            return Err((
                409,
                "The app must be approved on every selected device".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn owner_route(mut request: Request, db: &Database) -> io::Result<()> {
    let result = (|| -> ApiResult<Value> {
        if request.method() == &Method::Get {
            return devices(&*db.lock().map_err(db_error)?);
        }
        if request.method() != &Method::Post {
            return Err((405, "Use GET or POST".into()));
        }
        let data =
            webui::body(&mut request).map_err(|_| (400, "Invalid device settings".into()))?;
        let mut db = db.lock().map_err(db_error)?;
        if data["op"] == "revoke" {
            let tx = db.transaction().map_err(db_error)?;
            let id = data["id"].as_str().unwrap_or("");
            let removed = tx
                .execute(
                    "UPDATE ui_capture_devices SET revoked=1 WHERE id=? AND revoked=0",
                    [id],
                )
                .map_err(db_error)?;
            if removed != 1 {
                return Err((404, "Capture device not found".into()));
            }
            tx.execute("UPDATE ui_scheduled_captures SET device=NULL,lease=NULL,leased_at=NULL,lease_until=NULL
                WHERE device=? AND captured_at IS NULL", [id]).map_err(db_error)?;
            tx.commit().map_err(db_error)?;
            return Ok(json!({"revoked":true}));
        }
        if data["op"] != "enroll" {
            return Err((400, "Use enroll or revoke".into()));
        }
        let label = data["label"]
            .as_str()
            .filter(|name| valid_label(name, 120))
            .ok_or((400, "A device name is required".into()))?;
        let apps: Vec<App> = serde_json::from_value(data["apps"].clone())
            .map_err(|_| (400, "Provide app bundle IDs and names".into()))?;
        let distinct: std::collections::BTreeSet<_> = apps.iter().map(|app| &app.id).collect();
        if apps.is_empty()
            || apps.len() > 32
            || distinct.len() != apps.len()
            || !apps.iter().all(valid_app)
        {
            return Err((
                400,
                "Approve one to thirty-two distinct apps for this device".into(),
            ));
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let secret = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        db.execute(
            "INSERT INTO ui_capture_devices (id,label,token_hash,apps) VALUES (?,?,?,?)",
            params![
                id,
                label,
                digest(secret.as_bytes()),
                serde_json::to_string(&apps).map_err(db_error)?
            ],
        )
        .map_err(db_error)?;
        Ok(json!({"id":id,"label":label,"secret":secret}))
    })();
    respond(request, result);
    Ok(())
}

fn respond(request: Request, result: ApiResult<Value>) {
    match result {
        Ok(value) => server::response(request, 200, value),
        Err((code, error)) => server::response(request, code, json!({"error":error})),
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn authenticate(db: &Connection, id: &str, secret: &str) -> ApiResult<String> {
    let denied = || (401, "Capture device authorization required".into());
    if !server::identifier(id) || secret.len() != 64 {
        return Err(denied());
    }
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT token_hash,label FROM ui_capture_devices WHERE id=? AND revoked=0",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let (hash, label) = row.ok_or_else(denied)?;
    let given = digest(secret.as_bytes());
    if hash.len() != given.len()
        || hash
            .bytes()
            .zip(given.bytes())
            .fold(0, |d, (a, b)| d | (a ^ b))
            != 0
    {
        return Err(denied());
    }
    Ok(label)
}

pub(crate) fn worker_route(mut request: Request, db: &Database, path: &str) -> io::Result<()> {
    let result = (|| -> ApiResult<Value> {
        if request.method() != &Method::Post {
            return Err((405, "Use POST".into()));
        }
        let header = |name: &str| {
            request
                .headers()
                .iter()
                .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
                .map(|h| h.value.as_str().to_owned())
                .unwrap_or_default()
        };
        let device = header("X-Kageha-Capture-Device");
        let auth = header("Authorization");
        let secret = auth.strip_prefix("Bearer ").unwrap_or("");
        {
            let connection = db.lock().map_err(db_error)?;
            authenticate(&connection, &device, secret)?;
        }
        let now = crate::ui_schedules::timestamp();
        if path == "/api/capture-device/claim" {
            return claim(db, &device, secret, now);
        }
        if path != "/api/capture-device/complete" {
            return Err((404, "Unknown capture route".into()));
        }
        let mut body = Vec::new();
        let limit = (MAX_IMAGE_BYTES * 4 / 3) + 8192;
        request
            .as_reader()
            .take((limit + 1) as u64)
            .read_to_end(&mut body)
            .map_err(db_error)?;
        if body.len() > limit {
            return Err((413, "Capture exceeds the image limit".into()));
        }
        let data: Value =
            serde_json::from_slice(&body).map_err(|_| (400, "Invalid capture result".into()))?;
        complete(db, &device, secret, &data, now)
    })();
    respond(request, result);
    Ok(())
}

fn claim(db: &Database, device: &str, secret: &str, now: i64) -> ApiResult<Value> {
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    authenticate(&tx, device, secret)?;
    tx.execute(
        "UPDATE ui_capture_devices SET last_seen=? WHERE id=?",
        params![now, device],
    )
    .map_err(db_error)?;
    let task: Option<(String, String)> = tx
        .query_row(
            "SELECT c.turn,c.target FROM ui_scheduled_captures c
         JOIN ui_schedule_runs r ON r.turn=c.turn
         JOIN ui_capture_devices d ON d.id=?1 AND d.revoked=0
         WHERE r.missed=0 AND c.captured_at IS NULL AND c.expires>?2
           AND (c.lease_until IS NULL OR c.lease_until<=?2)
           AND NOT EXISTS(SELECT 1 FROM ui_scheduled_captures other
             WHERE other.device=?1 AND other.captured_at IS NULL AND other.lease_until>?2)
           AND EXISTS(SELECT 1 FROM json_each(c.target,'$.devices') WHERE value=?1)
           AND EXISTS(SELECT 1 FROM json_each(d.apps) WHERE
               json_extract(value,'$.id')=json_extract(c.target,'$.app_id'))
           AND NOT EXISTS(SELECT 1 FROM ui_capture_attempts a
               WHERE a.turn=c.turn AND a.device=?1 AND a.retry_after>?2)
         ORDER BY r.due,c.turn LIMIT 1",
            params![device, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let result = if let Some((turn, target)) = task {
        let target: Capture = serde_json::from_str(&target).map_err(db_error)?;
        let lease = uuid::Uuid::new_v4().simple().to_string();
        tx.execute("UPDATE ui_scheduled_captures SET device=?,lease=?,leased_at=?,lease_until=MIN(expires,?) WHERE turn=?",
            params![device,lease,now,now+LEASE_SECONDS,turn]).map_err(db_error)?;
        json!({"capture":{"turn":turn,"lease":lease,"app_id":target.app_id,"window_title":target.window_title}})
    } else {
        json!({"capture":null})
    };
    tx.commit().map_err(db_error)?;
    Ok(result)
}

fn image(encoded: &str) -> ApiResult<Vec<u8>> {
    let rejected = || {
        (
            400,
            "Capture must be a valid JPEG image within the supported size".into(),
        )
    };
    if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err(rejected());
    }
    let bytes = data_encoding::BASE64
        .decode(encoded.as_bytes())
        .map_err(|_| rejected())?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(rejected());
    }
    let mut reader =
        image::ImageReader::with_format(io::Cursor::new(bytes), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| rejected())?;
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 88)
        .encode_image(&decoded)
        .map_err(|_| rejected())?;
    if jpeg.len() > MAX_IMAGE_BYTES {
        return Err(rejected());
    }
    Ok(jpeg)
}

fn unavailable(reason: &str) -> &'static str {
    match reason {
        "permission" => "Screen Recording permission is unavailable on an approved device",
        "locked" => "An approved device is locked",
        "window" => "The requested window is unavailable or ambiguous",
        "app" => "The requested app is not running on an approved device",
        _ => "An approved device could not capture the window",
    }
}

fn complete(db: &Database, device: &str, secret: &str, data: &Value, now: i64) -> ApiResult<Value> {
    let turn = data["turn"]
        .as_str()
        .filter(|v| server::identifier(v))
        .ok_or((400, "Invalid capture turn".into()))?;
    let lease = data["lease"]
        .as_str()
        .filter(|v| server::identifier(v))
        .ok_or((400, "Invalid capture lease".into()))?;
    let jpeg = data["jpeg"].as_str().map(image).transpose()?;
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    let label = authenticate(&tx, device, secret)?;
    let found: Option<(String,String,String,i64,i64,Option<i64>)> = tx.query_row(
        "SELECT r.session,r.request,r.name,c.leased_at,c.lease_until,c.captured_at FROM ui_scheduled_captures c
         JOIN ui_schedule_runs r ON r.turn=c.turn WHERE c.turn=? AND c.device=? AND c.lease=? AND r.missed=0",
        params![turn,device,lease], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
    ).optional().map_err(db_error)?;
    let (session, request, name, leased_at, lease_until, captured) =
        found.ok_or((409, "Capture lease is no longer current".into()))?;
    if captured.is_some() {
        return Ok(json!({"received":true}));
    }
    if lease_until <= now {
        return Err((409, "Capture lease has expired".into()));
    }
    if let Some(jpeg) = jpeg {
        let captured_at = data["captured_at"]
            .as_i64()
            .filter(|at| *at >= leased_at - 5 && *at <= now + 5)
            .ok_or((
                400,
                "Capture timestamp is outside its lease. Check the device clock.".into(),
            ))?;
        let stamped = chrono::DateTime::from_timestamp(captured_at, 0)
            .ok_or((400, "Invalid capture time".into()))?;
        let caption = format!(
            "{}\nCaptured on {} at {}.",
            name,
            label,
            stamped.format("%Y-%m-%d %H:%M UTC")
        );
        save_capture(&tx, &session, &request, turn, &name, &caption, &jpeg)?;
        tx.execute(
            "UPDATE ui_scheduled_captures SET captured_at=? WHERE turn=?",
            params![captured_at, turn],
        )
        .map_err(db_error)?;
        tx.execute(
            "UPDATE ui_schedule_runs SET reason=NULL WHERE turn=?",
            [turn],
        )
        .map_err(db_error)?;
    } else {
        let reason = data["reason"]
            .as_str()
            .ok_or((400, "Report a capture or its availability reason".into()))?;
        tx.execute(
            "INSERT INTO ui_capture_attempts VALUES (?,?,?) ON CONFLICT(turn,device)
                    DO UPDATE SET retry_after=excluded.retry_after",
            params![turn, device, now + RETRY_SECONDS],
        )
        .map_err(db_error)?;
        tx.execute("UPDATE ui_scheduled_captures SET device=NULL,lease=NULL,leased_at=NULL,lease_until=NULL WHERE turn=?",[turn]).map_err(db_error)?;
        tx.execute(
            "UPDATE ui_schedule_runs SET reason=? WHERE turn=?",
            params![unavailable(reason), turn],
        )
        .map_err(db_error)?;
    }
    tx.commit().map_err(db_error)?;
    crate::ui_session_events::notify();
    Ok(json!({"received":true}))
}

fn save_capture(
    db: &Connection,
    session: &str,
    request: &str,
    turn: &str,
    name: &str,
    caption: &str,
    jpeg: &[u8],
) -> ApiResult<()> {
    use std::os::unix::fs::DirBuilderExt;
    let path = Path::new(
        db.path()
            .ok_or((500, "Capture storage unavailable".into()))?,
    );
    let folder = path
        .parent()
        .ok_or((500, "Capture storage unavailable".into()))?
        .join("sessions")
        .join(session)
        .join("artifacts");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .map_err(db_error)?;
    crate::browser_client::private(&folder).map_err(db_error)?;
    let filename = "scheduled-screenshot.jpg";
    let artifact = format!("artifacts/{filename}");
    let mut file = tempfile::NamedTempFile::new_in(&folder).map_err(db_error)?;
    file.write_all(jpeg).map_err(db_error)?;
    file.as_file().sync_all().map_err(db_error)?;
    file.persist(folder.join(filename)).map_err(db_error)?;
    let now = crate::ui_store::now();
    db.execute(
        "INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,?,?)",
        params![session, name, now, now],
    )
    .map_err(db_error)?;
    db.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES (?,?,?,?,'completed')",
        params![session,request,name,caption]).map_err(db_error)?;
    let sha256 = digest(jpeg);
    db.execute(
        "INSERT INTO ui_uploads VALUES (?,?,?,?,?,?)",
        params![
            session,
            artifact,
            filename,
            "image/jpeg",
            sha256,
            jpeg.len()
        ],
    )
    .map_err(db_error)?;
    db.execute(
        "INSERT INTO ui_turn_artifacts(chat_id,turn_id,path,sha256) VALUES (?,?,?,?)",
        params![session, turn, artifact, sha256],
    )
    .map_err(db_error)?;
    webui::insert_event(
        db,
        session,
        turn,
        "done",
        json!({"status":"success","message":caption,
        "scheduled_capture":true,"artifacts":[artifact],"turn_artifacts":[artifact],"sources":[]}),
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn expire(db: &Connection, now: i64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE ui_schedule_runs SET missed=1,reason=COALESCE(reason,'No approved device could capture the app window')
         WHERE missed=0 AND EXISTS(SELECT 1 FROM ui_scheduled_captures c
           WHERE c.turn=ui_schedule_runs.turn AND c.captured_at IS NULL AND c.expires<=?)",
        [now],
    )?;
    Ok(())
}
