//! Version 2 control authority, independent of Kageha and any model provider.
use crate::DesktopBackend;
use base64::Engine;
use fs2::FileExt;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    path::Path,
    time::{Duration, Instant},
};

const ACTIONS: &[&str] = &[
    "click",
    "move",
    "type_text",
    "press_key",
    "key_down",
    "key_up",
    "paste",
    "set_value",
    "scroll",
    "drag",
    "drag_handle",
    "perform_secondary_action",
    "select_text",
    "focus_window",
    "focus_element",
    "wait_until",
    "assert_ax",
];
const OPERATIONS: &[&str] = &[
    "info",
    "permissions",
    "activity",
    "list_apps",
    "list_windows",
    "launch_app",
    "observe",
    "inspect",
    "inspect_region",
    "resolve_text_range",
    "preview",
    "start_preview_stream",
    "poll_preview_frame",
    "stop_preview_stream",
    "acquire",
    "renew",
    "release",
    "execute",
    "execute_batch",
    "execute_script",
    "lookup_workflow",
    "receipt",
];
const MAX_RECEIPTS: i64 = 4096;

/// One controller owns one OS desktop, even when requests target different apps.
/// Call through a single serialized owner. Untrusted tenants need distinct OS sessions.
pub struct Controller<B> {
    backend: B,
    journal: Connection,
    _lock: File,
    _desktop_lock: Option<File>,
    epoch: String,
    lease: Option<Lease>,
    observation: Option<Observation>,
    preview: Option<Preview>,
    sequence: u64,
    hold: Option<String>,
    activity_revision: Option<String>,
    background_coverage: Option<u64>,
    authorize: Option<Authorizer>,
    capture_root: std::path::PathBuf,
    captures: std::collections::VecDeque<(String, std::path::PathBuf)>,
}
type Authorizer = Box<dyn FnMut(&str, &str, &Value) -> Result<(), String>>;
struct Lease {
    owner: String,
    token: String,
    expires: Instant,
    background: bool,
    virtual_display: bool,
    target: Option<(u64, u64)>,
    allowed_bundle_ids: Vec<String>,
    blocked_urls: Vec<String>,
}
struct Preview {
    owner: String,
    token: String,
    pid: u64,
    window: u64,
    expires: Instant,
    policy: CapturePolicy,
}
#[derive(Default)]
struct CapturePolicy {
    allowed_bundle_ids: Vec<String>,
    blocked_urls: Vec<String>,
}
impl CapturePolicy {
    fn apply(&self, args: &mut Value) {
        if !self.allowed_bundle_ids.is_empty() {
            args["allowed_bundle_ids"] = json!(self.allowed_bundle_ids);
        }
        if !self.blocked_urls.is_empty() {
            args["blocked_urls"] = json!(self.blocked_urls);
        }
    }
    fn extend_blocked_urls(&mut self, blocked_urls: Vec<String>) {
        for url in blocked_urls {
            if !self.blocked_urls.contains(&url) {
                self.blocked_urls.push(url);
            }
        }
    }
}
struct Observation {
    owner: String,
    token: String,
    pid: u64,
    window: u64,
    native_session: String,
    elements: HashSet<String>,
    labels: HashSet<String>,
    at: Instant,
}

fn fresh_nonce() -> Result<String, String> {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| error.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn error(code: &str, message: &str) -> Value {
    json!({"status":"error","error":{"code":code,"message":message},"execution_phase":"not_dispatched","retryable":false})
}
fn fields(value: &Value, allowed: &[&str]) -> Result<(), String> {
    let map = value.as_object().ok_or("expected an object")?;
    if map.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("unknown field".into());
    }
    Ok(())
}
fn identifier<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
        })
        .ok_or_else(|| format!("invalid {key}"))
}
fn positive(value: &Value, key: &str, maximum: u64) -> Result<u64, String> {
    value[key]
        .as_u64()
        .filter(|n| *n > 0 && *n <= maximum)
        .ok_or_else(|| format!("invalid {key}"))
}
fn owner(request: &Value) -> Result<String, String> {
    Ok(json!([
        identifier(request, "workspace_id")?,
        identifier(request, "client_id")?
    ])
    .to_string())
}
fn parse_string_list(value: &Value, key: &str) -> Result<Vec<String>, String> {
    let Some(raw) = value.get(key) else {
        return Ok(Vec::new());
    };
    let arr = raw
        .as_array()
        .ok_or_else(|| format!("{key} must be a string list"))?;
    if arr.len() > 128 {
        return Err(format!("{key} exceeds maximum 128 entries"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)
            .ok_or_else(|| format!("{key} entries must be non-empty strings"))?;
        out.push(s.to_owned());
    }
    Ok(out)
}
fn classify_activity_pause(message: &str) -> &'static str {
    if message.to_lowercase().contains("screen is locked") {
        "screen_locked"
    } else {
        "monitor_unavailable"
    }
}
fn cleanup_orphaned_captures(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl<B: DesktopBackend> Controller<B> {
    /// Journal parent must be private. Never use a shared journal across OS desktops.
    /// A crashed pending dispatch remains `unknown`; neither restart nor duplicate
    /// request IDs will replay it. Stored replies contain no action text/arguments.
    pub fn open(backend: B, path: &Path) -> Result<Self, String> {
        let desktop_lock = backend.desktop_id().map(lock_desktop).transpose()?;
        #[cfg(unix)]
        let lock = {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or("journal parent required")?;
            let metadata = std::fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
            if !metadata.is_dir()
                || metadata.permissions().mode() & 0o077 != 0
                || metadata.uid() != unsafe { libc::geteuid() }
            {
                return Err("journal parent must be an owned private directory".into());
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)
                .map_err(|e| e.to_string())?;
            let metadata = file.metadata().map_err(|e| e.to_string())?;
            if !metadata.is_file()
                || metadata.permissions().mode() & 0o077 != 0
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.nlink() != 1
            {
                return Err("journal must be an owned private regular file".into());
            }
            drop(file);
            // flock on the database itself conflicts with SQLite locking on macOS.
            // Keep the lifetime owner lock in its own private sidecar.
            let lock_path = path.with_file_name(format!(
                "{}.owner.lock",
                path.file_name()
                    .ok_or("journal file name required")?
                    .to_string_lossy()
            ));
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(lock_path)
                .map_err(|e| e.to_string())?;
            let metadata = lock.metadata().map_err(|e| e.to_string())?;
            if !metadata.is_file()
                || metadata.permissions().mode() & 0o077 != 0
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.nlink() != 1
            {
                return Err("journal lock must be an owned private regular file".into());
            }
            lock.try_lock_exclusive()
                .map_err(|_| "journal already has a live controller")?;
            lock
        };
        #[cfg(not(unix))]
        return Err("private journal storage is not implemented on this OS".into());
        #[cfg(unix)]
        {
            let journal = Connection::open(path).map_err(|e| e.to_string())?;
            journal
                .execute_batch(
                    "PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;
                CREATE TABLE IF NOT EXISTS receipts (
                    owner TEXT NOT NULL, request_id TEXT NOT NULL, intent TEXT NOT NULL,
                    epoch TEXT NOT NULL, response TEXT,
                    PRIMARY KEY(owner, request_id));
                CREATE TABLE IF NOT EXISTS receipts_archive (
                    owner TEXT NOT NULL, request_id TEXT NOT NULL, intent TEXT NOT NULL,
                    epoch TEXT NOT NULL, response TEXT NOT NULL,
                    archived_at INTEGER NOT NULL DEFAULT (strftime('%s','now')),
                    PRIMARY KEY(owner, request_id));
                CREATE TABLE IF NOT EXISTS control_state(key TEXT PRIMARY KEY,value TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS workflow_cache(
                    cache_key TEXT PRIMARY KEY,
                    bundle_id TEXT NOT NULL,
                    anchor_label TEXT NOT NULL,
                    steps_json TEXT NOT NULL,
                    script_sha256 TEXT NOT NULL,
                    hits INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT (strftime('%s','now')));",
                )
                .map_err(|e| e.to_string())?;
            let capture_root = path.with_file_name(format!(
                "{}.captures",
                path.file_name()
                    .ok_or("journal file name required")?
                    .to_string_lossy()
            ));
            cleanup_orphaned_captures(&capture_root);
            let stored_hold: Option<String> = journal
                .query_row(
                    "SELECT value FROM control_state WHERE key='hold'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let armed: Option<String> = journal
                .query_row(
                    "SELECT value FROM control_state WHERE key='armed'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let hold = stored_hold
                .or_else(|| (armed.as_deref() == Some("1")).then(|| "helper_restarted".into()));
            if let Some(reason) = hold.as_ref() {
                journal.execute("INSERT INTO control_state(key,value) VALUES('hold',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[reason]).map_err(|e|e.to_string())?;
            }
            Ok(Self {
                backend,
                journal,
                _lock: lock,
                _desktop_lock: desktop_lock,
                epoch: format!("computer-{}", fresh_nonce()?),
                lease: None,
                observation: None,
                preview: None,
                sequence: 0,
                hold,
                activity_revision: None,
                background_coverage: None,
                authorize: None,
                capture_root,
                captures: Default::default(),
            })
        }
    }

    fn persist_control(&self, key: &str, value: &str) -> Result<(), String> {
        self.journal.execute("INSERT INTO control_state(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value]).map(|_|()).map_err(|e|e.to_string())
    }
    fn pause_for_intervention(&mut self, reason: &str) -> Result<(), String> {
        self.hold = Some(reason.into());
        self.backend.release_held_inputs();
        if self.virtual_lease() {
            let _ = self.backend.call("release_virtual_display", json!({}));
        }
        if self.background_lease() {
            self.backend.clear_background_activity();
        }
        self.lease = None;
        self.observation = None;
        self.activity_revision = None;
        self.background_coverage = None;
        // The armed marker remains set if persisting the reason fails, so a
        // restart still requires operator review instead of clearing authority.
        self.persist_control("hold", reason)
    }
    fn background_lease(&self) -> bool {
        self.lease.as_ref().is_some_and(|lease| lease.background)
    }
    fn virtual_lease(&self) -> bool {
        self.lease.as_ref().is_some_and(|lease| lease.virtual_display)
    }
    fn sample_activity(&mut self) -> Result<Option<Value>, String> {
        let activity = self.backend.input_activity()?;
        if let Some(value) = activity.as_ref() {
            Self::check_activity(value)?;
        } else if self.backend.desktop_id().is_some() {
            return Err("Production adapter has no human-input monitor".into());
        }
        Ok(activity)
    }
    fn check_activity(value: &Value) -> Result<(), String> {
        if value["screen_locked"] == true || value["unavailable_reason"] == "screen_locked" {
            return Err("macOS screen is locked; unlock the screen before computer control".into());
        }
        if value["available"] != true
            || !value["revision"].as_str().is_some_and(|s| !s.is_empty() && s.len() <= 256)
            || !value["active"].is_boolean()
        {
            return Err(if value["unavailable_reason"] == "secure_input" { "macOS Secure Input is active; finish the secure input session before returning computer control" } else { "Human-input monitoring is unavailable; enable Input Monitoring for Kageha Computer" }.into());
        }
        Ok(())
    }
    fn background_activity(&mut self, pid: u64, window: u64) -> Result<Value, String> {
        let value = self.backend.background_activity(pid, window)?;
        Self::check_activity(&value)?;
        if !value["coverage_revision"].is_u64() {
            return Err("Background input monitoring did not report coverage".into());
        }
        Ok(value)
    }
    fn sync_activity(&mut self) -> Result<(), String> {
        if self.virtual_lease() {
            return Ok(());
        }
        let Some(expected) = self.activity_revision.clone() else {
            return Ok(());
        };
        if let Some((pid, window)) = self.lease.as_ref().and_then(|lease| lease.target) {
            match self.background_activity(pid, window) {
                Ok(value) if value["coverage_revision"].as_u64() != self.background_coverage => {
                    self.pause_for_intervention("monitor_unavailable")?;
                }
                Ok(value) if value["active"] == false && value["revision"] == expected => {}
                Ok(_) => {
                    self.backend.release_held_inputs();
                    self.observation = None;
                    self.activity_revision = None;
                }
                Err(ref message) => {
                    self.pause_for_intervention(classify_activity_pause(message))?;
                }
            }
            return Ok(());
        }
        match self.sample_activity() {
            // Hardware state can briefly include our own posted key-down before its
            // queued key-up is processed. Once monitoring has started, external
            // events are identified by the tap revision, not that state.
            Ok(Some(value)) if value["revision"] == expected => Ok(()),
            Ok(Some(_)) => self.pause_for_intervention("human_input"),
            Err(ref message) => self.pause_for_intervention(classify_activity_pause(message)),
            Ok(None) => self.pause_for_intervention("monitor_unavailable"),
        }
    }
    /// Host-only operator gesture. Never exposed as an agent operation.
    /// It clears a pause, not a receipt, and grants no lease or observation.
    pub fn resume_control(&mut self) -> Result<(), String> {
        if self
            .sample_activity()?
            .as_ref()
            .is_some_and(|v| v["active"] == true)
        {
            return Err("Release physical keys/buttons before returning computer control".into());
        }
        self.journal
            .execute_batch(
                "BEGIN IMMEDIATE; DELETE FROM control_state WHERE key IN ('hold','armed'); COMMIT;",
            )
            .map_err(|e| e.to_string())?;
        self.hold = None;
        self.lease = None;
        self.observation = None;
        self.activity_revision = None;
        self.background_coverage = None;
        Ok(())
    }

    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// Return pixels only from a capture this controller issued for this exact
    /// observation. Never open an arbitrary path supplied by a model or result.
    pub fn observation_image(&self, reply: &Value) -> Result<Option<(String, String)>, String> {
        let Some(token) = reply["observation_id"]
            .as_str()
            .or_else(|| reply["inspection_id"].as_str())
        else {
            return Ok(None);
        };
        let Some((_, path)) = self.captures.iter().find(|(id, _)| id == token) else {
            return Ok(None);
        };
        read_image(path).map(Some)
    }

    fn capture_policy(&self, who: &str) -> CapturePolicy {
        self.lease.as_ref().filter(|lease| lease.owner == who).map_or_else(
            CapturePolicy::default,
            |lease| CapturePolicy {
                allowed_bundle_ids: lease.allowed_bundle_ids.clone(),
                blocked_urls: lease.blocked_urls.clone(),
            },
        )
    }

    /// Short-lived read-only frames never replace an actionable observation.
    fn preview(&mut self, who: &str, args: &Value) -> Result<Value, String> {
        fields(args, &["preview_id"])?;
        let id = identifier(args, "preview_id")?;
        let Some(grant) = self
            .preview
            .as_ref()
            .filter(|p| p.owner == who && p.token == id && p.expires > Instant::now())
        else {
            return Ok(error(
                "preview_expired",
                "Observe this window again to grant a new read-only preview",
            ));
        };
        let (pid, window) = (grant.pid, grant.window);
        let mut args = json!({"pid":pid,"window_id":window,"image_format":"jpeg","max_image_dimension":1280});
        grant.policy.apply(&mut args);
        private_capture_directory(&self.capture_root)?;
        let frame_token = self.token("preview-frame");
        let path = self.capture_root.join(format!("{frame_token}.jpg"));
        args["screenshot_out_file"] = json!(path);
        let reply = self.backend.call("capture_window", args);
        let result = match reply {
            Ok(value) if value["pid"] == pid && value["window_id"] == window && value["screenshot_file_path"].as_str() == path.to_str() => read_image(&path).map(|(mime,data)| json!({"status":"ok","result":{"pid":pid,"window_id":window,"image":{"mime_type":mime,"data":data},"width":value["width"],"height":value["height"]}})),
            Ok(_) => Ok(error("preview_binding_failed", "Native preview did not match the granted window")),
            Err(message) => Ok(error("preview_unavailable", &message)),
        };
        let _ = std::fs::remove_file(path);
        result
    }

    fn preview_stream(&mut self, who: &str, op: &str, args: &Value) -> Result<Value, String> {
        match op {
            "start_preview_stream" => {
                fields(args, &["preview_id", "max_image_dimension", "fps", "codec"])?;
                let id = identifier(args, "preview_id")?;
                let Some(grant) = self
                    .preview
                    .as_ref()
                    .filter(|p| p.owner == who && p.token == id && p.expires > Instant::now())
                else {
                    return Ok(error(
                        "preview_expired",
                        "Observe this window again to grant a new read-only preview",
                    ));
                };
                let max_dim = match args.get("max_image_dimension") {
                    None => 960,
                    Some(_) => positive(args, "max_image_dimension", 1920)?,
                };
                let fps = match args.get("fps") {
                    None => 4,
                    Some(_) => positive(args, "fps", 60)?,
                };
                let codec = match args.get("codec") {
                    None => "jpeg",
                    Some(v) => match v.as_str() {
                        Some("jpeg") => "jpeg",
                        Some("h264") => "h264",
                        _ => return Err("codec must be 'jpeg' or 'h264'".into()),
                    },
                };
                let mut call_args = json!({
                    "pid": grant.pid,
                    "window_id": grant.window,
                    "max_image_dimension": max_dim,
                    "fps": fps,
                    "codec": codec,
                });
                grant.policy.apply(&mut call_args);
                Ok(match self.backend.call("start_preview_stream", call_args) {
                    Ok(value) => json!({"status":"ok","result":value}),
                    Err(message) => error("preview_unavailable", &message),
                })
            }
            "poll_preview_frame" => {
                fields(args, &["preview_id", "after_seq", "drain"])?;
                let id = identifier(args, "preview_id")?;
                let Some(grant) = self
                    .preview
                    .as_ref()
                    .filter(|p| p.owner == who && p.token == id && p.expires > Instant::now())
                else {
                    return Ok(error(
                        "preview_expired",
                        "Observe this window again to grant a new read-only preview",
                    ));
                };
                let after_seq = args.get("after_seq").and_then(Value::as_u64).unwrap_or(0);
                let drain = match args.get("drain") {
                    None => false,
                    Some(v) => v
                        .as_bool()
                        .ok_or_else(|| "drain must be a boolean".to_owned())?,
                };
                let mut call_args = json!({"pid":grant.pid,"window_id":grant.window,"after_seq":after_seq,"drain":drain});
                grant.policy.apply(&mut call_args);
                Ok(match self.backend.call("poll_preview_frame", call_args) {
                    Ok(value) if value["pid"] != grant.pid || value["window_id"] != grant.window =>
                        error("preview_binding_failed", "Native stream did not match the granted window"),
                    Ok(value) => json!({"status":"ok","result":value}),
                    Err(message) => error("preview_unavailable", &message),
                })
            }
            _ => {
                fields(args, &[])?;
                Ok(match self.backend.call("stop_preview_stream", json!({})) {
                    Ok(value) => json!({"status":"ok","result":value}),
                    Err(message) => error("preview_unavailable", &message),
                })
            }
        }
    }

    /// Host-only policy hook, denied by default. Receives immutable resolved
    /// arguments (including exact pid/window/session) immediately before journal
    /// admission. An agent cannot install or change this callback via RPC.
    /// The host must authenticate scope labels before routing remote requests.
    pub fn set_authorizer<F>(&mut self, authorize: F)
    where
        F: FnMut(&str, &str, &Value) -> Result<(), String> + 'static,
    {
        self.authorize = Some(Box::new(authorize));
    }

    /// Host-only takeover, deliberately absent from the agent operation catalog.
    /// It prevents later input; an OS call already entered cannot be cancelled.
    pub fn take_control(&mut self) {
        self.backend.release_held_inputs();
        if self.virtual_lease() {
            let _ = self.backend.call("release_virtual_display", json!({}));
        }
        if self.background_lease() {
            self.backend.clear_background_activity();
        }
        self.lease = None;
        self.observation = None;
        self.activity_revision = None;
        self.background_coverage = None;
        if self.hold.is_none() {
            let _ = self.persist_control("armed", "0");
        }
    }

    fn token(&mut self, prefix: &str) -> String {
        self.sequence += 1;
        format!("{prefix}-{}-{}", self.epoch, self.sequence)
    }
    fn lease_valid(&self, who: &str, args: &Value) -> bool {
        self.lease.as_ref().is_some_and(|lease| {
            lease.owner == who
                && lease.token == args["lease_id"].as_str().unwrap_or("")
                && Instant::now() < lease.expires
        })
    }
    fn receipt(&self, who: &str, request_id: &str) -> Result<Option<(String, Value)>, String> {
        let mut record: Option<(String, String, Option<String>)> = self
            .journal
            .query_row(
                "SELECT intent, epoch, response FROM receipts WHERE owner=? AND request_id=?",
                params![who, request_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if record.is_none() {
            record = self
                .journal
                .query_row(
                    "SELECT intent, epoch, response FROM receipts_archive WHERE owner=? AND request_id=?",
                    params![who, request_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
        }
        record.map(|(intent, epoch, response)| {
            let response = match response {
                Some(text) => serde_json::from_str(&text).map_err(|e| e.to_string())?,
                None => json!({"status":"unknown","execution_phase":"dispatch_started","receipt":{"request_id":request_id,"service_epoch":epoch,"state":"unknown"},"retryable":false,"summary":"Dispatch was reserved but its outcome was not recorded. Inspect fresh state; do not replay input."}),
            };
            Ok((intent, response))
        }).transpose()
    }

    fn ensure_receipt_capacity(&self) -> Result<bool, String> {
        let count: i64 = self
            .journal
            .query_row("SELECT COUNT(*) FROM receipts", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        if count < MAX_RECEIPTS {
            return Ok(true);
        }
        let target_archive = (count - MAX_RECEIPTS + 64).max(1);
        let mut stmt = self
            .journal
            .prepare(
                "SELECT rowid, owner, request_id, intent, epoch, response FROM receipts WHERE response IS NOT NULL ORDER BY rowid ASC LIMIT ?",
            )
            .map_err(|e| e.to_string())?;
        let candidates: Vec<(i64, String, String, String, String, String)> = stmt
            .query_map([target_archive * 4], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let mut archived = 0i64;
        self.journal
            .execute_batch("BEGIN IMMEDIATE;")
            .map_err(|e| e.to_string())?;
        for (rowid, row_owner, req_id, intent, epoch, response) in candidates {
            if archived >= target_archive {
                break;
            }
            let is_unknown = serde_json::from_str::<Value>(&response)
                .ok()
                .is_some_and(|v| v["receipt"]["state"] == "unknown");
            if is_unknown {
                continue;
            }
            self.journal
                .execute(
                    "INSERT OR IGNORE INTO receipts_archive(owner,request_id,intent,epoch,response) VALUES(?,?,?,?,?)",
                    params![row_owner, req_id, intent, epoch, response],
                )
                .map_err(|e| e.to_string())?;
            self.journal
                .execute("DELETE FROM receipts WHERE rowid=?", [rowid])
                .map_err(|e| e.to_string())?;
            archived += 1;
        }
        self.journal
            .execute_batch("COMMIT;")
            .map_err(|e| e.to_string())?;
        let after: i64 = self
            .journal
            .query_row("SELECT COUNT(*) FROM receipts", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        Ok(after < MAX_RECEIPTS)
    }

    /// Strict JSON RPC payload. Scope labels are routing, not authentication.
    /// Embed behind authenticated host transport or use an owned stdio process.
    pub fn handle(&mut self, request: Value) -> Value {
        let mut reply = match self.handle_inner(&request) {
            Ok(value) => value,
            Err(message) => error("invalid_request", &message),
        };
        if let Some(reason) = self.hold.as_ref() {
            reply["control"] =
                json!({"owner":"user","reason":reason,"operator_resume_required":true});
        }
        reply
    }
    fn handle_inner(&mut self, request: &Value) -> Result<Value, String> {
        fields(
            request,
            &[
                "protocol",
                "workspace_id",
                "client_id",
                "request_id",
                "service_epoch",
                "operation",
                "args",
            ],
        )?;
        if request["protocol"] != 2 {
            return Ok(error("protocol_mismatch", "computer protocol 2 required"));
        }
        let who = owner(request)?;
        let request_id = identifier(request, "request_id")?;
        let op = request["operation"].as_str().ok_or("operation required")?;
        let args = request.get("args").ok_or("args required")?;
        if !args.is_object() {
            return Err("args must be an object".into());
        }
        if op == "info" {
            fields(args, &[])?;
            return Ok(
                json!({"status":"ok","protocol":2,"service_epoch":self.epoch,"process_id":std::process::id(),"operations":OPERATIONS,"actions":ACTIONS,
                "limits":{"lease_ms":60000,"observation_ms":30000,"receipts":MAX_RECEIPTS},
                "host_takeover":true,"input_authorized":self.authorize.is_some(),"background_accessibility":self.backend.supports_background_accessibility(),"background_window_pointer":self.backend.supports_background_pointer(),"automatic_input_retry":false,"tenant_isolation":"one trusted desktop owner per process"}),
            );
        }
        // Receipt lookup intentionally survives epoch changes. It cannot dispatch.
        if op == "receipt" {
            fields(args, &["request_id"])?;
            let lookup = identifier(args, "request_id")?;
            return Ok(self
                .receipt(&who, lookup)?
                .map(|(_, value)| value)
                .unwrap_or_else(|| {
                    error(
                        "receipt_not_found",
                        "no admitted action with this request id",
                    )
                }));
        }
        if request["service_epoch"].as_str() != Some(&self.epoch) {
            return Ok(error(
                "service_epoch_stale",
                "Connect to this controller and observe again after restart",
            ));
        }
        if [
            "acquire",
            "renew",
            "release",
            "observe",
            "execute",
            "execute_batch",
            "activity",
            "preview",
        ]
        .contains(&op)
        {
            self.sync_activity()?;
        }
        match op {
            "activity" => {
                fields(args, &[])?;
                Ok(json!({"status":"ok","result":self.backend.input_activity()?}))
            }
            "acquire" => {
                fields(
                    args,
                    &[
                        "ttl_ms",
                        "background",
                        "mode",
                        "allowed_bundle_ids",
                        "blocked_urls",
                    ],
                )?;
                let ttl = positive(args, "ttl_ms", 60000)?;
                let mode = match args.get("mode") {
                    None => None,
                    Some(v) => match v.as_str() {
                        Some(m @ ("foreground" | "background" | "virtual")) => Some(m),
                        _ => return Err("mode must be 'foreground', 'background', or 'virtual'".into()),
                    },
                };
                let background = match (mode, args.get("background")) {
                    (Some("foreground"), _) => false,
                    (Some(_), _) => true,
                    (None, Some(value)) => value.as_bool().ok_or("background must be boolean")?,
                    (None, None) => false,
                };
                let virtual_display = mode == Some("virtual");
                let allowed_bundle_ids = parse_string_list(args, "allowed_bundle_ids")?;
                let blocked_urls = parse_string_list(args, "blocked_urls")?;
                if background && !virtual_display && !self.backend.supports_background_accessibility()
                    && !self.backend.supports_background_pointer() {
                    return Ok(error("background_action_unavailable", "This computer helper does not support window-scoped input"));
                }
                if self.hold.is_some() {
                    return Ok(error(
                        "human_intervention",
                        "Computer control is paused; an operator must explicitly return control",
                    ));
                }
                if self
                    .lease
                    .as_ref()
                    .is_some_and(|lease| Instant::now() < lease.expires)
                {
                    return Ok(error(
                        "desktop_busy",
                        "desktop already has a live owner; renew or explicitly release it",
                    ));
                }
                let mut virtual_info = Value::Null;
                if virtual_display {
                    match self
                        .backend
                        .call("acquire_virtual_display", json!({"width": 1920, "height": 1080}))
                    {
                        Ok(val) if val["ok"] == true => {
                            virtual_info = val;
                        }
                        Ok(val) => {
                            let msg = val["error"]
                                .as_str()
                                .unwrap_or("Virtual display unavailable");
                            return Ok(error("virtual_display_unavailable", msg));
                        }
                        Err(msg) => {
                            return Ok(error("virtual_display_unavailable", &msg));
                        }
                    }
                }
                if self.background_lease() {
                    self.backend.clear_background_activity();
                }
                self.activity_revision = if virtual_display {
                    None
                } else if self.authorize.is_some() {
                    match self.sample_activity() {
                        Ok(Some(value)) if background || value["active"] == false => {
                            self.persist_control("armed", "1")?;
                            (!background).then(|| value["revision"].as_str().unwrap().into())
                        }
                        Ok(None) if !background => None,
                        Ok(None) => return Ok(error("input_monitor_unavailable", "Background input requires an active input monitor")),
                        Ok(Some(_)) => {
                            self.pause_for_intervention("human_input")?;
                            return Ok(error(
                                "human_intervention",
                                "Physical input is active; an operator must return control",
                            ));
                        }
                        Err(message) => {
                            let reason = classify_activity_pause(&message);
                            self.pause_for_intervention(reason)?;
                            let code = if reason == "screen_locked" {
                                "screen_locked"
                            } else {
                                "input_monitor_unavailable"
                            };
                            return Ok(error(code, &message));
                        }
                    }
                } else {
                    None
                };
                self.preview = None;
                let token = self.token("lease");
                self.lease = Some(Lease {
                    owner: who,
                    token: token.clone(),
                    expires: Instant::now() + Duration::from_millis(ttl),
                    background,
                    virtual_display,
                    target: None,
                    allowed_bundle_ids,
                    blocked_urls,
                });
                self.observation = None;
                let mut out = json!({"status":"ok","lease_id":token,"expires_in_ms":ttl,"mode": mode.unwrap_or(if background { "background" } else { "foreground" })});
                if !virtual_info.is_null() {
                    out["virtual_display"] = virtual_info;
                }
                Ok(out)
            }
            "renew" | "release" => {
                fields(
                    args,
                    if op == "renew" {
                        &["lease_id", "ttl_ms"]
                    } else {
                        &["lease_id"]
                    },
                )?;
                // The owner can disarm an expired lease if it has not been replaced.
                if !(if op == "release" {
                    self.lease.as_ref().is_some_and(|lease| lease.owner == who
                        && Some(lease.token.as_str()) == args["lease_id"].as_str())
                } else {
                    self.lease_valid(&who, args)
                }) {
                    return Ok(error(
                        "lease_invalid",
                        "desktop lease expired or belongs to another owner",
                    ));
                }
                if op == "renew" {
                    let ttl = positive(args, "ttl_ms", 60000)?;
                    self.lease.as_mut().unwrap().expires =
                        Instant::now() + Duration::from_millis(ttl);
                } else {
                    self.take_control();
                }
                Ok(json!({"status":"ok"}))
            }
            "permissions" | "list_apps" | "list_windows" => {
                fields(args, if op == "list_windows" { &["pid"] } else { &[] })?;
                if op == "list_windows" {
                    positive(args, "pid", i32::MAX as u64)?;
                }
                let method = match op {
                    "permissions" => "check_permissions",
                    "list_apps" => "list_apps",
                    _ => "list_windows",
                };
                Ok(match self.backend.call(method, args.clone()) {
                    Ok(value) => json!({"status":"ok","result":value}),
                    Err(message) => error("observation_failed", &message),
                })
            }
            "observe" => self.observe(&who, args),
            "inspect" => self.inspect(&who, args),
            "inspect_region" => self.inspect_region(&who, args),
            "resolve_text_range" => self.resolve_text_range(&who, args),
            "preview" => self.preview(&who, args),
            "start_preview_stream" | "poll_preview_frame" | "stop_preview_stream" => {
                self.preview_stream(&who, op, args)
            }
            "execute" => self.execute(&who, request_id, args),
            "execute_batch" => self.execute_batch(&who, request_id, args),
            "execute_script" => self.execute_script(&who, request_id, args),
            "lookup_workflow" => self.lookup_workflow(&who, args),
            "launch_app" => self.launch_app(&who, request_id, args),
            _ => Ok(error(
                "unsupported_operation",
                "operation is not advertised by this controller",
            )),
        }
    }
    fn launch_app(&mut self, who: &str, request_id: &str, args: &Value) -> Result<Value, String> {
        fields(
            args,
            &[
                "bundle_id",
                "name",
                "reveal_path",
                "activate",
                "allowed_bundle_ids",
            ],
        )?;
        let intent = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(args).map_err(|e| e.to_string())?)
        );
        if let Some((stored, receipt)) = self.receipt(who, request_id)? {
            return Ok(if stored == intent {
                receipt
            } else {
                error(
                    "request_id_conflict",
                    "request id was admitted for different arguments; no app launch sent",
                )
            });
        }
        if self.hold.is_some() {
            return Ok(error(
                "human_intervention",
                "Computer control is paused; an operator must explicitly return control",
            ));
        }
        let bundle_id = args
            .get("bundle_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(id) = bundle_id {
            if id.len() > 255 || id.chars().any(char::is_control) {
                return Err("invalid bundle_id".into());
            }
        }
        if let Some(n) = name {
            if n.len() > 255 || n.chars().any(char::is_control) {
                return Err("invalid app name".into());
            }
        }
        if bundle_id.is_none() && name.is_none() {
            return Err("launch_app requires bundle_id or name".into());
        }
        let reveal_path = match args.get("reveal_path") {
            None => None,
            Some(v) => {
                let p = v
                    .as_str()
                    .filter(|p| {
                        Path::new(p).is_absolute()
                            && p.len() <= 4096
                            && !p.chars().any(char::is_control)
                    })
                    .ok_or("reveal_path requires an absolute non-control path")?;
                if bundle_id != Some("com.apple.finder") {
                    return Err("reveal_path is only permitted with com.apple.finder".into());
                }
                Some(p.to_owned())
            }
        };
        let activate = match args.get("activate") {
            None => false,
            Some(v) => v.as_bool().ok_or("activate must be boolean")?,
        };
        let mut allowed = parse_string_list(args, "allowed_bundle_ids")?;
        if allowed.is_empty() {
            if let Some(lease) = self
                .lease
                .as_ref()
                .filter(|l| l.owner == who && Instant::now() < l.expires)
            {
                allowed = lease.allowed_bundle_ids.clone();
            }
        }
        if let Some(id) = bundle_id {
            if let Err(msg) = validate_bundle_policy(id, &allowed) {
                return Ok(error("app_denied", &msg));
            }
        }
        let mut native = json!({"activate": activate});
        if let Some(id) = bundle_id {
            native["bundle_id"] = json!(id);
        }
        if let Some(n) = name {
            native["name"] = json!(n);
        }
        if let Some(p) = reveal_path {
            native["reveal_path"] = json!(p);
        }
        if !allowed.is_empty() {
            native["allowed_bundle_ids"] = json!(allowed);
        }
        let authorization = match self.authorize.as_mut() {
            Some(authorize) => authorize(who, "launch_app", &native),
            None => Err("Host has not authorized native app launching for this controller".into()),
        };
        if let Err(message) = authorization {
            return Ok(error("authorization_required", &message));
        }
        if !self.ensure_receipt_capacity()? {
            return Ok(error(
                "journal_capacity",
                "action journal is full of unresolved receipts; resolve them first",
            ));
        }
        self.journal
            .execute(
                "INSERT INTO receipts(owner,request_id,intent,epoch) VALUES(?,?,?,?)",
                params![who, request_id, intent, self.epoch],
            )
            .map_err(|e| e.to_string())?;
        let (state, phase, result, message) = match self.backend.call("launch_app", native) {
            Ok(value) if value["ok"] == false && value["execution_phase"] == "not_dispatched" => {
                let message = value["error"]["message"]
                    .as_str()
                    .unwrap_or("Native launch refused target application")
                    .to_owned();
                ("not_dispatched", "not_dispatched", value, Some(message))
            }
            Ok(value) if value["ok"] == true => ("verified", "effect_verified", value, None),
            Ok(value) => (
                "unknown",
                "dispatch_started",
                value,
                Some("native app launch did not establish its outcome".to_owned()),
            ),
            Err(message) => {
                if message.contains("app_denied") {
                    (
                        "not_dispatched",
                        "not_dispatched",
                        json!({"error":{"code":"app_denied","message":message}}),
                        Some(message),
                    )
                } else {
                    ("unknown", "dispatch_started", Value::Null, Some(message))
                }
            }
        };
        let mut reply = json!({
            "status": match state { "unknown" => "unknown", "not_dispatched" => "error", _ => "ok" },
            "execution_phase": phase,
            "receipt": {"request_id": request_id, "service_epoch": self.epoch, "state": state},
            "result": result,
            "retryable": false
        });
        if let Some(message) = message {
            let code = if state == "not_dispatched" {
                if message.contains("app_denied") {
                    "app_denied"
                } else {
                    "native_preflight_refused"
                }
            } else {
                "native_outcome_unknown"
            };
            reply["error"] = json!({"code": code, "message": message});
        }
        if self
            .journal
            .execute(
                "UPDATE receipts SET response=? WHERE owner=? AND request_id=?",
                params![reply.to_string(), who, request_id],
            )
            .is_err()
        {
            return Ok(json!({
                "status":"unknown",
                "execution_phase":"dispatch_started",
                "receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":"unknown"},
                "retryable":false,
                "summary":"App launch outcome could not be persisted. Inspect apps; do not repeat."
            }));
        }
        Ok(reply)
    }
    /// Recovery reads remain possible while input is held. Inspection never
    /// creates an actionable observation or grants an input lease.
    fn inspect(&mut self, who: &str, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        fields(
            args,
            &[
                "pid",
                "window_id",
                "expected_bundle_id",
                "include_accessibility_tree",
                "include_screenshot",
                "include_marks",
                "max_elements",
                "max_image_dimension",
                "disable_diff",
                "include_menubar",
                "condense",
                "blocked_urls",
            ],
        )?;
        let pid = positive(args, "pid", i32::MAX as u64)?;
        let window = positive(args, "window_id", u32::MAX as u64)?;
        let screenshot = match args.get("include_screenshot") {
            None => false,
            Some(v) => v.as_bool().ok_or("include_screenshot must be boolean")?,
        };
        let include_ax = match args.get("include_accessibility_tree") {
            None => true,
            Some(value) => value.as_bool().ok_or("include_accessibility_tree must be boolean")?,
        };
        if !include_ax && !screenshot {
            return Err("inspection must request Accessibility or a screenshot".into());
        }
        let expected_bundle = args.get("expected_bundle_id").map(|value| {
            value.as_str().filter(|id| !id.is_empty() && id.len() <= 160)
                .ok_or("expected_bundle_id must be a bundle identifier")
        }).transpose()?;
        let include_marks = match args.get("include_marks") {
            None => false,
            Some(v) => v.as_bool().ok_or("include_marks must be boolean")?,
        };
        let disable_diff = match args.get("disable_diff") {
            None => false,
            Some(v) => v.as_bool().ok_or("disable_diff must be boolean")?,
        };
        let include_menubar = match args.get("include_menubar") {
            None => false,
            Some(v) => v.as_bool().ok_or("include_menubar must be boolean")?,
        };
        let condense = match args.get("condense") {
            None => true,
            Some(v) => v.as_bool().ok_or("condense must be boolean")?,
        };
        let mut policy = self.capture_policy(who);
        policy.extend_blocked_urls(parse_string_list(args, "blocked_urls")?);
        let token = self.token("inspection");
        let cap = match args.get("max_elements") {
            None => 400,
            Some(_) => positive(args, "max_elements", 2000)?,
        };
        let dimension = match args.get("max_image_dimension") {
            None => 1280,
            Some(_) => positive(args, "max_image_dimension", 4096)?,
        };
        let mut native = json!({"pid":pid,"window_id":window,"session":token,"include_screenshot":screenshot,"include_marks":include_marks,"include_accessibility_tree":include_ax,"max_elements":cap,"max_image_dimension":dimension,"image_format":"jpeg","disable_diff":disable_diff,"include_menubar":include_menubar,"condense":condense});
        if let Some(id) = expected_bundle {
            if !policy.allowed_bundle_ids.is_empty()
                && !policy.allowed_bundle_ids.iter().any(|allowed| allowed.eq_ignore_ascii_case(id))
            {
                return Ok(error("target_denied", "Requested bundle is outside the desktop lease"));
            }
            policy.allowed_bundle_ids = vec![id.to_owned()];
        }
        policy.apply(&mut native);
        let capture = if screenshot {
            private_capture_directory(&self.capture_root)?;
            let path = self.capture_root.join(format!("{token}.jpg"));
            native["screenshot_out_file"] = json!(path);
            Some(path)
        } else {
            None
        };
        let grounding_started = Instant::now();
        let value = self.backend.call("get_window_state", native)?;
        let grounding_ms = grounding_started.elapsed().as_secs_f64() * 1000.0;
        if value["ok"] != true || value["pid"] != pid || value["window_id"] != window
            || expected_bundle.is_some_and(|id| value["bundle_id"] != id) {
            if let Some(path) = &capture {
                let _ = std::fs::remove_file(path);
            }
            return Ok(error(
                "target_changed",
                "Inspection did not match the requested exact window",
            ));
        }
        if let Some(path) = capture {
            if value["screenshot_file_path"].as_str() != path.to_str() {
                return Ok(error(
                    "capture_binding_failed",
                    "Inspection capture path did not match",
                ));
            }
            self.captures.push_back((token.clone(), path));
            while self.captures.len() > 8 {
                if let Some((_, old)) = self.captures.pop_front() {
                    let _ = std::fs::remove_file(old);
                }
            }
        }
        let preview = self.token("preview");
        self.preview = Some(Preview {
            owner: who.into(),
            token: preview.clone(),
            pid,
            window,
            expires: Instant::now() + Duration::from_secs(60),
            policy,
        });
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(json!({
            "status":"ok",
            "read_only":true,
            "inspection_id":token,
            "preview_id":preview,
            "result":value,
            "telemetry":{"span":"computer_use.inspect","grounding_ms":grounding_ms,"total_ms":total_ms}
        }))
    }

    fn resolve_text_range(&mut self, who: &str, args: &Value) -> Result<Value, String> {
        fields(
            args,
            &[
                "observation_id",
                "element_token",
                "substring",
                "occurrence",
                "location",
                "length",
            ],
        )?;
        let obs_id = identifier(args, "observation_id")?;
        let element_token = identifier(args, "element_token")?;
        let observed = match self.observation.as_ref() {
            Some(observed)
                if observed.owner == who
                    && observed.token == obs_id
                    && observed.at.elapsed() <= Duration::from_secs(30) =>
            {
                observed
            }
            _ => {
                return Ok(error(
                    "observation_stale",
                    "Observe the exact target before resolving text ranges",
                ));
            }
        };
        if !observed.elements.contains(element_token) {
            return Ok(error(
                "element_not_observed",
                "element token was not present in this exact observation",
            ));
        }
        let mut native = json!({
            "pid": observed.pid,
            "window_id": observed.window,
            "session": observed.native_session,
            "element_token": element_token,
        });
        if let Some(sub) = args.get("substring") {
            let s = sub
                .as_str()
                .filter(|v| !v.is_empty() && v.len() <= 4096)
                .ok_or("substring must be bounded nonempty text")?;
            native["substring"] = json!(s);
        }
        if let Some(occ) = args.get("occurrence") {
            let n = occ.as_u64().ok_or("occurrence must be nonnegative integer")?;
            native["occurrence"] = json!(n);
        }
        if let Some(loc) = args.get("location") {
            let n = loc.as_u64().ok_or("location must be nonnegative integer")?;
            native["location"] = json!(n);
        }
        if args.get("length").is_some() {
            let n = positive(args, "length", 100000)?;
            native["length"] = json!(n);
        }
        if native.get("substring").is_none()
            && (native.get("location").is_none() || native.get("length").is_none())
        {
            return Err("resolve_text_range requires substring or location+length".into());
        }
        self.capture_policy(who).apply(&mut native);
        Ok(match self.backend.call("resolve_text_range", native) {
            Ok(value) => json!({"status": "ok", "result": value}),
            Err(message) => error("observation_failed", &message),
        })
    }

    fn observe(&mut self, who: &str, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        fields(
            args,
            &[
                "lease_id",
                "pid",
                "window_id",
                "include_screenshot",
                "include_marks",
                "max_elements",
                "image_format",
                "max_image_dimension",
                "disable_diff",
                "include_menubar",
                "condense",
            ],
        )?;
        if !self.lease_valid(who, args) {
            return Ok(error(
                "lease_invalid",
                "Acquire the desktop before observing its actionable state",
            ));
        }
        let pid = positive(args, "pid", i32::MAX as u64)?;
        let window = positive(args, "window_id", u32::MAX as u64)?;
        let screenshot = match args.get("include_screenshot") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or("include_screenshot must be boolean")?,
        };
        let include_marks = match args.get("include_marks") {
            None => false,
            Some(value) => value.as_bool().ok_or("include_marks must be boolean")?,
        };
        let disable_diff = match args.get("disable_diff") {
            None => false,
            Some(value) => value.as_bool().ok_or("disable_diff must be boolean")?,
        };
        let include_menubar = match args.get("include_menubar") {
            None => false,
            Some(value) => value.as_bool().ok_or("include_menubar must be boolean")?,
        };
        let condense = match args.get("condense") {
            None => true,
            Some(value) => value.as_bool().ok_or("condense must be boolean")?,
        };
        let max_elements = match args.get("max_elements") {
            None => 400,
            Some(_) => positive(args, "max_elements", 2000)?,
        };
        let max_image_dimension = match args.get("max_image_dimension") {
            None => 1920,
            Some(_) => positive(args, "max_image_dimension", 4096)?,
        };
        let format = match args.get("image_format") {
            None => "jpeg",
            Some(value) => value.as_str().ok_or("image_format must be text")?,
        };
        if !["jpeg", "png"].contains(&format) {
            return Err("image_format must be jpeg or png".into());
        }
        self.observation = None;
        let native_session = format!("control-{}", self.epoch);
        let token = self.token("observation");
        if self.background_lease() && !self.virtual_lease() {
            if self.lease.as_ref().and_then(|lease| lease.target).is_some_and(|target| target != (pid, window)) {
                self.backend.release_held_inputs();
            }
            self.activity_revision = None;
            let activity = match self.background_activity(pid, window) {
                Ok(value) => value,
                Err(message) => {
                    self.pause_for_intervention(classify_activity_pause(&message))?;
                    return Ok(error("input_monitor_unavailable", &message));
                }
            };
            if activity["active"] == true {
                return Ok(background_target_in_use());
            }
            self.lease.as_mut().unwrap().target = Some((pid, window));
            self.activity_revision = activity["revision"].as_str().map(str::to_owned);
            self.background_coverage = activity["coverage_revision"].as_u64();
        } else if self.virtual_lease() {
            self.lease.as_mut().unwrap().target = Some((pid, window));
        }
        let mut native = json!({"pid":pid,"window_id":window,"session":native_session,"include_screenshot":screenshot,"include_marks":include_marks,"include_accessibility_tree":true,"max_elements":max_elements,"max_image_dimension":max_image_dimension,"image_format":format,"follow_focus":false,"disable_diff":disable_diff,"include_menubar":include_menubar,"condense":condense});
        let policy = self.capture_policy(who);
        policy.apply(&mut native);
        let capture = if screenshot {
            private_capture_directory(&self.capture_root)?;
            let path = self.capture_root.join(format!(
                "{token}.{}",
                if format == "jpeg" { "jpg" } else { "png" }
            ));
            native["screenshot_out_file"] = json!(path);
            Some(path)
        } else {
            None
        };
        let value = match self.backend.call("get_window_state", native) {
            Ok(value) if value["ok"] == true => value,
            Ok(_) => {
                return Ok(error(
                    "observation_failed",
                    "native adapter did not confirm an observation",
                ))
            }
            Err(message) => return Ok(error("observation_failed", &message)),
        };
        let labels: HashSet<String> = value["elements"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item["label"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if self.background_lease() && !self.virtual_lease() {
            self.sync_activity()?;
            if self.activity_revision.is_none() {
                if let Some(path) = capture.as_ref() {
                    let _ = std::fs::remove_file(path);
                }
                return Ok(if self.hold.is_some() {
                    error("input_monitor_unavailable", "Input monitoring stopped during observation")
                } else {
                    background_target_in_use()
                });
            }
        }
        // Never silently switch to a different modal/window.
        if value["pid"] != pid || value["window_id"] != window {
            return Ok(error(
                "target_changed",
                "native observation did not match the requested exact window",
            ));
        }
        let elements = value["valid_element_tokens"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_else(|| {
                value["elements"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item["element_token"].as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            });
        if let Some(path) = capture {
            if value["screenshot_file_path"].as_str() != path.to_str() {
                return Ok(error(
                    "capture_binding_failed",
                    "adapter returned pixels for a different capture path",
                ));
            }
            self.captures.push_back((token.clone(), path));
            while self.captures.len() > 8 {
                if let Some((_, old)) = self.captures.pop_front() {
                    let _ = std::fs::remove_file(old);
                }
            }
        }
        let preview_id = self.token("preview");
        self.preview = Some(Preview {
            owner: who.into(),
            token: preview_id.clone(),
            pid,
            window,
            expires: Instant::now() + Duration::from_secs(60),
            policy,
        });
        self.observation = Some(Observation {
            owner: who.into(),
            token: token.clone(),
            pid,
            window,
            native_session,
            elements,
            labels,
            at: Instant::now(),
        });
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(
            json!({
                "status":"ok",
                "service_epoch":self.epoch,
                "observation_id":token,
                "preview_id":preview_id,
                "result":value,
                "telemetry":{"span":"computer_use.observe","total_ms":total_ms}
            }),
        )
    }
    fn prepare_action(
        &self,
        background: bool,
        observed: &Observation,
        action: &Value,
    ) -> Result<Result<(String, Value), Value>, String> {
        fields(action, &["method", "args"])?;
        let method = action["method"].as_str().ok_or("action method required")?;
        if !ACTIONS.contains(&method) {
            return Ok(Err(error(
                "unsupported_action",
                "action is not advertised by this controller",
            )));
        }
        let mut native = action["args"].clone();
        validate_action(method, &native)?;
        if background {
            if let Err(message) = validate_background_action(method, &native) {
                return Ok(Err(error("background_action_unavailable", &message)));
            }
            native["background_only"] = json!(true);
        }
        if let Some(element) = native["element_token"].as_str() {
            if !observed.elements.contains(element) {
                return Ok(Err(error(
                    "element_not_observed",
                    "element token was not present in this exact observation",
                )));
            }
        }
        native["pid"] = json!(observed.pid);
        native["window_id"] = json!(observed.window);
        native["session"] = json!(observed.native_session);
        if let Some(lease) = self.lease.as_ref() {
            if !lease.allowed_bundle_ids.is_empty() {
                native["allowed_bundle_ids"] = json!(lease.allowed_bundle_ids);
            }
            if !lease.blocked_urls.is_empty() {
                native["blocked_urls"] = json!(lease.blocked_urls);
            }
        }
        if let Some(revision) = self.activity_revision.as_ref() {
            native["activity_revision"] = json!(revision);
        } else if !self.virtual_lease() && self.backend.desktop_id().is_some() {
            return Ok(Err(error(
                "observation_stale",
                "Acquire and observe again with input authorization before native input",
            )));
        }
        Ok(Ok((method.to_owned(), native)))
    }
    fn execute(&mut self, who: &str, request_id: &str, args: &Value) -> Result<Value, String> {
        fields(args, &["lease_id", "observation_id", "action"])?;
        // Duplicate lookup precedes lease and observation checks: a lost response
        // can be recovered after observation consumption, lease expiry or restart.
        let intent = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(args).map_err(|e| e.to_string())?)
        );
        if let Some((stored, receipt)) = self.receipt(who, request_id)? {
            return Ok(if stored == intent {
                receipt
            } else {
                error(
                    "request_id_conflict",
                    "request id was admitted for different arguments; no input sent",
                )
            });
        }
        if self.hold.is_some() {
            return Ok(error(
                "human_intervention",
                "Computer control is paused; an operator must explicitly return control",
            ));
        }
        if !self.lease_valid(who, args) {
            return Ok(error(
                "lease_invalid",
                "desktop lease expired or belongs to another owner",
            ));
        }
        let background = self.background_lease();
        let virtual_ws = self.virtual_lease();
        if background && !virtual_ws && self.activity_revision.is_none() {
            return Ok(background_target_in_use());
        }
        let observed = match self.observation.as_ref() {
            Some(observed)
                if observed.owner == who
                    && args["observation_id"].as_str() == Some(&observed.token)
                    && observed.at.elapsed() <= Duration::from_secs(30) =>
            {
                observed
            }
            _ => {
                return Ok(error(
                    "observation_stale",
                    "Observe the exact target again; no input was dispatched",
                ))
            }
        };
        let (method, native) = match self.prepare_action(background, observed, &args["action"])? {
            Ok(pair) => pair,
            Err(rejected) => return Ok(rejected),
        };
        let authorization = match self.authorize.as_mut() {
            Some(authorize) => authorize(who, &method, &native),
            None => Err("Host has not authorized native input for this controller".into()),
        };
        if let Err(message) = authorization {
            return Ok(error("authorization_required", &message));
        }
        self.sync_activity()?;
        if self.hold.is_some() {
            return Ok(error(
                "human_intervention",
                "Human input interrupted host approval; no input sent",
            ));
        }
        if background && self.activity_revision.is_none() {
            return Ok(background_target_in_use());
        }
        // Approval callbacks can wait for a human. Do not let that wait extend
        // the lease or silently refresh an observation selected before approval.
        if !self.lease_valid(who, args) {
            return Ok(error(
                "lease_invalid",
                "Desktop lease expired while awaiting host authorization; no input sent",
            ));
        }
        if self
            .observation
            .as_ref()
            .is_none_or(|observation| observation.at.elapsed() > Duration::from_secs(30))
        {
            return Ok(error(
                "observation_stale",
                "Observation expired while awaiting host authorization; no input sent",
            ));
        }
        if !self.ensure_receipt_capacity()? {
            return Ok(error(
                "journal_capacity",
                "action journal is full of unresolved receipts; resolve them first",
            ));
        }
        // Commit before OS dispatch; failure here sends no input. An unrecorded
        // completion stays unknown, never erased or silently dispatched again.
        self.journal
            .execute(
                "INSERT INTO receipts(owner,request_id,intent,epoch) VALUES(?,?,?,?)",
                params![who, request_id, intent, self.epoch],
            )
            .map_err(|e| e.to_string())?;
        self.sync_activity()?;
        let intervention = self.hold.is_some();
        let target_in_use = background && !self.virtual_lease() && !intervention && self.activity_revision.is_none();
        let lease_expired = !self.lease_valid(who, args);
        let observation_expired = self
            .observation
            .as_ref()
            .is_none_or(|observation| observation.at.elapsed() > Duration::from_secs(30));
        if lease_expired || observation_expired {
            self.observation = None;
            let reply = json!({"status":"error","execution_phase":"not_dispatched","receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":"not_dispatched"},"error":{"code":if intervention {"human_intervention"} else if target_in_use {"background_target_in_use"} else if lease_expired { "lease_invalid" } else { "observation_stale" },"message":"Authority or observation changed during durable admission; no input sent"},"retryable":false});
            let _ = self.journal.execute(
                "UPDATE receipts SET response=? WHERE owner=? AND request_id=?",
                params![reply.to_string(), who, request_id],
            );
            return Ok(reply);
        }
        self.observation = None;
        let result = self.backend.call(&method, native);
        // Even when the just-finished effect is verified, intervention revokes
        // every later input and is returned independently from effect evidence.
        let _ = self.sync_activity();
        let (state, phase, result, message) = match result {
            Ok(value) if value["ok"] == false && value["execution_phase"] == "not_dispatched" => {
                let message = value["error"]["message"]
                    .as_str()
                    .unwrap_or("Native preflight refused input")
                    .to_owned();
                ("not_dispatched", "not_dispatched", value, Some(message))
            }
            Ok(value) if value["verified"] == true && value["ok"] == true => {
                ("verified", "effect_verified", value, None)
            }
            Ok(value) if value["ok"] == true => {
                ("dispatched", "dispatch_acknowledged", value, None)
            }
            Ok(value) => (
                "unknown",
                "dispatch_started",
                value,
                Some("native action did not establish its outcome".to_owned()),
            ),
            Err(message) => ("unknown", "dispatch_started", Value::Null, Some(message)),
        };
        let mut reply = json!({"status":match state { "unknown" => "unknown", "not_dispatched" => "error", _ => "ok" },"execution_phase":phase,"receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":state},"result":result,"retryable":false,
            "summary":"A desktop effect is not proof of task completion or a server-side commit. Observe again before any further input."});
        if let Some(message) = message {
            reply["error"] = json!({"code":if state == "not_dispatched" { "native_preflight_refused" } else { "native_outcome_unknown" },"message":message});
        }
        if background && self.hold.is_none() && self.activity_revision.is_none() {
            reply["background_target_in_use"] = json!(true);
        }
        if self
            .journal
            .execute(
                "UPDATE receipts SET response=? WHERE owner=? AND request_id=?",
                params![reply.to_string(), who, request_id],
            )
            .is_err()
        {
            return Ok(
                json!({"status":"unknown","execution_phase":"dispatch_started","receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":"unknown"},"retryable":false,"summary":"Input may have executed, but its outcome could not be persisted. Do not replay."}),
            );
        }
        Ok(reply)
    }

    fn execute_batch(&mut self, who: &str, request_id: &str, args: &Value) -> Result<Value, String> {
        fields(args, &["lease_id", "observation_id", "steps"])?;
        let intent = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(args).map_err(|e| e.to_string())?)
        );
        if let Some((stored, receipt)) = self.receipt(who, request_id)? {
            return Ok(if stored == intent {
                receipt
            } else {
                error(
                    "request_id_conflict",
                    "request id was admitted for different arguments; no input sent",
                )
            });
        }
        if self.hold.is_some() {
            return Ok(error(
                "human_intervention",
                "Computer control is paused; an operator must explicitly return control",
            ));
        }
        if !self.lease_valid(who, args) {
            return Ok(error(
                "lease_invalid",
                "desktop lease expired or belongs to another owner",
            ));
        }
        let background = self.background_lease();
        let virtual_ws = self.virtual_lease();
        if background && !virtual_ws && self.activity_revision.is_none() {
            return Ok(background_target_in_use());
        }
        let observed = match self.observation.as_ref() {
            Some(observed)
                if observed.owner == who
                    && args["observation_id"].as_str() == Some(&observed.token)
                    && observed.at.elapsed() <= Duration::from_secs(30) =>
            {
                observed
            }
            _ => {
                return Ok(error(
                    "observation_stale",
                    "Observe the exact target again; no input was dispatched",
                ))
            }
        };
        let steps_raw = args["steps"]
            .as_array()
            .filter(|s| !s.is_empty() && s.len() <= 20)
            .ok_or("batch requires 1..20 steps")?;
        let mut prepared_steps = Vec::with_capacity(steps_raw.len());
        for (idx, step) in steps_raw.iter().enumerate() {
            match self.prepare_action(background, observed, step)? {
                Ok((method, native)) => {
                    if idx + 1 < steps_raw.len()
                        && matches!(
                            method.as_str(),
                            "press_key" | "paste" | "focus_window" | "focus_element"
                        )
                    {
                        return Ok(error(
                            "batch_boundary_step",
                            "press_key, paste, and focus actions may only appear as the final step in execute_batch",
                        ));
                    }
                    prepared_steps.push(json!({"method": method, "args": native}));
                }
                Err(rejected) => return Ok(rejected),
            }
        }
        let batch_payload = json!({
            "pid": observed.pid,
            "window_id": observed.window,
            "session": observed.native_session,
            "steps": prepared_steps,
        });
        let authorization = match self.authorize.as_mut() {
            Some(authorize) => authorize(who, "execute_batch", &batch_payload),
            None => Err("Host has not authorized native input for this controller".into()),
        };
        if let Err(message) = authorization {
            return Ok(error("authorization_required", &message));
        }
        self.sync_activity()?;
        if self.hold.is_some() {
            return Ok(error(
                "human_intervention",
                "Human input interrupted host approval; no input sent",
            ));
        }
        if background && self.activity_revision.is_none() {
            return Ok(background_target_in_use());
        }
        if !self.lease_valid(who, args) {
            return Ok(error(
                "lease_invalid",
                "Desktop lease expired while awaiting host authorization; no input sent",
            ));
        }
        if self
            .observation
            .as_ref()
            .is_none_or(|observation| observation.at.elapsed() > Duration::from_secs(30))
        {
            return Ok(error(
                "observation_stale",
                "Observation expired while awaiting host authorization; no input sent",
            ));
        }
        if !self.ensure_receipt_capacity()? {
            return Ok(error(
                "journal_capacity",
                "action journal is full of unresolved receipts; resolve them first",
            ));
        }
        self.journal
            .execute(
                "INSERT INTO receipts(owner,request_id,intent,epoch) VALUES(?,?,?,?)",
                params![who, request_id, intent, self.epoch],
            )
            .map_err(|e| e.to_string())?;
        self.sync_activity()?;
        let intervention = self.hold.is_some();
        let target_in_use = background && !self.virtual_lease() && !intervention && self.activity_revision.is_none();
        let lease_expired = !self.lease_valid(who, args);
        let observation_expired = self
            .observation
            .as_ref()
            .is_none_or(|observation| observation.at.elapsed() > Duration::from_secs(30));
        if lease_expired || observation_expired {
            self.observation = None;
            let reply = json!({"status":"error","execution_phase":"not_dispatched","receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":"not_dispatched"},"error":{"code":if intervention {"human_intervention"} else if target_in_use {"background_target_in_use"} else if lease_expired { "lease_invalid" } else { "observation_stale" },"message":"Authority or observation changed during durable admission; no input sent"},"retryable":false});
            let _ = self.journal.execute(
                "UPDATE receipts SET response=? WHERE owner=? AND request_id=?",
                params![reply.to_string(), who, request_id],
            );
            return Ok(reply);
        }
        self.observation = None;
        let result = self.backend.call("execute_batch", batch_payload);
        let _ = self.sync_activity();
        let (state, phase, result, message) = match result {
            Ok(value) if value["ok"] == false && value["execution_phase"] == "not_dispatched" => {
                let msg = value["error"]["message"]
                    .as_str()
                    .unwrap_or("Native batch preflight refused input")
                    .to_owned();
                ("not_dispatched", "not_dispatched", value, Some(msg))
            }
            Ok(value) if value["ok"] == true => {
                let steps = value["steps"].as_array();
                let all_verified = steps.is_some_and(|arr| {
                    !arr.is_empty()
                        && arr.iter().all(|s| s["result"]["verified"] == true)
                });
                (
                    if all_verified { "verified" } else { "dispatched" },
                    if all_verified { "effect_verified" } else { "dispatch_acknowledged" },
                    value,
                    None,
                )
            }
            Ok(value) => (
                "unknown",
                "dispatch_started",
                value,
                Some("batch stopped before all steps completed; observe fresh state before further input".to_owned()),
            ),
            Err(message) => ("unknown", "dispatch_started", Value::Null, Some(message)),
        };
        let mut reply = json!({
            "status": match state { "unknown" => "unknown", "not_dispatched" => "error", _ => "ok" },
            "execution_phase": phase,
            "receipt": {"request_id": request_id, "service_epoch": self.epoch, "state": state},
            "result": result,
            "retryable": false,
            "summary": "Batch consumed this observation. Observe again before any further input."
        });
        if let Some(message) = message {
            reply["error"] = json!({"code": if state == "not_dispatched" { "native_preflight_refused" } else { "native_outcome_unknown" }, "message": message});
        }
        if background && !self.virtual_lease() && self.hold.is_none() && self.activity_revision.is_none() {
            reply["background_target_in_use"] = json!(true);
        }
        if self
            .journal
            .execute(
                "UPDATE receipts SET response=? WHERE owner=? AND request_id=?",
                params![reply.to_string(), who, request_id],
            )
            .is_err()
        {
            return Ok(
                json!({"status":"unknown","execution_phase":"dispatch_started","receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":"unknown"},"retryable":false,"summary":"Batch may have partially executed, but its outcome could not be persisted. Do not replay."}),
            );
        }
        Ok(reply)
    }

    fn inspect_region(&mut self, who: &str, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        fields(
            args,
            &[
                "observation_id",
                "pid",
                "window_id",
                "element_token",
                "x",
                "y",
                "width",
                "height",
                "zoom",
                "padding",
                "image_format",
                "blocked_urls",
            ],
        )?;
        let (pid, window, session_id) = if let Some(obs_val) = args.get("observation_id") {
            let obs_id = obs_val.as_str().ok_or("observation_id must be a string")?;
            let Some(observed) = self.observation.as_ref().filter(|o| {
                o.owner == who
                    && o.token == obs_id
                    && o.at.elapsed() <= Duration::from_secs(30)
            }) else {
                return Ok(error(
                    "observation_stale",
                    "Observe the exact target before cropping a region",
                ));
            };
            (observed.pid, observed.window, observed.native_session.clone())
        } else {
            let pid = positive(args, "pid", i32::MAX as u64)?;
            let wid = positive(args, "window_id", u32::MAX as u64)?;
            (pid, wid, self.token("region"))
        };
        let format = match args.get("image_format") {
            None => "png",
            Some(v) => v.as_str().ok_or("image_format must be text")?,
        };
        if !["jpeg", "png"].contains(&format) {
            return Err("image_format must be jpeg or png".into());
        }
        private_capture_directory(&self.capture_root)?;
        let token = self.token("region");
        let path = self.capture_root.join(format!(
            "{token}.{}",
            if format == "jpeg" { "jpg" } else { "png" }
        ));
        let mut native = json!({
            "pid": pid,
            "window_id": window,
            "session": session_id,
            "screenshot_out_file": path,
            "image_format": format,
        });
        if let Some(tok) = args.get("element_token").and_then(Value::as_str) {
            native["element_token"] = json!(tok);
            if let Some(obs) = self.observation.as_ref() {
                if !obs.elements.contains(tok) {
                    return Ok(error(
                        "element_not_observed",
                        "element_token was not present in this exact observation",
                    ));
                }
            }
        } else {
            for k in ["x", "y", "width", "height"] {
                let val = args[k]
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .ok_or_else(|| format!("{k} must be a non-negative finite number"))?;
                native[k] = json!(val);
            }
        }
        if let Some(zoom) = args.get("zoom").and_then(Value::as_f64) {
            native["zoom"] = json!(zoom.clamp(1.0, 4.0));
        }
        if let Some(pad) = args.get("padding").and_then(Value::as_f64) {
            native["padding"] = json!(pad.clamp(0.0, 256.0));
        }
        let mut policy = self.capture_policy(who);
        policy.extend_blocked_urls(parse_string_list(args, "blocked_urls")?);
        policy.apply(&mut native);
        let value = match self.backend.call("inspect_region", native) {
            Ok(v) if v["ok"] == true => v,
            Ok(v) => return Ok(error("capture_failed", v["error"].as_str().unwrap_or("Region crop failed"))),
            Err(m) => return Ok(error("observation_failed", &m)),
        };
        if value["screenshot_file_path"].as_str() != path.to_str() {
            let _ = std::fs::remove_file(&path);
            return Ok(error("capture_binding_failed", "Region capture path did not match"));
        }
        self.captures.push_back((token.clone(), path));
        while self.captures.len() > 8 {
            if let Some((_, old)) = self.captures.pop_front() {
                let _ = std::fs::remove_file(old);
            }
        }
        Ok(json!({
            "status": "ok",
            "read_only": true,
            "inspection_id": token,
            "result": value,
            "telemetry": {"span": "computer_use.inspect_region", "total_ms": started.elapsed().as_secs_f64() * 1000.0}
        }))
    }

    fn execute_script(&mut self, who: &str, request_id: &str, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        fields(
            args,
            &[
                "lease_id",
                "observation_id",
                "script",
                "vars",
                "cache_key",
                "anchor_label",
                "bundle_id",
            ],
        )?;
        let script = args["script"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("script is required")?;
        let compiled = crate::sandbox::compile_micro_script(script, args.get("vars"))?;
        let legacy_intent = format!("script:{}", compiled.sha256);
        let intent = format!("{legacy_intent}:{}", args["observation_id"]);
        if let Some((stored, receipt)) = self.receipt(who, request_id)? {
            // A legacy receipt remains recoverable, but has no observation
            // binding and cannot prove an exact action in the host.
            return Ok(if stored == intent || stored == legacy_intent {
                receipt
            } else {
                error(
                    "request_id_conflict",
                    "request id was admitted for a different script or observation; no input sent",
                )
            });
        }
        if self.hold.is_some() {
            return Ok(error(
                "human_intervention",
                "Computer control is paused; an operator must explicitly return control",
            ));
        }
        if !self.lease_valid(who, args) {
            return Ok(error(
                "lease_invalid",
                "desktop lease expired or belongs to another owner",
            ));
        }
        let background = self.background_lease();
        if background && !self.virtual_lease() && self.activity_revision.is_none() {
            return Ok(background_target_in_use());
        }
        let observed = match self.observation.as_ref() {
            Some(observed)
                if observed.owner == who
                    && args["observation_id"].as_str() == Some(&observed.token)
                    && observed.at.elapsed() <= Duration::from_secs(30) =>
            {
                observed
            }
            _ => {
                return Ok(error(
                    "observation_stale",
                    "Observe the exact target again; no script steps dispatched",
                ))
            }
        };
        let mut prepared_steps = Vec::with_capacity(compiled.steps.len());
        for (idx, step) in compiled.steps.iter().enumerate() {
            match self.prepare_action(background, observed, step)? {
                Ok((method, native)) => {
                    if idx + 1 < compiled.steps.len()
                        && matches!(
                            method.as_str(),
                            "press_key" | "paste" | "focus_window" | "focus_element"
                        )
                    {
                        return Ok(error(
                            "batch_boundary_step",
                            "press_key, paste, and focus actions may only appear as the final script step",
                        ));
                    }
                    prepared_steps.push(json!({"method": method, "args": native}));
                }
                Err(rejected) => return Ok(rejected),
            }
        }
        let script_payload = json!({
            "pid": observed.pid,
            "window_id": observed.window,
            "session": observed.native_session,
            "script_sha256": compiled.sha256,
            "steps": prepared_steps,
        });
        let authorization = match self.authorize.as_mut() {
            Some(authorize) => authorize(who, "execute_script", &script_payload),
            None => Err("Host has not authorized native input for this controller".into()),
        };
        if let Err(message) = authorization {
            return Ok(error("authorization_required", &message));
        }
        if !self.ensure_receipt_capacity()? {
            return Ok(error(
                "journal_capacity",
                "action journal is full of unresolved receipts; resolve them first",
            ));
        }
        self.journal
            .execute(
                "INSERT INTO receipts(owner,request_id,intent,epoch) VALUES(?,?,?,?)",
                params![who, request_id, intent, self.epoch],
            )
            .map_err(|e| e.to_string())?;
        if let Some(cache_key) = args["cache_key"].as_str().filter(|s| !s.is_empty() && s.len() <= 128) {
            let anchor = args["anchor_label"].as_str().unwrap_or("");
            let bundle = args["bundle_id"].as_str().unwrap_or("");
            let steps_json = serde_json::to_string(&compiled.steps).map_err(|e| e.to_string())?;
            let _ = self.journal.execute(
                "INSERT INTO workflow_cache(cache_key,bundle_id,anchor_label,steps_json,script_sha256)
                 VALUES(?,?,?,?,?)
                 ON CONFLICT(cache_key) DO UPDATE SET
                   bundle_id=excluded.bundle_id,
                   anchor_label=excluded.anchor_label,
                   steps_json=excluded.steps_json,
                   script_sha256=excluded.script_sha256,
                   updated_at=strftime('%s','now')",
                params![cache_key, bundle, anchor, steps_json, compiled.sha256],
            );
        }
        self.observation = None;
        let exec_started = Instant::now();
        let result = self.backend.call("execute_batch", json!({
            "pid": script_payload["pid"],
            "window_id": script_payload["window_id"],
            "session": script_payload["session"],
            "steps": script_payload["steps"],
        }));
        let execute_ms = exec_started.elapsed().as_secs_f64() * 1000.0;
        let _ = self.sync_activity();
        let (state, phase, result, message) = match result {
            Ok(value) if compiled.effect_verified(&value) => {
                ("verified", "effect_verified", value, None)
            }
            Ok(value) if value["ok"] == true => ("dispatched", "dispatch_acknowledged", value, None),
            Ok(value) if value["execution_phase"] == "not_dispatched" => (
                "not_dispatched",
                "not_dispatched",
                value.clone(),
                value["error"]["message"].as_str().map(str::to_owned),
            ),
            Ok(value) => (
                "unknown",
                "dispatch_started",
                value,
                Some("script execution interrupted mid-batch".to_owned()),
            ),
            Err(m) => ("unknown", "dispatch_started", Value::Null, Some(m)),
        };
        let mut reply = json!({
            "status": match state { "unknown" => "unknown", "not_dispatched" => "error", _ => "ok" },
            "execution_phase": phase,
            "observation_id": args["observation_id"],
            "script_sha256": compiled.sha256,
            "receipt": {"request_id": request_id, "service_epoch": self.epoch, "state": state},
            "result": result,
            "retryable": false,
            "telemetry": {
                "span": "computer_use.execute_script",
                "execute_ms": execute_ms,
                "total_ms": started.elapsed().as_secs_f64() * 1000.0
            }
        });
        if let Some(m) = message {
            reply["error"] = json!({"code": if state == "not_dispatched" { "native_preflight_refused" } else { "native_outcome_unknown" }, "message": m});
        }
        if !matches!(
            self.journal.execute(
                "UPDATE receipts SET response=? WHERE owner=? AND request_id=?",
                params![reply.to_string(), who, request_id],
            ),
            Ok(1)
        ) {
            return Ok(json!({
                "status":"unknown",
                "execution_phase":"dispatch_started",
                "receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":"unknown"},
                "retryable":false,
                "summary":"Script input may have executed, but its outcome could not be persisted. Do not replay."
            }));
        }
        Ok(reply)
    }

    fn lookup_workflow(&mut self, who: &str, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        fields(args, &["observation_id", "cache_key"])?;
        let obs_id = identifier(args, "observation_id")?;
        let cache_key = identifier(args, "cache_key")?;
        let observed = match self.observation.as_ref() {
            Some(observed)
                if observed.owner == who
                    && observed.token == obs_id
                    && observed.at.elapsed() <= Duration::from_secs(30) =>
            {
                observed
            }
            _ => {
                return Ok(error(
                    "observation_stale",
                    "Observe the window before verifying cached workflows",
                ));
            }
        };
        let row: Option<(String, String, String, i64)> = self
            .journal
            .query_row(
                "SELECT anchor_label, steps_json, script_sha256, hits FROM workflow_cache WHERE cache_key=?",
                [cache_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((anchor_label, steps_json, sha256, hits)) = row else {
            return Ok(json!({
                "status": "ok",
                "cache_hit": false,
                "verify_ms": started.elapsed().as_secs_f64() * 1000.0,
            }));
        };
        let anchor_verified = anchor_label.is_empty() || observed.labels.contains(&anchor_label);
        if anchor_verified {
            let _ = self.journal.execute(
                "UPDATE workflow_cache SET hits=hits+1 WHERE cache_key=?",
                [cache_key],
            );
        }
        let steps: Value = serde_json::from_str(&steps_json).unwrap_or(json!([]));
        Ok(json!({
            "status": "ok",
            "cache_hit": true,
            "anchor_verified": anchor_verified,
            "anchor_label": anchor_label,
            "script_sha256": sha256,
            "hits": if anchor_verified { hits + 1 } else { hits },
            "steps": steps,
            "verify_ms": started.elapsed().as_secs_f64() * 1000.0,
        }))
    }
}

fn background_target_in_use() -> Value {
    error("background_target_in_use", "The target window is in use. Switch to another window and observe the target again.")
}

const HARD_DENIED_BUNDLE_IDS: &[&str] = &[
    "com.apple.loginwindow",
    "com.apple.securityagent",
    "com.apple.passwords",
    "com.apple.keychainaccess",
    "com.apple.screencaptureui",
    "com.apple.usernotificationcenter",
    "com.apple.coreservices.uiagent",
    "com.apple.installer",
    "com.apple.systempreferences",
];

/// Validate a target macOS bundle ID against the hardcoded credential/auth deny list
/// and an optional allowlist without needing native IPC.
pub fn validate_bundle_policy(bundle_id: &str, allowed: &[String]) -> Result<(), String> {
    let lower = bundle_id.trim().to_ascii_lowercase();
    if HARD_DENIED_BUNDLE_IDS.contains(&lower.as_str()) {
        return Err(format!(
            "app_denied: access to restricted system or credential app '{bundle_id}' is blocked"
        ));
    }
    if !allowed.is_empty()
        && (lower.is_empty()
            || !allowed
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(bundle_id)))
    {
        return Err(format!(
            "app_denied: bundle '{bundle_id}' is outside allowed_bundle_ids"
        ));
    }
    Ok(())
}

pub fn window_pointer_action(method: &str) -> bool {
    matches!(method, "move" | "click" | "drag" | "drag_handle" | "scroll")
}

pub fn validate_background_action(method: &str, args: &Value) -> Result<(), String> {
    if args["delivery_mode"] != "foreground"
        && (window_pointer_action(method)
            || (args["element_token"].is_string()
            && matches!(
                method,
                "set_value" | "type_text" | "select_text" | "perform_secondary_action"
            ))
            || matches!(method, "wait_until" | "assert_ax"))
    {
        return Ok(());
    }
    Err("Background actions are limited to window-targeted mouse input, observed Accessibility controls, and assertions.".into())
}

/// Whether executing this action requires an interactive foreground lease rather than
/// window-targeted mouse or Accessibility input.
pub fn action_requires_foreground(method: &str, args: &Value) -> bool {
    validate_background_action(method, args).is_err()
}

/// Structural preflight only: does not authorize input or resolve live handles.
pub fn validate_action(method: &str, args: &Value) -> Result<(), String> {
    let allowed: &[&str] = match method {
        "click" => &[
            "element_token",
            "x",
            "y",
            "button",
            "count",
            "duration_ms",
            "delivery_mode",
            "substring",
            "occurrence",
            "location",
            "length",
            "settle_ms",
        ],
        "move" => &["element_token", "x", "y", "delivery_mode", "settle_ms"],
        "type_text" => &["element_token", "text", "settle_ms"],
        "set_value" => &[
            "element_token",
            "value",
            "animated",
            "fallback_type_on_unchanged",
            "settle_ms",
        ],
        "press_key" => &[
            "key",
            "duration_ms",
            "delivery_mode",
            "allow_system_hotkeys",
            "settle_ms",
        ],
        "key_down" | "key_up" => &["key", "delivery_mode", "allow_system_hotkeys", "settle_ms"],
        "paste" => &["text", "format", "element_token", "delivery_mode", "settle_ms"],
        "scroll" => &[
            "direction",
            "amount",
            "element_token",
            "x",
            "y",
            "by",
            "delivery_mode",
            "settle_ms",
        ],
        "drag" => &["from_x", "from_y", "to_x", "to_y", "path", "delivery_mode", "settle_ms"],
        "drag_handle" => &["phase", "x", "y", "delivery_mode", "settle_ms"],
        "perform_secondary_action" => &["element_token", "action", "settle_ms"],
        "select_text" => &["element_token", "mode", "text", "prefix", "suffix", "settle_ms"],
        "focus_window" => &["settle_ms"],
        "focus_element" => &["element_token", "settle_ms"],
        "wait_until" => &[
            "element_token",
            "role",
            "label",
            "value_contains",
            "expected_value",
            "enabled",
            "focused",
            "timeout_ms",
        ],
        "assert_ax" => &[
            "element_token",
            "role",
            "label",
            "value_contains",
            "expected_value",
            "enabled",
            "focused",
        ],
        _ => return Err("unsupported action".into()),
    };
    fields(args, allowed)?;
    if let Some(settle) = args.get("settle_ms") {
        let valid = settle.as_u64().is_some_and(|ms| ms <= 2000);
        if !valid {
            return Err("settle_ms must be 0..=2000".into());
        }
    }
    if let Some(mode) = args.get("delivery_mode") {
        if !matches!(mode.as_str(), Some("background" | "foreground")) {
            return Err("unsupported delivery_mode".into());
        }
        if mode == "foreground"
            && !matches!(method, "paste" | "click" | "move" | "scroll")
            && args.get("element_token").is_some()
        {
            return Err("foreground delivery with element_token is limited to click, move, scroll, and paste".into());
        }
    }
    let text = |key: &str| {
        args[key]
            .as_str()
            .filter(|text| text.len() <= 65536)
            .ok_or_else(|| format!("{key} must be bounded text"))
    };
    for key in [
        "element_token",
        "text",
        "value",
        "key",
        "action",
        "prefix",
        "suffix",
        "substring",
        "role",
        "label",
        "value_contains",
        "expected_value",
        "phase",
    ] {
        if args.get(key).is_some() {
            text(key)?;
        }
    }
    for key in ["x", "y", "from_x", "from_y", "to_x", "to_y"] {
        if args.get(key).is_some()
            && !args[key]
                .as_f64()
                .is_some_and(|n| n.is_finite() && (0.0..=100000.0).contains(&n))
        {
            return Err(format!("{key} must be a nonnegative finite coordinate"));
        }
    }
    if [
        "set_value",
        "select_text",
        "perform_secondary_action",
        "focus_element",
    ]
    .contains(&method)
    {
        text("element_token")?;
    }
    match method {
        "click" => {
            let element = args.get("element_token").is_some();
            if element && (args.get("x").is_some() || args.get("y").is_some()) {
                return Err("click requires element or coordinates, not both".into());
            }
            if !(element || args.get("x").is_some() && args.get("y").is_some()) {
                return Err("click requires element or both coordinates".into());
            }
            if !element && (args.get("substring").is_some() || args.get("location").is_some() || args.get("length").is_some()) {
                return Err("click text range targeting requires element_token".into());
            }
            if args.get("location").is_some() != args.get("length").is_some() {
                return Err("click location and length must appear together".into());
            }
            if let Some(len) = args.get("length") {
                if !len.as_u64().is_some_and(|n| n > 0 && n <= 100000) {
                    return Err("length must be positive".into());
                }
            }
            if args.get("button").is_some()
                && !["left", "right", "middle"].contains(&args["button"].as_str().unwrap_or(""))
            {
                return Err("unsupported button".into());
            }
            if let Some(count) = args.get("count") {
                if !count.as_u64().is_some_and(|n| (1..=3).contains(&n)) {
                    return Err("invalid click count".into());
                }
            }
            if args.get("duration_ms").is_some() {
                positive(args, "duration_ms", 5000)?;
            }
        }
        "move" => {
            let element = args.get("element_token").is_some();
            if element && (args.get("x").is_some() || args.get("y").is_some()) {
                return Err("move requires element or coordinates, not both".into());
            }
            if !(element || args.get("x").is_some() && args.get("y").is_some()) {
                return Err("move requires element or both coordinates".into());
            }
        }
        "type_text" => {
            text("text")?;
        }
        "paste" => {
            text("text")?;
            if let Some(format) = args.get("format") {
                if !matches!(format.as_str(), Some("text" | "md" | "html")) {
                    return Err("unsupported paste format".into());
                }
            }
        }
        "set_value" => {
            text("value")?;
            for bkey in ["animated", "fallback_type_on_unchanged"] {
                if let Some(b) = args.get(bkey) {
                    if !b.is_boolean() {
                        return Err(format!("{bkey} must be boolean"));
                    }
                }
            }
        }
        "press_key" | "key_down" | "key_up" => {
            if text("key")?.is_empty() {
                return Err("key required".into());
            }
            if method == "press_key" && args.get("duration_ms").is_some() {
                positive(args, "duration_ms", 5000)?;
            }
            if let Some(allow) = args.get("allow_system_hotkeys") {
                if !allow.is_boolean() {
                    return Err("allow_system_hotkeys must be boolean".into());
                }
            }
        }
        "perform_secondary_action" => {
            text("action")?;
        }
        "scroll" => {
            if !["up", "down", "left", "right"].contains(&args["direction"].as_str().unwrap_or(""))
            {
                return Err("invalid direction".into());
            }
            if args.get("amount").is_some() {
                positive(args, "amount", 100)?;
            }
            if (args.get("x").is_some() != args.get("y").is_some())
                || (args.get("element_token").is_some() && (args.get("x").is_some() || args.get("y").is_some()))
            {
                return Err("scroll coordinates require both x and y without element_token".into());
            }
            if let Some(by) = args.get("by") {
                if !matches!(by.as_str(), Some("line" | "page")) {
                    return Err("unsupported scroll unit".into());
                }
            }
        }
        "drag" => {
            if let Some(path) = args.get("path") {
                let pts = path
                    .as_array()
                    .filter(|p| p.len() >= 2 && p.len() <= 64)
                    .ok_or("drag path requires 2..=64 waypoints")?;
                for key in ["from_x", "from_y", "to_x", "to_y"] {
                    if args.get(key).is_some() {
                        return Err("drag accepts either path or from/to coordinates, not both".into());
                    }
                }
                for pt in pts {
                    fields(pt, &["x", "y"])?;
                    for k in ["x", "y"] {
                        if !pt[k].as_f64().is_some_and(|n| n.is_finite() && (0.0..=100000.0).contains(&n)) {
                            return Err("drag path waypoint requires nonnegative finite x and y".into());
                        }
                    }
                }
            } else {
                for key in ["from_x", "from_y", "to_x", "to_y"] {
                    if args.get(key).is_none() {
                        return Err(format!("{key} required"));
                    }
                }
            }
        }
        "drag_handle" => {
            let phase = text("phase")?;
            if !matches!(phase, "start" | "move_to" | "end") {
                return Err("drag_handle phase must be start, move_to, or end".into());
            }
            if phase != "end" && (args.get("x").is_none() || args.get("y").is_none()) {
                return Err("drag_handle start and move_to require x and y".into());
            }
            if args.get("x").is_some() != args.get("y").is_some() {
                return Err("drag_handle coordinates require both x and y".into());
            }
        }
        "wait_until" | "assert_ax" => {
            if args.get("element_token").is_none()
                && args.get("role").is_none()
                && args.get("label").is_none()
            {
                return Err(format!("{method} requires element_token, role, or label"));
            }
            if method == "wait_until" && args.get("timeout_ms").is_some() {
                let ms = positive(args, "timeout_ms", 5000)?;
                if ms < 10 {
                    return Err("timeout_ms must be 10..=5000".into());
                }
            }
            for bkey in ["enabled", "focused"] {
                if let Some(b) = args.get(bkey) {
                    if !b.is_boolean() {
                        return Err(format!("{bkey} must be boolean"));
                    }
                }
            }
        }
        "select_text" => {
            let mode = match args.get("mode") {
                None => "all",
                Some(value) => value.as_str().ok_or("mode must be text")?,
            };
            if !["all", "text", "cursor_before", "cursor_after"].contains(&mode) {
                return Err("unsupported selection mode".into());
            }
            if mode != "all" && text("text")?.is_empty() {
                return Err("selection text must be nonempty".into());
            }
        }
        _ => {}
    }
    Ok(())
}

// A stable per-user device lock prevents independent journals/processes from
// each believing they exclusively own the same physical desktop. This covers
// protocol-2 controllers only; legacy executors must not run alongside them.
#[cfg(unix)]
fn lock_desktop(identity: &str) -> Result<File, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    let uid = unsafe { libc::geteuid() };
    let directory = std::path::Path::new("/tmp").join(format!("kageha-computer-owner-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.to_string()),
    }
    let metadata = std::fs::symlink_metadata(&directory).map_err(|e| e.to_string())?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 || metadata.uid() != uid {
        return Err("desktop lock directory must be owned and private".into());
    }
    let name = format!("{:x}.lock", Sha256::digest(identity.as_bytes()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join(name))
        .map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.nlink() != 1
    {
        return Err("desktop lock must be an owned private regular file".into());
    }
    file.try_lock_exclusive()
        .map_err(|_| "physical desktop already has a live computer controller")?;
    Ok(file)
}
#[cfg(not(unix))]
fn lock_desktop(_identity: &str) -> Result<File, String> {
    Err("desktop locking is not implemented on this OS".into())
}

#[cfg(unix)]
fn private_capture_directory(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.to_string()),
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_dir()
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err("capture directory must be owned and private".into());
    }
    Ok(())
}
#[cfg(not(unix))]
fn private_capture_directory(_path: &Path) -> Result<(), String> {
    Err("private captures are not implemented on this OS".into())
}

fn read_image(path: &Path) -> Result<(String, String), String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|error| error.to_string())?;
    if !file
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("capture is not a regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("capture exceeds the 4 MiB image transport limit".into());
    }
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else {
        return Err("capture is not PNG or JPEG".into());
    };
    Ok((
        mime.into(),
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
}

#[cfg(test)]
mod tests {
    use super::validate_action;
    use serde_json::json;
    #[test]
    fn selection_modes_match_native_contract_and_do_not_default_bad_types() {
        for mode in ["all", "text", "cursor_before", "cursor_after"] {
            assert!(validate_action(
                "select_text",
                &json!({"element_token":"observed","mode":mode,"text":"needle"})
            )
            .is_ok());
        }
        for mode in [json!("range"), json!("unknown"), json!(null), json!(7)] {
            assert!(validate_action(
                "select_text",
                &json!({"element_token":"observed","mode":mode,"text":"needle"})
            )
            .is_err());
        }
        assert!(validate_action(
            "select_text",
            &json!({"element_token":"observed","mode":"text","text":""})
        )
        .is_err());
    }
    #[test]
    fn element_focus_requires_an_observed_token_and_cannot_override_its_window() {
        assert!(validate_action("focus_element", &json!({"element_token":"observed"})).is_ok());
        assert!(validate_action("focus_element", &json!({})).is_err());
        assert!(validate_action("focus_element", &json!({"element_token":null})).is_err());
        assert!(validate_action(
            "focus_element",
            &json!({"element_token":"observed","window_id":999})
        )
        .is_err());
    }
}
