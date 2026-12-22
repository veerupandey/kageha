use crate::cdp::{self, field, Cdp, Result};
use crate::private_profile::{PrivateProfile, Restore as PrivateRestore, Session as PrivateSession};
use crate::{
    panel, private_idle, protocol, research,
    watchdog::OwnedChromium,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::{watch, Mutex, OwnedMutexGuard, Semaphore};
use uuid::Uuid;

pub const CONTROL_METHODS: &[&str] = &["claim_control", "release_control"];

pub const METHODS: &[&str] = &[
    "launch_browser",
    "open_tab",
    "list_tabs",
    "close_browser",
    "browser_selection",
    "switch_profile",
    "select_tab",
    "close_tab",
    "list_user_tabs",
    "claim_user_tab",
    "preview_tab",
    "capture_tab",
    "panel_action",
    "read_page",
    "headless_exec",
    "headless_capture",
    "direct_exec",
    "direct_secret",
];
const MAX_UNCONFIGURED_BROWSERS: usize = 16;
const MAX_TABS: usize = 32;
const PROFILE_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const CHROME_APPROVAL_TIMEOUT: Duration = Duration::from_secs(20);
/// Reading the selected tab. The attached limit stays inside `PROFILE_PROBE_TIMEOUT`.
const TAB_READ_OWNED: Duration = Duration::from_secs(4);
const TAB_READ_ATTACHED: Duration = Duration::from_secs(3);
const TAB_READ_RETRY: Duration = Duration::from_millis(800);
/// Briefly throttle probes while a renderer is unresponsive.
const TAB_READ_COOLDOWN: Duration = Duration::from_millis(250);

fn default_guest_transfer() -> PathBuf {
    PathBuf::from("/browser-transfer")
}

#[derive(Deserialize)]
struct MachineAdapter {
    endpoint: String,
    transfer: PathBuf,
    #[serde(default = "default_guest_transfer")]
    guest_transfer: PathBuf,
}

impl MachineAdapter {
    fn load(root: &Path, workspace: &str) -> Option<Self> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        if workspace.is_empty() || workspace.len() > 64
            || !workspace.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
            return None;
        }
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join("machine-bindings").join(workspace)).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.uid() != crate::state::uid() || metadata.mode() & 0o077 != 0 {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(8193).read_to_end(&mut bytes).ok()?;
        let value: Self = serde_json::from_slice(&bytes).ok()?;
        let metadata = std::fs::symlink_metadata(&value.transfer).ok()?;
        if bytes.len() > 8192 || cdp::endpoint_port(&value.endpoint).is_none() || !value.transfer.is_absolute()
            || !value.guest_transfer.is_absolute()
            || !metadata.is_dir() || metadata.uid() != crate::state::uid() || metadata.mode() & 0o077 != 0 {
            return None;
        }
        Some(value)
    }
}

fn is_external_personal_profile(name: &str) -> bool {
    !name.is_empty()
        && !matches!(
            name,
            "private"
                | "machine"
                | "headless"
                | "electron"
                | "desktop"
                | "webview"
                | "safari"
                | "webkit"
                | "http"
        )
}

#[derive(Default)]
pub(crate) struct Adapters {
    pub curl: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenTab {
    browser_id: String,
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserRef {
    browser_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileRef {
    profile: String,
    binding_id: String,
    #[serde(default)]
    consent: bool,
    endpoint: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectionRef {
    browser_id: String,
    target_id: String,
    binding_id: String,
    #[serde(default)]
    activate: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewRequest {
    browser_id: String,
    target_id: String,
    binding_id: String,
    #[serde(default)]
    quality: Option<u8>,
    #[serde(default)]
    since_sequence: Option<u64>,
    #[serde(default)]
    since_cursor_seq: Option<u64>,
    #[serde(default)]
    wait_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabClaim {
    binding_id: String,
    browser_id: String,
    target_id: String,
    url: String,
    title: String,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ImageFormat {
    #[default]
    Jpeg,
    Png,
}

fn default_screenshot_quality() -> u8 {
    82
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenshotRequest {
    selection: SelectionRef,
    #[serde(default)]
    format: ImageFormat,
    #[serde(default = "default_screenshot_quality")]
    quality: u8,
    #[serde(default)]
    max_width: u64,
    #[serde(default)]
    full_page: bool,
    clip: Option<ScreenshotClip>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenshotClip {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PanelRequest {
    selection: SelectionRef,
    input: panel::Input,
    #[serde(default)]
    capture_semantic: bool,
}

#[derive(Default)]
struct Workspace {
    active: String,
    before_machine: Option<String>,
    profiles: HashMap<String, Browser>,
    revision: u64,
    binding_epoch: Option<String>,
    personal_recovery_attempted: bool,
}

impl Workspace {
    fn selected(&self) -> Option<&Browser> {
        self.profiles.get(&self.active)
    }

    fn selected_mut(&mut self) -> Option<&mut Browser> {
        self.profiles.get_mut(&self.active)
    }

    fn binding(&self) -> String {
        let binding = format!(
            "{}:{}",
            self.selected().map_or("empty", |b| b.id.as_str()),
            self.revision
        );
        self.binding_epoch
            .as_ref()
            .map_or_else(|| binding.clone(), |epoch| format!("{epoch}:{binding}"))
    }

    fn profiles(&self) -> Vec<Value> {
        let mut profiles: Vec<_> = self.profiles.iter().collect();
        profiles.sort_by_key(|(name, _)| *name);
        profiles
            .into_iter()
            .map(|(name, browser)| {
                json!({
                    "name": name, "browser_id": browser.id, "selected": *name == self.active,
                    "owned": browser.owned(), "connected": browser.online,
                })
            })
            .collect()
    }

    fn disconnected(&self) -> Value {
        json!({"binding_id": self.binding(), "revision": self.revision,
               "profile": if self.active.is_empty() { "private" } else { &self.active },
               "browser_id": null, "target_id": null, "tabs": [], "profiles": self.profiles()})
    }
}

struct ScreencastFrame {
    sequence: u64,
    binding_id: String,
    browser_id: String,
    target_id: String,
    /// The CSS viewport the frame shows (the panel's geometry key).
    width: u64,
    height: u64,
    /// The frame's real pixel size, when it decodes.
    pixels: Option<(u64, u64)>,
    bytes: Vec<u8>,
}

type ScreencastWatch = Option<std::result::Result<Arc<ScreencastFrame>, &'static str>>;

struct ScreencastHandle {
    binding_id: String,
    browser_id: String,
    target_id: String,
    quality: u8,
    rx: watch::Receiver<ScreencastWatch>,
    stop: watch::Sender<bool>,
    last_poll_ms: Arc<AtomicU64>,
}

struct WorkspaceGuard<'a> {
    browsers: &'a Browsers,
    workspace_id: String,
    initial_binding: String,
    guard: OwnedMutexGuard<Workspace>,
}

impl Deref for WorkspaceGuard<'_> {
    type Target = Workspace;
    fn deref(&self) -> &Workspace {
        &self.guard
    }
}

impl DerefMut for WorkspaceGuard<'_> {
    fn deref_mut(&mut self) -> &mut Workspace {
        &mut self.guard
    }
}

impl Drop for WorkspaceGuard<'_> {
    fn drop(&mut self) {
        let binding = self.guard.binding();
        if binding != self.initial_binding {
            self.browsers.publish_binding(&self.workspace_id, binding);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AgentCursorState {
    pub active: bool,
    pub x: f64,
    pub y: f64,
    pub viewport_w: u64,
    pub viewport_h: u64,
    pub phase: String, // "idle"|"browsing"|"clicking"|"scrolling"|"typing"|"loading"|"done"
    pub click_seq: u64,
    pub cursor_seq: u64,
    pub intent: String,
    pub label: String,
    pub updated_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LiveNavMeta {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub document_id: String,
    pub dialog: Option<Value>,
}

pub(crate) struct WorkspaceLiveState {
    pub agent_cursor: std::sync::Mutex<Option<AgentCursorState>>,
    pub cursor_tx: watch::Sender<u64>,
    pub active_step_count: AtomicUsize,
    pub last_css_cursor: std::sync::Mutex<String>,
    pub layout_tx: watch::Sender<Option<panel::Size>>,
    pub nav_meta: std::sync::Mutex<LiveNavMeta>,
}

impl WorkspaceLiveState {
    fn new() -> Self {
        let (cursor_tx, _) = watch::channel(0u64);
        let (layout_tx, _) = watch::channel(None);
        Self {
            agent_cursor: std::sync::Mutex::new(None),
            cursor_tx,
            active_step_count: AtomicUsize::new(0),
            last_css_cursor: std::sync::Mutex::new("default".to_owned()),
            layout_tx,
            nav_meta: std::sync::Mutex::new(LiveNavMeta::default()),
        }
    }

    pub(crate) fn emit_cursor(
        &self,
        active: bool,
        x: f64,
        y: f64,
        viewport_w: u64,
        viewport_h: u64,
        phase: &str,
        is_click: bool,
        intent: &str,
        label: &str,
    ) -> u64 {
        let mut guard = self.agent_cursor.lock().unwrap_or_else(|e| e.into_inner());
        let prev_click_seq = guard.as_ref().map_or(0, |s| s.click_seq);
        let next_cursor_seq = *self.cursor_tx.borrow() + 1;
        let next_click_seq = if is_click {
            prev_click_seq + 1
        } else {
            prev_click_seq
        };
        *guard = Some(AgentCursorState {
            active,
            x,
            y,
            viewport_w,
            viewport_h,
            phase: phase.to_owned(),
            click_seq: next_click_seq,
            cursor_seq: next_cursor_seq,
            intent: intent.to_owned(),
            label: label.to_owned(),
            updated_ms: protocol::now_ms(),
        });
        drop(guard);
        let _ = self.cursor_tx.send_replace(next_cursor_seq);
        next_cursor_seq
    }

    pub(crate) fn finish_cursor(&self) {
        let mut guard = self.agent_cursor.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.as_mut() {
            if state.active || state.phase != "done" {
                let next_cursor_seq = *self.cursor_tx.borrow() + 1;
                state.active = false;
                state.phase = "done".to_owned();
                state.cursor_seq = next_cursor_seq;
                state.updated_ms = protocol::now_ms();
                drop(guard);
                let _ = self.cursor_tx.send_replace(next_cursor_seq);
            }
        }
    }

    pub(crate) fn set_css_cursor(&self, cursor: String) {
        let mut guard = self.last_css_cursor.lock().unwrap_or_else(|e| e.into_inner());
        *guard = cursor;
    }

    pub(crate) fn set_dialog(&self, dialog: Option<Value>) {
        let mut guard = self.nav_meta.lock().unwrap_or_else(|e| e.into_inner());
        guard.dialog = dialog;
    }

    pub(crate) fn dialog(&self) -> Option<Value> {
        self.nav_meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dialog
            .clone()
    }

    pub(crate) fn update_nav(
        &self,
        url: Option<&str>,
        title: Option<&str>,
        loading: Option<bool>,
        can_go_back: Option<bool>,
        can_go_forward: Option<bool>,
        document_id: Option<&str>,
    ) {
        let mut guard = self.nav_meta.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(u) = url {
            if !u.is_empty() {
                guard.url = u.to_owned();
            }
        }
        if let Some(t) = title {
            guard.title = t.to_owned();
        }
        if let Some(l) = loading {
            guard.loading = l;
        }
        if let Some(b) = can_go_back {
            guard.can_go_back = b;
        }
        if let Some(f) = can_go_forward {
            guard.can_go_forward = f;
        }
        if let Some(d) = document_id {
            if !d.is_empty() {
                guard.document_id = d.to_owned();
            }
        }
    }

    pub(crate) fn enrich_preview_meta(&self, meta: &mut Value, binding_id: &str) {
        let cursor = self
            .agent_cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let cursor_seq = *self.cursor_tx.borrow();
        let css_cursor = self
            .last_css_cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let is_browser_step_active = self.active_step_count.load(Ordering::Relaxed) > 0;
        let nav = self.nav_meta.lock().unwrap_or_else(|e| e.into_inner()).clone();
        meta["agent_cursor"] = serde_json::to_value(&cursor).unwrap_or(Value::Null);
        meta["cursor_seq"] = json!(cursor_seq);
        meta["css_cursor"] = json!(if css_cursor.is_empty() {
            "default"
        } else {
            &css_cursor
        });
        meta["is_browser_step_active"] = json!(is_browser_step_active);
        if !nav.url.is_empty() {
            meta["url"] = json!(nav.url);
        }
        if !nav.title.is_empty() {
            meta["title"] = json!(nav.title);
        }
        meta["loading"] = json!(nav.loading);
        meta["can_go_back"] = json!(nav.can_go_back);
        meta["can_go_forward"] = json!(nav.can_go_forward);
        meta["binding_id"] = json!(binding_id);
    }
}

struct ActiveStepGuard {
    live: Arc<WorkspaceLiveState>,
}

impl ActiveStepGuard {
    fn enter(live: Arc<WorkspaceLiveState>) -> Self {
        live.active_step_count.fetch_add(1, Ordering::Relaxed);
        Self { live }
    }
}

impl Drop for ActiveStepGuard {
    fn drop(&mut self) {
        let prev = self.live.active_step_count.fetch_sub(1, Ordering::Relaxed);
        if prev == 1 {
            self.live.finish_cursor();
        }
    }
}

pub struct Browsers {
    executable: Option<PathBuf>,
    root: PathBuf,
    workspaces: std::sync::Mutex<HashMap<String, Arc<Mutex<Workspace>>>>,
    live_bindings: RwLock<HashMap<String, String>>,
    input_activity: RwLock<HashMap<String, Arc<AtomicU64>>>,
    live_states: RwLock<HashMap<String, Arc<WorkspaceLiveState>>>,
    launch_lock: Mutex<()>,
    browser_capacity: usize,
    claim_lock: Mutex<()>,
    screencasts: Mutex<HashMap<String, ScreencastHandle>>,
    revision: AtomicU64,
    adapters: Adapters,
    research_slots: Semaphore,
    private_epoch: Option<String>,
    standalone_epoch: Option<String>,
    control: std::sync::Mutex<crate::lean::ControlLeases>,
    headless: Mutex<crate::lean::HeadlessPool>,
    tab_locks: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

fn same_browser_binding(a: &str, b: &str) -> bool {
    a == b
        || match (a.rsplit_once(':'), b.rsplit_once(':')) {
            (Some((pa, _)), Some((pb, _))) => !pa.is_empty() && pa == pb,
            _ => false,
        }
}

impl Browsers {
    fn publish_binding(&self, workspace_id: &str, binding: String) {
        if let Ok(mut bindings) = self.live_bindings.write() {
            bindings.insert(workspace_id.to_owned(), binding);
        }
    }

    fn binding_matches(&self, workspace_id: &str, binding_id: &str) -> bool {
        self.live_bindings
            .read()
            .ok()
            .and_then(|bindings| bindings.get(workspace_id).map(|b| b == binding_id))
            .unwrap_or(false)
    }

    fn input_activity_for(&self, workspace_id: &str) -> Arc<AtomicU64> {
        if let Ok(map) = self.input_activity.read() {
            if let Some(counter) = map.get(workspace_id) {
                return Arc::clone(counter);
            }
        }
        let mut map = self
            .input_activity
            .write()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(workspace_id.to_owned())
                .or_insert_with(|| Arc::new(AtomicU64::new(0))),
        )
    }

    fn note_panel_input(&self, workspace_id: &str) {
        self.input_activity_for(workspace_id)
            .store(protocol::now_ms(), Ordering::Relaxed);
    }

    pub(crate) fn live_state_for(&self, workspace_id: &str) -> Arc<WorkspaceLiveState> {
        if let Ok(map) = self.live_states.read() {
            if let Some(state) = map.get(workspace_id) {
                return Arc::clone(state);
            }
        }
        let mut map = self
            .live_states
            .write()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(workspace_id.to_owned())
                .or_insert_with(|| Arc::new(WorkspaceLiveState::new())),
        )
    }

    fn tab_lock(&self, target_id: &str) -> Arc<Mutex<()>> {
        let mut map = self.tab_locks.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 256 {
            map.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(
            map.entry(target_id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn get_workspace_arc(&self, workspace_id: &str) -> Option<Arc<Mutex<Workspace>>> {
        self.workspaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(workspace_id)
            .cloned()
    }

    fn get_or_create_workspace_arc(&self, workspace_id: &str) -> Arc<Mutex<Workspace>> {
        let mut map = self.workspaces.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(arc) = map.get(workspace_id) {
            return Arc::clone(arc);
        }
        let ws = self.empty_workspace();
        self.publish_binding(workspace_id, ws.binding());
        let arc = Arc::new(Mutex::new(ws));
        map.insert(workspace_id.to_owned(), Arc::clone(&arc));
        arc
    }

    fn all_workspace_arcs(&self) -> Vec<(String, Arc<Mutex<Workspace>>)> {
        self.workspaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect()
    }

    async fn lock_workspace(&self, workspace_id: &str) -> Option<WorkspaceGuard<'_>> {
        let arc = self.get_workspace_arc(workspace_id)?;
        let guard = arc.lock_owned().await;
        let initial_binding = guard.binding();
        Some(WorkspaceGuard {
            browsers: self,
            workspace_id: workspace_id.to_owned(),
            initial_binding,
            guard,
        })
    }

    async fn lock_or_create_workspace(&self, workspace_id: &str) -> WorkspaceGuard<'_> {
        let arc = self.get_or_create_workspace_arc(workspace_id);
        let guard = arc.lock_owned().await;
        let initial_binding = guard.binding();
        WorkspaceGuard {
            browsers: self,
            workspace_id: workspace_id.to_owned(),
            initial_binding,
            guard,
        }
    }

    fn try_workspace(&self, workspace_id: &str) -> Option<WorkspaceGuard<'_>> {
        let guard = self.get_or_create_workspace_arc(workspace_id).try_lock_owned().ok()?;
        let initial_binding = guard.binding();
        Some(WorkspaceGuard { browsers: self, workspace_id: workspace_id.to_owned(), initial_binding, guard })
    }

    async fn other_targets(&self, exclude_workspace: &str) -> BTreeSet<(u16, String)> {
        let mut targets = BTreeSet::new();
        for (id, arc) in self.all_workspace_arcs() {
            if id == exclude_workspace {
                continue;
            }
            let ws = arc.lock().await;
            for browser in ws.profiles.values() {
                for target in &browser.targets {
                    targets.insert((browser.port, target.clone()));
                }
            }
        }
        targets
    }

    async fn other_claimed_targets(&self, workspace: &str) -> Result<BTreeSet<(u16, String)>> {
        let mut targets = self.other_targets(workspace).await;
        if self.standalone_epoch.is_some() {
            targets.extend(crate::state::personal_tab_reservations(&self.root, workspace)
                .map_err(|_| "browser_profile_state_unavailable")?);
        }
        Ok(targets)
    }

    pub(crate) fn private_session_retention(&self) -> bool {
        self.private_epoch.is_some()
    }

    pub(crate) fn research_http_transport(&self) -> Option<&'static str> {
        Some(if self.adapters.curl.is_some() { "curl" } else { "native" })
    }

    pub fn new(
        executable: Option<PathBuf>,
        root: PathBuf,
        adapters: Adapters,
        private_epoch: Option<String>,
        standalone_epoch: Option<String>,
    ) -> Self {
        let browser_capacity = MAX_UNCONFIGURED_BROWSERS;
        #[cfg(debug_assertions)]
        let browser_capacity = std::env::var("KAGEHA_TEST_BROWSER_CAPACITY").ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|capacity| (1..=MAX_UNCONFIGURED_BROWSERS).contains(capacity))
            .unwrap_or(browser_capacity);
        Self {
            executable,
            root,
            workspaces: std::sync::Mutex::new(HashMap::new()),
            live_bindings: RwLock::new(HashMap::new()),
            input_activity: RwLock::new(HashMap::new()),
            live_states: RwLock::new(HashMap::new()),
            launch_lock: Mutex::new(()),
            browser_capacity,
            claim_lock: Mutex::new(()),
            screencasts: Mutex::new(HashMap::new()),
            revision: AtomicU64::new(0),
            adapters,
            research_slots: Semaphore::new(2),
            private_epoch,
            standalone_epoch,
            control: std::sync::Mutex::new(crate::lean::ControlLeases::default()),
            headless: Mutex::new(crate::lean::HeadlessPool::default()),
            tab_locks: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn next_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn empty_workspace(&self) -> Workspace {
        Workspace {
            active: String::new(),
            binding_epoch: self.standalone_epoch.clone(),
            ..Workspace::default()
        }
    }

    fn save_managed_profile(&self, workspace: &str, profile: &str) -> Result<()> {
        if self.standalone_epoch.is_some() {
            let mut state = crate::state::load_personal_workspace(&self.root, workspace)
                .map_err(|_| "browser_profile_state_unavailable")?;
            let active = is_external_personal_profile(profile).then(|| profile.to_owned());
            if state.active != active {
                state.active = active;
                crate::state::save_personal_workspace(&self.root, workspace, &state)
                    .map_err(|_| "browser_profile_state_unavailable")?;
            }
        }
        Ok(())
    }

    fn forget_managed_personal_tabs(&self, workspace: &str, profile: &str) -> Result<()> {
        if !is_external_personal_profile(profile) { return Ok(()); }
        if self.standalone_epoch.is_some() {
            let mut state = crate::state::load_personal_workspace(&self.root, workspace)
                .map_err(|_| "browser_profile_state_unavailable")?;
            state.profiles.remove(profile);
            state.active = None;
            crate::state::save_personal_workspace(&self.root, workspace, &state)
                .map_err(|_| "browser_profile_state_unavailable")?;
        }
        Ok(())
    }

    fn save_personal_selection(&self, workspace: &str, profile: &str, browser: &mut Browser, selected: &str, include_claim: bool) -> Result<()> {
        if is_external_personal_profile(profile) && self.standalone_epoch.is_some() {
            browser.save_personal_selection(&self.root, workspace, profile, selected, include_claim)?;
        }
        Ok(())
    }

    async fn read_page(&self, request: &protocol::Request) -> Result<Value> {
        let input: research::ReadPage =
            serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
        if !(1..=research::MAX_CHARS).contains(&input.max_chars)
            || input.records.as_ref().is_some_and(|query| !query.valid()
                || !matches!(input.backend, research::Backend::Http)) {
            return Err("invalid_params");
        }
        research::validate_url(&input.url)?;
        let _slot = self
            .research_slots
            .acquire()
            .await
            .map_err(|_| "research_backend_unavailable")?;
        match input.backend {
            research::Backend::Http => {
                research::http(self.adapters.curl.as_deref(), &input).await
            }
            research::Backend::Chromium => {
                let mut browser = Browser::launch(self.executable.as_deref().ok_or("local_chromium_unavailable")?, &self.root).await?;
                let remaining = || request.deadline_ms.saturating_sub(protocol::now_ms());
                let result = browser.research_page(&input, Duration::from_millis(remaining().saturating_sub(200))).await;
                // Leave time to return the extraction result. If shutdown needs
                // longer, dropping the lease lets the watchdog finish cleanup.
                let closed = tokio::time::timeout(Duration::from_millis(remaining().saturating_sub(25)), browser.close())
                    .await.unwrap_or(Err("deadline_exceeded"));
                if result.is_ok() { closed?; }
                result
            }
        }
    }

    pub async fn preview(&self, request: &protocol::Request) -> Result<(Value, Vec<u8>)> {
        let remaining = request.deadline_ms.saturating_sub(protocol::now_ms());
        tokio::time::timeout(
            Duration::from_millis(remaining),
            self.capture_preview(request),
        )
        .await
        .unwrap_or(Err("deadline_exceeded"))
    }

    pub async fn headless_capture(&self, request: &protocol::Request) -> Result<(Value, Vec<u8>)> {
        let executable = self.executable.as_deref().ok_or("local_chromium_unavailable")?;
        let remaining = request.deadline_ms.saturating_sub(protocol::now_ms());
        let mut pool = self.headless.lock().await;
        tokio::time::timeout(
            Duration::from_millis(remaining),
            pool.capture(executable, &self.root, &request.workspace_id, &request.params),
        )
        .await
        .unwrap_or(Err("deadline_exceeded"))
    }

    async fn stop_screencast(&self, workspace: &str) {
        if let Some(handle) = self.screencasts.lock().await.remove(workspace) {
            let _ = handle.stop.send(true);
        }
    }

    fn verify_preview_target(
        b: &Browser,
        binding_ok: bool,
        browser_id: &str,
        target_id: &str,
        require_selected: bool,
    ) -> Result<()> {
        if !binding_ok
            || !b.online
            || b.id != browser_id
            || (require_selected && b.selected != target_id)
            || !b.targets.contains(target_id)
        {
            return Err("browser_binding_changed");
        }
        Ok(())
    }

    async fn unchanged_preview(
        &self,
        workspace: &str,
        preview: &PreviewRequest,
        since: u64,
        live: &WorkspaceLiveState,
    ) -> Result<(Value, Vec<u8>)> {
        if !self.binding_matches(workspace, &preview.binding_id) {
            self.stop_screencast(workspace).await;
            return Err("browser_binding_changed");
        }
        let mut meta = json!({
            "binding_id": preview.binding_id,
            "browser_id": preview.browser_id,
            "target_id": preview.target_id,
            "unchanged": true,
            "sequence": since,
            "byte_length": 0,
        });
        live.enrich_preview_meta(&mut meta, &preview.binding_id);
        Ok((meta, Vec::new()))
    }

    async fn stream_preview(
        &self,
        request: &protocol::Request,
        preview: PreviewRequest,
    ) -> Result<(Value, Vec<u8>)> {
        let since = preview.since_sequence.unwrap_or(0);
        let since_cursor = preview.since_cursor_seq;
        let quality = preview.quality.unwrap_or(78).clamp(50, 95);
        let wait_ms = preview.wait_ms.unwrap_or(1500).min(2500);
        let (port, path, size, owned) = {
            let ws = self
                .lock_workspace(&request.workspace_id)
                .await
                .ok_or("browser_not_launched")?;
            self.publish_binding(&request.workspace_id, ws.binding());
            let b = ws.selected().ok_or("browser_not_launched")?;
            Self::verify_preview_target(
                b,
                ws.binding() == preview.binding_id,
                &preview.browser_id,
                &preview.target_id,
                true,
            )?;
            (b.port, b.path.clone(), b.viewport, b.owned())
        };
        let last_input_ms = self.input_activity_for(&request.workspace_id);
        let live = self.live_state_for(&request.workspace_id);
        let mut cursor_rx = live.cursor_tx.subscribe();
        let workspace_arc = self.get_workspace_arc(&request.workspace_id);
        let mut rx = {
            let mut screencasts = self.screencasts.lock().await;
            let reuse = screencasts.get(&request.workspace_id).is_some_and(|h| {
                h.binding_id == preview.binding_id
                    && h.browser_id == preview.browser_id
                    && h.target_id == preview.target_id
                    && h.quality == quality
                    && !*h.stop.borrow()
                    && !matches!(&*h.rx.borrow(), Some(Err(_)))
            });
            if reuse {
                let handle = screencasts.get(&request.workspace_id).unwrap();
                handle.last_poll_ms.store(protocol::now_ms(), Ordering::Relaxed);
                handle.rx.clone()
            } else {
                if let Some(old) = screencasts.remove(&request.workspace_id) {
                    let _ = old.stop.send(true);
                }
                let (tx, rx) = watch::channel(None);
                let (stop_tx, stop_rx) = watch::channel(false);
                let last_poll_ms = Arc::new(AtomicU64::new(protocol::now_ms()));
                let params = ScreencastConfig {
                    port,
                    path,
                    expected_size: size,
                    owned,
                    binding_id: preview.binding_id.clone(),
                    browser_id: preview.browser_id.clone(),
                    target_id: preview.target_id.clone(),
                    quality,
                    last_poll_ms: Arc::clone(&last_poll_ms),
                    last_input_ms: Arc::clone(&last_input_ms),
                    live: Arc::clone(&live),
                    layout_rx: live.layout_tx.subscribe(),
                    workspace_arc,
                    tx,
                    stop: stop_rx,
                };
                tokio::spawn(run_screencast(params));
                screencasts.insert(
                    request.workspace_id.clone(),
                    ScreencastHandle {
                        binding_id: preview.binding_id.clone(),
                        browser_id: preview.browser_id.clone(),
                        target_id: preview.target_id.clone(),
                        quality,
                        rx: rx.clone(),
                        stop: stop_tx,
                        last_poll_ms,
                    },
                );
                rx
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        loop {
            let current = rx.borrow_and_update().clone();
            match current {
                Some(Ok(frame)) if frame.binding_id == preview.binding_id && frame.sequence > since => {
                    if !self.binding_matches(&request.workspace_id, &preview.binding_id) {
                        self.stop_screencast(&request.workspace_id).await;
                        return Err("browser_binding_changed");
                    }
                    let mut meta = json!({
                        "binding_id": frame.binding_id,
                        "browser_id": frame.browser_id,
                        "target_id": frame.target_id,
                        "width": frame.width,
                        "height": frame.height,
                        "pixel_width": frame.pixels.map_or(frame.width, |size| size.0),
                        "pixel_height": frame.pixels.map_or(frame.height, |size| size.1),
                        "content_type": "image/jpeg",
                        "byte_length": frame.bytes.len(),
                        "sequence": frame.sequence,
                    });
                    live.enrich_preview_meta(&mut meta, &frame.binding_id);
                    return Ok((meta, frame.bytes.clone()));
                }
                Some(Err(code)) => {
                    self.stop_screencast(&request.workspace_id).await;
                    return Err(code);
                }
                _ => {}
            }
            if let Some(sc) = since_cursor {
                if *cursor_rx.borrow_and_update() > sc {
                    return self.unchanged_preview(&request.workspace_id, &preview, since, &live).await;
                }
            }
            if wait_ms == 0 {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            if since_cursor.is_some() {
                tokio::select! {
                    _ = tokio::time::sleep(remaining) => break,
                    res = rx.changed() => if res.is_err() && rx.borrow().is_none() { break; },
                    res = cursor_rx.changed() => if res.is_err() { break; },
                }
            } else if tokio::time::timeout(remaining, rx.changed()).await.is_err()
                || (rx.has_changed().is_err() && rx.borrow().is_none())
            {
                break;
            }
        }
        self.unchanged_preview(&request.workspace_id, &preview, since, &live).await
    }

    /// A panel frame captured on the selected tab's emulating session, under
    /// the workspace lock so the binding cannot change during the capture.
    /// None when the tab has no panel layout.
    async fn capture_on_layout(
        &self,
        request: &protocol::Request,
        p: &SelectionRef,
        quality: u8,
        maximum: usize,
    ) -> Option<Result<(Value, Vec<u8>)>> {
        let mut ws = self.lock_workspace(&request.workspace_id).await?;
        let binding = ws.binding();
        let active = ws.active.clone();
        let b = ws.profiles.get_mut(&active)?;
        if let Err(err) = Self::verify_preview_target(b, binding == p.binding_id, &p.browser_id, &p.target_id, true) {
            return Some(Err(err));
        }
        let live = self.live_state_for(&request.workspace_id);
        let layout = b.layout.as_mut().filter(|layout| layout.target == p.target_id)?;
        let session = layout.session.clone();
        let cdp = &mut layout.cdp;
        let outcome = async {
            let (frame_id, loader) = main_frame(cdp, &session).await?;
            let viewport = panel::Viewport::read(cdp, &session, &frame_id).await?;
            let frame = cdp
                .call(
                    Some(&session),
                    "Page.captureScreenshot",
                    json!({"format": "jpeg", "quality": quality, "captureBeyondViewport": false}),
                )
                .await?;
            let encoded = field(&frame, "data")?;
            if encoded.len() > maximum.div_ceil(3) * 4 {
                return Err("preview_too_large");
            }
            let bytes = decode_valid_jpeg(Some(encoded), maximum).ok_or("invalid_preview")?;
            let (width, height) = (viewport.size.width, viewport.size.height);
            let (pixel_width, pixel_height) = jpeg_size(&bytes).unwrap_or((width, height));
            let mut meta = json!({
                "binding_id": p.binding_id,
                "browser_id": p.browser_id,
                "target_id": p.target_id,
                "width": width,
                "height": height,
                "pixel_width": pixel_width,
                "pixel_height": pixel_height,
                "content_type": "image/jpeg",
                "byte_length": bytes.len(),
            });
            live.enrich_preview_meta(&mut meta, &p.binding_id);
            Ok((loader, viewport.size, meta, bytes))
        }
        .await;
        match outcome {
            Ok((loader, size, meta, bytes)) => {
                b.selected_document = loader;
                b.viewport = Some(size);
                Some(Ok((meta, bytes)))
            }
            Err(e) => Some(Err(e)),
        }
    }

    async fn capture_preview(&self, request: &protocol::Request) -> Result<(Value, Vec<u8>)> {
        let (p, format, quality, max_width, maximum, full_page, clip) =
            if request.method == "capture_tab" {
                let capture: ScreenshotRequest =
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                if !(1..=100).contains(&capture.quality)
                    || capture.max_width > 4096
                    || (capture.full_page && capture.clip.is_some())
                {
                    return Err("invalid_params");
                }
                (
                    capture.selection,
                    capture.format,
                    capture.quality,
                    capture.max_width,
                    protocol::limit("screenshot_bytes"),
                    capture.full_page,
                    capture.clip,
                )
            } else {
                let preview: PreviewRequest =
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                if preview.since_sequence.is_some() || preview.since_cursor_seq.is_some() {
                    return self.stream_preview(request, preview).await;
                }
                let quality = preview.quality.unwrap_or(82).clamp(50, 95);
                (
                    SelectionRef {
                        browser_id: preview.browser_id,
                        target_id: preview.target_id,
                        binding_id: preview.binding_id,
                        activate: false,
                    },
                    ImageFormat::Jpeg,
                    quality,
                    0,
                    protocol::limit("frame_bytes"),
                    false,
                    None,
                )
            };
        if request.method != "capture_tab" {
            match self.capture_on_layout(request, &p, quality, maximum).await {
                None | Some(Err("cdp_disconnected" | "cdp_command_failed")) => {}
                Some(result) => return result,
            }
        }
        let is_tab_capture = request.method == "capture_tab";
        let mut owned_endpoint = None;
        let captured = {
            let mut ws = self
                .lock_workspace(&request.workspace_id)
                .await
                .ok_or("browser_not_launched")?;
            let binding_ok = if is_tab_capture {
                same_browser_binding(&ws.binding(), &p.binding_id)
            } else {
                ws.binding() == p.binding_id
            };
            let b = ws.selected_mut().ok_or("browser_not_launched")?;
            Self::verify_preview_target(b, binding_ok, &p.browser_id, &p.target_id, !is_tab_capture)?;
            if b.owned() {
                owned_endpoint = Some((b.port, b.path.clone()));
                None
            } else {
                let mut cdp = b.take_cdp().await?;
                let res = capture_preview_over(
                    &mut cdp,
                    &p.target_id,
                    format,
                    quality,
                    max_width,
                    maximum,
                    full_page,
                    clip,
                )
                .await;
                if !matches!(res, Err("cdp_disconnected")) {
                    b.return_cdp(cdp);
                }
                Some(res?)
            }
        };
        let (width, height, content_type, bytes) = if let Some(data) = captured {
            data
        } else {
            let (port, path) = owned_endpoint.unwrap();
            let mut cdp = Cdp::connect(port, &path).await?;
            let data = capture_preview_over(
                &mut cdp,
                &p.target_id,
                format,
                quality,
                max_width,
                maximum,
                full_page,
                clip,
            )
            .await?;
            if self
                .lock_workspace(&request.workspace_id)
                .await
                .is_none_or(|ws| {
                    if is_tab_capture {
                        !same_browser_binding(&ws.binding(), &p.binding_id)
                    } else {
                        ws.binding() != p.binding_id
                    }
                })
            {
                return Err("browser_binding_changed");
            }
            data
        };
        let mut meta = json!({
            "binding_id": p.binding_id,
            "browser_id": p.browser_id,
            "target_id": p.target_id,
            "width": width,
            "height": height,
            "content_type": content_type,
            "byte_length": bytes.len(),
        });
        if request.method != "capture_tab" {
            let live = self.live_state_for(&request.workspace_id);
            live.enrich_preview_meta(&mut meta, &p.binding_id);
        }
        Ok((meta, bytes))
    }

    pub async fn dispatch(&self, request: &protocol::Request) -> Result<Value> {
        let remaining = request.deadline_ms.saturating_sub(protocol::now_ms());
        if remaining == 0 {
            return Err("deadline_exceeded");
        }
        let dispatched = AtomicBool::new(false);
        let freed_slot = AtomicBool::new(false);
        let result = tokio::time::timeout(
            Duration::from_millis(remaining),
            async {
                let method = request.method.as_str();
                if matches!(method,
                    "open_tab" | "list_tabs" | "select_tab" | "panel_action" | "direct_exec" | "direct_secret"
                ) {
                    if let Some(mut ws) = self.lock_workspace(&request.workspace_id).await {
                        if let Some(browser) = ws.selected_mut() {
                            browser.last_used = Instant::now();
                            if self.private_session_retention() {
                                browser.note_private_use(&request.workspace_id)?;
                            }
                        }
                    }
                }
                self.run(request, &dispatched, &freed_slot).await
            },
        )
        .await
        .unwrap_or(Err("deadline_exceeded"));
        if freed_slot.load(Ordering::Relaxed) {
            return Ok(match result {
                Ok(mut reply) => {
                    reply["capacity_recovery"] = json!({"closed_sessions":1});
                    reply
                }
                Err(error) => json!({"capacity_recovery":{"closed_sessions":1},"launch_error":error}),
            });
        }
        if let Err(code) = result {
            let pre_dispatch_err = matches!(
                code,
                "invalid_params"
                    | "element_not_found"
                    | "element_not_actionable"
                    | "cdp_method_forbidden"
                    | "invalid_browser_files"
                    | "file_chooser_unavailable"
            );
            if dispatched.load(Ordering::Relaxed) && !pre_dispatch_err {
                eprintln!("browser uncertain method={} cause={}", request.method, code);
                Err("action_outcome_uncertain")
            } else {
                Err(code)
            }
        } else {
            result
        }
    }

    fn idle_private_candidates(&self, workspace: &str) -> Result<Vec<Value>> {
        let mut candidates = Vec::new();
        let own_key = private_idle::fingerprint(workspace);
        let now = protocol::now_ms();
        for profile in PrivateProfile::profiles(&self.root).map_err(|_| "browser_profile_state_unavailable")? {
            let Ok((owner, last_use)) = profile.last_use() else { continue };
            if profile.key() == own_key || !crate::private_profile::idle(last_use, now)
                || !profile.running().unwrap_or(false)
            {
                continue;
            }
            let Ok(Some(saved)) = profile.load() else { continue };
            let candidate = if let Some(workspace_id) = owner {
                let candidate = private_idle::Candidate { workspace_id, browser_id: saved.browser_id };
                if !candidate.valid_for(workspace) || private_idle::fingerprint(&candidate.workspace_id) != profile.key() {
                    continue;
                }
                json!(candidate)
            } else {
                json!({"profile_key":profile.key(),"browser_id":saved.browser_id})
            };
            candidates.push((last_use, candidate));
        }
        candidates.sort_by_key(|(last_use, _)| *last_use);
        Ok(candidates.into_iter().take(MAX_UNCONFIGURED_BROWSERS).map(|(_, candidate)| candidate).collect())
    }

    async fn suspend_private_profile(
        &self,
        request: &protocol::Request,
        profile: PrivateProfile,
        workspace: Option<&str>,
        expected_browser_id: Option<&str>,
        min_idle_ms: u64,
        dispatched: &AtomicBool,
    ) -> Result<bool> {
        let mut ws_guard = match workspace {
            Some(ws_id) => match self.try_workspace(ws_id) {
                Some(guard) => Some(guard),
                None => return Ok(false),
            },
            None => None,
        };
        let verified = tokio::time::timeout(PROFILE_PROBE_TIMEOUT, async {
            let saved = profile.load().ok()??;
            let (owner, last_use) = profile.last_use().ok()?;
            if let (Some(ws_id), Some(owner_id)) = (workspace, owner.as_ref()) {
                if owner_id != ws_id { return None; }
            }
            if protocol::now_ms().saturating_sub(last_use) < min_idle_ms
                || expected_browser_id.is_some_and(|id| saved.browser_id != id)
                || !profile.running().ok()?
                || ws_guard.as_deref().and_then(|ws| ws.profiles.get("private")).is_some_and(|browser|
                    browser.id != saved.browser_id || browser.path != saved.debugger_path)
                || profile.restore().ok()?.is_some()
            {
                return None;
            }
            let (port, path) = endpoint(&profile.endpoint().ok()?)?;
            if path != saved.debugger_path { return None; }
            let mut cdp = Cdp::connect(port, &path).await.ok()?;
            let mut fingerprints: Vec<_> = private_idle::pages(&mut cdp).await.unwrap_or_default()
                .iter().filter(|page| page.restorable(&saved.targets))
                .map(private_idle::Page::fingerprint).collect();
            fingerprints.sort();
            Some((path, cdp, fingerprints))
        }).await;
        let Ok(Some((path, mut cdp, fingerprints))) = verified else { return Ok(false) };
        if (request.method == private_idle::RECOVER
                && !request.params["binding_id"].as_str().is_some_and(|binding|
                    self.binding_matches(&request.workspace_id, binding)))
            || request.deadline_ms.saturating_sub(protocol::now_ms()) < 3_000
        {
            return Ok(false);
        }
        if !fingerprints.is_empty() {
            profile.save_restore(&PrivateRestore { debugger_path: path, pages: fingerprints })
                .map_err(|_| "browser_profile_state_unavailable")?;
        }
        dispatched.store(true, Ordering::Relaxed);
        // Chromium commonly closes the socket before sending the close reply.
        let _ = tokio::time::timeout(Duration::from_millis(400), cdp.command(None, "Browser.close")).await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while profile.running().map_err(|_| "browser_profile_state_unavailable")? {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Ok::<_, &'static str>(())
        }).await.map_err(|_| "browser_cleanup_unconfirmed")??;
        dispatched.store(false, Ordering::Relaxed);
        if let Some(ws) = ws_guard.as_deref_mut() {
            ws.profiles.remove("private");
            if ws.active == "private" {
                ws.revision = self.next_revision();
            }
        }
        Ok(true)
    }

    async fn suspend_idle_private(
        &self,
        request: &protocol::Request,
        candidate: &private_idle::Candidate,
        min_idle_ms: u64,
        dispatched: &AtomicBool,
    ) -> Result<bool> {
        let Ok(profile) = PrivateProfile::for_workspace(&self.root, &candidate.workspace_id, false) else {
            return Ok(false);
        };
        self.suspend_private_profile(
            request,
            profile,
            Some(&candidate.workspace_id),
            Some(&candidate.browser_id),
            min_idle_ms,
            dispatched,
        ).await
    }

    async fn evict_idle_owned_browser(
        &self,
        request: &protocol::Request,
        skip_workspace: &str,
        dispatched: &AtomicBool,
    ) -> Result<bool> {
        // Pass 1: Evict the oldest unlocked idle in-memory owned (e.g. headless) browser.
        let mut owned: Vec<(Instant, String, String)> = Vec::new();
        for (id, arc) in self.all_workspace_arcs() {
            if id == skip_workspace { continue; }
            let Ok(ws) = arc.try_lock() else { continue };
            for (name, browser) in &ws.profiles {
                if name != "machine" && browser.owned() && browser.private.is_none() {
                    owned.push((browser.last_used, id.clone(), name.clone()));
                }
            }
        }
        owned.sort_by_key(|(last_used, _, _)| *last_used);
        for (_, id, name) in owned {
            let Some(mut ws) = self.try_workspace(&id) else { continue };
            if ws.profiles.remove(&name).is_some() {
                if ws.active == name {
                    ws.revision = self.next_revision();
                }
                return Ok(true);
            }
        }
        // Pass 2: Evict the oldest idle retained private profile (>=60s idle, unlocked).
        if self.private_epoch.is_none() { return Ok(false); }
        let own_key = private_idle::fingerprint(skip_workspace);
        let mut retained = Vec::new();
        for profile in PrivateProfile::profiles(&self.root).map_err(|_| "browser_profile_state_unavailable")? {
            if profile.key() == own_key || !profile.running().unwrap_or(false) { continue; }
            let (owner, last_use) = profile.last_use().unwrap_or((None, 0));
            retained.push((last_use, owner, profile));
        }
        retained.sort_by_key(|(last_use, _, _)| *last_use);
        for (_, owner, profile) in retained {
            if self.suspend_private_profile(
                request,
                profile,
                owner.as_deref(),
                None,
                crate::private_profile::CAPACITY_EVICT_IDLE_MS,
                dispatched,
            ).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn run(&self, request: &protocol::Request, dispatched: &AtomicBool, freed_slot: &AtomicBool) -> Result<Value> {
        let recovering = request.method == private_idle::RECOVER;
        if private_idle::LOCAL_METHODS.contains(&request.method.as_str()) {
            if !self.private_session_retention()
                || request.client_id != format!("native-agent-{}", request.workspace_id)
            {
                return Err("private_browser_cleanup_unavailable");
            }
            if request.method == private_idle::CANDIDATES {
                if request.params != json!({}) {
                    return Err("invalid_params");
                }
                return Ok(json!({"candidates": self.idle_private_candidates(&request.workspace_id)?}));
            }
            if request.method == private_idle::SUSPEND {
                let candidate: private_idle::Candidate =
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                if request.workspace_id != "browser-maintenance" || !candidate.valid_for(&request.workspace_id) {
                    return Err("invalid_params");
                }
                let _launch = self.launch_lock.lock().await;
                let closed = self.suspend_idle_private(request, &candidate, crate::private_profile::IDLE_MS, dispatched).await?;
                return Ok(json!({"closed":closed}));
            }
        }
        let machine = MachineAdapter::load(&self.root, &request.workspace_id);
        // Retire stale browser bindings before any action, including requests from an older panel.
        {
            if let Some(mut ws) = self.lock_workspace(&request.workspace_id).await {
                if ws.active == "machine" && ws.before_machine.is_some() {
                    let endpoint_matches = machine.as_ref().is_some_and(|adapter| {
                        ws.selected().is_some_and(|browser| {
                            adapter.endpoint == format!("ws://127.0.0.1:{}{}", browser.port, browser.path)
                        })
                    });
                    if !endpoint_matches {
                        ws.profiles.remove("machine");
                        ws.active = ws.before_machine.take().unwrap_or_default();
                        ws.revision = self.next_revision();
                    }
                }
            }
            if machine.is_some() && !matches!(request.method.as_str(), "browser_selection" | "switch_profile" | "direct_exec")
                && self.lock_workspace(&request.workspace_id).await.is_none_or(|ws| ws.active != "machine") {
                return Err("machine_browser_unavailable");
            }
        }
        if request.method == "close_tab" {
            return self.close_tab(request, dispatched).await;
        }
        if matches!(request.method.as_str(), "list_user_tabs" | "claim_user_tab") {
            return self.user_tabs(request).await;
        }
        if request.method == "read_page" {
            return self.read_page(request).await;
        }
        if request.method == "headless_exec" {
            if MachineAdapter::load(&self.root, &request.workspace_id).is_some() {
                return if request.params["action"] == "status" { Err("machine_browser_profile_required") } else { self.direct_exec(request, dispatched).await };
            }
            let executable = self.executable.as_deref().ok_or("local_chromium_unavailable")?;
            let mut pool = self.headless.lock().await;
            return pool
                .exec(executable, &self.root, &request.workspace_id, &request.params)
                .await;
        }
        if request.method == "direct_exec" {
            return self.direct_exec(request, dispatched).await;
        }
        if request.method == "direct_secret" {
            return self.direct_secret(request, dispatched).await;
        }
        if CONTROL_METHODS.contains(&request.method.as_str()) {
            let mut leases = self.control.lock().unwrap_or_else(|e| e.into_inner());
            return if request.method == "claim_control" {
                let ttl_ms = request.params["ttl_ms"].as_u64().unwrap_or(60_000);
                if request.params["renew"] == true {
                    leases.renew(
                        &request.workspace_id,
                        &request.client_id,
                        request.authority.as_ref(),
                        ttl_ms,
                        protocol::now_ms(),
                    )
                } else {
                    Ok(leases.claim(&request.workspace_id, &request.client_id, ttl_ms, protocol::now_ms()))
                }
            } else {
                leases.release(&request.workspace_id, &request.client_id, request.authority.as_ref())
            };
        }
        if request.method == "panel_action" {
            return self.panel_action(request, dispatched).await;
        }
        if request.method == "browser_selection" {
            if request.params != json!({}) {
                return Err("invalid_params");
            }
            let mut selection = self.selection(&request.workspace_id).await?;
            selection["tab_count"] = json!(selection["tabs"].as_array().map_or(0, Vec::len));
            selection["tab_limit"] = json!(MAX_TABS);
            selection["input_status"] = json!({"ready": true});
            if machine.is_some() {
                selection["available_profiles"] = json!(["machine"]);
                if selection["profile"] != "machine" {
                    selection["browser_id"] = Value::Null;
                    selection["target_id"] = Value::Null;
                    selection["tabs"] = json!([]);
                }
            }
            return Ok(selection);
        }
        let workspace = &request.workspace_id;
        let method = request.method.as_str();
        if method == "launch_browser" || method == "switch_profile" || recovering {
            if machine.is_some() && (recovering || (method == "switch_profile" && !matches!(request.params["profile"].as_str(), Some("machine" | "private")))) {
                return Err("machine_browser_profile_required");
            }
            let _launch = self.launch_lock.lock().await;
            let mut current_ws = self.lock_workspace(workspace).await;
            let mut recovery = None;
            let (profile, endpoint) = if method == "switch_profile" || recovering {
                let p: ProfileRef = if recovering {
                    let retry: private_idle::Recovery =
                        serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                    if retry.candidates.len() > MAX_UNCONFIGURED_BROWSERS
                        || retry.candidates.iter().any(|item| !item.valid_for(workspace))
                    {
                        return Err("invalid_params");
                    }
                    recovery = Some(retry.candidates);
                    ProfileRef { profile: "private".into(), binding_id: retry.binding_id, consent: false, endpoint: None }
                } else {
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?
                };
                let binding = current_ws
                    .as_deref()
                    .map_or_else(|| self.empty_workspace().binding(), Workspace::binding);
                if p.binding_id != binding {
                    return Err("browser_binding_changed");
                }
                if p.profile.is_empty()
                    || p.profile.len() > 24
                    || !p
                        .profile
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                {
                    return Err("invalid_profile");
                }
                let profile = if machine.is_some() && p.profile == "private" && !p.consent && p.endpoint.is_none() { "machine".into() } else { p.profile };
                let endpoint = match (profile.as_str(), p.consent, p.endpoint) {
                    ("machine", false, None) if machine.is_some() =>
                        machine.as_ref().map(|adapter| adapter.endpoint.clone()),
                    ("chrome" | "comet" | "cdp", false, _) => {
                        return Err("browser_profile_consent_required")
                    }
                    ("chrome" | "comet" | "cdp", true, None) => return Err("cdp_invalid_endpoint"),
                    (name, true, Some(endpoint)) if is_external_personal_profile(name) => Some(endpoint),
                    (
                        "electron" | "desktop" | "webview" | "safari" | "webkit" | "http"
                        | "machine",
                        _,
                        _,
                    ) => return Err("browser_adapter_unavailable"),
                    (_, false, None) => None,
                    _ => return Err("invalid_params"),
                };
                (profile, endpoint)
            } else if request.params != json!({}) {
                return Err("invalid_params");
            } else if let Some(adapter) = &machine {
                ("machine".into(), Some(adapter.endpoint.clone()))
            } else {
                let active = current_ws.as_deref().map_or("", |ws| ws.active.as_str());
                let retained = if active.is_empty() && self.standalone_epoch.is_some() {
                    crate::state::load_personal_workspace(&self.root, workspace)
                        .map_err(|_| "browser_profile_state_unavailable")?.active
                } else { None };
                if self.standalone_epoch.is_some()
                    && matches!(retained.as_deref().unwrap_or(active), "chrome" | "comet") {
                    return Err("browser_profile_reconnect_required");
                }
                ("private".into(), None)
            };
            if method == "launch_browser"
                && current_ws.as_deref().and_then(Workspace::selected).is_some()
            {
                return Err("browser_already_launched");
            }
            if let Some(ep) = endpoint.as_deref() {
                if let Some(ws) = current_ws.as_deref_mut() {
                    if let Some(browser) = ws.profiles.get_mut(&profile) {
                        if !browser.owned() && browser.online && browser.transport.is_some() {
                            if let Ok((port, path)) = tokio::time::timeout(PROFILE_PROBE_TIMEOUT, cdp::discover(ep)).await.unwrap_or(Err("cdp_unavailable")) {
                                if browser.port == port && browser.path == path {
                                    if let Some(mut cdp) = browser.transport.take() {
                                        let alive = tokio::time::timeout(Duration::from_secs(2), cdp.command(None, "Browser.getVersion")).await;
                                        if matches!(alive, Ok(Ok(_))) {
                                            browser.transport = Some(cdp);
                                            let changed = ws.active != profile;
                                            if changed {
                                                let prev_name = ws.active.clone();
                                                if let Some(prev) = ws.profiles.get_mut(&prev_name) {
                                                    prev.layout = None;
                                                    prev.clear_external_panel_layout(true, None).await;
                                                }
                                            }
                                            ws.active = profile.clone();
                                            if changed {
                                                ws.revision = self.next_revision();
                                            }
                                            self.save_managed_profile(workspace, &ws.active)?;
                                            let browser_id = ws.profiles[&profile].id.clone();
                                            return Ok(json!({
                                                "browser_id": browser_id,
                                                "profile": ws.active,
                                                "binding_id": ws.binding(),
                                            }));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let existing = match current_ws.as_deref_mut().and_then(|ws| ws.profiles.get_mut(&profile)) {
                Some(browser) => browser.alive()?,
                None => false,
            };
            drop(current_ws);
            let private = self.private_epoch.is_some() && profile == "private" && endpoint.is_none();
            let existing_private = if private && !existing {
                match PrivateProfile::for_workspace(&self.root, workspace, false) {
                    Ok(profile) => profile.running().map_err(|_| "browser_profile_state_unavailable")?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                    Err(_) => return Err("browser_profile_state_unavailable"),
                }
            } else { false };
            let (retained_private, private_ports) = if self.private_epoch.is_some() {
                PrivateProfile::inventory(&self.root).map_err(|_| "browser_profile_state_unavailable")?
            } else { (0, BTreeSet::new()) };
            let mut owned_ports = BTreeSet::new();
            let mut attached_ports = BTreeSet::new();
            let mut same_profile_external_ports = BTreeSet::new();
            let mut other_profiles: Vec<(String, String, u16, bool)> = Vec::new();
            for (id, arc) in self.all_workspace_arcs() {
                let ws = arc.lock().await;
                for (name, browser) in &ws.profiles {
                    if name != "machine" && browser.private.is_none() {
                        if browser.owned() {
                            owned_ports.insert(browser.port);
                        } else {
                            attached_ports.insert(browser.port);
                        }
                    }
                    if name == &profile && !browser.owned() {
                        same_profile_external_ports.insert(browser.port);
                    }
                    other_profiles.push((id.clone(), name.clone(), browser.port, browser.owned()));
                }
            }
            let at_capacity = if endpoint.is_some() {
                attached_ports.len() >= self.browser_capacity
            } else {
                owned_ports.len() + retained_private >= self.browser_capacity
            };
            if !existing && !existing_private
                && profile != "machine"
                && at_capacity
                && !endpoint.as_deref().and_then(cdp::endpoint_port).is_some_and(|port| same_profile_external_ports.contains(&port))
            {
                let mut evicted = false;
                if let Some(candidates) = recovery.as_ref().filter(|_| private) {
                    for candidate in candidates {
                        if self.suspend_idle_private(request, candidate, 0, dispatched).await? {
                            freed_slot.store(true, Ordering::Relaxed);
                            evicted = true;
                            break;
                        }
                    }
                }
                if !evicted && endpoint.is_none() {
                    evicted = self.evict_idle_owned_browser(request, workspace, dispatched).await?;
                    if evicted && recovering {
                        freed_slot.store(true, Ordering::Relaxed);
                    }
                }
                if !evicted {
                    return Err("browser_capacity_exceeded");
                }
            }
            let attachment = if let Some(endpoint) = endpoint {
                let timeout = if is_external_personal_profile(&profile) {
                    CHROME_APPROVAL_TIMEOUT
                } else {
                    PROFILE_PROBE_TIMEOUT
                };
                Some(
                    tokio::time::timeout(timeout, async {
                        let (port, path) = cdp::discover(&endpoint).await?;
                        if private_ports.contains(&port) || other_profiles.iter().any(|(id, name, bport, owned)| {
                            *bport == port
                                && (name != &profile
                                    || *owned
                                    || (id != workspace && !is_external_personal_profile(&profile)))
                        }) {
                            return Err("browser_profile_endpoint_conflict");
                        }
                        let mut transport = Cdp::connect(port, &path).await?;
                        transport.command(None, "Browser.getVersion").await?;
                        Ok((port, path, transport))
                    })
                    .await
                    .unwrap_or(Err("cdp_unavailable"))?,
                )
            } else {
                None
            };
            let mut _ws_guard = self.lock_or_create_workspace(workspace).await;
            let ws: &mut Workspace = &mut *_ws_guard;
            if method == "switch_profile" {
                ws.personal_recovery_attempted = false;
            }
            if recovering && request.params["binding_id"] != ws.binding() {
                return Err("browser_binding_changed");
            }
            let mut changed = ws.active != profile;
            if let Some((port, path, transport)) = attachment {
                match ws.profiles.get_mut(&profile) {
                    Some(browser) if browser.port == port && browser.path == path => {
                        changed |= !browser.online;
                        browser.online = true;
                        browser.transport = Some(transport);
                    }
                    _ => {
                        let mut browser = Browser::new(None, port, path, transport);
                        browser.machine = machine.is_some();
                        if self.standalone_epoch.is_some() && is_external_personal_profile(&profile) {
                            let mut retained = crate::state::load_personal_workspace(&self.root, workspace)
                                .map_err(|_| "browser_profile_state_unavailable")?;
                            if let Some(saved) = retained.profiles.remove(&profile) {
                                tokio::time::timeout(PROFILE_PROBE_TIMEOUT, browser.restore_personal_tabs(saved, false))
                                    .await.map_err(|_| "cdp_unavailable")??;
                            }
                            let selected = browser.selected.clone();
                            self.save_personal_selection(workspace, &profile, &mut browser, &selected, false)?;
                        }
                        ws.profiles.insert(profile.clone(), browser);
                        changed = true;
                    }
                }
            } else {
                let retained = match ws.profiles.get_mut(&profile) {
                    Some(browser) => browser.alive()?,
                    None => false,
                };
                if !retained {
                    let executable = self.executable.as_deref().ok_or("local_chromium_unavailable")?;
                    let browser = if private {
                        let directory = PrivateProfile::for_workspace(&self.root, workspace, true)
                            .map_err(|_| "browser_profile_state_unavailable")?;
                        Browser::private(directory, Some(executable)).await?.ok_or("browser_launch_failed")?
                    } else {
                        Browser::launch(executable, &self.root).await?
                    };
                    ws.profiles.insert(profile.clone(), browser);
                    changed = true;
                }
            }
            if changed {
                if machine.is_some() {
                    if ws.active != "machine" {
                        ws.before_machine = Some(ws.active.clone());
                    }
                } else {
                    self.save_managed_profile(workspace, &profile)?;
                }
                if let Some(previous) = ws.profiles.get_mut(&ws.active) {
                    if ws.active != profile && machine.is_none() {
                        previous.set_private_active(false)?;
                    }
                    if ws.active != profile {
                        previous.layout = None;
                        previous.clear_external_panel_layout(true, None).await;
                    }
                }
                ws.active = profile;
                if let Some(browser) = ws.profiles.get_mut(&ws.active) {
                    browser.set_private_active(true)?;
                }
                ws.revision = self.next_revision();
            }
            let browser = ws.selected().ok_or("browser_not_launched")?;
            browser.note_private_use(workspace)?;
            return Ok(json!({"browser_id": browser.id}));
        }
        if method == "select_tab" {
            let p: SelectionRef =
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
            let mut _ws_guard = self
                .lock_workspace(workspace)
                .await
                .ok_or("browser_not_launched")?;
            let ws: &mut Workspace = &mut *_ws_guard;
            if ws.binding() != p.binding_id {
                return Err("browser_binding_changed");
            }
            let browser = ws.profiles.get_mut(&ws.active)
                .ok_or("browser_not_launched")?;
            if !browser.online
                || browser.id != p.browser_id
                || !browser.targets.contains(&p.target_id)
            {
                return Err("target_not_owned");
            }
            let target_id = p.target_id.clone();
            if browser.selected != p.target_id {
                browser.clear_external_panel_layout(false, None).await;
                self.save_personal_selection(workspace, &ws.active, browser, &p.target_id, false)?;
                browser.selected = p.target_id;
                browser.save_private()?;
                browser.reset_selected_document();
                if !p.activate {
                    browser.reapply_preferred_layout().await;
                }
                ws.revision = self.next_revision();
            }
            if p.activate {
                let _ = browser.set_panel_layout_in_place(None, dispatched).await;
                let activated = browser.activate_target(&target_id).await.unwrap_or(false);
                let window_pid = browser.window_pid();
                let mut reply = json!({"binding_id": ws.binding(), "activated": activated});
                if let Some(pid) = window_pid {
                    reply["window_pid"] = json!(pid);
                }
                return Ok(reply);
            }
            return Ok(json!({"binding_id": ws.binding()}));
        }
        let (browser_id, argument) = match method {
            "open_tab" => {
                let p: OpenTab =
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                (p.browser_id, p.url)
            }
            _ => {
                let p: BrowserRef =
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                (p.browser_id, String::new())
            }
        };
        let mut _ws_guard = self
            .lock_workspace(workspace)
            .await
            .ok_or("browser_not_launched")?;
        let ws: &mut Workspace = &mut *_ws_guard;
        let current = ws.selected().ok_or("browser_not_launched")?;
        if current.id != browser_id {
            return Err("browser_binding_changed");
        }
        if method == "close_browser" {
            if let Some((profile, _)) = &current.private {
                profile.clear_restore().map_err(|_| "browser_profile_state_unavailable")?;
            }
            self.forget_managed_personal_tabs(workspace, &ws.active)?;
            self.save_managed_profile(workspace, "private")?;
            let mut browser = ws
                .profiles
                .remove(&ws.active)
                .ok_or("browser_not_launched")?;
            browser.set_private_active(false)?;
            ws.active = if browser.owned() {
                ws.profiles
                    .iter()
                    .filter(|(_, b)| b.owned())
                    .map(|(name, _)| name)
                    .min()
                    .cloned()
                    .unwrap_or_else(|| "private".into())
            } else {
                "private".into()
            };
            ws.revision = self.next_revision();
            browser.close().await?;
            return Ok(json!({"closed": true}));
        }
        let browser = ws.profiles.get_mut(&ws.active)
            .ok_or("browser_not_launched")?;
        if !browser.online {
            return Err("cdp_unavailable");
        }
        if !browser.alive()? {
            browser.transport = None;
            return Err("browser_exited");
        }
        // Cancellation drops the socket. The next read reconnects to the same
        // owned browser, with the same explicit tab membership.
        let mut cdp = match browser.transport.take() {
            Some(cdp) => cdp,
            None if browser.owned() => browser.connect().await?,
            None => return Err("cdp_disconnected"),
        };
        if method == "open_tab" { ws.revision = self.next_revision(); }
        let mut result = browser
            .operation(&mut cdp, method, &argument)
            .await;
        if result == Err("cdp_disconnected") && method == "list_tabs" && browser.owned() {
            // A cached socket can close between calls. Retry reads on the same
            // browser and target without repeating navigation or input.
            cdp = browser.connect().await?;
            result = browser.operation(&mut cdp, method, &argument).await;
        }
        if result.is_ok() {
            browser.transport = Some(cdp);
        }
        if let Ok(value) = &result {
            if method == "open_tab" {
                browser.clear_external_panel_layout(false, None).await;
                browser.selected = field(value, "target_id")?.to_owned();
                browser.save_private()?;
                browser.reset_selected_document();
                if self.standalone_epoch.is_some() {
                    let selected = browser.selected.clone();
                    if let Err(code) = self.save_personal_selection(workspace, &ws.active, browser, &selected, false) {
                        dispatched.store(true, Ordering::Relaxed);
                        return Err(code);
                    }
                }
                browser.reapply_preferred_layout().await;
                ws.revision = self.next_revision();
            }
        }
        result
    }

    async fn user_tabs(&self, request: &protocol::Request) -> Result<Value> {
        let claim: Option<TabClaim> = if request.method == "claim_user_tab" {
            Some(serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?)
        } else {
            if request.params != json!({}) {
                return Err("invalid_params");
            }
            None
        };
        let _claim = if claim.is_some() {
            Some(self.claim_lock.lock().await)
        } else {
            None
        };
        let elsewhere = self.other_claimed_targets(&request.workspace_id).await?;
        let mut _ws_guard = self
            .lock_workspace(&request.workspace_id)
            .await
            .ok_or("browser_not_launched")?;
        let ws: &mut Workspace = &mut *_ws_guard;
        if !is_external_personal_profile(&ws.active) {
            return Err("browser_profile_not_personal");
        }
        let binding = ws.binding();
        let browser = ws.profiles.get_mut(&ws.active)
            .filter(|b| b.online)
            .ok_or("cdp_unavailable")?;
        if claim.as_ref().is_some_and(|p|elsewhere.contains(&(browser.port,p.target_id.clone()))) {return Err("browser_tab_in_use");}
        if claim
            .as_ref()
            .is_some_and(|p| p.binding_id != binding || p.browser_id != browser.id)
        {
            return Err("browser_binding_changed");
        }
        // This is discovery only until an exact candidate is explicitly claimed.
        let mut cdp = browser.take_cdp().await?;
        let targets_res = cdp.command(None, "Target.getTargets").await;
        let targets = match targets_res {
            Ok(t) => t,
            Err(e) => {
                if e != "cdp_disconnected" {
                    browser.return_cdp(cdp);
                }
                return Err(e);
            }
        };
        let candidates = targets["targetInfos"]
            .as_array()
            .ok_or("cdp_invalid_reply")?
            .iter()
            .filter_map(personal_tab_identity)
            .filter(|(id, url, title)| {
                !browser.targets.contains(*id)
                    && !elsewhere.contains(&(browser.port,(*id).to_owned()))
                    && url.len() <= 2048
                    && title.len() <= 512
                    && *url != "about:blank"
                    && cdp.check_url(url).is_ok()
            });
        if let Some(claim) = claim {
            let matched = candidates.into_iter().any(|(id, url, title)| {
                id == claim.target_id && url == claim.url && title == claim.title
            });
            browser.return_cdp(cdp);
            if !matched {
                return Err("browser_tab_changed");
            }
            if browser.targets.len() >= MAX_TABS {
                return Err("tab_capacity_exceeded");
            }
            browser.clear_external_panel_layout(false, None).await;
            self.save_personal_selection(&request.workspace_id, &ws.active, browser, &claim.target_id, true)?;
            browser.targets.insert(claim.target_id.clone());
            browser.selected = claim.target_id;
            browser.reset_selected_document();
            browser.reapply_preferred_layout().await;
            ws.revision = self.next_revision();
            return Ok(json!({"binding_id": ws.binding()}));
        }
        let tabs: Vec<Value> = candidates
            .take(16)
            .map(|(id, url, title)| json!({"tabHandle": id, "url": url, "title": title}))
            .collect();
        browser.return_cdp(cdp);
        Ok(json!({"binding_id": binding, "tabs": tabs}))
    }

    async fn close_tab(&self, request: &protocol::Request, dispatched: &AtomicBool) -> Result<Value> {
        let p: SelectionRef = serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
        let elsewhere = self.other_targets(&request.workspace_id).await;
        let mut _ws_guard = self.lock_workspace(&request.workspace_id).await.ok_or("browser_not_launched")?;
        let ws: &mut Workspace = &mut *_ws_guard;
        if ws.selected().is_some_and(|browser| elsewhere.contains(&(browser.port, p.target_id.clone()))) {
            return Err("browser_tab_in_use");
        }
        if ws.binding() != p.binding_id { return Err("browser_binding_changed"); }
        let browser = ws.profiles.get_mut(&ws.active).ok_or("browser_not_launched")?;
        if browser.id != p.browser_id { return Err("browser_binding_changed"); }
        if !browser.targets.contains(&p.target_id) { return Err("target_not_owned"); }
        if !browser.online { return Err("cdp_unavailable"); }
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .require(&request.workspace_id, &request.client_id, request.authority.as_ref(), protocol::now_ms())?;
        let mut cdp = browser.take_cdp().await?;
        // A close does not require a functioning renderer, only exact owned target identity.
        browser.refresh(&mut cdp).await?;
        if !browser.targets.contains(&p.target_id) {
            browser.return_cdp(cdp);
            return Err("target_not_owned");
        }
        if request.deadline_ms <= protocol::now_ms() {
            browser.return_cdp(cdp);
            return Err("deadline_exceeded");
        }
        dispatched.store(true, Ordering::Relaxed);
        let closed = cdp.call(None, "Target.closeTarget", json!({"targetId":p.target_id})).await?;
        if closed["success"] != true {
            browser.return_cdp(cdp);
            return Err("tab_close_unconfirmed");
        }
        loop {
            let current = cdp.command(None, "Target.getTargets").await?;
            if current["targetInfos"].as_array().is_some_and(|tabs| !tabs.iter().any(|t| t["targetId"] == p.target_id)) { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        browser.return_cdp(cdp);
        browser.targets.remove(&p.target_id);
        browser.unreadable.remove(&p.target_id);
        let reselected = browser.selected == p.target_id || browser.selected.is_empty();
        if reselected {
            browser.selected = browser.targets.first().cloned().unwrap_or_default();
            browser.reset_selected_document();
        }
        let selected = browser.selected.clone();
        self.save_personal_selection(&request.workspace_id, &ws.active, browser, &selected, false)?;
        browser.save_private()?;
        if reselected {
            // The tab that takes over keeps the panel's phone or desktop emulation.
            browser.reapply_preferred_layout().await;
        }
        ws.revision = self.next_revision();
        Ok(json!({"closed":true,"browser_id":p.browser_id,"target_id":p.target_id,
            "selected_target_id":ws.selected().and_then(|b| (!b.selected.is_empty()).then_some(&b.selected)),
            "tab_count":ws.selected().map_or(0, |b| b.targets.len()),"tab_limit":MAX_TABS}))
    }

    async fn direct_secret(
        &self,
        request: &protocol::Request,
        dispatched: &AtomicBool,
    ) -> Result<Value> {
        let op = request.params["operation"].as_str().ok_or("invalid_params")?;
        let workspace = &request.workspace_id;
        let mut ws = self.lock_workspace(workspace).await.ok_or("browser_not_launched")?;
        let (target_id, default_vp, mut cdp) = {
            let browser = ws.selected_mut().filter(|b| b.online).ok_or("cdp_unavailable")?;
            let target_id = browser.selected_target()?.to_owned();
            let default_vp = browser
                .viewport
                .map_or((1280, 800), |v| (v.width, v.height));
            let cdp = browser.take_cdp().await?;
            (target_id, default_vp, cdp)
        };
        let session = match cdp.attach(&target_id).await {
            Ok(session) => session,
            Err(error) => {
                if !matches!(error, "cdp_disconnected") {
                    if let Some(browser) = ws.selected_mut() {
                        browser.return_cdp(cdp);
                    }
                }
                return Err(error);
            }
        };
        let (url, _) = crate::lean::page_meta(&mut cdp, &session).await;
        if !url.starts_with("https://") {
            let _ = cdp.detach(&session).await;
            if let Some(browser) = ws.selected_mut() {
                browser.return_cdp(cdp);
            }
            return Err("https_origin_required");
        }
        let live = self.live_state_for(workspace);
        let cursor_ctx = crate::lean::CursorContext {
            live: &live,
            default_viewport: default_vp,
        };
        let _step = matches!(op, "fill_credential" | "fill_email_code")
            .then(|| ActiveStepGuard::enter(Arc::clone(&live)));
        let out = match op {
            "credential_get" => {
                let account = request.params["account"].as_str().ok_or("invalid_params")?;
                let vault = crate::credentials::Vault::configured()?;
                let handle = vault.generate(workspace, &url, account)?;
                Ok(json!({"credential": handle, "origin": url}))
            }
            "stage_rotation" => {
                let account = request.params["account"].as_str().ok_or("invalid_params")?;
                let vault = crate::credentials::Vault::configured()?;
                let candidate = vault.stage_rotation(workspace, &url, account)?;
                Ok(json!({"credential": candidate, "staged": true, "origin": url}))
            }
            "commit_rotation" => {
                let account = request.params["account"].as_str().ok_or("invalid_params")?;
                let candidate = request.params["credential"].as_str().ok_or("invalid_params")?;
                let vault = crate::credentials::Vault::configured()?;
                let receipt = vault.commit_rotation(workspace, &url, account, candidate)?;
                Ok(json!({"committed": true, "commit_receipt": receipt, "origin": url}))
            }
            "fill_credential" => {
                let target = request.params["target"].as_str().ok_or("invalid_params")?;
                let handle = request.params["credential"].as_str().ok_or("invalid_params")?;
                let vault = crate::credentials::Vault::configured()?;
                let secret = vault.resolve(workspace, &url, handle)?;
                dispatched.store(true, Ordering::Relaxed);
                crate::lean::direct_fill_secret(
                    &mut cdp,
                    &session,
                    &target_id,
                    target,
                    &secret,
                    false,
                    Some(cursor_ctx),
                )
                .await
            }
            "fill_email_code" => {
                let target = request.params["target"].as_str().ok_or("invalid_params")?;
                let code = request.params["code"].as_str().ok_or("invalid_params")?;
                if !(4..=12).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    Err("invalid_params")
                } else {
                    dispatched.store(true, Ordering::Relaxed);
                    crate::lean::direct_fill_secret(
                        &mut cdp,
                        &session,
                        &target_id,
                        target,
                        code,
                        true,
                        Some(cursor_ctx),
                    )
                    .await
                }
            }
            _ => Err("invalid_params"),
        };
        let _ = cdp.detach(&session).await;
        if !matches!(out, Err("cdp_disconnected")) {
            if let Some(browser) = ws.selected_mut() {
                browser.return_cdp(cdp);
            }
        }
        out
    }

    async fn selection(&self, workspace: &str) -> Result<Value> {
        let mut _ws_guard = self.lock_or_create_workspace(workspace).await;
        let ws: &mut Workspace = &mut *_ws_guard;
        if self.standalone_epoch.is_some() && ws.selected().is_none()
            && !ws.personal_recovery_attempted
            && (ws.active.is_empty() || is_external_personal_profile(&ws.active))
            && MachineAdapter::load(&self.root, workspace).is_none()
        {
            ws.personal_recovery_attempted = true;
            let mut retained = crate::state::load_personal_workspace(&self.root, workspace)
                .map_err(|_| "browser_profile_state_unavailable")?;
            if let Some(profile) = retained.active.filter(|name| is_external_personal_profile(name)) {
                ws.active = profile;
                if let Some(saved) = retained.profiles.remove(&ws.active)
                    .filter(|saved| saved.tabs.port != 0 && cdp::debugger_path(&saved.tabs.debugger_path))
                {
                    let saved_path = saved.tabs.debugger_path.clone();
                    let recovered = tokio::time::timeout(CHROME_APPROVAL_TIMEOUT, async {
                        let transport = Cdp::connect(saved.tabs.port, &saved.tabs.debugger_path).await?;
                        let mut browser = Browser::new(None, saved.tabs.port, saved.tabs.debugger_path.clone(), transport);
                        Ok::<_, &'static str>(browser.restore_personal_tabs(saved, true).await?.then_some(browser))
                    }).await;
                    if let Ok(Ok(Some(browser))) = recovered {
                        ws.profiles.insert(ws.active.clone(), browser);
                        ws.revision = self.next_revision();
                    } else if matches!(recovered, Ok(Ok(None)))
                        || personal_endpoint(&ws.active).is_some_and(|(_, path)| path != saved_path)
                    {
                        // The personal browser restarted or its saved tabs are gone, so stop
                        // pointing the agent at them and fall back to the private browser.
                        let profile = std::mem::take(&mut ws.active);
                        self.forget_managed_personal_tabs(workspace, &profile)?;
                        ws.revision = self.next_revision();
                    }
                }
            }
        }
        if self.private_epoch.is_some() && MachineAdapter::load(&self.root, workspace).is_none()
            && ws.selected().is_none() && matches!(ws.active.as_str(), "" | "private")
        {
            let profile = match PrivateProfile::for_workspace(&self.root, workspace, false) {
                Ok(profile) => Some(profile),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Err("browser_profile_state_unavailable"),
            };
            if let Some(profile) = profile {
                let recovered = tokio::time::timeout(PROFILE_PROBE_TIMEOUT, Browser::private(profile, None))
                    .await.unwrap_or(Ok(None))?;
                if let Some(browser) = recovered {
                    ws.profiles.insert("private".into(), browser);
                    ws.active = "private".into();
                    ws.revision = self.next_revision();
                }
            }
        }
        let Some(browser) = ws.profiles.get_mut(&ws.active) else {
            return Ok(ws.disconnected());
        };
        if !browser.alive()? {
            ws.profiles.remove(&ws.active);
            ws.revision = self.next_revision();
            return Ok(ws.disconnected());
        }
        let owned = browser.owned();
        let read_selection = async {
            match browser.read_selection().await {
                Err("cdp_disconnected") if owned => browser.read_selection().await,
                result => result,
            }
        };
        let result = if owned {
            read_selection.await
        } else {
            tokio::time::timeout(PROFILE_PROBE_TIMEOUT, read_selection)
                .await
                .unwrap_or(Err("cdp_unavailable"))
        };
        let (result, target, document, viewport) = match result {
            Ok(result) => result,
            Err(error) if browser.owned() => return Err(error),
            Err(error) => {
                if browser.online {
                    // Name the cause: "disconnected" alone cannot be diagnosed afterwards.
                    eprintln!("browser profile offline profile={} cause={error}", ws.active);
                    browser.online = false;
                    browser.transport = None;
                    browser.layout = None;
                    ws.revision = self.next_revision();
                }
                return Ok(ws.disconnected());
            }
        };
        let usability_changed = browser.selected_document.is_empty() != document.is_empty()
            || browser.viewport.is_none() != viewport.is_none();
        let target_changed = !browser.online || browser.selected != target || usability_changed;
        if target_changed {
            if browser.selected != target {
                browser.layout = None;
                browser.panel_transport = None;
                browser.shared_panel_session = None;
            }
            browser.online = true;
            browser.selected = target.clone();
            ws.revision = self.next_revision();
        }
        if browser.selected_document != document || browser.viewport != viewport {
            browser.selected_document = document;
            browser.viewport = viewport;
            browser.invalidate_panel_cache();
        }
        if let Some(tabs) = result["tabs"].as_array() {
            if let Some(active_tab) = tabs.iter().find(|t| t["target_id"].as_str() == Some(target.as_str())) {
                let live = self.live_state_for(workspace);
                live.update_nav(
                    active_tab["url"].as_str(),
                    active_tab["title"].as_str(),
                    None,
                    None,
                    None,
                    Some(&browser.selected_document),
                );
            }
        }
        browser.save_private()?;
        let layout = browser.active_panel_layout();
        let document_id = browser.selected_document.clone();
        let private_restore_pending = browser.private_restore.is_some();
        let window_capable = browser.window_pid().is_some();
        self.save_personal_selection(workspace, &ws.active, browser, &target, false)?;
        Ok(
            json!({"binding_id": ws.binding(), "revision": ws.revision, "profile": ws.active,
            "browser_id": result["browser_id"], "target_id": if target.is_empty() { None } else { Some(target) },
            "private_restore_pending":private_restore_pending,
            "window_capable": window_capable,
            "tabs": result["tabs"], "profiles": ws.profiles(), "viewport": viewport, "document_id": document_id,
            "layout": layout}),
        )
    }

    async fn panel_action(
        &self,
        request: &protocol::Request,
        dispatched: &AtomicBool,
    ) -> Result<Value> {
        let p: PanelRequest =
            serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
        self.dispatch_panel_action(request, p, dispatched).await
    }

    async fn dispatch_panel_action(
        &self,
        request: &protocol::Request,
        p: PanelRequest,
        dispatched: &AtomicBool,
    ) -> Result<Value> {
        let mut ws = self
            .lock_workspace(&request.workspace_id)
            .await
            .ok_or("browser_not_launched")?;
        if ws.binding() != p.selection.binding_id {
            return Err("browser_binding_changed");
        }
        let active = ws.active.clone();
        let browser = ws
            .profiles
            .get_mut(&active)
            .ok_or("browser_not_launched")?;
        if !browser.online
            || browser.id != p.selection.browser_id
            || browser.selected != p.selection.target_id
        {
            return Err("browser_binding_changed");
        }
        if !browser.targets.contains(&browser.selected) {
            return Err("target_not_owned");
        }
        let private_scroll = browser.owned();
        let live = self.live_state_for(&request.workspace_id);
        if let panel::Input::Layout { size } = &p.input {
            if browser.owned() && browser.layout.as_ref().map(|layout| layout.size) == *size && size.is_some() {
                if browser.reassert_panel_layout().await.is_ok() {
                    browser.invalidate_panel_cache();
                    let _ = live.layout_tx.send_replace(*size);
                    return Ok(json!({"binding_id": ws.binding()}));
                }
                browser.layout = None;
            }
            browser.set_panel_layout_in_place(*size, dispatched).await?;
            let _ = live.layout_tx.send_replace(*size);
            return Ok(json!({"binding_id": ws.binding()}));
        }

        let passive_wheel =
            matches!(p.input, panel::Input::Wheel { .. }) && request.authority.is_none();
        if passive_wheel && live.active_step_count.load(Ordering::Relaxed) > 0 {
            return Err("control_authority_required");
        }
        {
            let leases = self.control.lock().unwrap_or_else(|e| e.into_inner());
            if request.client_id.starts_with("native-user-") && !passive_wheel {
                leases.require(&request.workspace_id, &request.client_id, request.authority.as_ref(), protocol::now_ms())?;
            } else {
                leases.verify(&request.workspace_id, &request.client_id, request.authority.as_ref(), protocol::now_ms())?;
            }
        }

        let selected = browser.selected.clone();
        let owned = browser.owned();
        let mut pt = if owned {
            match browser.panel_transport.take() {
                Some(pt) if pt.target_id == selected => pt,
                _ => {
                    let mut cdp = browser.connect().await?;
                    let session = cdp.attach(&selected).await?;
                    let _ = cdp
                        .call(Some(&session), "Emulation.setFocusEmulationEnabled", json!({"enabled": true}))
                        .await;
                    PanelTransport::new(cdp, selected.clone(), session)
                }
            }
        } else {
            // External browsers (Comet, Chrome, etc.) prompt "Allow remote debugging?"
            // on every new WebSocket connection, so panel input MUST share browser.transport.
            let mut cdp = browser.take_cdp().await?;
            let state = match browser.shared_panel_session.take() {
                Some(s) if s.target_id == selected => s,
                stale => {
                    if let Some(old) = stale {
                        let _ = cdp.detach(&old.session).await;
                    }
                    match cdp.attach(&selected).await {
                        Ok(session) => PanelSessionState::new(selected.clone(), session),
                        Err(err) => {
                            if !matches!(err, "cdp_disconnected") {
                                browser.return_cdp(cdp);
                            }
                            return Err(err);
                        }
                    }
                }
            };
            PanelTransport { cdp, state }
        };
        let input = p.input;
        let capture_semantic = p.capture_semantic;
        let native_user = private_scroll
            && request.client_id == format!("native-user-{}", request.workspace_id);
        let outcome = async {
            pt.update_document(&mut browser.selected_document);
            let fast_cached_ok = matches!(
                &input,
                panel::Input::Move { .. }
                    | panel::Input::MouseDown { .. }
                    | panel::Input::MouseUp { .. }
                    | panel::Input::Wheel { .. }
                    | panel::Input::Click { .. }
                    | panel::Input::Type { .. }
                    | panel::Input::Press { .. }
                    | panel::Input::Copy
            );
            let viewport_fresh = private_scroll
                || protocol::now_ms().saturating_sub(pt.last_viewport_ms) < 5000;
            let (frame, loader, viewport) = if fast_cached_ok
                && viewport_fresh
                && pt.cached_frame_id.is_some()
                && pt.cached_viewport.is_some()
            {
                (
                    pt.cached_frame_id.clone().unwrap(),
                    pt.document_id.clone(),
                    pt.cached_viewport.unwrap(),
                )
            } else {
                let read = match async {
                    let (frame_id, loader) = main_frame(&mut pt.cdp, &pt.state.session).await?;
                    let cached_ctx = if pt.state.document_id == loader {
                        pt.state.context_id
                    } else {
                        None
                    };
                    let viewport = panel::Viewport::read_with_context(
                        &mut pt.cdp,
                        &pt.state.session,
                        &frame_id,
                        cached_ctx,
                    )
                    .await?;
                    Ok::<_, &'static str>((frame_id, loader, viewport))
                }
                .await
                {
                    Ok(read) => read,
                    Err("cdp_disconnected" | "cdp_command_failed") if owned => {
                        let mut cdp = browser.connect().await?;
                        let session = cdp.attach(&selected).await?;
                        let _ = cdp
                            .call(Some(&session), "Emulation.setFocusEmulationEnabled", json!({"enabled": true}))
                            .await;
                        pt = PanelTransport::new(cdp, selected.clone(), session);
                        let (frame_id, loader) = main_frame(&mut pt.cdp, &pt.state.session).await?;
                        let viewport = panel::Viewport::read(&mut pt.cdp, &pt.state.session, &frame_id).await?;
                        (frame_id, loader, viewport)
                    }
                    Err("cdp_command_failed") if !owned => {
                        let session = pt.cdp.attach(&selected).await?;
                        pt.state = PanelSessionState::new(selected.clone(), session);
                        let (frame_id, loader) = main_frame(&mut pt.cdp, &pt.state.session).await?;
                        let viewport = panel::Viewport::read(&mut pt.cdp, &pt.state.session, &frame_id).await?;
                        (frame_id, loader, viewport)
                    }
                    Err(error) => return Err(error),
                };
                if pt.document_id != read.1 {
                    pt.file_chooser = None;
                }
                pt.cached_frame_id = Some(read.0.clone());
                pt.document_id = read.1.clone();
                pt.context_id = Some(read.2.context());
                pt.cached_viewport = Some(read.2);
                pt.last_viewport_ms = protocol::now_ms();
                if browser.selected_document != read.1 {
                    browser.selected_document = read.1.clone();
                }
                browser.viewport = Some(read.2.size);
                read
            };

            if let panel::Input::AttachFiles { chooser_id, batch, names } = input {
                let chooser = pt.file_chooser.as_ref().filter(|chooser| {
                    native_user && chooser.id == chooser_id
                        && request.authority.as_ref().is_some_and(|authority| {
                            authority.grant_id == chooser.grant
                        })
                }).map(|chooser| (chooser.node, chooser.multiple));
                let (node, multiple) = chooser.ok_or("file_chooser_unavailable")?;
                if !multiple && names.len() != 1 {
                    return Err("invalid_browser_files");
                }
                let node = pt.cdp.call(Some(&pt.state.session), "DOM.resolveNode", json!({
                    "backendNodeId": node,
                    "executionContextId": viewport.context(),
                })).await?;
                let object = field(&node["object"], "objectId")?;
                let valid = pt.cdp.call(Some(&pt.state.session), "Runtime.callFunctionOn", json!({
                    "objectId": object,
                    "returnByValue": true,
                    "functionDeclaration": "function() { return this.isConnected && this.ownerDocument === document && this instanceof HTMLInputElement && this.type === 'file' && !this.webkitdirectory && !this.matches(':disabled'); }",
                })).await?;
                if valid["result"]["value"] != true
                    || main_frame(&mut pt.cdp, &pt.state.session).await?.1 != loader {
                    return Err("file_chooser_unavailable");
                }
                let files = adopt_panel_upload_batch(&self.root, &batch, &names)?;
                pt.state.file_chooser = None;
                dispatched.store(true, Ordering::Relaxed);
                pt.cdp.call(Some(&pt.state.session), "DOM.setFileInputFiles", json!({
                    "objectId":object, "files":files,
                })).await.map_err(|_| "action_outcome_uncertain")?;
                return Ok((None, None, None, None, true));
            }
            let intercept_chooser = native_user && request.authority.is_some() && matches!(
                &input,
                panel::Input::Click { .. } | panel::Input::MouseDown { .. }
                    | panel::Input::MouseUp { .. } | panel::Input::Press { .. }
            );
            let semantic_target = match &input {
                panel::Input::Click { x, y, .. } | panel::Input::MouseDown { x, y, .. } if capture_semantic => {
                    tokio::time::timeout(
                        Duration::from_millis(45),
                        panel::read_semantic_target(&mut pt.cdp, &pt.state.session, viewport.context(), *x, *y),
                    ).await.ok().flatten()
                }
                _ => None,
            };
            let hover_xy = match &input {
                panel::Input::Move { x, y, buttons: 0, .. } => Some((*x, *y)),
                _ => None,
            };
            let invalidates_nav = matches!(
                &input,
                panel::Input::Navigate { .. }
                    | panel::Input::Reload
                    | panel::Input::Back
                    | panel::Input::Forward
            );

            if matches!(
                &input,
                panel::Input::Wheel { .. }
                    | panel::Input::Move { .. }
                    | panel::Input::MouseDown { .. }
                    | panel::Input::MouseUp { .. }
                    | panel::Input::Click { .. }
                    | panel::Input::Type { .. }
                    | panel::Input::Press { .. }
                    | panel::Input::Copy
            ) {
                self.note_panel_input(&request.workspace_id);
            }
            // Enable Page + file chooser interception once per attached panel session
            // instead of toggling 3 CDP calls on every click.
            if intercept_chooser {
                pt.cdp.file_chooser = None;
                if !pt.state.page_enabled {
                    pt.cdp.command(Some(&pt.state.session), "Page.enable").await?;
                    pt.state.page_enabled = true;
                }
                if !pt.state.chooser_intercept_enabled {
                    pt.cdp
                        .call(
                            Some(&pt.state.session),
                            "Page.setInterceptFileChooserDialog",
                            json!({"enabled": true}),
                        )
                        .await?;
                    pt.state.chooser_intercept_enabled = true;
                }
            }
            let prefer_dom_wheel = browser.is_headed_private()
                || protocol::now_ms() < pt.state.wheel_dom_until_ms;
            let (clipboard, used_dom_wheel) = input
                .dispatch(&mut pt.cdp, &pt.state.session, &viewport, dispatched, prefer_dom_wheel)
                .await?;
            if used_dom_wheel {
                pt.state.wheel_dom_until_ms = protocol::now_ms() + 2000;
            }
            pt.update_document(&mut browser.selected_document);
            if invalidates_nav {
                pt.state.invalidate_cache();
            }
            let mut chooser_view = None;
            if intercept_chooser {
                if let Some(event) = pt.cdp.file_chooser.take() {
                    pt.state.file_chooser = None;
                    let params = &event["params"];
                    let node = params["backendNodeId"].as_u64()
                        .filter(|_| event["sessionId"] == pt.state.session && params["frameId"] == frame)
                        .ok_or("file_chooser_unavailable")?;
                    let description = pt.cdp.call(Some(&pt.state.session), "DOM.describeNode",
                        json!({"backendNodeId": node})).await?;
                    let attributes = description["node"]["attributes"].as_array()
                        .ok_or("file_chooser_unavailable")?;
                    if attributes.chunks_exact(2).any(|pair| pair[0] == "webkitdirectory") {
                        return Err("file_chooser_unavailable");
                    }
                    let accept = attributes.chunks_exact(2).find(|pair| pair[0] == "accept")
                        .and_then(|pair| pair[1].as_str())
                        .filter(|accept| accept.len() <= 1024)
                        .unwrap_or_default();
                    let chooser = PanelFileChooser {
                        id: uuid::Uuid::new_v4().to_string(),
                        node,
                        grant: request.authority.as_ref().ok_or("file_chooser_unavailable")?.grant_id.clone(),
                        multiple: params["mode"] == "selectMultiple",
                    };
                    chooser_view = Some(json!({"id":chooser.id, "multiple":chooser.multiple, "accept":accept}));
                    pt.state.file_chooser = Some(chooser);
                }
            }
            let mut sampled_cursor = None;
            if let Some((mx, my)) = hover_xy {
                let now = protocol::now_ms();
                if now.saturating_sub(pt.state.last_cursor_sample_ms) >= 180 {
                    pt.state.last_cursor_sample_ms = now;
                    if let Ok(cur) = tokio::time::timeout(
                        Duration::from_millis(45),
                        panel::read_css_cursor(
                            &mut pt.cdp,
                            &pt.state.session,
                            viewport.context(),
                            mx,
                            my,
                        ),
                    )
                    .await
                    {
                        live.set_css_cursor(cur.clone());
                        sampled_cursor = Some(cur);
                    }
                }
            }
            Ok((chooser_view, sampled_cursor, clipboard, semantic_target, false))
        }
        .await;
        if owned {
            if !matches!(outcome, Err("cdp_disconnected")) {
                browser.panel_transport = Some(pt);
            }
        } else if !matches!(outcome, Err("cdp_disconnected")) {
            if !matches!(outcome, Err("cdp_command_failed")) {
                browser.shared_panel_session = Some(pt.state);
            }
            browser.return_cdp(pt.cdp);
        }
        let (chooser_view, sampled_cursor, clipboard, semantic_target, attached_only) = outcome?;
        if attached_only {
            return Ok(json!({"attached": true}));
        }
        let mut reply = json!({"binding_id": ws.binding()});
        if let Some(chooser) = chooser_view {
            reply["file_chooser"] = chooser;
        }
        if let Some(cur) = sampled_cursor {
            reply["css_cursor"] = json!(cur);
        }
        if let Some(text) = clipboard {
            reply["clipboard"] = json!(text);
        }
        if let Some(st) = semantic_target {
            reply["semantic_target"] = st;
        }
        Ok(reply)
    }

    pub async fn shutdown(&self) {
        for handle in self.screencasts.lock().await.drain().map(|(_, h)| h) {
            let _ = handle.stop.send(true);
        }
        let workspace_arcs = std::mem::take(
            &mut *self.workspaces.lock().unwrap_or_else(|e| e.into_inner()),
        );
        let mut tasks = tokio::task::JoinSet::new();
        for arc in workspace_arcs.into_values() {
            let mut ws = arc.lock().await;
            for browser in ws.profiles.drain().map(|(_, b)| b) {
                if browser.private.is_none() {
                    tasks.spawn(browser.close());
                }
            }
        }
        while tasks.join_next().await.is_some() {}
        self.headless.lock().await.shutdown().await;
    }

    fn validate_direct_ws<'a>(
        &self,
        workspace: &str,
        ws: &'a mut Workspace,
        params: &Value,
        loose_binding: bool,
    ) -> Result<(String, &'a mut Browser)> {
        let machine = MachineAdapter::load(&self.root, workspace);
        let machine_active = machine.is_some();
        if let Some(machine) = machine {
            if ws.active != "machine"
                || !ws.selected().is_some_and(|b| machine.endpoint == format!("ws://127.0.0.1:{}{}", b.port, b.path))
            {
                return Err("machine_browser_unavailable");
            }
        } else if ws.active == "machine" && ws.before_machine.is_some() {
            return Err("machine_browser_unavailable");
        }
        let binding_bad = params["binding_id"].as_str().is_some_and(|b| {
            if loose_binding { !same_browser_binding(b, &ws.binding()) } else { b != ws.binding() }
        });
        let profile_bad = params["profile"]
            .as_str()
            .filter(|p| !p.is_empty())
            .is_some_and(|p| p != ws.active && !(machine_active && ws.active == "machine" && p == "private"));
        if profile_bad || binding_bad {
            return Err("browser_binding_changed");
        }
        let profile = ws.active.clone();
        let browser = ws.profiles.get_mut(&profile).ok_or("browser_not_launched")?;
        if !browser.online { return Err("cdp_unavailable"); }
        if !browser.alive()? {
            browser.transport = None;
            return Err("browser_exited");
        }
        Ok((profile, browser))
    }

    async fn direct_exec(&self, request: &protocol::Request, dispatched: &AtomicBool) -> Result<Value> {
        let action = request.params["action"].as_str().ok_or("invalid_params")?;
        let bg = request.params["background_tab"] == true;
        if bg && !matches!((action, request.params["tab_op"].as_str()), ("tab", Some("close" | "select"))) {
            return self.direct_exec_background(request, action, dispatched).await;
        }
        let workspace = &request.workspace_id;
        let elsewhere = self.other_claimed_targets(workspace).await?;
        let mut ws_guard = self.lock_workspace(workspace).await.ok_or("browser_not_launched")?;
        let ws: &mut Workspace = &mut *ws_guard;
        let (active_profile, browser) = self.validate_direct_ws(workspace, ws, &request.params, bg)?;
        let live = self.live_state_for(workspace);
        let _step = ActiveStepGuard::enter(Arc::clone(&live));
        let mut cdp = browser.take_cdp().await?;
        let mut outcome = self.direct_exec_over(
            request, dispatched, action, workspace, &elsewhere, ws, &active_profile, &live, &mut cdp,
        ).await;
        if outcome == Err("cdp_disconnected") && action == "observe" && !dispatched.load(Ordering::Relaxed) {
            if let Some(b) = ws.profiles.get_mut(&active_profile).filter(|b| b.owned()) {
                if let Ok(fresh) = b.connect().await {
                    cdp = fresh;
                    outcome = self.direct_exec_over(
                        request, dispatched, action, workspace, &elsewhere, ws, &active_profile, &live, &mut cdp,
                    ).await;
                }
            }
        }
        if outcome.is_ok() || outcome.as_ref().err() != Some(&"cdp_disconnected") {
            if let Some(b) = ws.profiles.get_mut(&active_profile) { b.return_cdp(cdp); }
        }
        outcome
    }

    fn is_wait_only_run(params: &Value) -> bool {
        params.get("wait").is_some_and(Value::is_object)
            && !params["js"].is_string()
            && ["cdp", "input", "dialog"].iter().all(|k| !params.get(k).is_some_and(Value::is_object))
    }

    async fn apply_download_dir(cdp: &mut Cdp, params: &Value, owned: bool) -> Result<()> {
        if let Some(dir_raw) = params["download_dir"].as_str().filter(|s| !s.is_empty()) {
            if !owned { return Err("download_requires_owned_browser"); }
            let dir = crate::lean::validate_download_dir(dir_raw)?;
            cdp.call(None, "Browser.setDownloadBehavior",
                json!({"behavior": "allow", "downloadPath": dir.to_string_lossy(), "eventsEnabled": true})).await?;
        }
        Ok(())
    }

    async fn tab_meta(cdp: &mut Cdp, target_id: &str, fallback_url: &str) -> (String, String, Option<String>) {
        let (mut url, mut title, mut loader) = (fallback_url.to_owned(), String::new(), None);
        if let Ok(session) = cdp.attach(target_id).await {
            if let Ok((_, lid)) = main_frame(cdp, &session).await {
                loader = Some(lid);
            }
            let (u, t) = crate::lean::page_meta(cdp, &session).await;
            if !u.is_empty() { url = u; }
            if !t.is_empty() { title = t; }
            let _ = cdp.detach(&session).await;
        }
        (url, title, loader)
    }

    async fn nav_history_action(cdp: &mut Cdp, target_id: &str, op: &str, params: &Value) -> Result<(bool, String, String)> {
        if op == "reload" {
            let (u, t) = crate::lean::reload_tab_live(cdp, target_id, params["ignore_cache"] == true).await?;
            Ok((true, u, t))
        } else {
            crate::lean::history_nav_live(cdp, target_id, if op == "back" { -1 } else { 1 }).await
        }
    }

    fn nav_history_reply(profile: Option<&str>, target_id: &str, op: &str, ok: bool, url: &str, title: &str) -> Value {
        let mut out = json!({"tab_handle": target_id, "url": url, "title": title});
        if let Some(p) = profile { out["profile"] = json!(p); }
        out[if op == "reload" { "reloaded" } else { "navigated" }] = json!(ok);
        out
    }

    /// Lock-free concurrent execution for parallel background worker tabs: locks workspace only
    /// to resolve/create target metadata (never stealing `browser.selected`), then runs CDP unlocked.
    async fn direct_exec_background(&self, request: &protocol::Request, action: &str, dispatched: &AtomicBool) -> Result<Value> {
        let workspace = &request.workspace_id;
        let requested_tab = request.params["tab"].as_str().filter(|t| !t.is_empty());
        let url_param = request.params["url"].as_str().filter(|u| !u.is_empty());
        let tab_op = request.params["tab_op"].as_str().unwrap_or("list");

        let (port, path, browser_id, active_profile, binding_id, target_id, is_selected, opened_fresh, owned, default_vp) = {
            let mut ws_guard = self.lock_workspace(workspace).await.ok_or("browser_not_launched")?;
            let ws: &mut Workspace = &mut *ws_guard;
            let (active_profile, browser) = self.validate_direct_ws(workspace, ws, &request.params, true)?;
            let need_new = (action == "tab" && tab_op == "open")
                || (matches!(action, "observe" | "run") && requested_tab.is_none() && url_param.is_some());
            let (tid, fresh) = if need_new {
                if browser.targets.len() >= MAX_TABS { return Err("tab_capacity_exceeded"); }
                let open_url = url_param.unwrap_or("about:blank");
                let mut cdp = browser.take_cdp().await?;
                let created = async {
                    cdp.check_url(open_url)?;
                    cdp.call(None, "Target.createTarget", json!({"url": open_url})).await
                }.await;
                if !matches!(created, Err("cdp_disconnected")) {
                    browser.return_cdp(cdp);
                }
                let tid = field(&created?, "targetId")?.to_owned();
                browser.targets.insert(tid.clone());
                if browser.selected.is_empty() {
                    browser.selected = tid.clone();
                    browser.reset_selected_document();
                }
                browser.save_private()?;
                (tid, true)
            } else if let Some(tid) = requested_tab {
                if !browser.targets.contains(tid) { return Err("target_not_owned"); }
                (tid.to_owned(), false)
            } else {
                (browser.selected_target()?.to_owned(), false)
            };
            let (is_selected, owned, port, path, browser_id) =
                (browser.selected == tid, browser.owned(), browser.port, browser.path.clone(), browser.id.clone());
            let default_vp = browser.viewport.map_or((1280, 800), |v| (v.width, v.height));
            if fresh { ws.revision = self.next_revision(); }
            (port, path, browser_id, active_profile, ws.binding(), tid, is_selected, fresh, owned, default_vp)
        };

        let _tab_guard = self.tab_lock(&target_id).lock_owned().await;
        let live = self.live_state_for(workspace);
        // External browsers (Comet, Chrome, etc.) prompt on every new WebSocket connection;
        // reuse browser.transport instead of opening a fresh Cdp::connect socket.
        let mut ext_ws_guard = if is_external_personal_profile(&active_profile) {
            Some(self.lock_workspace(workspace).await.ok_or("browser_not_launched")?)
        } else {
            None
        };
        let mut cdp = if let Some(ws) = ext_ws_guard.as_deref_mut() {
            let browser = ws.profiles.get_mut(&active_profile).ok_or("browser_not_launched")?;
            browser.take_cdp().await?
        } else {
            Cdp::connect(port, &path).await?
        };
        let bg_outcome: Result<Value> = async {
            if opened_fresh && url_param.is_some_and(|u| u != "about:blank") {
                crate::lean::wait_for_ready(&mut cdp, &target_id).await;
            } else if !opened_fresh && matches!(action, "observe" | "run") {
                if let Some(url) = url_param { crate::lean::navigate_tab_live(&mut cdp, &target_id, url).await?; }
            }

            let mut result = match action {
                "tab" => {
                    dispatched.store(true, Ordering::Relaxed);
                    match tab_op {
                        "open" | "navigate" => {
                            let url = url_param.unwrap_or("about:blank");
                            if tab_op == "navigate" {
                                crate::lean::navigate_tab_live(&mut cdp, &target_id, url_param.ok_or("invalid_params")?).await?;
                            }
                            let (live_url, live_title, _) = Self::tab_meta(&mut cdp, &target_id, url).await;
                            json!({"tab_handle": target_id, "url": live_url, "title": live_title})
                        }
                        "back" | "forward" | "reload" => {
                            let (ok, url, title) = Self::nav_history_action(&mut cdp, &target_id, tab_op, &request.params).await?;
                            Self::nav_history_reply(None, &target_id, tab_op, ok, &url, &title)
                        }
                        _ => return Err("invalid_params"),
                    }
                }
                "observe" => {
                    let session = cdp.attach(&target_id).await?;
                    let mut out = crate::lean::observe_live(
                        &mut cdp, &session, &target_id, request.params["frame"].as_str(),
                        request.params["console"] == true, request.params["network"] == true,
                        is_selected.then(|| live.dialog()).flatten(),
                    ).await?;
                    let _ = cdp.detach(&session).await;
                    if request.params["screenshot"] == true {
                        out["selection"] = json!({"browser_id": browser_id, "target_id": target_id, "binding_id": binding_id});
                    }
                    out
                }
                "run" => {
                    Self::apply_download_dir(&mut cdp, &request.params, owned).await?;
                    if crate::lean::has_execution(&request.params) {
                        if !Self::is_wait_only_run(&request.params) { dispatched.store(true, Ordering::Relaxed); }
                        let session = cdp.attach(&target_id).await?;
                        let cursor = is_selected.then_some(crate::lean::CursorContext { live: &live, default_viewport: default_vp });
                        let res = crate::lean::direct_run(&mut cdp, &session, &target_id, &request.params, cursor, false).await;
                        let _ = cdp.detach(&session).await;
                        res?
                    } else if request.params["download_dir"].as_str().is_some_and(|s| !s.is_empty()) {
                        json!({"tab_handle": target_id, "ok": true, "download_dir": request.params["download_dir"]})
                    } else {
                        return Err("invalid_params");
                    }
                }
                _ => return Err("invalid_params"),
            };
            if is_selected {
                if let Some(u) = result["url"].as_str() {
                    live.update_nav(Some(u), result["title"].as_str(), Some(false), None, None, None);
                }
            }
            result["profile"] = json!(active_profile);
            Ok(result)
        }.await;
        if let Some(ws) = ext_ws_guard.as_deref_mut() {
            if !matches!(bg_outcome, Err("cdp_disconnected")) {
                if let Some(browser) = ws.profiles.get_mut(&active_profile) {
                    browser.return_cdp(cdp);
                }
            }
        }
        bg_outcome
    }

    #[allow(clippy::too_many_arguments)]
    async fn direct_exec_over(
        &self,
        request: &protocol::Request,
        dispatched: &AtomicBool,
        action: &str,
        workspace: &str,
        elsewhere: &BTreeSet<(u16, String)>,
        ws: &mut Workspace,
        active_profile: &str,
        live: &Arc<WorkspaceLiveState>,
        cdp: &mut Cdp,
    ) -> Result<Value> {
        let browser = ws
            .profiles
            .get_mut(active_profile)
            .ok_or("browser_not_launched")?;
        browser.refresh(cdp).await?;

        // Adopt an explicitly targeted unclaimed user tab on signed-in profiles.
        let requested_tab = request.params["tab"].as_str().filter(|t| !t.is_empty());
        if let Some(tab_id) = requested_tab {
            if !browser.targets.contains(tab_id) {
                if !browser.owned() && !elsewhere.contains(&(browser.port, tab_id.to_owned())) {
                    let targets = cdp.command(None, "Target.getTargets").await?;
                    let exists = targets["targetInfos"]
                        .as_array()
                        .is_some_and(|list| {
                            list.iter()
                                .any(|t| t["targetId"] == tab_id && t["type"] == "page")
                        });
                    if exists {
                        if browser.targets.len() >= MAX_TABS {
                            return Err("tab_capacity_exceeded");
                        }
                        browser.targets.insert(tab_id.to_owned());
                    } else {
                        return Err("target_not_owned");
                    }
                } else {
                    return Err("target_not_owned");
                }
            }
            if browser.selected != tab_id {
                browser.selected = tab_id.to_owned();
                browser.reset_selected_document();
                ws.revision = self.next_revision();
            }
        } else if !browser.owned()
            && browser.selected.is_empty()
            && matches!(action, "observe" | "run")
            && request.params["url"].as_str().is_none_or(|u| u.is_empty())
        {
            // Auto-adopt an unclaimed active user tab on signed-in profiles when tab & url are omitted.
            if let Ok(targets) = cdp.command(None, "Target.getTargets").await {
                if let Some(list) = targets["targetInfos"].as_array() {
                    let unclaimed = |t: &&Value| -> bool {
                        t["type"] == "page"
                            && t["targetId"].as_str().is_some_and(|id| {
                                !id.is_empty() && !elsewhere.contains(&(browser.port, id.to_owned()))
                            })
                    };
                    let picked = list
                        .iter()
                        .find(|t| {
                            unclaimed(t)
                                && t["url"].as_str().is_some_and(|u| {
                                    u.starts_with("https://") || u.starts_with("http://")
                                })
                        })
                        .or_else(|| list.iter().find(unclaimed));
                    if let Some(tab) = picked {
                        if let Some(tab_id) = tab["targetId"].as_str() {
                            if browser.targets.len() < MAX_TABS {
                                browser.targets.insert(tab_id.to_owned());
                                browser.selected = tab_id.to_owned();
                                browser.reset_selected_document();
                                ws.revision = self.next_revision();
                                live.update_nav(
                                    tab["url"].as_str(),
                                    tab["title"].as_str(),
                                    Some(false),
                                    None,
                                    None,
                                    None,
                                );
                            }
                        }
                    }
                }
            }
        }

        if matches!(action, "observe" | "run") {
            if let Some(url) = request.params["url"].as_str().filter(|u| !u.is_empty()) {
                if requested_tab.is_some() && !browser.selected.is_empty() {
                    crate::lean::navigate_tab_live(cdp, &browser.selected, url).await?;
                    browser.invalidate_panel_cache();
                } else {
                    let tab = browser.operation(cdp, "open_tab", url).await?;
                    browser.selected = field(&tab, "target_id")?.to_owned();
                    browser.save_private()?;
                    browser.reset_selected_document();
                    browser.reapply_preferred_layout().await;
                    if url != "about:blank" {
                        let sel = browser.selected.clone();
                        crate::lean::wait_for_ready(cdp, &sel).await;
                    }
                    ws.revision = self.next_revision();
                }
            }
        }
        match action {
            "tab" => {
                let op = request.params["tab_op"].as_str().unwrap_or("list");
                match op {
                    "open" => {
                        let url = request.params["url"].as_str().ok_or("invalid_params")?;
                        dispatched.store(true, Ordering::Relaxed);
                        let tab = browser.operation(cdp, "open_tab", url).await?;
                        let target_id = field(&tab, "target_id")?.to_owned();
                        browser.selected = target_id.clone();
                        browser.save_private()?;
                        browser.reset_selected_document();
                        browser.reapply_preferred_layout().await;
                        if !url.is_empty() && url != "about:blank" {
                            crate::lean::wait_for_ready(cdp, &target_id).await;
                        }
                        let (live_url, live_title, loader) = Self::tab_meta(cdp, &target_id, tab["url"].as_str().unwrap_or(url)).await;
                        if let Some(l) = loader { browser.selected_document = l; }
                        live.update_nav(Some(&live_url), Some(&live_title), Some(false), None, None, Some(&browser.selected_document));
                        ws.revision = self.next_revision();
                        Ok(json!({"profile": active_profile, "tab_handle": target_id, "url": live_url, "title": live_title}))
                    }
                    "navigate" => {
                        let url = request.params["url"].as_str().ok_or("invalid_params")?;
                        let target_id = browser.selected_target()?.to_owned();
                        dispatched.store(true, Ordering::Relaxed);
                        self.note_panel_input(workspace);
                        crate::lean::navigate_tab_live(cdp, &target_id, url).await?;
                        browser.invalidate_panel_cache();
                        let (live_url, live_title, loader) = Self::tab_meta(cdp, &target_id, url).await;
                        if let Some(l) = loader { browser.selected_document = l; }
                        live.update_nav(Some(&live_url), Some(&live_title), Some(false), None, None, Some(&browser.selected_document));
                        Ok(json!({"profile": active_profile, "tab_handle": target_id, "url": live_url, "title": live_title}))
                    }
                    "back" | "forward" | "reload" => {
                        let target_id = browser.selected_target()?.to_owned();
                        dispatched.store(true, Ordering::Relaxed);
                        self.note_panel_input(workspace);
                        let (navigated, live_url, live_title) =
                            Self::nav_history_action(cdp, &target_id, op, &request.params).await?;
                        browser.invalidate_panel_cache();
                        if let (_, _, Some(l)) = Self::tab_meta(cdp, &target_id, &live_url).await {
                            browser.selected_document = l;
                        }
                        live.update_nav(Some(&live_url), Some(&live_title), Some(false), None, None, Some(&browser.selected_document));
                        Ok(Self::nav_history_reply(Some(active_profile), &target_id, op, navigated, &live_url, &live_title))
                    }
                    "select" => {
                        let target_id = requested_tab.ok_or("invalid_params")?.to_owned();
                        browser.save_private()?;
                        browser.reapply_preferred_layout().await;
                        Ok(json!({
                            "profile": active_profile,
                            "tab_handle": target_id,
                            "binding_id": ws.binding(),
                        }))
                    }
                    "close" => {
                        let target_id = requested_tab
                            .map(str::to_owned)
                            .unwrap_or_else(|| browser.selected.clone());
                        if target_id.is_empty() || !browser.targets.contains(&target_id) {
                            return Err("target_not_owned");
                        }
                        dispatched.store(true, Ordering::Relaxed);
                        let closed = cdp
                            .call(None, "Target.closeTarget", json!({"targetId": target_id}))
                            .await?;
                        if closed["success"] != true {
                            return Err("tab_close_unconfirmed");
                        }
                        browser.targets.remove(&target_id);
                        if browser.selected == target_id {
                            browser.selected = browser.targets.first().cloned().unwrap_or_default();
                            browser.reset_selected_document();
                            browser.reapply_preferred_layout().await;
                        }
                        browser.save_private()?;
                        ws.revision = self.next_revision();
                        Ok(json!({
                            "profile": active_profile,
                            "closed": target_id,
                            "selected": if browser.selected.is_empty() { Value::Null } else { json!(browser.selected) },
                        }))
                    }
                    _ => Err("invalid_params"),
                }
            }
            "observe" => {
                let target_id = browser.selected_target()?.to_owned();
                let session = cdp.attach(&target_id).await?;
                let mut result = crate::lean::observe_live(
                    cdp,
                    &session,
                    &target_id,
                    request.params["frame"].as_str(),
                    request.params["console"] == true,
                    request.params["network"] == true,
                    live.dialog(),
                )
                .await?;
                if let Ok((frame, document)) = main_frame(cdp, &session).await {
                    if browser.selected_document != document {
                        browser.selected_document = document;
                    }
                    if request.params["screenshot"] == true || browser.viewport.is_none() {
                        if let Ok(vp) = panel::Viewport::read(cdp, &session, &frame).await {
                            browser.viewport = Some(vp.size);
                        }
                    }
                }
                let _ = cdp.detach(&session).await;
                live.update_nav(
                    result["url"].as_str(),
                    result["title"].as_str(),
                    Some(false),
                    None,
                    None,
                    Some(&browser.selected_document),
                );
                if request.params["screenshot"] == true {
                    result["selection"] = json!({
                        "browser_id": browser.id,
                        "target_id": target_id,
                        "binding_id": ws.binding(),
                    });
                }
                result["profile"] = json!(active_profile);
                Ok(result)
            }
            "run" => {
                let target_id = browser.selected_target()?.to_owned();
                Self::apply_download_dir(cdp, &request.params, browser.owned()).await?;
                let mut viewport_applied = None;
                if let Some(vp_param) = request.params.get("viewport").filter(|v| !v.is_null()) {
                    let parsed = crate::lean::parse_viewport_param(vp_param)?;
                    browser.set_panel_layout_in_place(parsed, dispatched).await?;
                    let _ = live.layout_tx.send_replace(parsed);
                    viewport_applied = Some(parsed);
                }
                let mut result = if crate::lean::has_execution(&request.params) {
                    if !Self::is_wait_only_run(&request.params) {
                        dispatched.store(true, Ordering::Relaxed);
                        self.note_panel_input(workspace);
                    }
                    let session = cdp.attach(&target_id).await?;
                    let cursor_ctx = crate::lean::CursorContext {
                        live: &live,
                        default_viewport: browser.viewport.map_or((1280, 800), |v| (v.width, v.height)),
                    };
                    let bring_to_front = browser.owned() && !browser.is_headed_private();
                    let res = crate::lean::direct_run(cdp, &session, &target_id, &request.params, Some(cursor_ctx), bring_to_front).await;
                    if let Ok((_, after_loader)) = main_frame(cdp, &session).await {
                        if after_loader != browser.selected_document {
                            browser.selected_document = after_loader;
                            browser.invalidate_panel_cache();
                        }
                    }
                    let _ = cdp.detach(&session).await;
                    res?
                } else if viewport_applied.is_some()
                    || request.params["download_dir"].as_str().is_some_and(|s| !s.is_empty())
                {
                    let mut obj = json!({"tab_handle": target_id, "ok": true});
                    if let Some(vp) = viewport_applied { obj["viewport"] = serde_json::to_value(vp).unwrap_or(Value::Null); }
                    if let Some(dir) = request.params["download_dir"].as_str().filter(|s| !s.is_empty()) { obj["download_dir"] = json!(dir); }
                    obj
                } else {
                    return Err("invalid_params");
                };
                if let Some(u) = result["url"].as_str() {
                    live.update_nav(Some(u), result["title"].as_str(), None, None, None, Some(&browser.selected_document));
                }
                result["profile"] = json!(active_profile);
                Ok(result)
            }
            _ => Err("invalid_params"),
        }
    }
}

struct ScreencastConfig {
    port: u16,
    path: String,
    expected_size: Option<panel::Size>,
    owned: bool,
    binding_id: String,
    browser_id: String,
    target_id: String,
    quality: u8,
    last_poll_ms: Arc<AtomicU64>,
    last_input_ms: Arc<AtomicU64>,
    live: Arc<WorkspaceLiveState>,
    layout_rx: watch::Receiver<Option<panel::Size>>,
    workspace_arc: Option<Arc<Mutex<Workspace>>>,
    tx: watch::Sender<ScreencastWatch>,
    stop: watch::Receiver<bool>,
}

const DEFAULT_PANEL_SIZE: panel::Size = panel::Size { width: 1280, height: 800, dpr: 1.0, mobile: false };

impl ScreencastConfig {
    fn publish_frame(&self, sequence: u64, width: u64, height: u64, bytes: Vec<u8>) {
        let _ = self.tx.send(Some(Ok(Arc::new(ScreencastFrame {
            sequence, binding_id: self.binding_id.clone(), browser_id: self.browser_id.clone(),
            target_id: self.target_id.clone(), width, height, pixels: jpeg_size(&bytes), bytes,
        }))));
    }

    fn publish_jpeg(&self, data: Option<&str>, max_bytes: usize, size: panel::Size, sequence: &mut u64) -> bool {
        let Some(bytes) = decode_valid_jpeg(data, max_bytes) else { return false; };
        *sequence += 1;
        self.publish_frame(*sequence, size.width, size.height, bytes);
        true
    }

    async fn apply_layout_change(&mut self, cdp: &mut Cdp, session: &str, frame_id: &str, viewport: &mut panel::Viewport) {
        let requested = *self.layout_rx.borrow_and_update();
        if let Some(new_size) = requested {
            viewport.size = new_size;
        } else if let Ok(vp) = panel::Viewport::read(cdp, session, frame_id).await {
            *viewport = vp;
        }
    }
}

pub(crate) fn screencast_dimensions(size: &panel::Size) -> (u64, u64) {
    let w = (size.width as f64).max(2.0);
    let h = (size.height as f64).max(2.0);
    let dpr = if size.dpr.is_finite() { size.dpr } else { 1.0 };
    let scale = dpr.clamp(1.0, 2.0).min(3840.0 / w).min(2160.0 / h);
    let max_w = ((w * scale).round() as u64).clamp(2, 3840);
    let max_h = ((h * scale).round() as u64).clamp(2, 2160);
    ((max_w & !1).max(2), (max_h & !1).max(2))
}

async fn start_screencast_for_size(
    cdp: &mut Cdp,
    session: &str,
    stream_quality: u8,
    size: &panel::Size,
) -> Result<()> {
    let (max_w, max_h) = screencast_dimensions(size);
    cdp.call(
        Some(session),
        "Page.startScreencast",
        json!({
            "format": "jpeg",
            "quality": stream_quality,
            "maxWidth": max_w,
            "maxHeight": max_h,
            "everyNthFrame": 1
        }),
    )
    .await?;
    Ok(())
}

async fn capture_preview_over(
    cdp: &mut Cdp,
    target_id: &str,
    format: ImageFormat,
    quality: u8,
    max_width: u64,
    maximum: usize,
    full_page: bool,
    clip: Option<ScreenshotClip>,
) -> Result<(u64, u64, &'static str, Vec<u8>)> {
    let session = cdp.attach(target_id).await?;
    let captured = async {
        let (frame_id, _loader) = main_frame(cdp, &session).await?;
        let viewport = panel::Viewport::read(cdp, &session, &frame_id).await?;
        let panel::Size {
            mut width,
            mut height,
            ..
        } = viewport.size;
        let (format, content_type) = match format {
            ImageFormat::Jpeg => ("jpeg", "image/jpeg"),
            ImageFormat::Png => ("png", "image/png"),
        };
        let mut params = json!({"format": format, "captureBeyondViewport": false});
        if format == "jpeg" {
            params["quality"] = json!(quality);
        }
        if full_page || clip.is_some() || (max_width > 0 && max_width < width) {
            let metrics = cdp.command(Some(&session), "Page.getLayoutMetrics")
                .await?;
            let vp = &metrics["cssVisualViewport"];
            let mut x = vp["pageX"]
                .as_f64()
                .ok_or("preview_geometry_unavailable")?;
            let mut y = vp["pageY"]
                .as_f64()
                .ok_or("preview_geometry_unavailable")?;
            if full_page {
                let content = &metrics["cssContentSize"];
                x = 0.0;
                y = 0.0;
                width = content["width"]
                    .as_f64()
                    .map(|v| v.round() as u64)
                    .or_else(|| content["width"].as_u64())
                    .ok_or("preview_geometry_unavailable")?;
                height = content["height"]
                    .as_f64()
                    .map(|v| v.round() as u64)
                    .or_else(|| content["height"].as_u64())
                    .ok_or("preview_geometry_unavailable")?;
                params["captureBeyondViewport"] = json!(true);
            } else if let Some(clip) = clip {
                if !clip.x.is_finite()
                    || !clip.y.is_finite()
                    || !clip.width.is_finite()
                    || !clip.height.is_finite()
                    || clip.x < 0.0
                    || clip.y < 0.0
                    || clip.width < 1.0
                    || clip.height < 1.0
                    || clip.x + clip.width > (width as f64) + 1.0
                    || clip.y + clip.height > (height as f64) + 1.0
                {
                    return Err("invalid_screenshot_clip");
                }
                x += clip.x;
                y += clip.y;
                width = clip.width.round().max(1.0) as u64;
                height = clip.height.round().max(1.0) as u64;
            }
            if width == 0 || height == 0 || width > 32_768 || height > 32_768 {
                return Err("screenshot_dimensions_too_large");
            }
            let max_width = if max_width == 0 { 4096 } else { max_width };
            let scale = (max_width as f64 / width as f64)
                .min(4096.0 / height as f64)
                .min(1.0);
            params["clip"] =
                json!({"x": x, "y": y, "width": width, "height": height, "scale": scale});
            width = ((width as f64 * scale).round() as u64).max(1);
            height = ((height as f64 * scale).round() as u64).max(1);
        }
        let frame = cdp
            .call(Some(&session), "Page.captureScreenshot", params)
            .await?;
        let encoded = field(&frame, "data")?;
        if encoded.len() > maximum.div_ceil(3) * 4 {
            return Err("preview_too_large");
        }
        let bytes = data_encoding::BASE64
            .decode(encoded.as_bytes())
            .map_err(|_| "invalid_preview")?;
        let valid = if format == "jpeg" {
            bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9])
        } else {
            bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.ends_with(b"IEND\xae\x42\x60\x82")
        };
        if bytes.len() > maximum || !valid {
            return Err("invalid_preview");
        }
        Ok((width, height, content_type, bytes))
    }
    .await;
    let _ = cdp.detach(&session).await;
    captured
}

fn update_workspace_document_nonblocking(
    workspace_arc: &Option<Arc<Mutex<Workspace>>>,
    target_id: &str,
    loader: &str,
) {
    if loader.is_empty() {
        return;
    }
    if let Some(arc) = workspace_arc {
        if let Ok(mut ws) = arc.try_lock() {
            let active = ws.active.clone();
            if let Some(b) = ws.profiles.get_mut(&active) {
                if b.selected == target_id && b.selected_document != loader {
                    b.selected_document = loader.to_owned();
                    if let Some(pt) = b.panel_transport.as_mut() {
                        pt.invalidate_cache();
                    }
                    if let Some(shared) = b.shared_panel_session.as_mut() {
                        shared.invalidate_cache();
                    }
                }
            }
        }
    }
}

fn apply_nav_history_reply(live: &WorkspaceLiveState, result: &Value) {
    let idx = result["currentIndex"].as_i64().unwrap_or(0);
    let entries = result["entries"].as_array();
    let len = entries.map_or(0, Vec::len) as i64;
    let can_back = idx > 0;
    let can_forward = idx >= 0 && idx + 1 < len;
    let (url, title) = entries
        .and_then(|arr| (idx >= 0).then(|| arr.get(idx as usize)).flatten())
        .map(|e| (e["url"].as_str(), e["title"].as_str()))
        .unwrap_or((None, None));
    live.update_nav(url, title, None, Some(can_back), Some(can_forward), None);
}

async fn run_screencast(mut cfg: ScreencastConfig) {
    let result = run_screencast_inner(&mut cfg).await;
    if let Err(code) = result {
        if !*cfg.stop.borrow() {
            let _ = cfg.tx.send(Some(Err(code)));
        }
    }
}

async fn run_external_screencast_loop(cfg: &mut ScreencastConfig) -> Result<()> {
    let workspace_arc = cfg.workspace_arc.as_ref().ok_or("browser_not_launched")?.clone();
    let max_bytes = protocol::limit("frame_bytes");
    let stream_quality = cfg.quality.max(85);
    let mut sequence: u64 = 0;
    let mut nav_tick: u64 = 0;
    let mut last_capture_ms: u64 = 0;
    // Fast 40ms tick with adaptive capture cadence: ~12 FPS while user is interacting,
    // ~4 FPS when idle, and never contends with active user input.
    let mut interval = tokio::time::interval(Duration::from_millis(40));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = cfg.stop.changed() => {
                if *cfg.stop.borrow() { break; }
            }
            Ok(()) = cfg.layout_rx.changed() => {
                last_capture_ms = 0;
            }
            _ = interval.tick() => {
                let now = protocol::now_ms();
                if now.saturating_sub(cfg.last_poll_ms.load(Ordering::Relaxed)) > 5000 {
                    break;
                }
                let input_age = now.saturating_sub(cfg.last_input_ms.load(Ordering::Relaxed));
                // Give user input priority: avoid grabbing the workspace lock during a click burst.
                if sequence > 0 && input_age < 20 {
                    continue;
                }
                let target_interval_ms = if input_age < 1500 { 45 } else { 250 };
                if sequence > 0 && now.saturating_sub(last_capture_ms) < target_interval_ms {
                    continue;
                }
                let Ok(mut ws) = workspace_arc.try_lock() else {
                    continue;
                };
                let frame_data = {
                    let binding_ok = ws.binding() == cfg.binding_id;
                    let browser = ws.selected_mut().ok_or("browser_not_launched")?;
                    Browsers::verify_preview_target(browser, binding_ok, &cfg.browser_id, &cfg.target_id, true)?;
                    let mut cdp = browser.take_cdp().await?;
                    let mut state = match browser.shared_panel_session.take() {
                        Some(s) if s.target_id == cfg.target_id => s,
                        stale => {
                            if let Some(old) = stale {
                                let _ = cdp.detach(&old.session).await;
                            }
                            match cdp.attach(&cfg.target_id).await {
                                Ok(session) => PanelSessionState::new(cfg.target_id.clone(), session),
                                Err(err) => {
                                    if !matches!(err, "cdp_disconnected") {
                                        browser.return_cdp(cdp);
                                    }
                                    return Err(err);
                                }
                            }
                        }
                    };
                    let res = async {
                        // Reuse the cached viewport on the shared session instead of
                        // calling Page.getFrameTree + createIsolatedWorld on every frame.
                        let vp = if let Some(cached) = state.cached_viewport {
                            cached.size
                        } else if let Ok((fid, loader)) = main_frame(&mut cdp, &state.session).await {
                            state.cached_frame_id = Some(fid.clone());
                            if !loader.is_empty() {
                                cfg.live.update_nav(None, None, None, None, None, Some(&loader));
                                state.document_id = loader.clone();
                                if browser.selected_document != loader {
                                    browser.selected_document = loader;
                                }
                            }
                            if let Ok(vp) = panel::Viewport::read(&mut cdp, &state.session, &fid).await {
                                state.context_id = Some(vp.context());
                                state.cached_viewport = Some(vp);
                                state.last_viewport_ms = protocol::now_ms();
                                browser.viewport = Some(vp.size);
                                vp.size
                            } else {
                                browser.viewport.or(cfg.expected_size).unwrap_or(DEFAULT_PANEL_SIZE)
                            }
                        } else {
                            browser.viewport.or(cfg.expected_size).unwrap_or(DEFAULT_PANEL_SIZE)
                        };
                        if nav_tick.is_multiple_of(12) {
                            if let Ok(hist) = cdp.command(Some(&state.session), "Page.getNavigationHistory").await {
                                apply_nav_history_reply(&cfg.live, &hist);
                            }
                        }
                        nav_tick += 1;
                        let shot = cdp.call(
                            Some(&state.session),
                            "Page.captureScreenshot",
                            json!({"format": "jpeg", "quality": stream_quality, "captureBeyondViewport": false}),
                        ).await?;
                        Ok::<_, &'static str>((vp, shot))
                    }
                    .await;
                    if !matches!(res, Err("cdp_disconnected")) {
                        if !matches!(res, Err("cdp_command_failed")) {
                            browser.shared_panel_session = Some(state);
                        }
                        browser.return_cdp(cdp);
                    }
                    res?
                };
                drop(ws);
                last_capture_ms = protocol::now_ms();
                cfg.publish_jpeg(frame_data.1["data"].as_str(), max_bytes, frame_data.0, &mut sequence);
            }
        }
    }
    // Restore the external tab to native window metrics once no viewer is streaming this binding.
    let mut ws = workspace_arc.lock().await;
    if ws.binding() == cfg.binding_id {
        if let Some(b) = ws.selected_mut().filter(|b| b.selected == cfg.target_id) {
            b.clear_external_panel_layout(true, None).await;
        }
    }
    Ok(())
}

async fn run_screencast_inner(cfg: &mut ScreencastConfig) -> Result<()> {
    if !cfg.owned && cfg.workspace_arc.is_some() {
        return run_external_screencast_loop(cfg).await;
    }
    let mut cdp = Cdp::connect(cfg.port, &cfg.path).await?;
    let session = cdp.attach(&cfg.target_id).await?;
    let (mut frame_id, initial_loader) = main_frame(&mut cdp, &session).await?;
    cfg.live
        .update_nav(None, None, None, None, None, Some(&initial_loader));
    update_workspace_document_nonblocking(&cfg.workspace_arc, &cfg.target_id, &initial_loader);
    let mut viewport = match panel::Viewport::read(&mut cdp, &session, &frame_id).await {
        Ok(vp) => vp,
        Err(_) => {
            let size = cfg.expected_size.unwrap_or(DEFAULT_PANEL_SIZE);
            panel::Viewport::read(&mut cdp, &session, &frame_id)
                .await
                .unwrap_or_else(|_| panel::Viewport::from_size_for_stream(size))
        }
    };
    if let Some(expected) = cfg.expected_size {
        if viewport.size.dpr <= 1.0 && expected.dpr > 1.0 {
            viewport.size.dpr = expected.dpr;
        }
    }
    let _ = cdp.command(Some(&session), "Page.enable").await;
    if let Ok(hist) = cdp.command(Some(&session), "Page.getNavigationHistory")
        .await
    {
        apply_nav_history_reply(&cfg.live, &hist);
    }
    let stream_quality = cfg.quality.max(85);
    let sharp_quality = cfg.quality.max(92);
    let screencast_ok = start_screencast_for_size(&mut cdp, &session, stream_quality, &viewport.size)
        .await
        .is_ok();
    let max_bytes = protocol::limit("frame_bytes");
    let mut sequence: u64 = 0;
    let mut got_first = false;
    if !screencast_ok {
        let mut interval = tokio::time::interval(Duration::from_millis(33));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cfg.stop.changed() => {
                    if *cfg.stop.borrow() { break; }
                }
                Ok(()) = cfg.layout_rx.changed() => {
                    cfg.apply_layout_change(&mut cdp, &session, &frame_id, &mut viewport).await;
                }
                _ = interval.tick() => {
                    if protocol::now_ms().saturating_sub(cfg.last_poll_ms.load(Ordering::Relaxed)) > 5000 {
                        break;
                    }
                    if let Ok((fid, loader)) = main_frame(&mut cdp, &session).await {
                        frame_id = fid;
                        cfg.live.update_nav(None, None, None, None, None, Some(&loader));
                        update_workspace_document_nonblocking(&cfg.workspace_arc, &cfg.target_id, &loader);
                    }
                    let shot = cdp.call(Some(&session), "Page.captureScreenshot", json!({"format": "jpeg", "quality": cfg.quality, "captureBeyondViewport": false})).await?;
                    cfg.publish_jpeg(shot["data"].as_str(), max_bytes, viewport.size, &mut sequence);
                }
            }
        }
        return Ok(());
    }

    let initial_fallback = tokio::time::sleep(Duration::from_millis(45));
    tokio::pin!(initial_fallback);
    let mut initial_capture_id: Option<u64> = None;
    let mut sharp_capture_id: Option<u64> = None;
    let mut nav_history_id: Option<u64> = None;
    let mut last_sharp_frame: u64 = 0;
    let mut last_frame_ms: u64 = 0;
    let mut initial_meta: Option<(f64, f64)> = None;
    let mut idle_tick = tokio::time::interval(Duration::from_millis(1000));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut settle_tick = tokio::time::interval(Duration::from_millis(100));
    settle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = cfg.stop.changed() => {
                if *cfg.stop.borrow() { break; }
            }
            Ok(()) = cfg.layout_rx.changed() => {
                cfg.apply_layout_change(&mut cdp, &session, &frame_id, &mut viewport).await;
                initial_meta = None;
                let _ = start_screencast_for_size(&mut cdp, &session, stream_quality, &viewport.size).await;
            }
            _ = idle_tick.tick() => {
                if protocol::now_ms().saturating_sub(cfg.last_poll_ms.load(Ordering::Relaxed)) > 5000 {
                    break;
                }
            }
            _ = settle_tick.tick() => {
                if got_first && sharp_capture_id.is_none() {
                    let activity_ms = last_frame_ms.max(cfg.last_input_ms.load(Ordering::Relaxed));
                    let now = protocol::now_ms();
                    if activity_ms > last_sharp_frame && now.saturating_sub(activity_ms) >= 220 {
                        if let Ok(id) = cdp.send_call(
                            Some(&session),
                            "Page.captureScreenshot",
                            json!({"format": "jpeg", "quality": sharp_quality, "captureBeyondViewport": false}),
                        ).await {
                            sharp_capture_id = Some(id);
                            last_sharp_frame = activity_ms;
                        }
                    }
                }
            }
            _ = &mut initial_fallback, if !got_first && initial_capture_id.is_none() => {
                if let Ok(id) = cdp.send_call(Some(&session), "Page.captureScreenshot", json!({"format": "jpeg", "quality": cfg.quality, "captureBeyondViewport": false})).await {
                    initial_capture_id = Some(id);
                }
            }
            event = cdp.next_event() => {
                let event = event?;
                if event["sessionId"].as_str() == Some(session.as_str()) {
                    match event["method"].as_str() {
                        Some("Page.screencastFrame") => {
                            let sid = event["params"]["sessionId"].clone();
                            let _ = cdp.send_call(Some(&session), "Page.screencastFrameAck", json!({"sessionId": sid})).await;
                            let meta = &event["params"]["metadata"];
                            if let (Some(dw), Some(dh)) = (meta["deviceWidth"].as_f64(), meta["deviceHeight"].as_f64()) {
                                if dw > 0.0 && dh > 0.0 {
                                    match initial_meta {
                                        None => initial_meta = Some((dw, dh)),
                                        Some((iw, ih)) if (dw - iw).abs() > 1.0 || (dh - ih).abs() > 1.0 => {
                                            if let Ok(current) = panel::Viewport::read(&mut cdp, &session, &frame_id).await {
                                                viewport.size = current.size;
                                            } else {
                                                viewport.size.width = (dw.round() as u64).clamp(1, 3840);
                                                viewport.size.height = (dh.round() as u64).clamp(1, 2400);
                                            }
                                            initial_meta = Some((dw, dh));
                                            let _ = start_screencast_for_size(&mut cdp, &session, stream_quality, &viewport.size).await;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            if cfg.publish_jpeg(event["params"]["data"].as_str(), max_bytes, viewport.size, &mut sequence) {
                                got_first = true;
                                last_frame_ms = protocol::now_ms();
                            }
                        }
                        Some("Page.frameNavigated") if event["params"]["frame"]["parentId"].is_null() => {
                            let frame_obj = &event["params"]["frame"];
                            if let Some(fid) = frame_obj["id"].as_str().filter(|s| !s.is_empty()) {
                                frame_id = fid.to_owned();
                            }
                            let loader = frame_obj["loaderId"].as_str().unwrap_or("");
                            let url = frame_obj["url"].as_str();
                            cfg.live.update_nav(url, None, None, None, None, Some(loader));
                            update_workspace_document_nonblocking(&cfg.workspace_arc, &cfg.target_id, loader);
                            if let Ok(id) = cdp.send_call(Some(&session), "Page.getNavigationHistory", json!({})).await {
                                nav_history_id = Some(id);
                            }
                        }
                        Some("Page.navigatedWithinDocument") => {
                            if event["params"]["frameId"].as_str() == Some(frame_id.as_str()) {
                                let url = event["params"]["url"].as_str();
                                cfg.live.update_nav(url, None, None, None, None, None);
                                if let Ok(id) = cdp.send_call(Some(&session), "Page.getNavigationHistory", json!({})).await {
                                    nav_history_id = Some(id);
                                }
                            }
                        }
                        Some("Page.frameStartedLoading") => {
                            if event["params"]["frameId"].as_str() == Some(frame_id.as_str()) {
                                cfg.live.update_nav(None, None, Some(true), None, None, None);
                            }
                        }
                        Some("Page.frameStoppedLoading") => {
                            if event["params"]["frameId"].as_str() == Some(frame_id.as_str()) {
                                cfg.live.update_nav(None, None, Some(false), None, None, None);
                                if let Ok(id) = cdp.send_call(Some(&session), "Page.getNavigationHistory", json!({})).await {
                                    nav_history_id = Some(id);
                                }
                                if sharp_capture_id.is_none() {
                                    if let Ok(id) = cdp.send_call(
                                        Some(&session),
                                        "Page.captureScreenshot",
                                        json!({"format": "jpeg", "quality": sharp_quality, "captureBeyondViewport": false}),
                                    ).await {
                                        sharp_capture_id = Some(id);
                                        last_sharp_frame = last_frame_ms.max(cfg.last_input_ms.load(Ordering::Relaxed));
                                    }
                                }
                            }
                        }
                        Some("Page.javascriptDialogOpening") => {
                            cfg.live.set_dialog(Some(event["params"].clone()));
                        }
                        Some("Page.javascriptDialogClosed") => {
                            cfg.live.set_dialog(None);
                        }
                        Some("Inspector.detached") => {
                            return Err("browser_binding_changed");
                        }
                        _ => {}
                    }
                }
                let event_id = event["id"].as_u64();
                if nav_history_id.is_some() && event_id == nav_history_id {
                    nav_history_id = None;
                    if let Some(res) = event.get("result") {
                        apply_nav_history_reply(&cfg.live, res);
                    }
                } else if initial_capture_id.is_some() && event_id == initial_capture_id {
                    initial_capture_id = None;
                    if !got_first && cfg.publish_jpeg(event["result"]["data"].as_str(), max_bytes, viewport.size, &mut sequence) {
                        got_first = true;
                        last_frame_ms = protocol::now_ms();
                    }
                } else if sharp_capture_id.is_some() && event_id == sharp_capture_id {
                    sharp_capture_id = None;
                    if cfg.publish_jpeg(event["result"]["data"].as_str(), max_bytes, viewport.size, &mut sequence) {
                        got_first = true;
                        last_sharp_frame = last_frame_ms.max(cfg.last_input_ms.load(Ordering::Relaxed));
                    }
                }
            }
        }
    }
    let _ = tokio::time::timeout(
        Duration::from_millis(200),
        cdp.command(Some(&session), "Page.stopScreencast"),
    )
    .await;
    Ok(())
}

pub(crate) fn cdp_method_allowed(method: &str) -> bool {
    if let Some(rest) = method.strip_prefix("DOM.") {
        return !rest.is_empty() && rest != "setFileInputFiles";
    }
    if let Some(rest) = method.strip_prefix("Input.") {
        return !rest.is_empty();
    }
    if let Some(rest) = method.strip_prefix("Accessibility.") {
        return !rest.is_empty();
    }
    if let Some(rest) = method.strip_prefix("Runtime.") {
        return matches!(
            rest,
            "evaluate"
                | "callFunctionOn"
                | "getProperties"
                | "releaseObject"
                | "releaseObjectGroup"
                | "enable"
                | "disable"
                | "discardConsoleEntries"
        );
    }
    if let Some(rest) = method.strip_prefix("Page.") {
        return matches!(
            rest,
            "navigate"
                | "reload"
                | "stopLoading"
                | "getFrameTree"
                | "getNavigationHistory"
                | "navigateToHistoryEntry"
                | "getLayoutMetrics"
                | "captureScreenshot"
                | "bringToFront"
                | "enable"
                | "setLifecycleEventsEnabled"
                | "handleJavaScriptDialog"
        );
    }
    if let Some(rest) = method.strip_prefix("Emulation.") {
        return matches!(
            rest,
            "setDeviceMetricsOverride"
                | "clearDeviceMetricsOverride"
                | "setTouchEmulationEnabled"
                | "setEmulatedMedia"
                | "setScrollbarsHidden"
                | "setFocusEmulationEnabled"
                | "setPageScaleFactor"
                | "setDefaultBackgroundColorOverride"
                | "setUserAgentOverride"
        );
    }
    false
}

/// Whether a tab that lost its panel override should get the preferred size again.
fn layout_to_reapply(
    has_tab: bool,
    current: Option<panel::Size>,
    preferred: Option<panel::Size>,
) -> Option<panel::Size> {
    match (has_tab, current, preferred) {
        (true, None, Some(preferred)) => Some(preferred),
        _ => None,
    }
}

/// Emulation.setDeviceMetricsOverride parameters for a panel size. A mobile
/// size also reports a screen orientation that matches its shape.
fn device_metrics_params(size: &panel::Size) -> Value {
    let mut params = json!({
        "width": size.width,
        "height": size.height,
        "deviceScaleFactor": size.dpr.clamp(1.0, 3.0),
        "mobile": size.mobile,
    });
    if size.mobile {
        params["screenOrientation"] = if size.height >= size.width {
            json!({"type": "portraitPrimary", "angle": 0})
        } else {
            json!({"type": "landscapePrimary", "angle": 90})
        };
    }
    params
}

/// The same metrics without the mobile viewport. Pages that lack a mobile
/// viewport meta otherwise lay out at 980 CSS px and zoom out, which the
/// preview and input paths (scale 1, window = panel size) cannot follow.
fn desktop_fallback_params(size: &panel::Size) -> Value {
    let mut params = device_metrics_params(size);
    params["mobile"] = json!(false);
    params
}

/// Whether a mobile layout produced a page the panel cannot drive: zoomed
/// out, or with a window wider than the requested size.
fn mobile_layout_needs_fallback(requested: &panel::Size, current: &panel::Size, scale: f64) -> bool {
    requested.mobile && ((scale - 1.0).abs() > 0.01 || current.width != requested.width)
}

/// Emulation.setTouchEmulationEnabled parameters.
fn touch_emulation_params(enabled: bool) -> Value {
    json!({"enabled": enabled, "maxTouchPoints": if enabled { 5 } else { 1 }})
}

/// Pixel size of a baseline or progressive JPEG.
fn jpeg_size(bytes: &[u8]) -> Option<(u64, u64)> {
    let mut offset = 2;
    while offset + 9 < bytes.len() {
        if bytes[offset] != 0xff {
            return None;
        }
        let marker = bytes[offset + 1];
        let length = u16::from_be_bytes([bytes[offset + 2], bytes[offset + 3]]) as usize;
        if matches!(marker, 0xc0..=0xc3) {
            let height = u16::from_be_bytes([bytes[offset + 5], bytes[offset + 6]]);
            let width = u16::from_be_bytes([bytes[offset + 7], bytes[offset + 8]]);
            return Some((width as u64, height as u64));
        }
        offset += 2 + length;
    }
    None
}

fn decode_valid_jpeg(encoded: Option<&str>, max_bytes: usize) -> Option<Vec<u8>> {
    let encoded = encoded?;
    if encoded.len() > max_bytes.div_ceil(3) * 4 {
        return None;
    }
    let bytes = data_encoding::BASE64.decode(encoded.as_bytes()).ok()?;
    if bytes.len() <= max_bytes && bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]) {
        Some(bytes)
    } else {
        None
    }
}

struct PanelSessionState {
    target_id: String,
    session: String,
    document_id: String,
    context_id: Option<u64>,
    cached_frame_id: Option<String>,
    cached_viewport: Option<panel::Viewport>,
    page_enabled: bool,
    chooser_intercept_enabled: bool,
    last_cursor_sample_ms: u64,
    last_viewport_ms: u64,
    wheel_dom_until_ms: u64,
    file_chooser: Option<PanelFileChooser>,
    layout_size: Option<panel::Size>,
}

impl PanelSessionState {
    fn new(target_id: String, session: String) -> Self {
        Self {
            target_id,
            session,
            document_id: String::new(),
            context_id: None,
            cached_frame_id: None,
            cached_viewport: None,
            page_enabled: false,
            chooser_intercept_enabled: false,
            last_cursor_sample_ms: 0,
            last_viewport_ms: 0,
            wheel_dom_until_ms: 0,
            file_chooser: None,
            layout_size: None,
        }
    }

    fn invalidate_cache(&mut self) {
        self.cached_frame_id = None;
        self.cached_viewport = None;
        self.context_id = None;
    }
}

struct PanelTransport {
    cdp: Cdp,
    state: PanelSessionState,
}

impl Deref for PanelTransport {
    type Target = PanelSessionState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl DerefMut for PanelTransport {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

impl PanelTransport {
    fn new(cdp: Cdp, target_id: String, session: String) -> Self {
        Self {
            cdp,
            state: PanelSessionState::new(target_id, session),
        }
    }

    fn update_document(&mut self, selected_document: &mut String) {
        if let Some((frame, loader)) = self.cdp.take_main_frame_navigated() {
            self.state.cached_frame_id = Some(frame);
            if self.state.document_id != loader {
                self.state.document_id = loader.clone();
                self.state.file_chooser = None;
                self.state.context_id = None;
                self.state.cached_viewport = None;
                *selected_document = loader;
            }
        }
    }
}

struct PanelFileChooser {
    id: String,
    node: u64,
    grant: String,
    multiple: bool,
}

struct Browser {
    id: String,
    process: Option<OwnedChromium>,
    private: Option<(PrivateProfile, PrivateSession)>,
    private_restore: Option<PrivateRestore>,
    machine: bool,
    online: bool,
    port: u16,
    path: String,
    transport: Option<Cdp>,
    panel_transport: Option<PanelTransport>,
    shared_panel_session: Option<PanelSessionState>,
    targets: BTreeSet<String>,
    selected: String,
    selected_document: String,
    viewport: Option<panel::Size>,
    layout: Option<panel::Layout>,
    /// The panel size the viewer last asked for. A new or switched tab starts
    /// without an override, so the same size is applied to it again.
    preferred_layout: Option<panel::Size>,
    saved_personal_tabs: Option<crate::state::PersonalTabs>,
    needs_personal_tab_selection: bool,
    /// Tabs whose last read failed or timed out, so later reads skip them for a while.
    unreadable: HashMap<String, Instant>,
    last_used: Instant,
}

impl Browser {
    async fn research_page(&mut self, input: &research::ReadPage, remaining: Duration) -> Result<Value> {
        let cdp = self.transport.as_mut().ok_or("cdp_unavailable")?;
        tokio::time::timeout(remaining, async {
        let target = cdp
            .call(None, "Target.createTarget", json!({"url": "about:blank", "background": true}))
            .await?;
        let session = cdp.attach(field(&target, "targetId")?).await?;
        let navigation = cdp
            .call(Some(&session), "Page.navigate", json!({"url": input.url}))
            .await?;
        if navigation.get("errorText").is_some() || navigation["isDownload"] == true {
            return Err("research_source_unavailable");
        }
        let mut loader = navigation["loaderId"].as_str().unwrap_or("").to_owned();
        loop {
            let tree = cdp.command(Some(&session), "Page.getFrameTree")
                .await?;
            let frame = &tree["frameTree"]["frame"];
            if let Some(current) = frame["loaderId"].as_str() {
                loader = current.to_owned();
            }
            if !loader.is_empty() {
                let world = match cdp
                    .call(
                        Some(&session),
                        "Page.createIsolatedWorld",
                        json!({"frameId": field(frame, "id")?, "worldName": "kageha-research"}),
                    )
                    .await {
                        Ok(world) => world,
                        Err("cdp_command_failed") => { tokio::time::sleep(Duration::from_millis(25)).await; continue; }
                        Err(error) => return Err(error),
                    };
                let value = match cdp.call(Some(&session), "Runtime.evaluate", json!({
                    "contextId": world["executionContextId"], "returnByValue": true,
                    "expression": r#"document.readyState === 'complete' && ({
                        url: location.href, title: document.title.slice(0, 200),
                        status: performance.getEntriesByType('navigation')[0]?.responseStatus ?? 0,
                        type: document.contentType, text: Array.from((document.body?.innerText ?? '').slice(0, SOURCE_LIMIT * 2)).slice(0, SOURCE_LIMIT).join(''),
                        links: Array.from(document.querySelectorAll('a[href]')).filter(a =>
                            /^https?:/.test(a.href) && a.innerText.trim() && a.checkVisibility()).slice(0, 60)
                            .map(a => ({title:a.innerText.trim().slice(0, 180),url:a.href.slice(0, 2048)}))
                    })"#.replace("SOURCE_LIMIT", &(if input.retain_text { research::MAX_SOURCE_CHARS + 1 } else { 17000 }).to_string()),
                })).await {
                    Ok(value) => value,
                    Err("cdp_command_failed") => { tokio::time::sleep(Duration::from_millis(25)).await; continue; }
                    Err(error) => return Err(error),
                };
                let page = &value["result"]["value"];
                if page["status"].as_u64().is_some_and(|status| status >= 400) {
                    return Err("research_source_unavailable");
                }
                if page["text"].as_str().is_some_and(|text| !text.trim().is_empty()) {
                    let mut result = research::page(
                        "chromium",
                        field(page, "url")?,
                        page["status"].as_u64().unwrap_or(0),
                        field(page, "type")?,
                        "text",
                        page["title"].as_str().unwrap_or(""),
                        page["text"].as_str().unwrap_or(""),
                        input.max_chars,
                    )?;
                    result["links"] = page["links"].clone();
                    research::retain_text(&mut result, page["text"].as_str().unwrap_or(""), input.retain_text);
                    return Ok(result);
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        }).await.unwrap_or(Err("research_unreadable"))
    }

    async fn launch(executable: &Path, root: &Path) -> Result<Self> {
        let mut process = OwnedChromium::spawn(executable, root).await?;
        let discovery = process.profile.join("DevToolsActivePort");
        let (port, path) = loop {
            if !process.alive()? {
                return Err("browser_launch_failed");
            }
            if let Ok(file) = tokio::fs::File::open(&discovery).await {
                let mut data = String::new();
                file.take(512)
                    .read_to_string(&mut data)
                    .await
                    .map_err(|_| "cdp_invalid_endpoint")?;
                if let Some(endpoint) = endpoint(&data) {
                    break endpoint;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let mut transport = Cdp::connect(port, &path).await?;
        transport.command(None, "Browser.getVersion")
            .await?;
        transport
            .call(
                None,
                "Browser.setDownloadBehavior",
                json!({"behavior": "deny"}),
            )
            .await?;
        Ok(Self::new(Some(process), port, path, transport))
    }

    fn new(
        process: Option<OwnedChromium>,
        port: u16,
        path: String,
        transport: Cdp,
    ) -> Self {
        Self {
            id: Uuid::new_v4().simple().to_string(),
            process,
            private: None,
            private_restore: None,
            machine: false,
            online: true,
            port,
            path,
            transport: Some(transport),
            panel_transport: None,
            shared_panel_session: None,
            targets: BTreeSet::new(),
            selected: String::new(),
            selected_document: String::new(),
            viewport: None,
            layout: None,
            preferred_layout: None,
            saved_personal_tabs: None,
            needs_personal_tab_selection: false,
            unreadable: HashMap::new(),
            last_used: Instant::now(),
        }
    }

    async fn private(profile: PrivateProfile, executable: Option<&Path>) -> Result<Option<Self>> {
        let saved = profile.load().map_err(|_| "browser_profile_state_unavailable")?;
        let restore = profile.restore().map_err(|_| "browser_profile_state_unavailable")?;
        let running = profile.running().map_err(|_| "browser_profile_state_unavailable")?;
        if executable.is_none() && (!running || !saved.as_ref().is_some_and(|session| session.active)) {
            return Ok(None);
        }
        let mut keeper = match (running, executable) {
            (false, Some(executable)) => Some(profile.launch_keeper(executable).map_err(|_| "browser_launch_failed")?),
            _ => None,
        };
        let (port, path, mut transport) = loop {
            if let Some(child) = &mut keeper {
                if child.try_wait().map_err(|_| "browser_process_error")?.is_some() {
                    return Err("browser_launch_failed");
                }
            }
            if profile.running().map_err(|_| "browser_profile_state_unavailable")? {
                if let Some((port, path)) = profile.endpoint().ok().as_deref().and_then(endpoint) {
                    if let Ok(transport) = Cdp::connect(port, &path).await {
                        break (port, path, transport);
                    }
                }
            } else if keeper.is_none() {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        transport.call(None, "Browser.setDownloadBehavior", json!({"behavior":"deny"})).await?;
        let mut browser = Self::new(None, port, path, transport);
        let mut current = PrivateSession {
            browser_id: browser.id.clone(),
            debugger_path: browser.path.clone(),
            targets: Vec::new(),
            selected: String::new(),
            active: true,
        };
        if let Some(saved) = saved.filter(|saved| saved.debugger_path == browser.path && saved.targets.len() <= MAX_TABS) {
            browser.id = saved.browser_id.clone();
            browser.targets.extend(saved.targets.iter().cloned());
            browser.selected = saved.selected.clone();
            current = saved;
        } else {
            profile.save(&current).map_err(|_| "browser_profile_state_unavailable")?;
        }
        browser.private_restore = restore.filter(|state| state.debugger_path != browser.path);
        browser.private = Some((profile, current));
        browser.set_private_active(true)?;
        if executable.is_some() && browser.private_restore.is_some() {
            // Await tab discovery on the explicit reopen. The durable marker
            // still survives a crash, slow restore, or browser redirect.
            let _ = tokio::time::timeout(Duration::from_millis(1500), async {
                let mut cdp = browser.connect().await?;
                while browser.private_restore.is_some() {
                    browser.refresh(&mut cdp).await?;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Ok::<_, &'static str>(())
            }).await;
        }
        Ok(Some(browser))
    }

    fn note_private_use(&self, workspace: &str) -> Result<()> {
        if let Some((profile, _)) = &self.private {
            profile.note_use(workspace, protocol::now_ms()).map_err(|_| "browser_profile_state_unavailable")?;
        }
        Ok(())
    }

    fn save_private(&mut self) -> Result<()> {
        if let Some((profile, previous)) = &mut self.private {
            let next = PrivateSession {
                selected: self.selected.clone(),
                targets: self.targets.iter().cloned().collect(),
                ..previous.clone()
            };
            if *previous != next {
                profile.save(&next).map_err(|_| "browser_profile_state_unavailable")?;
                *previous = next;
            }
        }
        Ok(())
    }

    fn set_private_active(&mut self, active: bool) -> Result<()> {
        if let Some((profile, previous)) = &mut self.private {
            if previous.active != active {
                let next = PrivateSession { active, ..previous.clone() };
                profile.save(&next).map_err(|_| "browser_profile_state_unavailable")?;
                *previous = next;
            }
        }
        Ok(())
    }

    fn owned(&self) -> bool {
        self.process.is_some() || self.private.is_some()
    }

    fn window_pid(&self) -> Option<u32> {
        self.private.as_ref().and_then(|(profile, _)| profile.headed_pid())
    }

    fn is_headed_private(&self) -> bool {
        self.window_pid().is_some()
    }

    fn alive(&mut self) -> Result<bool> {
        if let Some((profile, _)) = &self.private {
            return profile.running().map_err(|_| "browser_profile_state_unavailable");
        }
        self.process.as_mut().map_or(Ok(true), OwnedChromium::alive)
    }

    async fn connect(&self) -> Result<Cdp> {
        Cdp::connect(self.port, &self.path).await
    }

    async fn take_cdp(&mut self) -> Result<Cdp> {
        if let Some(cdp) = self.transport.take() {
            return Ok(cdp);
        }
        // A fresh WebSocket connection cannot reuse session IDs from a closed socket.
        self.shared_panel_session = None;
        if !self.owned() {
            // Never silently open a new CDP WebSocket to an external browser (Comet/Chrome);
            // each new connection prompts "Allow remote debugging?".
            return Err("cdp_disconnected");
        }
        self.connect().await
    }

    fn return_cdp(&mut self, cdp: Cdp) {
        self.transport = Some(cdp);
    }

    async fn activate_target(&mut self, target_id: &str) -> Result<bool> {
        let mut cdp = self.take_cdp().await?;
        let res = async {
            if let Ok(window) = cdp
                .call(None, "Browser.getWindowForTarget", json!({"targetId": target_id}))
                .await
            {
                if let Some(window_id) = window["windowId"].as_u64() {
                    if window["bounds"]["windowState"].as_str() == Some("minimized") {
                        let _ = cdp
                            .call(
                                None,
                                "Browser.setWindowBounds",
                                json!({"windowId": window_id, "bounds": {"windowState": "normal"}}),
                            )
                            .await;
                    }
                }
            }
            if cdp
                .call(None, "Target.activateTarget", json!({"targetId": target_id}))
                .await
                .is_ok()
            {
                return Ok(true);
            }
            if let Ok(session) = cdp.attach(target_id).await {
                let brought = cdp.command(Some(&session), "Page.bringToFront").await.is_ok();
                let _ = cdp
                    .call(None, "Target.detachFromTarget", json!({"sessionId": session}))
                    .await;
                return Ok(brought);
            }
            Ok(false)
        }
        .await;
        if !matches!(res, Err("cdp_disconnected")) {
            self.return_cdp(cdp);
        }
        res
    }

    fn save_personal_selection(
        &mut self,
        root: &Path,
        workspace: &str,
        profile: &str,
        selected: &str,
        include_claim: bool,
    ) -> Result<()> {
        let mut targets = self.targets.clone();
        if include_claim {
            targets.insert(selected.to_owned());
        }
        let selected = if selected.is_empty() {
            self.saved_personal_tabs.as_ref().map(|tabs| tabs.selected.as_str())
                .filter(|previous| targets.contains(*previous)).unwrap_or(selected)
        } else { selected };
        let saved = crate::state::PersonalTabs {
            port: self.port,
            debugger_path: self.path.clone(),
            selected: selected.to_owned(),
            targets: targets.into_iter().collect(),
        };
        if self.saved_personal_tabs.as_ref() != Some(&saved) {
            let mut state = crate::state::load_personal_workspace(root, workspace)
                .map_err(|_| "browser_profile_state_unavailable")?;
            state.profiles.insert(profile.to_owned(), crate::state::RetainedPersonalTabs {
                browser_id: self.id.clone(),
                tabs: saved.clone(),
            });
            crate::state::save_personal_workspace(root, workspace, &state)
                .map_err(|_| "browser_profile_state_unavailable")?;
            self.saved_personal_tabs = Some(saved);
        }
        Ok(())
    }

    async fn restore_personal_tabs(&mut self, saved: crate::state::RetainedPersonalTabs, require_selected_tab: bool) -> Result<bool> {
        if self.port != saved.tabs.port || self.path != saved.tabs.debugger_path
            || saved.browser_id.len() != 32 || Uuid::parse_str(&saved.browser_id).is_err()
            || saved.tabs.targets.len() > MAX_TABS
        {
            return Ok(false);
        }
        let cdp = self.transport.as_mut().ok_or("cdp_unavailable")?;
        let reply = cdp.command(None, "Target.getTargets").await?;
        let pages = reply["targetInfos"].as_array().ok_or("cdp_invalid_reply")?;
        let targets: BTreeSet<String> = pages.iter().filter_map(personal_tab_identity)
            .filter(|(id, url, _)| cdp.check_url(url).is_ok() && saved.tabs.targets.iter().any(|saved| saved == id))
            .map(|(id, _, _)| id.to_owned()).collect();
        let selected_alive = targets.contains(&saved.tabs.selected);
        if targets.is_empty() || require_selected_tab && !selected_alive { return Ok(false); }
        // Only the logical browser identity survives. Observations and grants
        // still belong to the daemon epoch in which they were issued.
        self.id = saved.browser_id;
        if selected_alive {
            self.selected.clone_from(&saved.tabs.selected);
        }
        // Keep the verified selection exact through the first renderer read.
        // A tab can close between discovery and attachment.
        self.needs_personal_tab_selection = true;
        self.targets = targets;
        self.saved_personal_tabs = Some(saved.tabs);
        Ok(true)
    }

    async fn read_selection(&mut self) -> Result<(Value, String, String, Option<panel::Size>)> {
        if !self.owned() {
            let mut cdp = match self.transport.take() {
                Some(cdp) => cdp,
                None => return Err("cdp_disconnected"),
            };
            let result = self.read_selection_over(&mut cdp).await;
            if result.is_ok() || result.as_ref().err() != Some(&"cdp_disconnected") {
                self.transport = Some(cdp);
            }
            if result.is_ok() && self.layout_to_reapply().is_some() {
                self.reapply_preferred_layout().await;
            }
            return result;
        }
        let mut cdp = self.connect().await?;
        self.read_selection_over(&mut cdp).await
    }

    async fn read_selection_over(&mut self, cdp: &mut Cdp) -> Result<(Value, String, String, Option<panel::Size>)> {
        let result = self.operation(cdp, "list_tabs", "").await?;
        if !self.targets.contains(&self.selected) {
            if self.targets.len() != 1 || self.needs_personal_tab_selection {
                return Ok((result, String::new(), String::new(), None));
            }
            self.selected = self.targets.first().cloned().unwrap_or_default();
            self.selected_document.clear();
            self.drop_layout_if_moved();
            // Owned browsers reapply on their own layout socket; external browsers reapply
            // right after read_selection returns self.transport to avoid a second socket.
            if self.owned() {
                self.reapply_preferred_layout().await;
            }
        }
        // A selected tab that is closed, crashed, discarded or hung is a bad tab, not a bad
        // browser. A hung renderer never answers, so bound the read; the outer probe for an
        // attached browser would otherwise time out and mark the whole profile offline.
        self.unreadable.retain(|_, at| at.elapsed() < TAB_READ_COOLDOWN);
        if self.unreadable.contains_key(&self.selected) {
            return Ok((result, self.selected.clone(), String::new(), None));
        }
        let limit = if self.owned() { TAB_READ_OWNED } else { TAB_READ_ATTACHED };
        let selected = self.selected.clone();
        let deadline = tokio::time::Instant::now() + limit;
        let read = tokio::time::timeout_at(deadline, attach_main_frame(cdp, &selected)).await;
        let (read, deadline) = match read {
            Ok(Err("cdp_command_failed")) | Err(_) => {
                // A renderer can reject the first attach during a transient handoff.
                // Retry the same target over a fresh connection.
                let retry_deadline = tokio::time::Instant::now() + TAB_READ_RETRY;
                let retry = tokio::time::timeout_at(retry_deadline, async {
                    if self.owned() {
                        *cdp = self.connect().await?;
                    }
                    attach_main_frame(cdp, &selected).await
                }).await;
                (retry, retry_deadline)
            }
            _ => (read, deadline),
        };
        let (session, (frame_id, document)) = match read {
            Ok(Ok(read)) => read,
            Ok(Err("cdp_command_failed")) | Err(_) => {
                // Retain the exact target while retiring its document and cached input.
                self.unreadable.insert(selected.clone(), Instant::now());
                if self.owned() {
                    self.transport = None;
                }
                self.panel_transport = None;
                self.shared_panel_session = None;
                self.drop_layout_if_moved();
                return Ok((result, selected, String::new(), None));
            }
            Ok(Err(error)) => return Err(error),
        };
        let mut viewport = tokio::time::timeout_at(
            deadline,
            panel::Viewport::read(cdp, &session, &frame_id),
        )
        .await
        .ok()
        .and_then(std::result::Result::ok);
        let zoomed_out = match (&viewport, &self.layout) {
            (Some(read), Some(layout)) => !layout.desktop_fallback
                && mobile_layout_needs_fallback(&layout.size, &read.size, read.scale),
            _ => false,
        };
        if zoomed_out {
            match self.fall_back_to_desktop_metrics().await {
                Ok(()) => {
                    viewport = tokio::time::timeout_at(
                        deadline,
                        panel::Viewport::read(cdp, &session, &frame_id),
                    )
                    .await
                    .ok()
                    .and_then(std::result::Result::ok);
                }
                Err(error) => eprintln!("browser panel mobile fallback skipped cause={error}"),
            }
        }
        let viewport = viewport.map(|viewport| viewport.size);
        self.needs_personal_tab_selection = false;
        Ok((result, self.selected.clone(), document, viewport))
    }

    fn active_panel_layout(&self) -> Option<panel::Size> {
        self.layout.as_ref().map(|l| l.size).or_else(|| {
            self.shared_panel_session.as_ref().filter(|s| s.target_id == self.selected).and_then(|s| s.layout_size)
        })
    }

    async fn clear_external_panel_layout(&mut self, clear_preferred: bool, dispatched: Option<&AtomicBool>) {
        if self.owned() { return; }
        if clear_preferred { self.preferred_layout = None; }
        let Some(mut cdp) = self.transport.take() else {
            self.shared_panel_session = None;
            self.viewport = None;
            return;
        };
        if let Some(mut state) = self.shared_panel_session.take() {
            if let Some(prev) = state.layout_size.take() {
                if let Some(d) = dispatched { d.store(true, Ordering::Relaxed); }
                if prev.mobile {
                    let _ = cdp.call(Some(&state.session), "Emulation.setTouchEmulationEnabled", touch_emulation_params(false)).await;
                }
                let _ = cdp.command(Some(&state.session), "Emulation.clearDeviceMetricsOverride").await;
                state.invalidate_cache();
            }
            if state.target_id == self.selected { self.shared_panel_session = Some(state); }
            else { let _ = cdp.detach(&state.session).await; }
        }
        self.return_cdp(cdp);
        self.viewport = None;
    }

    async fn set_external_panel_layout(&mut self, size: Option<panel::Size>, dispatched: &AtomicBool) -> Result<()> {
        let Some(size) = size else {
            self.clear_external_panel_layout(true, Some(dispatched)).await;
            return Ok(());
        };
        if !(1..=3840).contains(&size.width) || !(1..=2400).contains(&size.height) { return Err("invalid_panel_geometry"); }
        let selected = self.selected_target()?.to_owned();
        let mut cdp = self.take_cdp().await?;
        let mut state = match self.shared_panel_session.take() {
            Some(s) if s.target_id == selected => s,
            stale => {
                if let Some(old) = stale {
                    if old.layout_size.is_some() {
                        let _ = cdp.command(Some(&old.session), "Emulation.clearDeviceMetricsOverride").await;
                    }
                    let _ = cdp.detach(&old.session).await;
                }
                match cdp.attach(&selected).await {
                    Ok(session) => PanelSessionState::new(selected.clone(), session),
                    Err(err) => {
                        if err != "cdp_disconnected" { self.return_cdp(cdp); }
                        return Err(err);
                    }
                }
            }
        };
        dispatched.store(true, Ordering::Relaxed);
        let applied: Result<()> = async {
            if state.layout_size.is_some_and(|p| p.mobile) && !size.mobile {
                cdp.call(Some(&state.session), "Emulation.setTouchEmulationEnabled", touch_emulation_params(false)).await?;
            }
            cdp.call(Some(&state.session), "Emulation.setDeviceMetricsOverride", device_metrics_params(&size)).await?;
            if size.mobile {
                cdp.call(Some(&state.session), "Emulation.setTouchEmulationEnabled", touch_emulation_params(true)).await?;
            }
            Ok(())
        }.await;
        if applied.is_ok() {
            state.layout_size = Some(size);
            state.invalidate_cache();
            self.preferred_layout = Some(size);
            self.viewport = Some(size);
        }
        if !matches!(applied, Err("cdp_disconnected")) {
            self.shared_panel_session = Some(state);
            self.return_cdp(cdp);
        }
        applied
    }

    async fn set_panel_layout_in_place(
        &mut self,
        size: Option<panel::Size>,
        dispatched: &AtomicBool,
    ) -> Result<()> {
        if !self.owned() {
            return self.set_external_panel_layout(size, dispatched).await;
        }
        if size.is_none() {
            let Some(mut layout) = self.layout.take() else {
                self.preferred_layout = None;
                self.viewport = None;
                self.invalidate_panel_cache();
                return Ok(());
            };
            self.preferred_layout = None;
            dispatched.store(true, Ordering::Relaxed);
            if layout.size.mobile {
                let _ = layout
                    .cdp
                    .call(
                        Some(&layout.session),
                        "Emulation.setTouchEmulationEnabled",
                        touch_emulation_params(false),
                    )
                    .await;
            }
            let _ = layout
                .cdp.command(Some(&layout.session), "Emulation.clearDeviceMetricsOverride")
                .await;
            self.viewport = None;
            self.invalidate_panel_cache();
            return Ok(());
        }
        if self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.target == self.selected)
        {
            if let Some(layout) = self.layout.take() {
                let res = self
                    .apply_panel_layout_on(layout, size.unwrap(), dispatched)
                    .await;
                if res.is_ok() {
                    return Ok(());
                }
            }
        }
        let size = size.unwrap();
        let mut cdp = self.connect().await?;
        let session = cdp.attach(&self.selected).await?;
        self.set_panel_layout(cdp, session, size, dispatched).await
    }

    async fn apply_panel_layout_on(
        &mut self,
        layout: panel::Layout,
        size: panel::Size,
        dispatched: &AtomicBool,
    ) -> Result<()> {
        if !(1..=3840).contains(&size.width) || !(1..=2400).contains(&size.height) {
            self.layout = Some(layout);
            return Err("invalid_panel_geometry");
        }
        let previous = Some(layout.size);
        self.configure_panel_layout(layout, previous, size, dispatched).await
    }

    async fn configure_panel_layout(
        &mut self,
        mut layout: panel::Layout,
        previous: Option<panel::Size>,
        size: panel::Size,
        dispatched: &AtomicBool,
    ) -> Result<()> {
        let owned = self.owned();
        let bring_front = owned && !self.is_headed_private();
        dispatched.store(true, Ordering::Relaxed);
        if owned {
            if bring_front {
                let _ = layout
                    .cdp.command(Some(&layout.session), "Page.bringToFront")
                    .await;
            }
            // Chrome clamps real window width to ~500px; calling setContentsSize below that
            // (e.g. mobile 390px) causes startScreencast to emit a 500px frame with a white bar.
            if !size.mobile && size.width >= 520 {
                if let Ok(window) = layout
                    .cdp
                    .call(
                        None,
                        "Browser.getWindowForTarget",
                        json!({"targetId": &layout.target}),
                    )
                    .await
                {
                    if let Some(window_id) = window["windowId"].as_u64() {
                        let _ = layout
                            .cdp
                            .call(
                                None,
                                "Browser.setContentsSize",
                                json!({
                                    "windowId": window_id,
                                    "width": size.width,
                                    "height": size.height,
                                }),
                            )
                            .await;
                    }
                }
            }
        }
        if previous.is_some_and(|p| p.mobile) && !size.mobile {
            layout
                .cdp
                .call(
                    Some(&layout.session),
                    "Emulation.setTouchEmulationEnabled",
                    touch_emulation_params(false),
                )
                .await?;
        }
        layout
            .cdp
            .call(
                Some(&layout.session),
                "Emulation.setDeviceMetricsOverride",
                device_metrics_params(&size),
            )
            .await?;
        if size.mobile {
            layout
                .cdp
                .call(
                    Some(&layout.session),
                    "Emulation.setTouchEmulationEnabled",
                    touch_emulation_params(true),
                )
                .await?;
        }
        layout.size = size;
        layout.desktop_fallback = false;
        if size.mobile {
            let read = async {
                let (frame_id, _) = main_frame(&mut layout.cdp, &layout.session).await?;
                panel::Viewport::read(&mut layout.cdp, &layout.session, &frame_id).await
            }
            .await;
            if let Ok(viewport) = read {
                if mobile_layout_needs_fallback(&size, &viewport.size, viewport.scale) {
                    layout
                        .cdp
                        .call(
                            Some(&layout.session),
                            "Emulation.setDeviceMetricsOverride",
                            desktop_fallback_params(&size),
                        )
                        .await?;
                    layout.desktop_fallback = true;
                }
            }
        }
        self.layout = Some(layout);
        self.preferred_layout = Some(size);
        self.viewport = Some(size);
        self.invalidate_panel_cache();
        Ok(())
    }

    async fn set_panel_layout(
        &mut self,
        cdp: Cdp,
        session: String,
        size: panel::Size,
        dispatched: &AtomicBool,
    ) -> Result<()> {
        // Standalone clients may use small viewports (e.g. MiniWoB 332×214).
        // UI minimum panel sizes belong to the host, not the browser runtime.
        if !(1..=3840).contains(&size.width) || !(1..=2400).contains(&size.height) {
            return Err("invalid_panel_geometry");
        }
        let (layout, previous) = match self.layout.take() {
            Some(layout) => {
                let previous = Some(layout.size);
                (layout, previous)
            }
            None => (panel::Layout { cdp, session, target: self.selected.clone(), size, desktop_fallback: false }, None),
        };
        self.configure_panel_layout(layout, previous, size, dispatched).await
    }

    fn invalidate_panel_cache(&mut self) {
        if let Some(transport) = self.panel_transport.as_mut() {
            transport.invalidate_cache();
        }
        if let Some(shared) = self.shared_panel_session.as_mut() {
            shared.invalidate_cache();
        }
    }

    fn selected_target(&self) -> Result<&str> {
        if self.selected.is_empty() || !self.targets.contains(&self.selected) {
            return Err("no_open_tab");
        }
        Ok(&self.selected)
    }

    fn reset_selected_document(&mut self) {
        self.selected_document.clear();
        self.viewport = None;
        self.drop_layout_if_moved();
        self.panel_transport = None;
        self.shared_panel_session = None;
    }

    /// Drop the emulating session only when the selected tab changed. Closing
    /// it makes Chrome clear that tab's emulation (even when another session
    /// set the same override), so dropping it on a navigation or a script on
    /// the same tab would put the page back at its native size while the
    /// panel still expects the phone or HD size.
    fn drop_layout_if_moved(&mut self) {
        if self.layout.as_ref().is_some_and(|layout| layout.target != self.selected) {
            self.layout = None;
        }
    }

    /// Set the current override again on the session that holds it.
    async fn reassert_panel_layout(&mut self) -> Result<()> {
        let bring_front = self.owned() && !self.is_headed_private();
        let Some(layout) = self.layout.as_mut() else {
            return Ok(());
        };
        if bring_front {
            let _ = layout.cdp.command(Some(&layout.session), "Page.bringToFront").await;
        }
        let params = if layout.desktop_fallback {
            desktop_fallback_params(&layout.size)
        } else {
            device_metrics_params(&layout.size)
        };
        layout
            .cdp
            .call(Some(&layout.session), "Emulation.setDeviceMetricsOverride", params)
            .await?;
        Ok(())
    }

    /// A navigation in a mobile layout reached a page that zoomed out: keep
    /// the size and touch input, drop the mobile viewport for this tab.
    async fn fall_back_to_desktop_metrics(&mut self) -> Result<()> {
        let Some(layout) = self.layout.as_mut() else {
            return Ok(());
        };
        layout
            .cdp
            .call(
                Some(&layout.session),
                "Emulation.setDeviceMetricsOverride",
                desktop_fallback_params(&layout.size),
            )
            .await?;
        layout.desktop_fallback = true;
        Ok(())
    }

    /// The size to apply again after the selected tab changed and lost its
    /// override. None when nothing was requested or the override is in place.
    fn layout_to_reapply(&self) -> Option<panel::Size> {
        layout_to_reapply(
            !self.selected.is_empty() && self.online,
            self.active_panel_layout(),
            self.preferred_layout,
        )
    }

    /// Best effort: put the viewer's last panel size back on a new or switched
    /// tab. Failures are logged; the viewer requests the size again anyway.
    async fn reapply_preferred_layout(&mut self) {
        let Some(size) = self.layout_to_reapply() else {
            return;
        };
        let dispatched = AtomicBool::new(false);
        let applied: Result<()> = if !self.owned() {
            self.set_external_panel_layout(Some(size), &dispatched).await
        } else {
            async {
                let mut cdp = self.connect().await?;
                let session = cdp.attach(&self.selected).await?;
                self.set_panel_layout(cdp, session, size, &dispatched).await
            }
            .await
        };
        match applied {
            Ok(()) => self.viewport = None,
            Err(error) => eprintln!("browser panel layout reapply skipped cause={error}"),
        }
    }

    async fn operation(
        &mut self,
        cdp: &mut Cdp,
        method: &str,
        argument: &str,
    ) -> Result<Value> {
        let targets = self.refresh(cdp).await?;
        match method {
            "open_tab" => {
                cdp.check_url(argument)?;
                if self.targets.len() >= MAX_TABS {
                    return Err("tab_capacity_exceeded");
                }
                let result = cdp
                    .call(None, "Target.createTarget", json!({"url": argument, "background": !self.machine}))
                    .await?;
                let id = field(&result, "targetId")?;
                self.targets.insert(id.to_owned());
                // Creation is acknowledged independently of navigation. Keep
                // the known target visible even if a later navigation reply is
                // lost; recovery must inspect it rather than create a duplicate.
                self.selected = id.to_owned();
                self.selected_document.clear();
                self.viewport = None;
                self.drop_layout_if_moved();
                // Native creation starts navigation without attaching a session
                // to a renderer still being initialized. This acknowledges only
                // target creation; snapshots/waits must verify the loaded page.
                Ok(json!({"browser_id": self.id, "target_id": id}))
            }
            "list_tabs" => Ok(json!({"browser_id": self.id, "tabs": self.owned_tabs(&targets), "tab_count": self.targets.len(), "tab_limit": MAX_TABS})),
            _ => Err("unsupported_method"),
        }
    }

    fn owned_tabs(&self, targets: &[Value]) -> Vec<Value> {
        targets
            .iter()
            .filter_map(|target| {
                let id = target["targetId"].as_str()?;
                let raw_title = target["title"].as_str().unwrap_or("");
                let title: String = raw_title.chars().take(240).collect();
                self.targets.contains(id).then(|| json!({
                "target_id": id,
                "title": title,
                "url": target["url"].as_str().unwrap_or(""),
                "opener_id": target["openerId"].as_str().filter(|id| self.targets.contains(*id)),
            }))
            })
            .collect()
    }

    async fn refresh(&mut self, cdp: &mut Cdp) -> Result<Vec<Value>> {
        let mut response = cdp.command(None, "Target.getTargets").await?;
        let targets = response["targetInfos"]
            .take()
            .as_array()
            .cloned()
            .ok_or("cdp_invalid_reply")?;
        let pages: HashMap<&str, &Value> = targets
            .iter()
            .filter(|target| target["type"] == "page" && target["subtype"].is_null())
            .filter_map(|target| Some((target["targetId"].as_str()?, target)))
            .collect();
        self.targets.retain(|id| pages.contains_key(id.as_str()));
        if self.machine || self.private.is_some() {
            let restore_blank = self.private_restore.as_ref().is_some_and(|restore|
                restore.pages.contains(&private_idle::fingerprint("about:blank")));
            for (id, page) in &pages {
                if self.targets.len() >= MAX_TABS { break; }
                // The private profile belongs exclusively to this workspace.
                // Discover native Chrome-restored pages as they become available.
                if self.machine || page["url"].as_str().is_some_and(|url|
                    (restore_blank || url != "about:blank") && cdp.check_url(url).is_ok())
                {
                    self.targets.insert((*id).to_owned());
                }
            }
        }
        loop {
            let previous = self.targets.len();
            for (id, target) in &pages {
                if self.targets.len() >= MAX_TABS {
                    break;
                }
                if let Some(opener) = target["openerId"]
                    .as_str()
                    .filter(|id| self.targets.contains(*id))
                {
                    if target["browserContextId"] == pages[opener]["browserContextId"] {
                        self.targets.insert((*id).to_owned());
                    }
                }
            }
            if previous == self.targets.len() {
                if let (Some(restore), Some((profile, _))) = (&self.private_restore, &self.private) {
                    let mut found: Vec<_> = pages.iter().filter(|(id, _)| self.targets.contains(**id))
                        .filter_map(|(_, page)| page["url"].as_str()).map(private_idle::fingerprint).collect();
                    if restore.pages.iter().all(|wanted| {
                        if let Some(position) = found.iter().position(|seen| seen == wanted) {
                            found.swap_remove(position);
                            true
                        } else {
                            false
                        }
                    }) {
                        if self.selected.is_empty() {
                            self.selected = targets.iter().filter_map(|page| page["targetId"].as_str())
                                .find(|id| self.targets.contains(*id)).unwrap_or("").to_owned();
                        }
                        let profile = profile.clone();
                        self.save_private()?;
                        profile.clear_restore().map_err(|_| "browser_profile_state_unavailable")?;
                        self.private_restore = None;
                        return Ok(targets);
                    }
                }
                self.save_private()?;
                return Ok(targets);
            }
        }
    }

    async fn close(mut self) -> Result<()> {
        if let Some((profile, _)) = &self.private {
            let mut cdp = self.connect().await?;
            let _ = cdp.command(None, "Browser.close").await;
            tokio::time::timeout(Duration::from_secs(3), async {
                while profile.running().map_err(|_| "browser_profile_state_unavailable")? {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Ok::<(), &'static str>(())
            }).await.map_err(|_| "browser_cleanup_pending")??;
            return Ok(());
        }
        let Some(mut process) = self.process.take() else {
            return Ok(());
        };
        if !process.alive()? {
            return Ok(());
        }
        let graceful = async {
            let mut cdp = match self.transport.take() {
                Some(cdp) => cdp,
                None => self.connect().await?,
            };
            let _ = cdp.command(None, "Browser.close").await;
            process.wait().await?;
            Ok::<_, &'static str>(())
        };
        if !matches!(
            tokio::time::timeout(Duration::from_secs(2), graceful).await,
            Ok(Ok(()))
        ) {
            process.stop().await?;
        }
        Ok(())
    }
}

async fn main_frame(cdp: &mut Cdp, session: &str) -> Result<(String, String)> {
    let frame = cdp.command(Some(session), "Page.getFrameTree")
        .await?;
    let frame = &frame["frameTree"]["frame"];
    Ok((
        field(frame, "id")?.to_owned(),
        field(frame, "loaderId")?.to_owned(),
    ))
}

async fn attach_main_frame(cdp: &mut Cdp, target: &str) -> Result<(String, (String, String))> {
    let session = cdp.attach(target).await?;
    let frame = main_frame(cdp, &session).await?;
    Ok((session, frame))
}

/// The live DevTools endpoint a signed-in personal browser advertises, if any.
fn personal_endpoint(profile: &str) -> Option<(u16, String)> {
    let dir = match profile { "comet" => "Comet", "chrome" => "Google/Chrome", _ => return None };
    let file = std::path::Path::new(&std::env::var_os("HOME")?)
        .join("Library/Application Support").join(dir).join("DevToolsActivePort");
    endpoint(&std::fs::read_to_string(file).ok()?)
}

pub(crate) fn endpoint(value: &str) -> Option<(u16, String)> {
    let mut lines = value.lines();
    let port: u16 = lines.next()?.parse().ok()?;
    let path = lines.next()?;
    (port > 0 && cdp::debugger_path(path)).then(|| (port, path.to_owned()))
}

fn personal_tab_identity(tab: &Value) -> Option<(&str, &str, &str)> {
    if tab["type"] != "page" || !tab["subtype"].is_null() {
        return None;
    }
    Some((
        tab["targetId"].as_str()?,
        tab["url"].as_str()?,
        tab["title"].as_str()?,
    ))
}

pub(crate) fn fixture_url(url: &str) -> bool {
    use tokio_tungstenite::tungstenite::http::Uri;
    if url == "about:blank" {
        return true;
    }
    url.len() <= 2048
        && url.parse::<Uri>().is_ok_and(|uri| {
            uri.scheme_str() == Some("http")
                && matches!(uri.host(), Some("127.0.0.1" | "localhost"))
                && uri.port_u16().is_some_and(|port| port > 0)
                && !uri
                    .authority()
                    .is_some_and(|authority| authority.as_str().contains('@'))
        })
}

#[cfg(test)]
mod direct_dispatch_tests {
    use super::*;

    #[tokio::test]
    async fn direct_dispatch_rejects_an_inactive_profile_and_stale_binding() {
        let root = tempfile::tempdir().unwrap();
        let browsers = Browsers::new(None, root.path().to_owned(), Adapters::default(), None, None);
        let workspace = "direct-dispatch";
        browsers.lock_or_create_workspace(workspace).await.active = "machine".into();
        let mut request = protocol::Request {
            protocol_version: 1, request_id: "request".into(), instance_id: "instance".into(),
            application_id: "app".into(), workspace_id: workspace.into(), client_id: "client".into(),
            state_root: root.path().display().to_string(), service_epoch: None, deadline_ms: 0,
            expected_binding: None, authority: None, method: "direct_exec".into(),
            params: json!({"action":"observe","profile":"private"}),
        };
        let dispatched = AtomicBool::new(false);
        assert_eq!(browsers.direct_exec(&request, &dispatched).await.unwrap_err(), "browser_binding_changed");

        request.params = json!({"action":"observe","profile":"machine","binding_id":"old:1"});
        assert_eq!(browsers.direct_exec(&request, &dispatched).await.unwrap_err(), "browser_binding_changed");
        assert!(!dispatched.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod panel_layout_tests {
    use super::{desktop_fallback_params, device_metrics_params, layout_to_reapply, mobile_layout_needs_fallback, touch_emulation_params, jpeg_size};
    use crate::panel::Size;
    use serde_json::json;

    fn size(width: u64, height: u64, dpr: f64, mobile: bool) -> Size {
        Size { width, height, dpr, mobile }
    }

    #[test]
    fn desktop_metrics_have_no_orientation() {
        let params = device_metrics_params(&size(1200, 800, 2.0, false));
        assert_eq!(params, json!({"width":1200,"height":800,"deviceScaleFactor":2.0,"mobile":false}));
    }

    #[test]
    fn mobile_metrics_report_orientation_from_shape() {
        let portrait = device_metrics_params(&size(390, 736, 3.0, true));
        assert_eq!(portrait["mobile"], true);
        assert_eq!(portrait["screenOrientation"], json!({"type":"portraitPrimary","angle":0}));
        let landscape = device_metrics_params(&size(736, 390, 2.0, true));
        assert_eq!(landscape["screenOrientation"], json!({"type":"landscapePrimary","angle":90}));
    }

    #[test]
    fn metrics_clamp_device_scale_factor() {
        assert_eq!(device_metrics_params(&size(390, 736, 0.5, true))["deviceScaleFactor"], 1.0);
        assert_eq!(device_metrics_params(&size(390, 736, 4.0, false))["deviceScaleFactor"], 3.0);
    }

    #[test]
    fn preferred_layout_is_reapplied_only_to_a_tab_without_override() {
        let phone = size(390, 736, 3.0, true);
        assert_eq!(layout_to_reapply(true, None, Some(phone)), Some(phone));
        assert_eq!(layout_to_reapply(true, Some(phone), Some(phone)), None);
        assert_eq!(layout_to_reapply(true, None, None), None);
        assert_eq!(layout_to_reapply(false, None, Some(phone)), None);
    }

    #[test]
    fn a_zoomed_out_mobile_page_falls_back_to_desktop_metrics() {
        let phone = size(390, 736, 3.0, true);
        // A page with a mobile viewport meta keeps the requested window at scale 1.
        assert!(!mobile_layout_needs_fallback(&phone, &size(390, 736, 3.0, false), 1.0));
        // Without one, Chrome lays out 980 CSS px and zooms out.
        assert!(mobile_layout_needs_fallback(&phone, &size(980, 1849, 3.0, false), 0.398));
        assert!(mobile_layout_needs_fallback(&phone, &size(390, 736, 3.0, false), 0.5));
        // Desktop sizes never fall back.
        assert!(!mobile_layout_needs_fallback(&size(800, 600, 1.0, false), &size(980, 600, 1.0, false), 0.8));
        let params = desktop_fallback_params(&phone);
        assert_eq!(params["mobile"], false);
        assert_eq!(params["width"], 390);
        assert_eq!(params["height"], 736);
        assert_eq!(params["screenOrientation"], json!({"type":"portraitPrimary","angle":0}));
    }

    #[test]
    fn jpeg_size_reads_the_frame_header() {
        // SOI, an APP0 segment, then a baseline SOF0 with height 1458 and width 780.
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00];
        bytes.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08, 0x05, 0xb2, 0x03, 0x0c, 0x03]);
        bytes.extend_from_slice(&[0; 12]);
        assert_eq!(jpeg_size(&bytes), Some((780, 1458)));
        assert_eq!(jpeg_size(&[0xff, 0xd8, 0x00]), None);
    }

    #[test]
    fn touch_emulation_params_follow_mobile() {
        assert_eq!(touch_emulation_params(true), json!({"enabled":true,"maxTouchPoints":5}));
        assert_eq!(touch_emulation_params(false), json!({"enabled":false,"maxTouchPoints":1}));
    }

    #[test]
    fn screencast_dimensions_cap_at_4k_retina_and_round_even() {
        use super::screencast_dimensions;
        // 1280x800 @ 2.0 -> 2560x1600
        assert_eq!(screencast_dimensions(&size(1280, 800, 2.0, false)), (2560, 1600));
        // 1280x800 @ 3.0 -> clamped dpr=2.0 -> 2560x1600
        assert_eq!(screencast_dimensions(&size(1280, 800, 3.0, false)), (2560, 1600));
        // Odd dimensions round down to even
        let (w, h) = screencast_dimensions(&size(801, 601, 1.0, false));
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert_eq!((w, h), (800, 600));
        // Huge viewport caps to 3840x2160
        let (w, h) = screencast_dimensions(&size(2560, 1440, 2.0, false));
        assert!(w <= 3840 && h <= 2160);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert_eq!((w, h), (3840, 2160));
    }

    #[test]
    fn cdp_allowlist_permits_dialog_and_blocks_raw_downloads() {
        use super::cdp_method_allowed;
        assert!(cdp_method_allowed("Page.handleJavaScriptDialog"));
        assert!(!cdp_method_allowed("Browser.setDownloadBehavior"));
        assert!(!cdp_method_allowed("DOM.setFileInputFiles"));
    }

    #[test]
    fn workspace_live_state_tracks_cursor_and_active_step_guard() {
        use super::{ActiveStepGuard, WorkspaceLiveState};
        use std::sync::Arc;

        let live = Arc::new(WorkspaceLiveState::new());
        let mut meta = json!({});
        live.enrich_preview_meta(&mut meta, "b:1");
        assert_eq!(meta["is_browser_step_active"], false);
        assert_eq!(meta["css_cursor"], "default");
        assert_eq!(meta["cursor_seq"], 0);
        assert!(meta["agent_cursor"].is_null());

        {
            let _guard = ActiveStepGuard::enter(Arc::clone(&live));
            let s1 = live.emit_cursor(true, 100.0, 200.0, 1280, 800, "browsing", false, "hover", "Hovering Link");
            assert_eq!(s1, 1);
            let s2 = live.emit_cursor(true, 100.0, 200.0, 1280, 800, "clicking", true, "click", "Clicking Link");
            assert_eq!(s2, 2);
            live.set_css_cursor("pointer".into());
            live.update_nav(Some("https://example.com"), Some("Example"), Some(false), Some(true), Some(false), Some("loader-1"));

            let mut m = json!({});
            live.enrich_preview_meta(&mut m, "b:1");
            assert_eq!(m["is_browser_step_active"], true);
            assert_eq!(m["cursor_seq"], 2);
            assert_eq!(m["css_cursor"], "pointer");
            assert_eq!(m["url"], "https://example.com");
            assert_eq!(m["title"], "Example");
            assert_eq!(m["can_go_back"], true);
            assert_eq!(m["can_go_forward"], false);
            assert_eq!(m["agent_cursor"]["active"], true);
            assert_eq!(m["agent_cursor"]["click_seq"], 1);
            assert_eq!(m["agent_cursor"]["phase"], "clicking");
        }

        // Guard dropped -> active step ends and cursor transitions to done.
        let mut after = json!({});
        live.enrich_preview_meta(&mut after, "b:1");
        assert_eq!(after["is_browser_step_active"], false);
        assert_eq!(after["agent_cursor"]["active"], false);
        assert_eq!(after["agent_cursor"]["phase"], "done");
        assert_eq!(after["cursor_seq"], 3);
    }

    #[tokio::test]
    async fn continuous_screencast_survives_navigation_resize_and_scale_shift() {
        use super::*;
        use futures_util::{SinkExt, StreamExt};
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::Message;

        // Minimal valid JPEG SOI + EOI.
        let tiny_jpeg_b64 = data_encoding::BASE64.encode(&[0xff, 0xd8, 0xff, 0xd9]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = format!("/devtools/browser/{}", Uuid::new_v4());

        let start_screencast_calls = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
        let sc_calls = Arc::clone(&start_screencast_calls);
        let jpeg_for_server = tiny_jpeg_b64.clone();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let mut frame_seq = 0u64;
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let req: Value = serde_json::from_str(&text).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap_or("");
                let sid = req["sessionId"].as_str().map(str::to_owned);
                let mut reply = match method {
                    "Target.attachToTarget" => json!({"id": id, "result": {"sessionId": "s1"}}),
                    "Page.getFrameTree" => json!({"id": id, "result": {"frameTree": {"frame": {"id": "f1", "loaderId": "loader-1"}}}}),
                    "Page.createIsolatedWorld" => json!({"id": id, "result": {"executionContextId": 7}}),
                    "Runtime.evaluate" => json!({"id": id, "result": {"result": {"value": {"width": 1280, "height": 800, "scale": 1.0, "dpr": 2.0}}}}),
                    "Page.getNavigationHistory" => json!({"id": id, "result": {"currentIndex": 1, "entries": [{"id": 1, "url": "https://a.test", "title": "A"}, {"id": 2, "url": "https://b.test", "title": "B"}]}}),
                    "Page.startScreencast" => {
                        sc_calls.lock().await.push(req["params"].clone());
                        json!({"id": id, "result": {}})
                    }
                    _ => json!({"id": id, "result": {}}),
                };
                if let Some(s) = &sid {
                    reply["sessionId"] = json!(s);
                }
                ws.send(Message::Text(reply.to_string().into())).await.unwrap();

                if method == "Page.startScreencast" {
                    frame_seq += 1;
                    if frame_seq == 1 {
                        // Frame 1: initial frame
                        let ev1 = json!({
                            "method": "Page.screencastFrame",
                            "sessionId": "s1",
                            "params": {"data": jpeg_for_server, "sessionId": 1, "metadata": {"deviceWidth": 1280, "deviceHeight": 800, "pageScaleFactor": 1.0}}
                        });
                        ws.send(Message::Text(ev1.to_string().into())).await.unwrap();
                        // Navigate to new loaderId! Must NOT kill screencast.
                        let nav = json!({
                            "method": "Page.frameNavigated",
                            "sessionId": "s1",
                            "params": {"frame": {"id": "f1", "loaderId": "loader-2", "url": "https://b.test/page2", "parentId": null}}
                        });
                        ws.send(Message::Text(nav.to_string().into())).await.unwrap();
                        // Frame 2: shifted deviceWidth & pageScaleFactor != 1.0! Must NOT kill screencast.
                        let ev2 = json!({
                            "method": "Page.screencastFrame",
                            "sessionId": "s1",
                            "params": {"data": jpeg_for_server, "sessionId": 2, "metadata": {"deviceWidth": 1440, "deviceHeight": 900, "pageScaleFactor": 1.25}}
                        });
                        ws.send(Message::Text(ev2.to_string().into())).await.unwrap();
                    } else {
                        // Emit a frame after layout restart
                        let ev = json!({
                            "method": "Page.screencastFrame",
                            "sessionId": "s1",
                            "params": {"data": jpeg_for_server, "sessionId": frame_seq + 10, "metadata": {"deviceWidth": 1440, "deviceHeight": 900, "pageScaleFactor": 1.0}}
                        });
                        ws.send(Message::Text(ev.to_string().into())).await.unwrap();
                    }
                }
            }
        });

        let live = Arc::new(WorkspaceLiveState::new());
        let (tx, mut rx) = watch::channel(None);
        let (stop_tx, stop_rx) = watch::channel(false);
        let cfg = ScreencastConfig {
            port,
            path,
            expected_size: Some(size(1280, 800, 2.0, false)),
            owned: false,
            binding_id: "b:1".into(),
            browser_id: "b".into(),
            target_id: "t1".into(),
            quality: 78,
            last_poll_ms: Arc::new(AtomicU64::new(protocol::now_ms())),
            last_input_ms: Arc::new(AtomicU64::new(0)),
            live: Arc::clone(&live),
            layout_rx: live.layout_tx.subscribe(),
            workspace_arc: None,
            tx,
            stop: stop_rx,
        };
        let task = tokio::spawn(run_screencast(cfg));

        // Wait until at least 2 frames arrive across the navigation & scale shift without error!
        let mut latest_seq = 0u64;
        for _ in 0..20 {
            if let Some(Ok(frame)) = rx.borrow_and_update().clone() {
                latest_seq = frame.sequence;
                if latest_seq >= 2 {
                    break;
                }
            }
            if let Some(Err(e)) = rx.borrow().clone() {
                panic!("screencast should not have errored: {e}");
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
        }
        assert!(latest_seq >= 2, "expected frames across navigation and shift, got {latest_seq}");

        // Send an in-place layout resize via layout_tx and ensure screencast restarts in-place.
        let _ = live.layout_tx.send(Some(size(1440, 900, 2.0, false)));
        for _ in 0..20 {
            let calls = start_screencast_calls.lock().await;
            if calls.iter().any(|c| c["maxWidth"] == 2880 && c["maxHeight"] == 1800) {
                break;
            }
            drop(calls);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let calls = start_screencast_calls.lock().await.clone();
        assert!(
            calls.iter().any(|c| c["maxWidth"] == 2880 && c["maxHeight"] == 1800),
            "expected in-place screencast restart with 2880x1800, got: {calls:?}"
        );
        let nav = live.nav_meta.lock().unwrap().clone();
        assert_eq!(nav.document_id, "loader-2");
        assert!(nav.url.contains("b.test"));

        let _ = stop_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
        server.abort();
    }

    #[tokio::test]
    async fn set_panel_layout_updates_in_place_without_bumping_revision() {
        use super::*;
        use futures_util::{SinkExt, StreamExt};
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::Message;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = format!("/devtools/browser/{}", Uuid::new_v4());

        let server = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                    while let Some(Ok(Message::Text(text))) = ws.next().await {
                        let req: Value = serde_json::from_str(&text).unwrap();
                        let id = req["id"].as_u64().unwrap();
                        let method = req["method"].as_str().unwrap_or("");
                        let sid = req["sessionId"].as_str().map(str::to_owned);
                        let mut reply = match method {
                            "Target.attachToTarget" => json!({"id": id, "result": {"sessionId": "s-layout"}}),
                            _ => json!({"id": id, "result": {}}),
                        };
                        if let Some(s) = &sid {
                            reply["sessionId"] = json!(s);
                        }
                        if ws.send(Message::Text(reply.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let root = tempfile::tempdir().unwrap();
        let browsers = Browsers::new(None, root.path().to_owned(), Adapters::default(), None, None);
        let workspace = "layout-inplace";
        let transport = Cdp::connect(port, &path).await.unwrap();
        let mut browser = Browser::new(None, port, path, transport);
        browser.targets.insert("t1".into());
        browser.selected = "t1".into();
        let browser_id = browser.id.clone();

        let binding_before = {
            let mut ws = browsers.lock_or_create_workspace(workspace).await;
            ws.active = "private".into();
            ws.profiles.insert("private".into(), browser);
            ws.revision = 5;
            ws.binding()
        };

        let live = browsers.live_state_for(workspace);
        let mut layout_rx = live.layout_tx.subscribe();
        let request = protocol::Request {
            protocol_version: 1,
            request_id: "req-layout".into(),
            instance_id: "inst".into(),
            application_id: "app".into(),
            workspace_id: workspace.into(),
            client_id: "native-user".into(),
            state_root: root.path().display().to_string(),
            service_epoch: None,
            deadline_ms: protocol::now_ms() + 5000,
            expected_binding: None,
            authority: None,
            method: "panel_action".into(),
            params: json!({
                "selection": {
                    "browser_id": browser_id,
                    "target_id": "t1",
                    "binding_id": binding_before,
                },
                "input": {
                    "action": "layout",
                    "size": {"width": 1440, "height": 900, "dpr": 2.0, "mobile": false}
                }
            }),
        };
        let dispatched = AtomicBool::new(false);
        let reply = browsers.panel_action(&request, &dispatched).await.unwrap();
        assert_eq!(reply["binding_id"], binding_before, "set_panel_layout must NOT bump ws.revision");
        assert_eq!(
            *layout_rx.borrow_and_update(),
            Some(size(1440, 900, 2.0, false)),
            "set_panel_layout must notify screencast via layout_tx"
        );
        server.abort();
    }

    #[tokio::test]
    async fn background_tabs_execute_concurrently_without_changing_selected_tab() {
        use super::*;
        use futures_util::{SinkExt, StreamExt};
        use tokio::net::TcpListener;
        use tokio_tungstenite::{accept_async, tungstenite::Message};

        assert!(same_browser_binding("ep:b1:5", "ep:b1:6") && !same_browser_binding("ep:b1:5", "ep:b2:5"));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = format!("/devtools/browser/{}", uuid::Uuid::new_v4());
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_async(stream).await else { return };
                    let mut target = String::new();
                    while let Some(Ok(Message::Text(text))) = ws.next().await {
                        let Ok(req) = serde_json::from_str::<Value>(&text) else { continue };
                        let result = match req["method"].as_str().unwrap_or("") {
                            "Target.attachToTarget" => {
                                target = req["params"]["targetId"].as_str().unwrap_or("").into();
                                json!({"sessionId": format!("s-{target}")})
                            }
                            "Runtime.evaluate" => {
                                tokio::time::sleep(Duration::from_millis(120)).await;
                                json!({"result": {"type": "string", "value": format!("from-{target}")}})
                            }
                            _ => json!({}),
                        };
                        if ws.send(Message::Text(json!({"id": req["id"], "result": result}).to_string().into())).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let root = tempfile::tempdir().unwrap();
        let browsers = Browsers::new(None, root.path().to_owned(), Adapters::default(), None, None);
        let mut browser = Browser::new(None, port, path.clone(), Cdp::connect(port, &path).await.unwrap());
        for t in ["t1", "t2", "t3"] { browser.targets.insert(t.into()); }
        browser.selected = "t1".into();
        let binding = {
            let mut ws = browsers.lock_or_create_workspace("bg").await;
            ws.active = "private".into();
            ws.profiles.insert("private".into(), browser);
            ws.revision = 1;
            ws.binding()
        };
        let req = |id: &str, tab: &str| protocol::Request {
            protocol_version: 1, request_id: id.into(), instance_id: "i".into(), application_id: "a".into(),
            workspace_id: "bg".into(), client_id: "agent".into(), state_root: root.path().display().to_string(),
            service_epoch: None, deadline_ms: protocol::now_ms() + 5000, expected_binding: None, authority: None,
            method: "direct_exec".into(),
            params: json!({"action":"run","profile":"private","binding_id":binding,"tab":tab,"background_tab":true,"js":"'ok'"}),
        };
        let (ra, rb, da, db) = (req("a", "t2"), req("b", "t3"), AtomicBool::new(false), AtomicBool::new(false));
        let started = std::time::Instant::now();
        let (oa, ob) = tokio::join!(browsers.direct_exec(&ra, &da), browsers.direct_exec(&rb, &db));
        let (oa, ob) = (oa.unwrap(), ob.unwrap());
        assert_eq!((&oa["tab_handle"], &oa["value"]), (&json!("t2"), &json!("from-t2")));
        assert_eq!((&ob["tab_handle"], &ob["value"]), (&json!("t3"), &json!("from-t3")));
        assert!(started.elapsed() < Duration::from_millis(220), "expected parallel execution");
        assert_eq!(browsers.lock_workspace("bg").await.unwrap().selected().unwrap().selected, "t1");
        server.abort();
    }

    #[tokio::test]
    async fn external_browser_reuses_single_cdp_websocket_across_panel_switch_and_background() {
        use super::*;
        use futures_util::{SinkExt, StreamExt};
        use tokio::net::TcpListener;
        use tokio_tungstenite::{accept_async, tungstenite::Message};

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = format!("/devtools/browser/{}", uuid::Uuid::new_v4());
        let endpoint = format!("ws://127.0.0.1:{port}{path}");
        let connects = Arc::new(AtomicUsize::new(0));
        let connects_srv = Arc::clone(&connects);
        let methods = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let methods_srv = Arc::clone(&methods);
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                connects_srv.fetch_add(1, Ordering::SeqCst);
                let methods_conn = Arc::clone(&methods_srv);
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_async(stream).await else { return };
                    while let Some(Ok(Message::Text(text))) = ws.next().await {
                        let Ok(req) = serde_json::from_str::<Value>(&text) else { continue };
                        let method = req["method"].as_str().unwrap_or("");
                        methods_conn.lock().unwrap().push(method.to_owned());
                        let result = match method {
                            "Browser.getVersion" => json!({"product": "Comet/136"}),
                            "Target.attachToTarget" => json!({"sessionId": "s-comet"}),
                            "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "f1", "loaderId": "l1"}}}),
                            "Page.createIsolatedWorld" => json!({"executionContextId": 7}),
                            "Runtime.evaluate" => json!({"result": {"value": {"width": 1280, "height": 800, "scale": 1.0, "dpr": 2.0}}}),
                            _ => json!({}),
                        };
                        if ws.send(Message::Text(json!({"id": req["id"], "result": result}).to_string().into())).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let root = tempfile::tempdir().unwrap();
        let browsers = Browsers::new(None, root.path().to_owned(), Adapters::default(), None, None);
        let mut browser = Browser::new(None, port, path.clone(), Cdp::connect(port, &path).await.unwrap());
        browser.targets.insert("t1".into());
        browser.selected = "t1".into();
        let browser_id = browser.id.clone();
        let binding = {
            let mut ws = browsers.lock_or_create_workspace("comet-ws").await;
            ws.active = "comet".into();
            ws.profiles.insert("comet".into(), browser);
            ws.revision = 1;
            ws.binding()
        };
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // 1. Re-switching to already-attached Comet must reuse existing WebSocket (no 2nd connect).
        let sw_req = protocol::Request {
            protocol_version: 1, request_id: "sw".into(), instance_id: "i".into(), application_id: "a".into(),
            workspace_id: "comet-ws".into(), client_id: "native-user-comet-ws".into(), state_root: root.path().display().to_string(),
            service_epoch: None, deadline_ms: protocol::now_ms() + 5000, expected_binding: None, authority: None,
            method: "switch_profile".into(),
            params: json!({"profile": "comet", "binding_id": binding, "consent": true, "endpoint": endpoint}),
        };
        browsers.dispatch(&sw_req).await.unwrap();

        // 2. Panel input (wheel/click) on Comet must share browser.transport (no 2nd connect).
        let panel_req = protocol::Request {
            protocol_version: 1, request_id: "pa".into(), instance_id: "i".into(), application_id: "a".into(),
            workspace_id: "comet-ws".into(), client_id: "native-user-comet-ws".into(), state_root: root.path().display().to_string(),
            service_epoch: None, deadline_ms: protocol::now_ms() + 5000, expected_binding: None, authority: None,
            method: "panel_action".into(),
            params: json!({
                "selection": {"browser_id": browser_id, "target_id": "t1", "binding_id": binding},
                "input": {"action": "wheel", "x": 100.0, "y": 100.0, "delta_x": 0.0, "delta_y": 120.0}
            }),
        };
        browsers.dispatch(&panel_req).await.unwrap();

        // 3. Background tab command on Comet must also share browser.transport (no 2nd connect).
        let bg_req = protocol::Request {
            protocol_version: 1, request_id: "bg".into(), instance_id: "i".into(), application_id: "a".into(),
            workspace_id: "comet-ws".into(), client_id: "agent".into(), state_root: root.path().display().to_string(),
            service_epoch: None, deadline_ms: protocol::now_ms() + 5000, expected_binding: None, authority: None,
            method: "direct_exec".into(),
            params: json!({"action": "run", "profile": "comet", "binding_id": binding, "tab": "t1", "background_tab": true, "js": "1"}),
        };
        browsers.dispatch(&bg_req).await.unwrap();

        // 4. Responsive panel layout resize and native reset on Comet must share browser.transport (no 2nd connect).
        let layout_req = protocol::Request {
            protocol_version: 1, request_id: "lay".into(), instance_id: "i".into(), application_id: "a".into(),
            workspace_id: "comet-ws".into(), client_id: "native-user-comet-ws".into(), state_root: root.path().display().to_string(),
            service_epoch: None, deadline_ms: protocol::now_ms() + 5000, expected_binding: None, authority: None,
            method: "panel_action".into(),
            params: json!({
                "selection": {"browser_id": browser_id, "target_id": "t1", "binding_id": binding},
                "input": {"action": "layout", "size": {"width": 720, "height": 860, "dpr": 2.0, "mobile": false}}
            }),
        };
        browsers.dispatch(&layout_req).await.unwrap();
        let native_req = protocol::Request {
            request_id: "lay-native".into(),
            params: json!({
                "selection": {"browser_id": browser_id, "target_id": "t1", "binding_id": binding},
                "input": {"action": "layout", "size": null}
            }),
            ..layout_req
        };
        browsers.dispatch(&native_req).await.unwrap();

        let seen = methods.lock().unwrap().clone();
        assert!(seen.iter().any(|m| m == "Emulation.setDeviceMetricsOverride"), "external layout must apply emulation metrics");
        assert!(seen.iter().any(|m| m == "Emulation.clearDeviceMetricsOverride"), "native reset must clear emulation metrics");
        assert!(!seen.iter().any(|m| m == "Browser.setContentsSize"), "external layout must never resize native browser window");
        assert_eq!(connects.load(Ordering::SeqCst), 1, "external browser must never open extra CDP WebSockets");

        // 5. After a dropped transport, polling selection must NEVER silently reconnect (no prompt storm).
        {
            let mut ws = browsers.lock_workspace("comet-ws").await.unwrap();
            ws.profiles.get_mut("comet").unwrap().transport = None;
        }
        let sel1 = browsers.selection("comet-ws").await.unwrap();
        let sel2 = browsers.selection("comet-ws").await.unwrap();
        assert_eq!(sel1["tabs"], json!([]));
        assert_eq!(sel2["tabs"], json!([]));
        assert_eq!(connects.load(Ordering::SeqCst), 1, "selection polling must never silently reconnect external browser");
        server.abort();
    }
}

fn adopt_panel_upload_batch(root: &Path, batch: &str, names: &[String]) -> Result<Vec<String>> {
    if batch.is_empty() || batch.len() > 64 || !batch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("invalid_browser_files");
    }
    let dir = root.join("panel-uploads").join(batch);
    let mut files = Vec::with_capacity(names.len());
    for name in names {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
            return Err("invalid_browser_files");
        }
        let path = dir.join(name);
        let meta = std::fs::symlink_metadata(&path).map_err(|_| "invalid_browser_files")?;
        if !meta.is_file() {
            return Err("invalid_browser_files");
        }
        files.push(path.to_string_lossy().into_owned());
    }
    Ok(files)
}
