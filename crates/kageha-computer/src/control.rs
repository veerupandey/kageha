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
    "click", "move", "type_text", "press_key", "key_down", "key_up", "paste", "set_value", "scroll",
    "drag", "drag_handle", "perform_secondary_action", "select_text", "focus_window", "focus_element",
    "wait_until", "assert_ax", "sleep",
];
const OPERATIONS: &[&str] = &[
    "info", "permissions", "activity", "list_apps", "list_windows", "launch_app", "observe", "inspect",
    "inspect_region", "preview", "start_preview_stream", "poll_preview_frame", "stop_preview_stream",
    "acquire", "renew", "release", "execute", "execute_batch", "receipt", "display", "live_start",
    "live_frame", "live_audio", "live_steer", "live_typing", "live_stop", "overlay_draw", "overlay_clear", "overlay_actions", "overlay_capture",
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
    live: Option<(String, u64)>,
    sequence: u64,
    hold: Option<String>,
    activity_revision: Option<String>,
    escape_generation: Option<u64>,
    foreground_coverage: Option<u64>,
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
    at: Instant,
}

fn fresh_nonce() -> Result<String, String> {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn error(code: &str, message: &str) -> Value {
    json!({"status":"error","error":{"code":code,"message":message},"execution_phase":"not_dispatched","retryable":false})
}
fn rejected(code: &str, message: &str) -> Result<Value, String> { Ok(error(code, message)) }
fn fields(value: &Value, allowed: &[&str]) -> Result<(), String> {
    let map = value.as_object().ok_or("expected an object")?;
    let unknown: Vec<&str> = map.keys().map(String::as_str).filter(|k| !allowed.contains(k)).collect();
    if !unknown.is_empty() {
        return Err(format!("unknown field(s): {} (allowed: {})", unknown.join(", "), allowed.join(", ")));
    }
    Ok(())
}
fn identifier<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key].as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c)))
        .ok_or_else(|| format!("invalid {key}"))
}
fn positive(value: &Value, key: &str, maximum: u64) -> Result<u64, String> {
    value[key].as_u64().filter(|n| *n > 0 && *n <= maximum).ok_or_else(|| format!("invalid {key}"))
}
fn boolean(args: &Value, key: &str, default: bool) -> Result<bool, String> {
    args.get(key).map_or(Ok(default), |v| v.as_bool().ok_or_else(|| format!("{key} must be boolean")))
}
fn positive_or(args: &Value, key: &str, default: u64, maximum: u64) -> Result<u64, String> {
    args.get(key).map_or(Ok(default), |_| positive(args, key, maximum))
}
fn owner(request: &Value) -> Result<String, String> {
    Ok(json!([identifier(request, "workspace_id")?, identifier(request, "client_id")?]).to_string())
}
fn parse_string_list(value: &Value, key: &str) -> Result<Vec<String>, String> {
    let Some(raw) = value.get(key) else { return Ok(Vec::new()); };
    let arr = raw.as_array().ok_or_else(|| format!("{key} must be a string list"))?;
    if arr.len() > 128 { return Err(format!("{key} exceeds maximum 128 entries")); }
    arr.iter().map(|item| {
        item.as_str().filter(|s| !s.is_empty() && s.len() <= 512)
            .map(str::to_owned).ok_or_else(|| format!("{key} entries must be non-empty strings"))
    }).collect()
}
fn classify_activity_pause(message: &str) -> &'static str {
    if message.to_lowercase().contains("screen is locked") { "screen_locked" } else { "monitor_unavailable" }
}
fn cleanup_orphaned_captures(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return; };
    for entry in entries.flatten() {
        let path = entry.path();
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) { let _ = std::fs::remove_file(path); }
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
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).ok_or("journal parent required")?;
            verify_private_dir(parent, "journal parent")?;
            private_file(path, "journal")?;
            // flock on the database itself conflicts with SQLite locking on macOS.
            // Keep the lifetime owner lock in its own private sidecar.
            let file_name = path.file_name().ok_or("journal file name required")?.to_string_lossy();
            let lock = private_file(&path.with_file_name(format!("{file_name}.owner.lock")), "journal lock")?;
            lock.try_lock_exclusive().map_err(|_| "journal already has a live controller")?;
            lock
        };
        #[cfg(not(unix))]
        return Err("private journal storage is not implemented on this OS".into());
        #[cfg(unix)]
        {
            let journal = Connection::open(path).map_err(|e| e.to_string())?;
            journal.execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;
                CREATE TABLE IF NOT EXISTS receipts (
                    owner TEXT NOT NULL, request_id TEXT NOT NULL, intent TEXT NOT NULL,
                    epoch TEXT NOT NULL, response TEXT, PRIMARY KEY(owner, request_id));
                CREATE TABLE IF NOT EXISTS receipts_archive (
                    owner TEXT NOT NULL, request_id TEXT NOT NULL, intent TEXT NOT NULL,
                    epoch TEXT NOT NULL, response TEXT NOT NULL,
                    archived_at INTEGER NOT NULL DEFAULT (strftime('%s','now')), PRIMARY KEY(owner, request_id));
                CREATE TABLE IF NOT EXISTS control_state(key TEXT PRIMARY KEY,value TEXT NOT NULL);",
            ).map_err(|e| e.to_string())?;
            let capture_root = path.with_file_name(format!("{}.captures", path.file_name().ok_or("journal file name required")?.to_string_lossy()));
            cleanup_orphaned_captures(&capture_root);
            let state = |key: &str| journal.query_row("SELECT value FROM control_state WHERE key=?",
                [key], |row| row.get::<_, String>(0)).optional().map_err(|e| e.to_string());
            let armed = state("armed")?;
            let hold = state("hold")?.or_else(|| (armed.as_deref() == Some("1")).then(|| "helper_restarted".into()));
            if let Some(reason) = hold.as_ref() {
                journal.execute("INSERT INTO control_state(key,value) VALUES('hold',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[reason]).map_err(|e|e.to_string())?;
            }
            Ok(Self {
                backend, journal, _lock: lock, _desktop_lock: desktop_lock,
                epoch: format!("computer-{}", fresh_nonce()?), lease: None, observation: None,
                preview: None, live: None, sequence: 0, hold, activity_revision: None,
                escape_generation: None, foreground_coverage: None, background_coverage: None,
                authorize: None, capture_root, captures: Default::default(),
            })
        }
    }

    fn persist_control(&self, key: &str, value: &str) -> Result<(), String> {
        self.journal.execute("INSERT INTO control_state(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value]).map(|_|()).map_err(|e|e.to_string())
    }
    fn pause_for_intervention(&mut self, reason: &str) -> Result<(), String> {
        self.hold = Some(reason.into());
        self.take_control();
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
        if let Some(esc) = self.escape_generation {
            if self.activity_revision.is_none() && self.hold.as_deref() == Some("human_input") {
                if let Ok(Some(value)) = self.sample_activity() {
                    if value["double_escape_generation"].as_u64() != Some(esc) {
                        return self.pause_for_intervention("double_escape");
                    }
                }
            }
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
            Ok(Some(value))
                if self.escape_generation.is_some()
                    && value["double_escape_generation"].as_u64() != self.escape_generation =>
            {
                self.pause_for_intervention("double_escape")
            }
            Ok(Some(value))
                if self.foreground_coverage.is_some()
                    && value["coverage_revision"].as_u64() != self.foreground_coverage =>
            {
                self.pause_for_intervention("monitor_unavailable")
            }
            Ok(Some(value)) if value["revision"] == expected => Ok(()),
            Ok(Some(_)) => self.pause_for_intervention("human_input"),
            Err(ref message) => self.pause_for_intervention(classify_activity_pause(message)),
            Ok(None) => self.pause_for_intervention("monitor_unavailable"),
        }
    }
    /// Host-only operator gesture. Never exposed as an agent operation.
    /// It clears a pause, not a receipt, and grants no lease or observation.
    pub fn resume_control(&mut self) -> Result<(), String> {
        let activity = self.sample_activity()?;
        if activity.as_ref().is_some_and(|v| v["active"] == true) {
            return Err("Release physical keys/buttons before returning computer control".into());
        }
        if let (Some(esc), Some(current_esc)) = (
            self.escape_generation,
            activity.as_ref().and_then(|v| v["double_escape_generation"].as_u64()),
        ) {
            if current_esc != esc && self.hold.as_deref() != Some("double_escape") {
                self.escape_generation = Some(current_esc);
                self.pause_for_intervention("double_escape")?;
                return Err("Double Escape stopped computer control; an operator must explicitly return control".into());
            }
            self.escape_generation = Some(current_esc);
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
        self.foreground_coverage = None;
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

    fn active_preview(&self, who: &str, args: &Value) -> Result<Option<&Preview>, String> {
        let id = identifier(args, "preview_id")?;
        Ok(self.preview.as_ref().filter(|p| p.owner == who && p.token == id && p.expires > Instant::now()))
    }

    fn observation_expired(&self) -> bool {
        self.observation.as_ref().is_none_or(|o| o.at.elapsed() > Duration::from_secs(30))
    }

    /// Short-lived read-only frames never replace an actionable observation.
    fn preview(&mut self, who: &str, args: &Value) -> Result<Value, String> {
        fields(args, &["preview_id"])?;
        let Some(grant) = self.active_preview(who, args)? else {
            return rejected("preview_expired", "Observe this window again to grant a new read-only preview");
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
            Ok(_) => rejected("preview_binding_failed", "Native preview did not match the granted window"),
            Err(message) => Ok(error("preview_unavailable", &message)),
        };
        let _ = std::fs::remove_file(path);
        result
    }

    fn preview_stream(&mut self, who: &str, op: &str, args: &Value) -> Result<Value, String> {
        let start = op == "start_preview_stream";
        if !start && op != "poll_preview_frame" {
            fields(args, &[])?;
            return Ok(match self.backend.call("stop_preview_stream", json!({})) {
                Ok(value) => json!({"status":"ok","result":value}),
                Err(message) => error("preview_unavailable", &message),
            });
        }
        fields(args, if start { &["preview_id", "max_image_dimension", "fps", "codec"] }
                     else { &["preview_id", "after_seq", "drain"] })?;
        let Some(grant) = self.active_preview(who, args)? else {
            return rejected("preview_expired", "Observe this window again to grant a new read-only preview");
        };
        let (pid, window) = (grant.pid, grant.window);
        let mut native = if start {
            let max_dim = positive_or(args, "max_image_dimension", 960, 1920)?;
            let fps = positive_or(args, "fps", 4, 60)?;
            let codec = match args.get("codec") {
                None => "jpeg",
                Some(v) => match v.as_str() {
                    Some(codec @ ("jpeg" | "h264")) => codec,
                    _ => return Err("codec must be 'jpeg' or 'h264'".into()),
                },
            };
            json!({"pid":pid,"window_id":window,"max_image_dimension":max_dim,"fps":fps,"codec":codec})
        } else {
            let after_seq = args.get("after_seq").and_then(Value::as_u64).unwrap_or(0);
            let drain = args.get("drain").map_or(Ok(false), |v| v.as_bool().ok_or("drain must be a boolean"))?;
            json!({"pid":pid,"window_id":window,"after_seq":after_seq,"drain":drain})
        };
        grant.policy.apply(&mut native);
        Ok(match self.backend.call(op, native) {
            Ok(value) if !start && (value["pid"] != pid || value["window_id"] != window) =>
                error("preview_binding_failed", "Native stream did not match the granted window"),
            Ok(value) => json!({"status":"ok","result":value}),
            Err(message) => error("preview_unavailable", &message),
        })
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

    pub fn clear_authorizer(&mut self) {
        self.authorize = None;
    }

    /// Release any active lease or preview grant owned by `owner` (used when a
    /// shared-daemon client disconnects without calling `release`).
    pub fn release_owner_if_held(&mut self, owner: &str) {
        if self.live.as_ref().is_some_and(|(who, _)| who == owner) {
            self.live = None;
            let _ = self.backend.call("live_stop", json!({}));
        }
        if self.lease.as_ref().is_some_and(|lease| lease.owner == owner) {
            self.take_control();
        }
        if self.preview.as_ref().is_some_and(|preview| preview.owner == owner) {
            self.preview = None;
        }
    }

    pub fn has_live_lease(&self) -> bool {
        self.lease
            .as_ref()
            .is_some_and(|lease| Instant::now() < lease.expires)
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
        self.foreground_coverage = None;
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
        let mut record = None;
        for table in ["receipts", "receipts_archive"] {
            record = self.journal.query_row(
                &format!("SELECT intent, epoch, response FROM {table} WHERE owner=? AND request_id=?"),
                params![who, request_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?)),
            ).optional().map_err(|e| e.to_string())?;
            if record.is_some() { break; }
        }
        record.map(|(intent, epoch, response)| {
            let response = match response {
                Some(text) => serde_json::from_str(&text).map_err(|e| e.to_string())?,
                None => json!({"status":"unknown","execution_phase":"dispatch_started","receipt":{"request_id":request_id,"service_epoch":epoch,"state":"unknown"},"retryable":false,"summary":"Dispatch was reserved but its outcome was not recorded. Inspect fresh state; do not replay input."}),
            };
            Ok((intent, response))
        }).transpose()
    }

    fn prior_receipt(&self, who: &str, id: &str, args: &Value) -> Result<(String, Option<Value>), String> {
        let intent = format!("{:x}", Sha256::digest(args.to_string()));
        let prior = self.receipt(who, id)?.map(|(stored, reply)| {
            if stored == intent { reply }
            else { error("request_id_conflict", "request id was admitted for different arguments; no input sent") }
        });
        Ok((intent, prior))
    }
    fn reserve_receipt(&self, who: &str, request_id: &str, intent: &str) -> Result<(), String> {
        self.journal.execute("INSERT INTO receipts(owner,request_id,intent,epoch) VALUES(?,?,?,?)",
            params![who, request_id, intent, self.epoch]).map(|_| ()).map_err(|e| e.to_string())
    }
    fn save_receipt(&self, who: &str, request_id: &str, reply: &Value) -> rusqlite::Result<usize> {
        self.journal.execute("UPDATE receipts SET response=? WHERE owner=? AND request_id=?",
            params![reply.to_string(), who, request_id])
    }
    fn finish_receipt(&self, who: &str, request_id: &str, reply: Value, summary: &str, exact: bool) -> Value {
        match self.save_receipt(who, request_id, &reply) {
            Ok(rows) if !exact || rows == 1 => reply,
            _ => json!({"status":"unknown","execution_phase":"dispatch_started",
                "receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":"unknown"},
                "retryable":false,"summary":summary}),
        }
    }

    fn ensure_receipt_capacity(&self) -> Result<bool, String> {
        let count: i64 = self.journal.query_row("SELECT COUNT(*) FROM receipts", [], |r| r.get(0)).map_err(|e| e.to_string())?;
        if count < MAX_RECEIPTS { return Ok(true); }
        let target_archive = (count - MAX_RECEIPTS + 64).max(1);
        let mut stmt = self.journal.prepare(
            "SELECT rowid, owner, request_id, intent, epoch, response FROM receipts WHERE response IS NOT NULL ORDER BY rowid ASC LIMIT ?"
        ).map_err(|e| e.to_string())?;
        let candidates: Vec<(i64, String, String, String, String, String)> = stmt
            .query_map([target_archive * 4], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
            .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        let mut archived = 0i64;
        self.journal.execute_batch("BEGIN IMMEDIATE;").map_err(|e| e.to_string())?;
        for (rowid, row_owner, req_id, intent, epoch, response) in candidates {
            if archived >= target_archive { break; }
            if serde_json::from_str::<Value>(&response).ok().is_some_and(|v| v["receipt"]["state"] == "unknown") { continue; }
            self.journal.execute(
                "INSERT OR IGNORE INTO receipts_archive(owner,request_id,intent,epoch,response) VALUES(?,?,?,?,?)",
                params![row_owner, req_id, intent, epoch, response],
            ).map_err(|e| e.to_string())?;
            self.journal.execute("DELETE FROM receipts WHERE rowid=?", [rowid]).map_err(|e| e.to_string())?;
            archived += 1;
        }
        self.journal.execute_batch("COMMIT;").map_err(|e| e.to_string())?;
        let after: i64 = self.journal.query_row("SELECT COUNT(*) FROM receipts", [], |r| r.get(0)).map_err(|e| e.to_string())?;
        Ok(after < MAX_RECEIPTS)
    }

    /// Strict JSON RPC payload. Scope labels are routing, not authentication.
    /// Embed behind authenticated host transport or use an owned stdio process.
    pub fn handle(&mut self, request: Value) -> Value {
        let mut reply = self.handle_inner(&request).unwrap_or_else(|m| error("invalid_request", &m));
        if let Some(reason) = self.hold.as_ref() {
            reply["control"] = json!({"owner":"user","reason":reason,"operator_resume_required":true});
        }
        reply
    }
    fn handle_inner(&mut self, request: &Value) -> Result<Value, String> {
        fields(request, &["protocol", "workspace_id", "client_id", "request_id", "service_epoch", "operation", "args"])?;
        if request["protocol"] != 2 { return rejected("protocol_mismatch", "computer protocol 2 required"); }
        let who = owner(request)?;
        let request_id = identifier(request, "request_id")?;
        let op = request["operation"].as_str().ok_or("operation required")?;
        let args = request.get("args").ok_or("args required")?;
        if !args.is_object() { return Err("args must be an object".into()); }
        if op == "info" {
            fields(args, &[])?;
            return Ok(json!({"status":"ok","protocol":2,"service_epoch":self.epoch,"process_id":std::process::id(),
                "operations":OPERATIONS,"actions":ACTIONS,
                "screen_actions":["click","double_click","right_click","move","drag","scroll","type_text","press_key","hotkey"],
                "limits":{"lease_ms":60000,"observation_ms":30000,"receipts":MAX_RECEIPTS},
                "host_takeover":true,"input_authorized":self.authorize.is_some(),
                "background_accessibility":self.backend.supports_background_accessibility(),
                "background_window_pointer":self.backend.supports_background_pointer(),
                "automatic_input_retry":false,"tenant_isolation":"one trusted desktop owner per process"}));
        }
        // Receipt lookup intentionally survives epoch changes. It cannot dispatch.
        if op == "receipt" {
            fields(args, &["request_id"])?;
            let lookup = identifier(args, "request_id")?;
            return Ok(self.receipt(&who, lookup)?.map(|(_, v)| v)
                .unwrap_or_else(|| error("receipt_not_found", "no admitted action with this request id")));
        }
        if request["service_epoch"].as_str() != Some(&self.epoch) {
            return rejected("service_epoch_stale", "Connect to this controller and observe again after restart");
        }
        if matches!(op, "acquire" | "renew" | "release" | "observe" | "execute" | "execute_batch" | "activity" | "preview") {
            self.sync_activity()?;
        }
        match op {
            "activity" => { fields(args, &[])?; Ok(json!({"status":"ok","result":self.backend.input_activity()?})) }
            "acquire" => {
                fields(args, &["ttl_ms", "background", "mode", "allowed_bundle_ids", "blocked_urls"])?;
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
                    return rejected("background_action_unavailable", "This computer helper does not support window-scoped input");
                }
                if self.hold.is_some() {
                    return rejected("human_intervention", "Computer control is paused; an operator must explicitly return control");
                }
                if self.lease.as_ref().is_some_and(|lease| Instant::now() < lease.expires) {
                    return rejected("desktop_busy", "desktop already has a live owner; renew or explicitly release it");
                }
                let mut virtual_info = Value::Null;
                if virtual_display {
                    match self.backend.call("acquire_virtual_display", json!({"width": 1920, "height": 1080})) {
                        Ok(val) if val["ok"] == true => virtual_info = val,
                        Ok(val) => return Ok(error("virtual_display_unavailable", val["error"].as_str().unwrap_or("Virtual display unavailable"))),
                        Err(msg) => return Ok(error("virtual_display_unavailable", &msg)),
                    }
                }
                if self.background_lease() { self.backend.clear_background_activity(); }
                self.escape_generation = None;
                self.foreground_coverage = None;
                self.activity_revision = if virtual_display { None } else if self.authorize.is_some() {
                    match self.sample_activity() {
                        Ok(Some(value)) if background || value["active"] == false => {
                            self.persist_control("armed", "1")?;
                            if !background {
                                self.escape_generation = value["double_escape_generation"].as_u64();
                                self.foreground_coverage = value["coverage_revision"].as_u64();
                                Some(value["revision"].as_str().unwrap().into())
                            } else { None }
                        }
                        Ok(None) if !background => None,
                        Ok(None) => return rejected("input_monitor_unavailable", "Background input requires an active input monitor"),
                        Ok(Some(_)) => {
                            self.pause_for_intervention("human_input")?;
                            return rejected("human_intervention", "Physical input is active; an operator must return control");
                        }
                        Err(message) => {
                            let reason = classify_activity_pause(&message);
                            self.pause_for_intervention(reason)?;
                            return Ok(error(if reason == "screen_locked" { "screen_locked" } else { "input_monitor_unavailable" }, &message));
                        }
                    }
                } else { None };
                self.preview = None;
                let token = self.token("lease");
                self.lease = Some(Lease {
                    owner: who, token: token.clone(), expires: Instant::now() + Duration::from_millis(ttl),
                    background, virtual_display, target: None, allowed_bundle_ids, blocked_urls,
                });
                self.observation = None;
                let mut out = json!({"status":"ok","lease_id":token,"expires_in_ms":ttl,"mode": mode.unwrap_or(if background { "background" } else { "foreground" })});
                if !virtual_info.is_null() { out["virtual_display"] = virtual_info; }
                Ok(out)
            }
            "renew" | "release" => {
                fields(args, if op == "renew" { &["lease_id", "ttl_ms"] } else { &["lease_id"] })?;
                // The owner can disarm an expired lease if it has not been replaced.
                let valid = if op == "release" {
                    self.lease.as_ref().is_some_and(|l| l.owner == who && Some(l.token.as_str()) == args["lease_id"].as_str())
                } else { self.lease_valid(&who, args) };
                if !valid { return rejected("lease_invalid", "desktop lease expired or belongs to another owner"); }
                if op == "renew" {
                    let ttl = positive(args, "ttl_ms", 60000)?;
                    self.lease.as_mut().unwrap().expires = Instant::now() + Duration::from_millis(ttl);
                } else { self.take_control(); }
                Ok(json!({"status":"ok"}))
            }
            "permissions" | "list_apps" | "list_windows" => {
                fields(args, if op == "list_windows" { &["pid"] } else { &[] })?;
                if op == "list_windows" { positive(args, "pid", i32::MAX as u64)?; }
                let method = match op { "permissions" => "check_permissions", "list_apps" => "list_apps", _ => "list_windows" };
                Ok(match self.backend.call(method, args.clone()) {
                    Ok(value) => json!({"status":"ok","result":value}),
                    Err(message) => error("observation_failed", &message),
                })
            }
            "display" | "live_start" | "live_frame" | "live_audio" | "live_steer" | "live_typing" | "live_stop" | "overlay_draw" | "overlay_clear" | "overlay_actions" | "overlay_capture" => {
                if self.live.as_ref().is_some_and(|(owner, _)| *owner != who) {
                    return rejected("desktop_busy", "Another operator owns the stream");
                }
                if matches!(op, "live_start" | "display") {
                    let policy = self.capture_policy(&who);
                    if !policy.blocked_urls.is_empty() || !policy.allowed_bundle_ids.is_empty() {
                        return Err("A scoped lease requires scoped preview".into());
                    }
                    if op == "display" {
                        fields(args, &["display_id"])?;
                        private_capture_directory(&self.capture_root)?;
                        let token = self.token("display");
                        let path = self.capture_root.join(format!("{token}.jpg"));
                        let result = self.backend.call(op, json!({
                            "display_id": args["display_id"],
                            "screenshot_out_file": path,
                            "allow_terminals": terminals_allowed_by_env(),
                        }))?;
                        if result["screenshot_file_path"].as_str() != path.to_str() {
                            return rejected("capture_binding_failed", "Unexpected display capture path");
                        }
                        self.remember_capture(&token, path);
                        return Ok(json!({"status":"ok","read_only":true,"result":result}));
                    }
                    fields(args, &["all", "pid", "window_id", "include_system_audio"])?;
                    let activity = self.sample_activity()?.ok_or("Input monitoring required")?;
                    if self.hold.is_some() || activity["active"] == true { return Err("Return control before streaming".into()); }
                    let generation = activity["cancel_generation"].as_u64().ok_or("Helper lacks live cancellation")?;
                    let mut live_args = args.clone();
                    live_args["allow_terminals"] = json!(terminals_allowed_by_env());
                    let layout = self.backend.call(op, live_args)?;
                    self.live = Some((who, generation));
                    return Ok(json!({"status":"ok","cancel_generation":generation,"result":layout}));
                }
                if op == "live_stop" { self.live = None; }
                if matches!(op, "live_frame" | "live_audio" | "live_typing" | "live_steer") && self.live.is_none() {
                    return Err("Stream expired".into());
                }
                if op == "live_steer" {
                    let activity = self.sample_activity()?;
                    let next = activity.as_ref().and_then(|v| v["cancel_generation"].as_u64());
                    let active_input = activity.as_ref().is_some_and(|v| v["active"] == true);
                    let current_esc = activity.as_ref().and_then(|v| v["double_escape_generation"].as_u64());
                    let esc_changed = self.escape_generation.is_some() && current_esc != self.escape_generation;
                    if esc_changed {
                        self.pause_for_intervention("double_escape")?;
                        return rejected("human_intervention", "Double Escape stopped computer control");
                    }
                    let requested = args["cancel_generation"].as_u64();
                    let cooperative = args["cooperative"] == true;
                    let current = self.live.as_ref().unwrap().1;
                    let valid_advance = if cooperative {
                        requested.is_some_and(|req| req >= current && next == Some(req)) && !active_input
                    } else {
                        next == Some(current.wrapping_add(1)) && next == requested
                    };
                    let can_clear_coop_hold = cooperative && self.hold.as_deref() == Some("human_input");
                    if (self.hold.is_some() && !can_clear_coop_hold) || !valid_advance {
                        return rejected("human_intervention", "Desktop control changed");
                    }
                    let next_gen = next.unwrap();
                    self.backend.call("live_steer", json!({"cancel_generation": next_gen}))?;
                    if can_clear_coop_hold {
                        self.resume_control()?;
                    }
                    if let Some((_, cur)) = self.live.as_mut() {
                        *cur = next_gen;
                    }
                    self.observation = None;
                    return Ok(json!({"status":"ok","cancel_generation": next_gen}));
                }
                let mut native = args.clone();
                if matches!(op, "overlay_draw" | "overlay_capture") {
                    if let Some(obj) = native.as_object_mut() {
                        for k in ["allowed_bundle_ids", "blocked_urls", "allow_terminals"] { obj.remove(k); }
                    }
                    let policy = self.capture_policy(&who);
                    if op == "overlay_capture" && native["cancel"] != true {
                        if self.hold.is_some() { return rejected("human_intervention", "Desktop control is paused"); }
                        if !policy.blocked_urls.is_empty() || !policy.allowed_bundle_ids.is_empty() {
                            return Err("A scoped lease requires scoped preview".into());
                        }
                        private_capture_directory(&self.capture_root)?;
                        let root = self.capture_root.canonicalize().unwrap_or_else(|_| self.capture_root.clone());
                        let valid_dest = native["snapshot_path"].as_str().map(Path::new).is_some_and(|p| {
                            p.parent().and_then(|d| d.canonicalize().ok()).is_some_and(|d| d == root)
                                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".png") && !n.contains('/'))
                        });
                        if !valid_dest { return rejected("capture_binding_failed", "Invalid capture output path"); }
                    }
                    if !policy.allowed_bundle_ids.is_empty() { native["allowed_bundle_ids"] = json!(policy.allowed_bundle_ids); }
                    if !policy.blocked_urls.is_empty() { native["blocked_urls"] = json!(policy.blocked_urls); }
                    native["allow_terminals"] = json!(terminals_allowed_by_env());
                }
                if let Some((_, generation)) = &self.live { native["cancel_generation"] = json!(generation); }
                let result = self.backend.call(op, native)?;
                Ok(json!({"status":"ok","result":result}))
            }
            "observe" | "inspect" => self.window_state(&who, args, op == "inspect"),
            "inspect_region" => self.inspect_region(&who, args),
            "preview" => self.preview(&who, args),
            "start_preview_stream" | "poll_preview_frame" | "stop_preview_stream" => {
                self.preview_stream(&who, op, args)
            }
            "execute" | "execute_batch" => self.execute(&who, request_id, args, op == "execute_batch"),
            "launch_app" => self.launch_app(&who, request_id, args),
            _ => rejected("unsupported_operation", "operation is not advertised by this controller"),
        }
    }
    fn launch_app(&mut self, who: &str, request_id: &str, args: &Value) -> Result<Value, String> {
        fields(args, &["bundle_id", "name", "app", "reveal_path", "activate", "allowed_bundle_ids"])?;
        let (intent, prior) = self.prior_receipt(who, request_id, args)?;
        if let Some(reply) = prior { return Ok(reply); }
        if self.hold.is_some() {
            return rejected("human_intervention", "Computer control is paused; an operator must explicitly return control");
        }
        let target = |key: &str| args[key].as_str().map(str::trim).filter(|s| !s.is_empty());
        let bundle_id = target("bundle_id");
        let name = target(if args.get("name").is_none() && args.get("bundle_id").is_none() { "app" } else { "name" });
        for (value, label) in [(bundle_id, "bundle_id"), (name, "app name")] {
            if value.is_some_and(|s| s.len() > 255 || s.chars().any(char::is_control)) {
                return Err(format!("invalid {label}"));
            }
        }
        if bundle_id.is_none() && name.is_none() {
            return Err("launch_app requires bundle_id or name".into());
        }
        let mut native = json!({"activate":boolean(args, "activate", false)?});
        if let Some(id) = bundle_id { native["bundle_id"] = json!(id); }
        if let Some(name) = name { native["name"] = json!(name); }
        if let Some(path) = args.get("reveal_path") {
            if !path.as_str().is_some_and(|p| {
                Path::new(p).is_absolute()
                    && p.len() <= 4096
                    && !p.chars().any(char::is_control)
                    && !Path::new(p).components().any(|c| matches!(c, std::path::Component::ParentDir))
            }) {
                return Err("reveal_path requires a normalized absolute non-control path".into());
            }
            if bundle_id != Some("com.apple.finder") {
                return Err("reveal_path is only permitted with com.apple.finder".into());
            }
            native["reveal_path"] = path.clone();
        }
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
        if !allowed.is_empty() {
            native["allowed_bundle_ids"] = json!(allowed);
        }
        if let Some((_, generation)) = self.live.as_ref().filter(|(owner, _)| owner == who) {
            native["cancel_generation"] = json!(generation);
        }
        let authorization = match self.authorize.as_mut() {
            Some(authorize) => authorize(who, "launch_app", &native),
            None => Err("Host has not authorized native app launching for this controller".into()),
        };
        if let Err(message) = authorization {
            return Ok(error("authorization_required", &message));
        }
        if !self.ensure_receipt_capacity()? {
            return rejected("journal_capacity", "action journal is full of unresolved receipts; resolve them first");
        }
        self.reserve_receipt(who, request_id, &intent)?;
        let reply = self.dispatch_action("launch_app", native, request_id);
        Ok(self.finish_receipt(who, request_id, reply, "App launch outcome could not be persisted. Inspect apps; do not repeat.", false))
    }
    fn remember_capture(&mut self, token: &str, path: std::path::PathBuf) {
        self.captures.push_back((token.into(), path));
        while self.captures.len() > 8 {
            if let Some((_, old)) = self.captures.pop_front() {
                let _ = std::fs::remove_file(old);
            }
        }
    }
    // Both paths bind the same capture and preview. Only observe grants input.
    fn window_state(&mut self, who: &str, args: &Value, inspect: bool) -> Result<Value, String> {
        let started = Instant::now();
        let mut allowed = vec!["pid", "window_id", "include_screenshot", "include_marks", "max_elements",
                               "max_image_dimension", "image_format", "disable_diff", "include_menubar", "condense"];
        if inspect {
            allowed.extend(["expected_bundle_id", "include_accessibility_tree", "blocked_urls"]);
        } else {
            allowed.extend(["lease_id"]);
        }
        fields(args, &allowed)?;
        if !inspect && !self.lease_valid(who, args) {
            return rejected("lease_invalid", "Acquire the desktop before observing its actionable state");
        }
        let pid = positive(args, "pid", i32::MAX as u64)?;
        let window = positive(args, "window_id", u32::MAX as u64)?;
        let screenshot = boolean(args, "include_screenshot", false)?;
        let ax = boolean(args, "include_accessibility_tree", true)?;
        if !ax && !screenshot { return Err("inspection must request Accessibility or a screenshot".into()); }
        let format = args.get("image_format").map_or(Some("jpeg"), Value::as_str)
            .filter(|f| matches!(*f, "jpeg" | "png")).ok_or("image_format must be jpeg or png")?;
        let mut policy = self.capture_policy(who);
        policy.extend_blocked_urls(parse_string_list(args, "blocked_urls")?);
        let expected = args.get("expected_bundle_id").map(|value| value.as_str()
            .filter(|id| !id.is_empty() && id.len() <= 160).ok_or("expected_bundle_id must be a bundle identifier")).transpose()?;
        if let Some(id) = expected {
            if !policy.allowed_bundle_ids.is_empty() && !policy.allowed_bundle_ids.iter().any(|v| v.eq_ignore_ascii_case(id)) {
                return rejected("target_denied", "Requested bundle is outside the desktop lease");
            }
            policy.allowed_bundle_ids = vec![id.to_owned()];
        }
        let token = self.token(if inspect { "inspection" } else { "observation" });
        let native_session = if inspect { token.clone() } else { format!("control-{}", self.epoch) };
        let mut native = json!({"pid":pid,"window_id":window,"session":native_session,
            "include_screenshot":screenshot,"include_accessibility_tree":ax,"image_format":format,
            "max_elements":positive_or(args, "max_elements", 400, 2000)?,
            "max_image_dimension":positive_or(args, "max_image_dimension", if inspect {1280} else {1568}, 4096)?});
        for key in ["include_marks", "disable_diff", "include_menubar", "condense"] {
            native[key] = json!(boolean(args, key, key == "condense")?);
        }
        if !inspect {
            self.observation = None;
            native["follow_focus"] = json!(false);
        }
        if !inspect && self.background_lease() && !self.virtual_lease() {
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
        } else if !inspect && self.virtual_lease() {
            self.lease.as_mut().unwrap().target = Some((pid, window));
        }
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
        let grounding = Instant::now();
        let value = match self.backend.call("get_window_state", native) {
            Ok(value) if value["ok"] == true => value,
            Ok(_) => {
                return rejected("observation_failed", "native adapter did not confirm an observation")
            }
            Err(message) => return Ok(error("observation_failed", &message)),
        };
        if !inspect && self.background_lease() && !self.virtual_lease() {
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
        if value["pid"] != pid || value["window_id"] != window || expected.is_some_and(|id| value["bundle_id"] != id) {
            if let Some(path) = capture { let _ = std::fs::remove_file(path); }
            return rejected("target_changed", "native observation did not match the requested exact window");
        }
        if let Some(path) = capture {
            if value["screenshot_file_path"].as_str() != path.to_str() {
                return rejected("capture_binding_failed", "adapter returned pixels for a different capture path");
            }
            self.remember_capture(&token, path);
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
        let total = started.elapsed().as_secs_f64() * 1000.0;
        if inspect {
            return Ok(json!({"status":"ok","read_only":true,"inspection_id":token,"preview_id":preview_id,"result":value,
                "telemetry":{"span":"computer_use.inspect","grounding_ms":grounding.elapsed().as_secs_f64()*1000.0,"total_ms":total}}));
        }
        let elements = match value["valid_element_tokens"].as_array() {
            Some(tokens) => tokens.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            None => value["elements"].as_array().into_iter().flatten()
                .filter_map(|item| item["element_token"].as_str().map(str::to_owned)).collect(),
        };
        self.observation = Some(Observation { owner: who.into(), token: token.clone(), pid, window, native_session, elements, at: Instant::now() });
        Ok(json!({"status":"ok","service_epoch":self.epoch,"observation_id":token,"preview_id":preview_id,
                  "result":value,"telemetry":{"span":"computer_use.observe","total_ms":total}}))
    }
    fn observed(&self, who: &str, token: Option<&str>) -> Option<&Observation> {
        self.observation.as_ref().filter(|observed| observed.owner == who
            && token == Some(observed.token.as_str())
            && observed.at.elapsed() <= Duration::from_secs(30))
    }
    fn action_authority(&self, who: &str, args: &Value, stale: &str) -> Result<&Observation, Value> {
        if self.hold.is_some() {
            return Err(error("human_intervention", "Computer control is paused; an operator must explicitly return control"));
        }
        if !self.lease_valid(who, args) {
            return Err(error("lease_invalid", "desktop lease expired or belongs to another owner"));
        }
        if self.background_lease() && !self.virtual_lease() && self.activity_revision.is_none() {
            return Err(background_target_in_use());
        }
        self.observed(who, args["observation_id"].as_str()).ok_or_else(|| error("observation_stale", stale))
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
        self.capture_policy(&observed.owner).apply(&mut native);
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
    fn execute(&mut self, who: &str, request_id: &str, args: &Value, batch: bool) -> Result<Value, String> {
        fields(args, &["lease_id", "observation_id", "cancel_generation", if batch { "steps" } else { "action" }])?;
        // Duplicate lookup precedes lease and observation checks: a lost response
        // can be recovered after observation consumption, lease expiry or restart.
        let (intent, prior) = self.prior_receipt(who, request_id, args)?;
        if let Some(reply) = prior { return Ok(reply); }
        let background = self.background_lease();
        let screen = args.get("cancel_generation").is_some() && args.get("observation_id").is_none();
        let generation = match &self.live {
            Some((owner, g)) if owner == who => Some(*g),
            Some(_) => return rejected("desktop_busy", "Another operator owns the stream"),
            None if screen => args["cancel_generation"].as_u64(),
            None => None,
        };
        if args.get("cancel_generation").is_some() && (generation.is_none() || generation != args["cancel_generation"].as_u64()) {
            return rejected("human_intervention", "Desktop generation is stale");
        }
        let observed = if screen {
            if background || !self.lease_valid(who, args) || self.hold.is_some()
                || self.sample_activity()?.and_then(|v| v["cancel_generation"].as_u64()) != generation
                || self.lease.as_ref().is_some_and(|l| !l.allowed_bundle_ids.is_empty() || !l.blocked_urls.is_empty()) {
                return rejected("human_intervention", "Desktop control changed");
            }
            None
        } else {
            match self.action_authority(who, args, "Observe the exact target again; no input was dispatched") {
                Ok(observed) => Some(observed),
                Err(rejected) => return Ok(rejected),
            }
        };
        let steps = if batch {
            args["steps"].as_array().filter(|s| !s.is_empty() && s.len() <= 20)
                .ok_or("batch requires 1..20 steps")?.as_slice()
        } else { std::slice::from_ref(&args["action"]) };
        let mut prepared = Vec::new();
        for step in steps {
            let (method, native) = if let Some(obs) = observed {
                match self.prepare_action(background, obs, step)? {
                    Ok(pair) => pair,
                    Err(rejected) => return Ok(rejected),
                }
            } else { screen_action(step)? };
            prepared.push((method, native));
        }
        let (method, mut native) = if batch {
            let mut body = json!({"steps":prepared.into_iter().map(|(method,mut args)| {
                Self::inject_host_motion_config(&method, &mut args);
                json!({"method":method,"args":args})
            }).collect::<Vec<_>>()});
            if let Some(obs) = observed {
                body["pid"] = json!(obs.pid);
                body["window_id"] = json!(obs.window);
                body["session"] = json!(obs.native_session);
            }
            ("execute_batch".to_owned(), body)
        } else {
            let (m, mut a) = prepared.pop().unwrap();
            Self::inject_host_motion_config(&m, &mut a);
            (m, a)
        };
        if let Some(g) = generation { native["cancel_generation"] = json!(g); }
        let authorization = match self.authorize.as_mut() {
            Some(authorize) => authorize(who, &method, &native),
            None => Err("Host has not authorized native input for this controller".into()),
        };
        if let Err(message) = authorization {
            return Ok(error("authorization_required", &message));
        }
        self.sync_activity()?;
        if self.hold.is_some() {
            return rejected("human_intervention", "Human input interrupted host approval; no input sent");
        }
        if background && self.activity_revision.is_none() {
            return Ok(background_target_in_use());
        }
        // Approval callbacks can wait for a human. Do not let that wait extend
        // the lease or silently refresh an observation selected before approval.
        if !self.lease_valid(who, args) {
            return rejected("lease_invalid", "Desktop lease expired while awaiting host authorization; no input sent");
        }
        if !screen && self.observation_expired() {
            return rejected("observation_stale", "Observation expired while awaiting host authorization; no input sent");
        }
        if !self.ensure_receipt_capacity()? {
            return rejected("journal_capacity", "action journal is full of unresolved receipts; resolve them first");
        }
        // Commit before OS dispatch; failure here sends no input. An unrecorded
        // completion stays unknown, never erased or silently dispatched again.
        self.reserve_receipt(who, request_id, &intent)?;
        self.sync_activity()?;
        let intervention = self.hold.is_some();
        let target_in_use = background && !self.virtual_lease() && !intervention && self.activity_revision.is_none();
        let lease_expired = !self.lease_valid(who, args);
        let observation_expired = !screen && self.observation_expired();
        if intervention || target_in_use || lease_expired || observation_expired {
            self.observation = None;
            let reply = json!({"status":"error","execution_phase":"not_dispatched","receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":"not_dispatched"},"error":{"code":if intervention {"human_intervention"} else if target_in_use {"background_target_in_use"} else if lease_expired { "lease_invalid" } else { "observation_stale" },"message":"Authority or observation changed during durable admission; no input sent"},"retryable":false});
            let _ = self.save_receipt(who, request_id, &reply);
            return Ok(reply);
        }
        self.observation = None;
        let mut reply = self.dispatch_action(&method, native, request_id);
        // Intervention revokes later input independently of effect evidence.
        let _ = self.sync_activity();
        reply["summary"] = json!(if screen { "Check the display for the effect." }
            else if batch { "Batch consumed this observation. Observe again before any further input." }
            else { "A desktop effect is not proof of task completion or a server-side commit. Observe again before any further input." });
        if background && (!batch || !self.virtual_lease()) && self.hold.is_none() && self.activity_revision.is_none() {
            reply["background_target_in_use"] = json!(true);
        }
        Ok(self.finish_receipt(who, request_id, reply, if batch { "Batch may have partially executed, but its outcome could not be persisted. Do not replay." } else { "Input may have executed, but its outcome could not be persisted. Do not replay." }, false))
    }

fn inject_host_motion_config(method: &str, args: &mut Value) {
    if !matches!(method, "click" | "move") { return; }
    let Some(map) = args.as_object_mut() else { return };
    if let Ok(speed) = std::env::var("KAGEHA_CURSOR_SPEED") {
        let s = speed.trim().to_ascii_lowercase();
        if matches!(s.as_str(), "deliberate" | "balanced" | "fast") {
            map.insert("_cursor_speed".into(), json!(s));
        }
    }
    if method == "click" {
        if let Some(ms) = std::env::var("KAGEHA_CLICK_PAUSE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
            map.insert("_click_pause_ms".into(), json!(ms.min(1500)));
        }
    }
}

    fn dispatch_action(&mut self, method: &str, native: Value, request_id: &str) -> Value {
        let batch = method == "execute_batch";
        let launch = method == "launch_app";
        let result = self.backend.call(method, native);
        let (state, phase, result, message) = match result {
            Ok(value) if value["ok"] == false && value["execution_phase"] == "not_dispatched" => {
                let message = value["error"]["message"]
                    .as_str()
                    .unwrap_or(if launch { "Native launch refused target application" } else if batch { "Native batch preflight refused input" } else { "Native preflight refused input" })
                    .to_owned();
                ("not_dispatched", "not_dispatched", value, Some(message))
            }
            Ok(value) if value["ok"] == true => {
                let verified = launch || if batch {
                    value["steps"].as_array().is_some_and(|steps| !steps.is_empty()
                        && steps.iter().all(|step| step["result"]["verified"] == true))
                } else { value["verified"] == true };
                (if verified { "verified" } else { "dispatched" },
                 if verified { "effect_verified" } else { "dispatch_acknowledged" }, value, None)
            }
            Ok(value) => (
                "unknown",
                "dispatch_started",
                value,
                Some(if launch { "native app launch did not establish its outcome" } else if batch { "batch stopped before all steps completed; observe fresh state before further input" } else { "native action did not establish its outcome" }.to_owned()),
            ),
            Err(message) if launch && message.contains("app_denied") => (
                "not_dispatched", "not_dispatched", json!({"error":{"code":"app_denied","message":message}}), Some(message)
            ),
            Err(message) => ("unknown", "dispatch_started", Value::Null, Some(message)),
        };
        let mut reply = json!({
            "status": match state { "unknown" => "unknown", "not_dispatched" => "error", _ => "ok" },
            "execution_phase":phase, "receipt":{"request_id":request_id,"service_epoch":self.epoch,"state":state},
            "result":result, "retryable":false,
        });
        if let Some(message) = message {
            let code = if state != "not_dispatched" { "native_outcome_unknown" }
                else if launch && message.contains("app_denied") { "app_denied" }
                else { "native_preflight_refused" };
            reply["error"] = json!({"code":code, "message":message});
        }
        reply
    }

    fn inspect_region(&mut self, who: &str, args: &Value) -> Result<Value, String> {
        let started = Instant::now();
        fields(args, &["observation_id", "pid", "window_id", "element_token", "x", "y",
            "width", "height", "zoom", "padding", "image_format", "blocked_urls", "coordinate_space"])?;
        let (pid, window, session_id) = if let Some(obs_val) = args.get("observation_id") {
            let obs_id = obs_val.as_str().ok_or("observation_id must be a string")?;
            let Some(observed) = self.observed(who, Some(obs_id)) else {
                return rejected("observation_stale", "Observe the exact target before cropping a region");
            };
            (observed.pid, observed.window, observed.native_session.clone())
        } else {
            let pid = positive(args, "pid", i32::MAX as u64)?;
            let wid = positive(args, "window_id", u32::MAX as u64)?;
            (pid, wid, self.token("region"))
        };
        let format = match args.get("image_format") {
            None => "png",
            Some(v) => v.as_str().filter(|f| ["jpeg", "png"].contains(f)).ok_or("image_format must be jpeg or png")?,
        };
        private_capture_directory(&self.capture_root)?;
        let token = self.token("region");
        let path = self.capture_root.join(format!("{token}.{}", if format == "jpeg" { "jpg" } else { "png" }));
        let mut native = json!({"pid": pid, "window_id": window, "session": session_id, "screenshot_out_file": path, "image_format": format});
        let coord_space = match args.get("coordinate_space") {
            None => None,
            Some(v) => match v.as_str() {
                Some(s @ ("screen" | "window")) => { native["coordinate_space"] = json!(s); Some(s) }
                _ => return Err("coordinate_space must be screen or window".into()),
            },
        };
        if let Some(tok) = args.get("element_token").and_then(Value::as_str) {
            native["element_token"] = json!(tok);
            if let Some(obs) = self.observation.as_ref() {
                if !obs.elements.contains(tok) {
                    return rejected("element_not_observed", "element_token was not present in this exact observation");
                }
            }
        } else {
            for k in ["x", "y"] {
                let val = args[k].as_f64().filter(|n| n.is_finite() && (coord_space != Some("window") || *n >= 0.0))
                    .ok_or_else(|| format!("{k} must be a finite number"))?;
                native[k] = json!(val);
            }
            for k in ["width", "height"] {
                let val = args[k].as_f64().filter(|n| n.is_finite() && *n > 0.0)
                    .ok_or_else(|| format!("{k} must be a positive finite number"))?;
                native[k] = json!(val);
            }
        }
        if let Some(zoom) = args.get("zoom").and_then(Value::as_f64) { native["zoom"] = json!(zoom.clamp(1.0, 4.0)); }
        if let Some(pad) = args.get("padding").and_then(Value::as_f64) { native["padding"] = json!(pad.clamp(0.0, 256.0)); }
        let mut policy = self.capture_policy(who);
        policy.extend_blocked_urls(parse_string_list(args, "blocked_urls")?);
        policy.apply(&mut native);
        let value = match self.backend.call("inspect_region", native) {
            Ok(v) if v["ok"] == true => v,
            Ok(v) => {
                let _ = std::fs::remove_file(&path);
                return Ok(error("capture_failed", v["error"].as_str().unwrap_or("Region crop failed")));
            }
            Err(m) => {
                let _ = std::fs::remove_file(&path);
                return Ok(error("observation_failed", &m));
            }
        };
        if value["screenshot_file_path"].as_str() != path.to_str() {
            let _ = std::fs::remove_file(&path);
            return rejected("capture_binding_failed", "Region capture path did not match");
        }
        self.remember_capture(&token, path);
        Ok(json!({
            "status": "ok",
            "read_only": true,
            "inspection_id": token,
            "result": value,
            "telemetry": {"span": "computer_use.inspect_region", "total_ms": started.elapsed().as_secs_f64() * 1000.0}
        }))
    }
}

fn background_target_in_use() -> Value {
    error("background_target_in_use", "The target window is in use. Switch to another window and observe the target again.")
}

const HARD_DENIED_BUNDLE_IDS: &[&str] = &[
    "com.apple.loginwindow", "com.apple.securityagent", "com.apple.localauthenticationremoteservice",
    "com.apple.screencontinuity", "com.apple.passwords", "com.apple.keychainaccess",
    "com.1password.1password", "com.1password.safari", "com.agilebits.onepassword7",
    "com.bitwarden.desktop", "org.keepassxc.keepassxc", "com.dashlane.dashlanephonefinal",
    "com.lastpass.lastpass", "com.nordsec.nordpass", "me.proton.pass.electron", "me.proton.pass.catalyst",
];

const TERMINAL_BUNDLE_IDS: &[&str] = &[
    "com.apple.terminal", "com.googlecode.iterm2", "dev.warp.warp-stable", "net.kovidgoyal.kitty",
    "com.github.wez.wezterm", "com.mitchellh.ghostty", "com.raphaelamorim.rio", "dev.commandline.waveterm",
];

pub fn terminals_allowed_by_env() -> bool { std::env::var("KAGEHA_COMPUTER_ALLOW_TERMINALS").as_deref() == Ok("1") }

/// Validate a target macOS bundle ID against the hardcoded credential/auth deny list,
/// default-denied terminal emulators (unless opted in), and an optional allowlist
/// without needing native IPC.
pub fn validate_bundle_policy(bundle_id: &str, allowed: &[String]) -> Result<(), String> {
    validate_bundle_policy_with_terminals(bundle_id, allowed, terminals_allowed_by_env())
}

pub fn validate_bundle_policy_with_terminals(bundle_id: &str, allowed: &[String], allow_terminals: bool) -> Result<(), String> {
    let lower = bundle_id.trim().to_ascii_lowercase();
    if HARD_DENIED_BUNDLE_IDS.contains(&lower.as_str()) {
        return Err(format!("app_denied: access to restricted system or credential app '{bundle_id}' is blocked"));
    }
    let explicitly_allowed = !lower.is_empty() && allowed.iter().any(|e| e.eq_ignore_ascii_case(bundle_id));
    if TERMINAL_BUNDLE_IDS.contains(&lower.as_str()) && !allow_terminals && !explicitly_allowed {
        return Err(format!("app_denied: terminal app '{bundle_id}' is blocked by default; use the sandboxed shell tool or set KAGEHA_COMPUTER_ALLOW_TERMINALS=1"));
    }
    if !allowed.is_empty() && !explicitly_allowed {
        return Err(format!("app_denied: bundle '{bundle_id}' is outside allowed_bundle_ids"));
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
pub fn normalize_action(method: &str, mut args: Value) -> Result<(&str, Value), String> {
    if !args.is_object() { return Err("action args required".into()); }
    let method = match method {
        "double_click" => { args["count"] = json!(2); "click" }
        "right_click" => { args["button"] = json!("right"); "click" }
        "hotkey" => {
            if let Some(keys) = args.as_object_mut().unwrap().remove("keys") {
                let keys: Vec<String> = serde_json::from_value(keys).map_err(|_| "expected keys array")?;
                args["key"] = json!(keys.join("+"));
            }
            "press_key"
        }
        other => other,
    };
    Ok((method, args))
}

fn screen_action(step: &Value) -> Result<(String, Value), String> {
    fields(step, &["method", "args"])?;
    let (method, mut args) = normalize_action(step["method"].as_str().ok_or("action method required")?, step["args"].clone())?;
    if !matches!(method, "click" | "move" | "drag" | "scroll" | "type_text" | "paste" | "press_key" | "sleep") {
        return Err("Unsupported screen action".into());
    }
    if args.get("element_token").is_some() { return Err("Element actions require an observation".into()); }
    validate(method, &args, true)?;
    args["screen_space"] = json!(true);
    args["delivery_mode"] = json!("foreground");
    Ok((method.into(), args))
}

pub fn validate_action(method: &str, args: &Value) -> Result<(), String> {
    validate(method, args, false)
}

fn validate(method: &str, args: &Value, screen: bool) -> Result<(), String> {
    let coordinate = |v: &Value| if screen { v.as_f64().is_some_and(f64::is_finite) }
        else { crate::backends::coordinate(v, 100001.0).is_some_and(|n| n <= 100000.0) };
    let allowed = match method {
        "click" => "element_token x y button count duration_ms delivery_mode substring occurrence location length settle_ms keep_below_menubar avoid_dock",
        "move" => "element_token x y delivery_mode settle_ms keep_below_menubar avoid_dock",
        "type_text" => "element_token text settle_ms",
        "set_value" => "element_token value animated fallback_type_on_unchanged settle_ms",
        "press_key" => "key duration_ms delivery_mode allow_system_hotkeys settle_ms",
        "key_down" | "key_up" => "key delivery_mode allow_system_hotkeys settle_ms",
        "paste" => "text format element_token delivery_mode settle_ms",
        "scroll" => "direction amount dx dy element_token x y by delivery_mode settle_ms",
        "drag" => "from_x from_y to_x to_y path delivery_mode settle_ms",
        "drag_handle" => "phase x y delivery_mode settle_ms",
        "perform_secondary_action" => "element_token action settle_ms",
        "select_text" => "element_token mode text prefix suffix settle_ms",
        "focus_window" => "settle_ms",
        "focus_element" => "element_token settle_ms",
        "wait_until" => "element_token role label value_contains expected_value enabled focused timeout_ms",
        "assert_ax" => "element_token role label value_contains expected_value enabled focused",
        "sleep" => "ms duration_ms",
        _ => return Err("unsupported action".into()),
    };
    fields(args, &allowed.split_whitespace().collect::<Vec<_>>())?;
    if args.get("duration_ms").is_some() && !(screen && args["duration_ms"] == 0) {
        positive(args, "duration_ms", 5000)?;
    }
    for key in ["animated", "fallback_type_on_unchanged", "allow_system_hotkeys", "enabled", "focused", "keep_below_menubar", "avoid_dock"] {
        boolean(args, key, false)?;
    }
    if args.get("settle_ms").is_some_and(|v| !v.as_u64().is_some_and(|ms| ms <= 2000)) {
        return Err("settle_ms must be 0..=2000".into());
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
    for key in ["element_token", "text", "value", "key", "action", "prefix", "suffix",
                "substring", "role", "label", "value_contains", "expected_value", "phase"] {
        if args.get(key).is_some() { text(key)?; }
    }
    let has = |key: &str| args.get(key).is_some();
    for key in ["x", "y", "from_x", "from_y", "to_x", "to_y"] {
        if has(key) && !coordinate(&args[key]) {
            return Err(format!("{key} must be a finite coordinate within the target"));
        }
    }
    if matches!(method, "set_value" | "select_text" | "perform_secondary_action" | "focus_element") {
        text("element_token")?;
    }
    let element = has("element_token");
    if matches!(method, "click" | "move" | "scroll") {
        if element && (has("x") || has("y")) {
            return Err(format!("{method} requires element or coordinates, not both"));
        }
        if has("x") != has("y") || (!element && !has("x") && method != "scroll") {
            return Err(format!("{method} requires element or both coordinates"));
        }
    }
    match method {
        "click" => {
            if !element && (has("substring") || has("location") || has("length")) {
                return Err("click text range targeting requires element_token".into());
            }
            if has("location") != has("length") {
                return Err("click location and length must appear together".into());
            }
            positive_or(args, "length", 1, 100000).map_err(|_| "length must be positive")?;
            positive_or(args, "count", 1, 3).map_err(|_| "invalid click count")?;
            if has("button") && !matches!(args["button"].as_str(), Some("left" | "right" | "middle")) {
                return Err("unsupported button".into());
            }
        }
        "type_text" | "paste" => {
            text("text")?;
            if has("format") && !matches!(args["format"].as_str(), Some("text" | "md" | "html")) {
                return Err("unsupported paste format".into());
            }
        }
        "set_value" => {
            text("value")?;
        }
        "press_key" | "key_down" | "key_up" => {
            if text("key")?.is_empty() {
                return Err("key required".into());
            }
        }
        "perform_secondary_action" => {
            text("action")?;
        }
        "scroll" => {
            if has("dx") || has("dy") {
                for k in ["dx", "dy"] {
                    if let Some(v) = args.get(k) {
                        if !v.as_i64().is_some_and(|n| (-100000..=100000).contains(&n)) {
                            return Err(format!("{k} must be an integer in -100000..=100000"));
                        }
                    }
                }
            } else {
                if !matches!(args["direction"].as_str(), Some("up" | "down" | "left" | "right")) {
                    return Err("invalid direction".into());
                }
                let max_amt = if args["by"] == "pixel" { 10000 } else { 100 };
                if args["by"] == "page" {
                    if has("amount") && !args["amount"].as_f64().is_some_and(|v| v.is_finite() && (0.1..=100.0).contains(&v)) {
                        return Err("invalid amount".into());
                    }
                } else { positive_or(args, "amount", 3, max_amt)?; }
            }
            if has("by") && !matches!(args["by"].as_str(), Some("line" | "page" | "pixel")) {
                return Err("unsupported scroll unit".into());
            }
        }
        "sleep" => {
            let key = if has("ms") { "ms" } else { "duration_ms" };
            positive(args, key, 5000)?;
        }
        "drag" => {
            for key in ["from_x", "from_y", "to_x", "to_y"] {
                if has("path") && has(key) { return Err("drag accepts either path or from/to coordinates, not both".into()); }
                if !has("path") && !has(key) { return Err(format!("{key} required")); }
            }
            if let Some(path) = args.get("path") {
                let pts = path.as_array().filter(|p| (2..=64).contains(&p.len()))
                    .ok_or("drag path requires 2..=64 waypoints")?;
                for pt in pts {
                    fields(pt, &["x", "y"])?;
                    if !coordinate(&pt["x"]) || !coordinate(&pt["y"]) {
                        return Err("drag path waypoint requires finite x and y within the target".into());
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

#[cfg(unix)]
fn verify_private_dir(path: &Path, label: &str) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err(format!("{label} must be an owned private directory"));
    }
    Ok(())
}
#[cfg(unix)]
fn ensure_private_dir(path: &Path, label: &str) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.to_string()),
    }
    verify_private_dir(path, label)
}
#[cfg(unix)]
fn private_file(path: &Path, kind: &str) -> Result<File, String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .mode(0o600).custom_flags(libc::O_NOFOLLOW).open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(format!("{kind} must be an owned private regular file"));
    }
    Ok(file)
}

// A stable per-user device lock prevents independent journals/processes from
// each believing they exclusively own the same physical desktop. This covers
// protocol-2 controllers only; legacy executors must not run alongside them.
#[cfg(unix)]
fn lock_desktop(identity: &str) -> Result<File, String> {
    let dir = std::path::Path::new("/tmp").join(format!("kageha-computer-owner-{}", unsafe { libc::geteuid() }));
    ensure_private_dir(&dir, "desktop lock directory")?;
    let file = private_file(&dir.join(format!("{:x}.lock", Sha256::digest(identity.as_bytes()))), "desktop lock")?;
    file.try_lock_exclusive().map_err(|_| "physical desktop already has a live computer controller")?;
    Ok(file)
}
#[cfg(not(unix))]
fn lock_desktop(_identity: &str) -> Result<File, String> { Err("desktop locking is not implemented on this OS".into()) }

#[cfg(unix)]
fn private_capture_directory(path: &Path) -> Result<(), String> { ensure_private_dir(path, "capture directory") }
#[cfg(not(unix))]
fn private_capture_directory(_path: &Path) -> Result<(), String> { Err("private captures are not implemented on this OS".into()) }

fn read_image(path: &Path) -> Result<(String, String), String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    { use std::os::unix::fs::OpenOptionsExt; options.custom_flags(libc::O_NOFOLLOW); }
    let file = options.open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() { return Err("capture is not a regular file".into()); }
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() > 4 * 1024 * 1024 { return Err("capture exceeds the 4 MiB image transport limit".into()); }
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { "image/png" }
        else if bytes.starts_with(b"\xff\xd8\xff") { "image/jpeg" }
        else { return Err("capture is not PNG or JPEG".into()); };
    Ok((mime.into(), base64::engine::general_purpose::STANDARD.encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::validate_action;
    use serde_json::json;
    #[test]
    fn page_scroll_accepts_only_bounded_fractions() {
        for amount in [0.1, 0.5, 1.5, 100.0] {
            assert!(validate_action("scroll", &json!({"direction":"down", "by":"page", "amount":amount})).is_ok());
        }
        for amount in [0.0, 0.09, 100.1] {
            assert!(validate_action("scroll", &json!({"direction":"down", "by":"page", "amount":amount})).is_err());
        }
        assert!(validate_action("scroll", &json!({"direction":"down", "by":"line", "amount":0.5})).is_err());
    }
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
    #[test]
    fn bundle_policy_blocks_credentials_continuity_and_default_terminals() {
        use super::validate_bundle_policy_with_terminals;
        for blocked in [
            "com.apple.ScreenContinuity",
            "com.nordsec.nordpass",
            "me.proton.pass.electron",
            "me.proton.pass.catalyst",
            "com.1password.safari",
            "com.apple.keychainaccess",
        ] {
            assert!(validate_bundle_policy_with_terminals(blocked, &[], true).is_err());
            assert!(
                validate_bundle_policy_with_terminals(blocked, &[blocked.to_owned()], true)
                    .is_err()
            );
        }
        for term in [
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "com.mitchellh.ghostty",
            "dev.warp.Warp-Stable",
            "net.kovidgoyal.kitty",
            "com.github.wez.wezterm",
            "com.raphaelamorim.rio",
            "dev.commandline.waveterm",
        ] {
            assert!(validate_bundle_policy_with_terminals(term, &[], false).is_err());
            assert!(validate_bundle_policy_with_terminals(term, &[], true).is_ok());
            assert!(validate_bundle_policy_with_terminals(term, &[term.to_owned()], false).is_ok());
        }
        assert!(validate_bundle_policy_with_terminals("com.apple.TextEdit", &[], false).is_ok());
    }
}
