use crate::application_journal::{ActionBackend, ActionJournal};
use crate::cdp::{self, field, Cdp, Result};
use crate::private_profile::{PrivateProfile, Restore as PrivateRestore, Session as PrivateSession};
use crate::{
    action_journal, actions, observe, panel, private_idle, protocol, research, script, script_artifact,
    watchdog::OwnedChromium,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock, Weak};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::{watch, Mutex, OwnedMutexGuard, Semaphore};
use uuid::Uuid;

pub const METHODS: &[&str] = &[
    "launch_browser",
    "open_tab",
    "list_tabs",
    "observe_tab",
    "disconnect_browser",
    "close_browser",
    "browser_selection",
    "recover_private_drafts",
    "switch_profile",
    "detach_profile",
    "select_tab",
    "list_user_tabs",
    "claim_user_tab",
    "query_tab",
    "submission_context",
    "confirm_submission",
    "preview_tab",
    "capture_tab",
    "panel_action",
    "browser_adapters",
    "read_page",
];
const MAX_UNCONFIGURED_BROWSERS: usize = 16;
const MAX_TABS: usize = 32;
const PROFILE_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
// Managed profiles may start an SSH or Docker command before CDP responds.
const MACHINE_PROFILE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Reading the selected tab. The attached limit stays inside `PROFILE_PROBE_TIMEOUT`.
const TAB_READ_OWNED: Duration = Duration::from_secs(2);
const TAB_READ_ATTACHED: Duration = Duration::from_millis(600);
/// A newly selected tab may still be launching its renderer process.
const TAB_READ_STARTUP: Duration = Duration::from_secs(8);
const TAB_READ_RETRY: Duration = Duration::from_millis(300);
/// How long a tab that failed to read is skipped before it is tried again.
const TAB_READ_COOLDOWN: Duration = Duration::from_millis(250);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostedAdapters {
    workspace_id: String,
    endpoints: HashMap<String, String>,
    embedded_target: Option<String>,
}

impl HostedAdapters {
    pub(crate) fn load(path: &str) -> Result<Self> {
        if !Path::new(path).is_absolute() {
            return Err("expected an absolute path");
        }
        let file = std::fs::File::open(path).map_err(|_| "could not read adapter configuration")?;
        let mut data = Vec::new();
        file.take(8193)
            .read_to_end(&mut data)
            .map_err(|_| "could not read adapter configuration")?;
        let config: Self =
            serde_json::from_slice(&data).map_err(|_| "invalid adapter configuration")?;
        let ports: BTreeSet<_> = config
            .endpoints
            .values()
            .map(|endpoint| cdp::endpoint_port(endpoint).ok_or("expected a loopback CDP endpoint"))
            .collect::<Result<_>>()?;
        if data.len() > 8192
            || config.workspace_id.is_empty()
            || config.workspace_id.len() > protocol::limit("id_bytes")
            || config.endpoints.keys().any(|name| !hosted_profile(name))
            || ports.len() != config.endpoints.len()
            || config.endpoints.contains_key("embedded") != config.embedded_target.is_some()
            || config.embedded_target.as_ref().is_some_and(|target| {
                target.is_empty()
                    || target.len() > protocol::limit("id_bytes")
                    || !target
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
        {
            return Err("invalid adapter configuration");
        }
        Ok(config)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineAdapter {
    endpoint: String,
    #[serde(flatten)]
    transfer: crate::workstation_transfer::Transfer,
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
        let metadata = std::fs::symlink_metadata(&value.transfer.transfer).ok()?;
        if bytes.len() > 8192 || cdp::endpoint_port(&value.endpoint).is_none() || !value.transfer.transfer.is_absolute()
            || !value.transfer.guest_transfer.is_absolute()
            || !metadata.is_dir() || metadata.uid() != crate::state::uid() || metadata.mode() & 0o077 != 0 {
            return None;
        }
        Some(value)
    }
}

fn hosted_profile(name: &str) -> bool {
    matches!(name, "docker" | "machine" | "remote" | "embedded")
}

#[derive(Default)]
pub(crate) struct Adapters {
    pub lightpanda: Option<PathBuf>,
    pub curl: Option<PathBuf>,
    pub hosted: Option<HostedAdapters>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenTab {
    browser_id: String,
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObserveTab {
    browser_id: String,
    target_id: String,
    #[serde(default)]
    compact: bool,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabQuery {
    selection: SelectionRef,
    selector: String,
    frame_id: Option<String>,
    text: Option<String>,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
    wait_for: Option<String>,
    url: Option<String>,
    #[serde(default)]
    console: bool,
    value_probe: Option<crate::input_evidence::Probe>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ImageFormat {
    Jpeg,
    Png,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenshotRequest {
    selection: SelectionRef,
    format: ImageFormat,
    quality: u8,
    max_width: u64,
    #[serde(default)]
    full_page: bool,
    clip: Option<ScreenshotClip>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenshotClip {
    x: u64,
    y: u64,
    width: u64,
    height: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingRef {
    binding_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PanelRequest {
    selection: SelectionRef,
    viewport: Option<panel::Size>,
    input: panel::Input,
}

#[derive(Default)]
struct Workspace {
    active: String,
    before_machine: Option<String>,
    profiles: HashMap<String, Browser>,
    revision: u64,
    binding_epoch: Option<String>,
}

impl Workspace {
    fn selected(&self) -> Option<&Browser> {
        self.profiles.get(&self.active)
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
    width: u64,
    height: u64,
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

pub struct Browsers {
    executable: Option<PathBuf>,
    root: PathBuf,
    workspaces: std::sync::Mutex<HashMap<String, Arc<Mutex<Workspace>>>>,
    live_bindings: RwLock<HashMap<String, String>>,
    input_activity: RwLock<HashMap<String, Arc<AtomicU64>>>,
    launch_lock: Mutex<()>,
    browser_capacity: usize,
    claim_lock: Mutex<()>,
    screencasts: Mutex<HashMap<String, ScreencastHandle>>,
    revision: AtomicU64,
    adapters: Adapters,
    research_slots: Semaphore,
    canary_epoch: Option<String>,
    initial_profile: String,
    private_epoch: Option<String>,
    standalone_epoch: Option<String>,
    pub action_backend: ActionBackend,
    pub scripts: script::Registry,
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
        matches!(self.action_backend, ActionBackend::Application | ActionBackend::Standalone)
            .then_some(if self.adapters.curl.is_some() { "curl" } else { "native" })
    }

    pub(crate) async fn decision_evidence(&self,request:&protocol::Request,observation:Option<&str>)->Result<(Value,Value)> {
        let ws=self.lock_workspace(&request.workspace_id).await.ok_or("browser_not_launched")?;
        let browser=ws.selected().filter(|b|b.online).ok_or("cdp_unavailable")?;
        if request.method == "close_tab" {
            let target = request.params["target_id"].as_str().ok_or("invalid_params")?;
            if request.params["binding_id"] != ws.binding() || request.params["browser_id"] != browser.id {
                return Err("browser_binding_changed");
            }
            if !browser.targets.contains(target) { return Err("target_not_owned"); }
            let mut cdp = browser.connect().await?;
            let targets = cdp.call(None,"Target.getTargets",json!({})).await?;
            let tab = targets["targetInfos"].as_array().and_then(|tabs|tabs.iter().find(|tab|tab["targetId"]==target))
                .ok_or("target_not_owned")?;
            return Ok((json!({"binding_id":ws.binding(),"browser_id":browser.id,"target_id":target,"profile":ws.active}),
                json!({"url":tab["url"],"controls":[],"text":[]})));
        }
        if request.params["browser_id"].as_str().is_some_and(|id|id!=browser.id)
            || request.params["target_id"].as_str().is_some_and(|id|id!=browser.selected) {return Err("browser_binding_changed");}
        let snapshot=browser.observations.get(&browser.selected).filter(|(at,s)|at.elapsed()<Duration::from_secs(30)&&observation.is_none_or(|id|s["observation_id"]==id)).map(|(_,s)|s.clone());
        if observation.is_some()&&snapshot.is_none(){return Err("observation_stale");}
        Ok((json!({"binding_id":ws.binding(),"browser_id":browser.id,"target_id":browser.selected,"profile":ws.active}),snapshot.map(observe::expanded).unwrap_or(Value::Null)))
    }
    pub fn new(
        executable: Option<PathBuf>,
        root: PathBuf,
        action_backend: ActionBackend,
        adapters: Adapters,
        managed: Option<(String, String)>,
        private_epoch: Option<String>,
        standalone_epoch: Option<String>,
    ) -> Self {
        let (canary_epoch, initial_profile) = managed.map_or_else(
            || (None, String::new()),
            |(epoch, profile)| (Some(epoch), profile),
        );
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
            launch_lock: Mutex::new(()),
            browser_capacity,
            claim_lock: Mutex::new(()),
            screencasts: Mutex::new(HashMap::new()),
            revision: AtomicU64::new(0),
            adapters,
            research_slots: Semaphore::new(2),
            canary_epoch,
            initial_profile,
            private_epoch,
            standalone_epoch,
            action_backend,
            scripts: script::Registry::default(),
        }
    }

    fn next_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn empty_workspace(&self) -> Workspace {
        Workspace {
            active: self.initial_profile.clone(),
            binding_epoch: self.standalone_epoch.clone().or_else(|| self.canary_epoch.clone()),
            ..Workspace::default()
        }
    }

    fn save_managed_profile(&self, workspace: &str, profile: &str) -> Result<()> {
        if self.canary_epoch.is_some() {
            crate::state::save_managed_profile(&self.root, profile)
                .map_err(|_| "browser_profile_state_unavailable")?;
        } else if self.standalone_epoch.is_some() {
            let mut state = crate::state::load_personal_workspace(&self.root, workspace)
                .map_err(|_| "browser_profile_state_unavailable")?;
            let active = matches!(profile, "chrome" | "comet").then(|| profile.to_owned());
            if state.active != active {
                state.active = active;
                crate::state::save_personal_workspace(&self.root, workspace, &state)
                    .map_err(|_| "browser_profile_state_unavailable")?;
            }
        }
        Ok(())
    }

    fn forget_managed_personal_tabs(&self, workspace: &str, profile: &str) -> Result<()> {
        if !matches!(profile, "chrome" | "comet") { return Ok(()); }
        if self.canary_epoch.is_some() {
            crate::state::forget_personal_tabs(&self.root, profile)
                .map_err(|_| "browser_profile_state_unavailable")?;
        } else if self.standalone_epoch.is_some() {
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
        if matches!(profile, "chrome" | "comet") && (self.canary_epoch.is_some() || self.standalone_epoch.is_some()) {
            browser.save_personal_selection(&self.root, self.standalone_epoch.as_ref().map(|_| workspace), profile, selected, include_claim)?;
        }
        Ok(())
    }

    fn hosted_endpoints(&self, workspace: &str) -> Option<&HashMap<String, String>> {
        self.adapters
            .hosted
            .as_ref()
            .filter(|hosted| hosted.workspace_id == workspace)
            .map(|hosted| &hosted.endpoints)
    }

    fn research_backends(&self) -> Vec<&'static str> {
        if !matches!(
            self.action_backend,
            ActionBackend::Application | ActionBackend::Standalone
        ) {
            return Vec::new();
        }
        let mut backends = vec!["chromium"];
        if self.adapters.lightpanda.is_some() {
            backends.push("lightpanda");
        }
        if self.adapters.curl.is_some() {
            backends.push("http");
        }
        backends
    }

    async fn read_page(&self, request: &protocol::Request) -> Result<Value> {
        if !matches!(
            self.action_backend,
            ActionBackend::Application | ActionBackend::Standalone
        ) {
            return Err("research_backend_unavailable");
        }
        let input: research::ReadPage =
            serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
        if !(1..=research::MAX_CHARS).contains(&input.max_chars) || input.title_contains.len() > 200
            || input.records.as_ref().is_some_and(|query| !query.valid()
                || !input.title_contains.is_empty() || !matches!(input.backend, research::Backend::Http)) {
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
            research::Backend::Lightpanda => {
                research::lightpanda(
                    self.adapters
                        .lightpanda
                        .as_deref()
                        .ok_or("research_backend_unavailable")?,
                    &input,
                )
                .await
            }
            research::Backend::Chromium => {
                let browser = Browser::launch(self.executable.as_deref().ok_or("local_chromium_unavailable")?, &self.root, true).await?;
                // The watchdog closes the browser and removes its profile if the
                // request times out while either extraction or shutdown is pending.
                let remaining = request.deadline_ms.saturating_sub(protocol::now_ms()).saturating_sub(200);
                let result = browser.research_page(&input, Duration::from_millis(remaining)).await;
                let closed = browser.close().await;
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

    async fn stop_screencast(&self, workspace: &str) {
        if let Some(handle) = self.screencasts.lock().await.remove(workspace) {
            let _ = handle.stop.send(true);
        }
    }

    async fn stream_preview(
        &self,
        request: &protocol::Request,
        preview: PreviewRequest,
    ) -> Result<(Value, Vec<u8>)> {
        let since = preview.since_sequence.unwrap_or(0);
        let quality = preview.quality.unwrap_or(78).clamp(50, 95);
        let wait_ms = preview.wait_ms.unwrap_or(1500).min(2500);
        let (port, path, document, size, owned) = {
            let ws = self
                .lock_workspace(&request.workspace_id)
                .await
                .ok_or("browser_not_launched")?;
            self.publish_binding(&request.workspace_id, ws.binding());
            let b = ws.selected().ok_or("browser_not_launched")?;
            if ws.binding() != preview.binding_id
                || !b.online
                || b.id != preview.browser_id
                || b.selected != preview.target_id
                || !b.targets.contains(&preview.target_id)
            {
                return Err("browser_binding_changed");
            }
            (
                b.port,
                b.path.clone(),
                b.selected_document.clone(),
                b.viewport,
                b.owned(),
            )
        };
        let last_input_ms = self.input_activity_for(&request.workspace_id);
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
                    document,
                    expected_size: size,
                    owned,
                    binding_id: preview.binding_id.clone(),
                    browser_id: preview.browser_id.clone(),
                    target_id: preview.target_id.clone(),
                    quality,
                    last_poll_ms: Arc::clone(&last_poll_ms),
                    last_input_ms: Arc::clone(&last_input_ms),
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
                    return Ok((
                        json!({
                            "binding_id": frame.binding_id,
                            "browser_id": frame.browser_id,
                            "target_id": frame.target_id,
                            "width": frame.width,
                            "height": frame.height,
                            "content_type": "image/jpeg",
                            "byte_length": frame.bytes.len(),
                            "sequence": frame.sequence,
                        }),
                        frame.bytes.clone(),
                    ));
                }
                Some(Err(code)) => {
                    self.stop_screencast(&request.workspace_id).await;
                    return Err(code);
                }
                _ => {}
            }
            if wait_ms == 0 {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            if tokio::time::timeout(remaining, rx.changed()).await.is_err() {
                break;
            }
            if rx.has_changed().is_err() && rx.borrow().is_none() {
                break;
            }
        }
        if !self.binding_matches(&request.workspace_id, &preview.binding_id) {
            self.stop_screencast(&request.workspace_id).await;
            return Err("browser_binding_changed");
        }
        Ok((
            json!({
                "binding_id": preview.binding_id,
                "browser_id": preview.browser_id,
                "target_id": preview.target_id,
                "unchanged": true,
                "sequence": since,
                "byte_length": 0,
            }),
            Vec::new(),
        ))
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
                if preview.since_sequence.is_some() {
                    return self.stream_preview(request, preview).await;
                }
                let quality = preview.quality.unwrap_or(82).clamp(50, 95);
                (
                    SelectionRef {
                        browser_id: preview.browser_id,
                        target_id: preview.target_id,
                        binding_id: preview.binding_id,
                    },
                    ImageFormat::Jpeg,
                    quality,
                    0,
                    protocol::limit("frame_bytes"),
                    false,
                    None,
                )
            };
        let (port, path, document, size) = {
            let ws = self
                .lock_workspace(&request.workspace_id)
                .await
                .ok_or("browser_not_launched")?;
            let b = ws.selected().ok_or("browser_not_launched")?;
            if ws.binding() != p.binding_id
                || !b.online
                || b.id != p.browser_id
                || b.selected != p.target_id
                || !b.targets.contains(&p.target_id)
            {
                return Err("browser_binding_changed");
            }
            (
                b.port,
                b.path.clone(),
                b.selected_document.clone(),
                b.viewport,
            )
        };
        // This connection never owns the workspace command transport.
        let mut cdp = Cdp::connect(port, &path, false).await?;
        let session = cdp.attach(&p.target_id).await?;
        let (frame_id, loader) = main_frame(&mut cdp, &session).await?;
        if loader != document {
            return Err("browser_binding_changed");
        }
        let viewport = panel::Viewport::read(&mut cdp, &session, &frame_id).await?;
        if Some(viewport.size) != size {
            return Err("browser_binding_changed");
        }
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
            let metrics = cdp
                .call(Some(&session), "Page.getLayoutMetrics", json!({}))
                .await?;
            let viewport = &metrics["cssVisualViewport"];
            let mut x = viewport["pageX"]
                .as_f64()
                .ok_or("preview_geometry_unavailable")?;
            let mut y = viewport["pageY"]
                .as_f64()
                .ok_or("preview_geometry_unavailable")?;
            if full_page {
                let content = &metrics["cssContentSize"];
                x = 0.0;
                y = 0.0;
                width = content["width"]
                    .as_u64()
                    .ok_or("preview_geometry_unavailable")?;
                height = content["height"]
                    .as_u64()
                    .ok_or("preview_geometry_unavailable")?;
                params["captureBeyondViewport"] = json!(true);
            } else if let Some(clip) = clip {
                if clip.width == 0
                    || clip.height == 0
                    || clip.x.saturating_add(clip.width) > width
                    || clip.y.saturating_add(clip.height) > height
                {
                    return Err("invalid_screenshot_clip");
                }
                x += clip.x as f64;
                y += clip.y as f64;
                width = clip.width;
                height = clip.height;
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
        if panel::Viewport::read(&mut cdp, &session, &frame_id)
            .await?
            .size
            != viewport.size
            || main_frame(&mut cdp, &session).await?.1 != document
        {
            return Err("browser_binding_changed");
        }
        if self
            .lock_workspace(&request.workspace_id)
            .await
            .is_none_or(|ws| ws.binding() != p.binding_id)
        {
            return Err("browser_binding_changed");
        }
        Ok((
            json!({"binding_id": p.binding_id, "browser_id": p.browser_id, "target_id": p.target_id,
                   "width": width, "height": height, "content_type": content_type, "byte_length": bytes.len()}),
            bytes,
        ))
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
                if self.private_session_retention() && (matches!(method,
                    "open_tab" | "list_tabs" | "observe_tab" | "query_tab" | "select_tab"
                    | "panel_action" | "run_script" | "submission_context" | "confirm_submission"
                ) || actions::DISPATCH_METHODS.contains(&method)) {
                    if let Some(ws) = self.lock_workspace(&request.workspace_id).await {
                        if let Some(browser) = ws.selected() {
                            browser.note_private_use(&request.workspace_id)?;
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
        if result.is_err() && dispatched.load(Ordering::Relaxed) {
            eprintln!("browser uncertain method={} cause={}", request.method, result.as_ref().unwrap_err());
            Err("action_outcome_uncertain")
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

    async fn suspend_idle_private(
        &self,
        request: &protocol::Request,
        candidate: &private_idle::Candidate,
        blank_only: Option<bool>,
        dispatched: &AtomicBool,
    ) -> Result<bool> {
        let workspace = &candidate.workspace_id;
        let Some(mut ws) = self.try_workspace(workspace) else { return Ok(false) };
        let verified = tokio::time::timeout(PROFILE_PROBE_TIMEOUT, async {
            let profile = PrivateProfile::for_workspace(&self.root, workspace, false).ok()?;
            let saved = profile.load().ok()??;
            let (owner, last_use) = profile.last_use().ok()?;
            if owner.as_ref().is_some_and(|owner| owner != workspace)
                || !crate::private_profile::idle(last_use, protocol::now_ms())
                || saved.browser_id != candidate.browser_id || !profile.running().ok()?
                || ws.profiles.get("private").is_some_and(|browser|
                    browser.id != saved.browser_id || browser.path != saved.debugger_path)
                || profile.restore().ok()?.is_some()
                || crate::draft_checkpoint::protects(&profile)
            {
                return None;
            }
            let (port, path) = endpoint(&profile.endpoint().ok()?)?;
            if path != saved.debugger_path {
                return None;
            }
            let mut cdp = Cdp::connect(port, &path, true).await.ok()?;
            let pages = private_idle::pages(&mut cdp).await.ok()?;
            if blank_only.is_some_and(|blank_only| blank_only != pages.iter().all(private_idle::Page::blank))
                || !private_idle::safe_to_suspend(&mut cdp, &pages).await.ok()?
            {
                return None;
            }
            let mut fingerprints: Vec<_> = pages.iter().filter(|page| page.restorable(&saved.targets))
                .map(private_idle::Page::fingerprint).collect();
            fingerprints.sort();
            Some((profile, path, cdp, fingerprints))
        }).await;
        let Ok(Some((profile, path, mut cdp, fingerprints))) = verified else { return Ok(false) };
        let Ok(journal) = action_journal::Journal::lock_read(&self.root) else { return Ok(false) };
        if journal.protects_workspace(workspace, request).unwrap_or(true)
            || crate::draft_checkpoint::protects(&profile)
            || request.method == private_idle::RECOVER
                && !request.params["binding_id"].as_str().is_some_and(|binding|
                    self.binding_matches(&request.workspace_id, binding))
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
        let _ = tokio::time::timeout(Duration::from_millis(400), cdp.call(None, "Browser.close", json!({}))).await;
        drop(journal);
        tokio::time::timeout(Duration::from_secs(2), async {
            while profile.running().map_err(|_| "browser_profile_state_unavailable")? {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Ok::<_, &'static str>(())
        }).await.map_err(|_| "browser_cleanup_unconfirmed")??;
        dispatched.store(false, Ordering::Relaxed);
        ws.profiles.remove("private");
        if ws.active == "private" {
            ws.revision = self.next_revision();
        }
        Ok(true)
    }

    async fn run(&self, request: &protocol::Request, dispatched: &AtomicBool, freed_slot: &AtomicBool) -> Result<Value> {
        let recovering = request.method == private_idle::RECOVER;
        if private_idle::LOCAL_METHODS.contains(&request.method.as_str()) {
            let actor = if request.method == private_idle::VIEW { "user" } else { "agent" };
            if !self.private_session_retention() || self.action_backend != ActionBackend::Standalone
                || request.client_id != format!("native-{actor}-{}", request.workspace_id)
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
                let closed = self.suspend_idle_private(request, &candidate, None, dispatched).await?;
                return Ok(json!({"closed":closed}));
            }
            if request.method == private_idle::VIEW {
                let selection: BindingRef = serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                if let Some(ws) = self.lock_workspace(&request.workspace_id).await {
                    if ws.binding() == selection.binding_id {
                        if let Some(browser) = ws.selected() {
                            browser.note_private_use(&request.workspace_id)?;
                        }
                    }
                }
                return Ok(json!({}));
            }
        }
        if request.method == "recover_private_drafts" {
            if self.private_epoch.is_none()
                || request.params != json!({})
                || request.client_id != format!("native-user-{}", request.workspace_id)
            {
                return Err("draft_recovery_requires_owner");
            }
            let drafts = match PrivateProfile::for_workspace(&self.root, &request.workspace_id, false) {
                Ok(profile) => crate::draft_checkpoint::read(&profile).map_err(|_| "browser_drafts_unavailable")?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(_) => return Err("browser_drafts_unavailable"),
            };
            return Ok(json!({"drafts":drafts,"input_sent":false}));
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
                        ws.active = ws.before_machine.take().unwrap_or_else(|| self.initial_profile.clone());
                        ws.revision = self.next_revision();
                    }
                }
            }
            if machine.is_some() && !matches!(request.method.as_str(), "browser_selection" | "browser_adapters" | "switch_profile")
                && self.lock_workspace(&request.workspace_id).await.is_none_or(|ws| ws.active != "machine") {
                return Err("machine_browser_unavailable");
            }
        }
        if request.method == "close_tab" {
            return self.close_tab(request, dispatched).await;
        }
        if matches!(request.method.as_str(),"submission_context"|"confirm_submission") {return self.submission_confirmation(request).await;}
        if request.method == "query_tab" {
            return self.query_tab(request).await;
        }
        if matches!(request.method.as_str(), "list_user_tabs" | "claim_user_tab") {
            return self.user_tabs(request).await;
        }
        if request.method == "read_page" {
            return self.read_page(request).await;
        }
        if request.method == "browser_adapters" {
            if request.params != json!({}) {
                return Err("invalid_params");
            }
            let hosted_profiles: BTreeSet<_> = self
                .hosted_endpoints(&request.workspace_id)
                .into_iter()
                .flat_map(|endpoints| endpoints.keys())
                .collect();
            return Ok(
                json!({"research": self.research_backends(), "hosted_profiles": hosted_profiles}),
            );
        }
        if action_journal::CONTROL_METHODS.contains(&request.method.as_str()) {
            if !matches!(self.action_backend,ActionBackend::Standalone|ActionBackend::Fixture) {
                return Err("unsupported_method");
            }
            // A user can edit the live tab outside the panel during takeover.
            let mut workspace = if request.method == "release_control"
                && request.client_id == format!("native-user-{}", request.workspace_id)
            {
                self.lock_workspace(&request.workspace_id).await
            } else {
                None
            };
            let result = action_journal::control(&self.root, request)?;
            if let Some(workspace) = workspace.as_mut() {
                for browser in workspace.profiles.values_mut() {
                    browser.observations.clear();
                }
            }
            return Ok(result);
        }
        if actions::METHODS.contains(&request.method.as_str()) {
            if self.action_backend == ActionBackend::Disabled {
                return Err("fixture_actions_unavailable");
            }
            return self.action(request, dispatched).await;
        }
        if request.method == "panel_action" {
            return self.panel_action(request, dispatched).await;
        }
        if request.method == "run_script" {
            if !self.scripts_available() {
                return Err("script_runner_unavailable");
            }
            return script::run(self, request, dispatched).await;
        }
        if request.method == "browser_selection" {
            if request.params != json!({}) {
                return Err("invalid_params");
            }
            let mut selection = self.selection(&request.workspace_id).await?;
            selection["tab_count"] = json!(selection["tabs"].as_array().map_or(0, Vec::len));
            selection["tab_limit"] = json!(MAX_TABS);
            if matches!(self.action_backend,ActionBackend::Standalone | ActionBackend::Fixture) {
                selection["input_status"] = crate::journal_store::status(&self.root);
            }
            if machine.is_some() {
                selection["available_profiles"] = json!(["machine"]);
                if selection["profile"] != "machine" {
                    selection["browser_id"] = Value::Null;
                    selection["target_id"] = Value::Null;
                    selection["tabs"] = json!([]);
                }
            } else if self.canary_epoch.is_some() {
                selection["available_profiles"] = json!(["private", "chrome", "comet"]);
            } else if let Some(endpoints) = self.hosted_endpoints(&request.workspace_id) {
                let profiles: BTreeSet<_> = endpoints.keys().collect();
                selection["available_profiles"] = json!(profiles);
            }
            return Ok(selection);
        }
        let workspace = &request.workspace_id;
        let method = request.method.as_str();
        if method == "launch_browser" || method == "switch_profile" || recovering {
            if machine.is_some() && (method != "switch_profile" || request.params["profile"] != "machine") {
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
                if self.canary_epoch.is_some() && machine.is_none()
                    && !matches!(p.profile.as_str(), "private" | "chrome" | "comet")
                {
                    return Err("browser_adapter_unavailable");
                }
                let endpoint = match (p.profile.as_str(), p.consent, p.endpoint) {
                    ("machine", false, None) if machine.is_some() =>
                        machine.as_ref().map(|adapter| adapter.endpoint.clone()),
                    ("chrome" | "comet" | "cdp", true, Some(endpoint)) => Some(endpoint),
                    ("chrome" | "comet" | "cdp", false, _) => {
                        return Err("browser_profile_consent_required")
                    }
                    ("chrome" | "comet" | "cdp", true, None) => return Err("cdp_invalid_endpoint"),
                    (name, false, None) if hosted_profile(name) => Some(
                        self.hosted_endpoints(workspace)
                            .and_then(|endpoints| endpoints.get(name))
                            .ok_or("browser_adapter_unavailable")?
                            .clone(),
                    ),
                    (
                        "electron" | "desktop" | "webview" | "safari" | "webkit" | "lightpanda"
                        | "http",
                        _,
                        _,
                    ) => return Err("browser_adapter_unavailable"),
                    (_, false, None) => None,
                    _ => return Err("invalid_params"),
                };
                (p.profile, endpoint)
            } else if request.params != json!({}) {
                return Err("invalid_params");
            } else {
                let active = current_ws.as_deref().map_or(self.initial_profile.as_str(), |ws| ws.active.as_str());
                let retained = if active.is_empty() && self.standalone_epoch.is_some() {
                    crate::state::load_personal_workspace(&self.root, workspace)
                        .map_err(|_| "browser_profile_state_unavailable")?.active
                } else { None };
                if (self.canary_epoch.is_some() || self.standalone_epoch.is_some())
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
                    if !hosted_profile(name) && browser.private.is_none() {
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
                && !hosted_profile(&profile)
                && at_capacity
                && !endpoint.as_deref().and_then(cdp::endpoint_port).is_some_and(|port| same_profile_external_ports.contains(&port))
            {
                if let Some(candidates) = recovery.as_ref().filter(|_| private) {
                    'search: for blank_only in [true, false] {
                        for candidate in candidates {
                            if self.suspend_idle_private(request, candidate, Some(blank_only), dispatched).await? {
                                freed_slot.store(true, Ordering::Relaxed);
                                break 'search;
                            }
                        }
                    }
                }
                if !freed_slot.load(Ordering::Relaxed) {
                    return Err("browser_capacity_exceeded");
                }
            }
            let allow_web = matches!(
                self.action_backend,
                ActionBackend::Application | ActionBackend::Standalone
            );
            let attachment = if let Some(endpoint) = endpoint {
                if !allow_web {
                    return Err("browser_personal_profile_unavailable");
                }
                let timeout = if machine.is_some() {
                    MACHINE_PROFILE_PROBE_TIMEOUT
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
                                    || (id != workspace && (self.canary_epoch.is_some() || !matches!(profile.as_str(),"chrome"|"comet"|"cdp"))))
                        }) || (!hosted_profile(&profile)
                            && self.adapters.hosted.as_ref().is_some_and(|hosted| {
                                hosted
                                    .endpoints
                                    .values()
                                    .any(|endpoint| cdp::endpoint_port(endpoint) == Some(port))
                            }))
                        {
                            return Err("browser_profile_endpoint_conflict");
                        }
                        let mut transport = Cdp::connect(port, &path, true).await?;
                        transport
                            .call(None, "Browser.getVersion", json!({}))
                            .await?;
                        let fixed_target = if profile == "embedded" {
                            let target = self
                                .adapters
                                .hosted
                                .as_ref()
                                .and_then(|hosted| hosted.embedded_target.as_deref())
                                .ok_or("browser_adapter_unavailable")?;
                            let response = transport
                                .call(None, "Target.getTargetInfo", json!({"targetId": target}))
                                .await?;
                            if !embedded_target(&response["targetInfo"], target) {
                                return Err("browser_adapter_unavailable");
                            }
                            Some(target.to_owned())
                        } else {
                            None
                        };
                        Ok((port, path, transport, fixed_target))
                    })
                    .await
                    .unwrap_or(Err("cdp_unavailable"))?,
                )
            } else {
                None
            };
            let mut _ws_guard = self.lock_or_create_workspace(workspace).await;
            let ws: &mut Workspace = &mut *_ws_guard;
            if recovering && request.params["binding_id"] != ws.binding() {
                return Err("browser_binding_changed");
            }
            let mut changed = ws.active != profile;
            if let Some((port, path, transport, fixed_target)) = attachment {
                match ws.profiles.get_mut(&profile) {
                    Some(browser) if browser.port == port && browser.path == path => {
                        changed |= !browser.online;
                        browser.online = true;
                        browser.transport = Some(transport);
                    }
                    _ => {
                        let mut browser = Browser::new(None, port, path, transport, true);
                        browser.machine = machine.is_some();
                        if self.canary_epoch.is_some()
                            && matches!(profile.as_str(), "chrome" | "comet")
                        {
                            let retained = crate::state::load_personal_tabs(&self.root, &profile)
                                .map_err(|_| "browser_profile_state_unavailable")?;
                            if let Some(tabs) = retained.filter(|tabs| {
                                tabs.port == browser.port
                                    && tabs.debugger_path == browser.path
                                    && tabs.targets.len() <= MAX_TABS
                            }) {
                                browser.targets.extend(tabs.targets.iter().cloned());
                                if browser.targets.contains(&tabs.selected) {
                                    browser.selected = tabs.selected.clone();
                                }
                                browser.saved_personal_tabs = Some(tabs);
                            }
                        } else if self.standalone_epoch.is_some() && matches!(profile.as_str(), "chrome" | "comet") {
                            let mut retained = crate::state::load_personal_workspace(&self.root, workspace)
                                .map_err(|_| "browser_profile_state_unavailable")?;
                            if let Some(saved) = retained.profiles.remove(&profile) {
                                tokio::time::timeout(PROFILE_PROBE_TIMEOUT, browser.restore_personal_tabs(saved, false))
                                    .await.map_err(|_| "cdp_unavailable")??;
                            }
                            let selected = browser.selected.clone();
                            self.save_personal_selection(workspace, &profile, &mut browser, &selected, false)?;
                        }
                        if let Some(target) = fixed_target {
                            browser.targets.insert(target.clone());
                            browser.selected = target.clone();
                            browser.fixed_target = Some(target);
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
                        Browser::launch(executable, &self.root, allow_web).await?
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
                    previous.observations.clear();
                    if ws.active != profile {
                        previous.layout = None;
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
        if method == "detach_profile" {
            let p: BindingRef =
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
            let mut _ws_guard = self.lock_or_create_workspace(workspace).await;
            let ws: &mut Workspace = &mut *_ws_guard;
            if ws.binding() != p.binding_id {
                return Err("browser_binding_changed");
            }
            if !matches!(ws.active.as_str(), "chrome" | "comet" | "cdp") {
                return Err("browser_profile_not_personal");
            }
            self.forget_managed_personal_tabs(workspace, &ws.active)?;
            self.save_managed_profile(workspace, "private")?;
            ws.profiles.remove(&ws.active);
            ws.active = "private".into();
            ws.revision = self.next_revision();
            return Ok(json!({"binding_id": ws.binding()}));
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
            let browser = ws
                .profiles
                .get_mut(&ws.active)
                .ok_or("browser_not_launched")?;
            if !browser.online
                || browser.id != p.browser_id
                || !browser.targets.contains(&p.target_id)
            {
                return Err("target_not_owned");
            }
            if browser.selected != p.target_id {
                self.save_personal_selection(workspace, &ws.active, browser, &p.target_id, false)?;
                browser.selected = p.target_id;
                browser.save_private()?;
                browser.selected_document.clear();
                browser.viewport = None;
                browser.layout = None;
                browser.panel_transport = None;
                ws.revision = self.next_revision();
            }
            return Ok(json!({"binding_id": ws.binding()}));
        }
        let (browser_id, argument, compact) = match method {
            "open_tab" => {
                let p: OpenTab =
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                (p.browser_id, p.url, false)
            }
            "observe_tab" => {
                let p: ObserveTab =
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                (p.browser_id, p.target_id, p.compact)
            }
            _ => {
                let p: BrowserRef =
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
                (p.browser_id, String::new(), false)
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
        let browser = ws
            .profiles
            .get_mut(&ws.active)
            .ok_or("browser_not_launched")?;
        if method == "disconnect_browser" {
            browser.transport = None;
            browser.panel_transport = None;
            return Ok(json!({"browser_id": browser.id, "connected": false}));
        }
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
            None => browser.connect().await?,
        };
        if method == "open_tab" { ws.revision = self.next_revision(); }
        let mut result = browser
            .operation(&mut cdp, method, &argument, compact)
            .await;
        if result == Err("cdp_disconnected") && matches!(method, "list_tabs" | "observe_tab") {
            // A cached socket can close between calls. Retry reads on the same
            // browser and target without repeating navigation or input.
            cdp = browser.connect().await?;
            result = browser.operation(&mut cdp, method, &argument, compact).await;
        }
        if result.is_ok() {
            browser.transport = Some(cdp);
        }
        if let Ok(value) = &result {
            if method == "open_tab" {
                browser.selected = field(value, "target_id")?.to_owned();
                browser.save_private()?;
                browser.selected_document.clear();
                browser.viewport = None;
                browser.layout = None;
                browser.panel_transport = None;
                if self.standalone_epoch.is_some() {
                    let selected = browser.selected.clone();
                    if let Err(code) = self.save_personal_selection(workspace, &ws.active, browser, &selected, false) {
                        dispatched.store(true, Ordering::Relaxed);
                        return Err(code);
                    }
                }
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
        if !matches!(ws.active.as_str(), "chrome" | "comet" | "cdp") {
            return Err("browser_profile_not_personal");
        }
        let binding = ws.binding();
        let browser = ws
            .profiles
            .get_mut(&ws.active)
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
        let mut cdp = browser.connect().await?;
        let targets = cdp.call(None, "Target.getTargets", json!({})).await?;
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
            if !candidates.into_iter().any(|(id, url, title)| {
                id == claim.target_id && url == claim.url && title == claim.title
            }) {
                return Err("browser_tab_changed");
            }
            if browser.targets.len() >= MAX_TABS {
                return Err("tab_capacity_exceeded");
            }
            self.save_personal_selection(&request.workspace_id, &ws.active, browser, &claim.target_id, true)?;
            browser.targets.insert(claim.target_id.clone());
            browser.selected = claim.target_id;
            browser.selected_document.clear();
            browser.viewport = None;
            browser.layout = None;
            browser.panel_transport = None;
            ws.revision = self.next_revision();
            return Ok(json!({"binding_id": ws.binding()}));
        }
        Ok(json!({"binding_id": binding, "tabs": candidates.take(16)
            .map(|(id, url, title)| json!({"tabHandle": id, "url": url, "title": title}))
            .collect::<Vec<_>>()}))
    }

    async fn close_tab(&self, request: &protocol::Request, dispatched: &AtomicBool) -> Result<Value> {
        if self.action_backend == ActionBackend::Disabled {
            return Err("fixture_actions_unavailable");
        }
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
        if browser.fixed_target.is_some() { return Err("browser_embedded_single_tab"); }
        if !browser.online { return Err("cdp_unavailable"); }
        let journal = ActionJournal::open(&self.root, self.action_backend, request, true).await?;
        journal.authorize(request).await?;
        journal.check_navigation(request, &p.browser_id, &p.target_id).await?;
        let mut cdp = browser.connect().await?;
        // A close does not require a functioning renderer, only exact owned target identity.
        browser.refresh(&mut cdp).await?;
        if !browser.targets.contains(&p.target_id) { return Err("target_not_owned"); }
        journal.authorize(request).await?;
        if request.deadline_ms <= protocol::now_ms() { return Err("deadline_exceeded"); }
        dispatched.store(true, Ordering::Relaxed);
        let closed = cdp.call(None, "Target.closeTarget", json!({"targetId":p.target_id})).await?;
        if closed["success"] != true { return Err("tab_close_unconfirmed"); }
        loop {
            let current = cdp.call(None, "Target.getTargets", json!({})).await?;
            if current["targetInfos"].as_array().is_some_and(|tabs| !tabs.iter().any(|t| t["targetId"] == p.target_id)) { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        browser.targets.remove(&p.target_id);
        browser.observations.remove(&p.target_id);
        browser.uploads.retain(|id| id != p.target_id);
        browser.unreadable.remove(&p.target_id);
        if browser.selected == p.target_id || browser.selected.is_empty() {
            browser.selected = browser.targets.first().cloned().unwrap_or_default();
            browser.selected_document.clear();
            browser.viewport = None;
            browser.layout = None;
            browser.panel_transport = None;
            browser.download_view = None;
        }
        let selected = browser.selected.clone();
        self.save_personal_selection(&request.workspace_id, &ws.active, browser, &selected, false)?;
        browser.save_private()?;
        ws.revision = self.next_revision();
        Ok(json!({"closed":true,"browser_id":p.browser_id,"target_id":p.target_id,
            "selected_target_id":ws.selected().and_then(|b| (!b.selected.is_empty()).then_some(&b.selected)),
            "tab_count":ws.selected().map_or(0, |b| b.targets.len()),"tab_limit":MAX_TABS}))
    }

    async fn submission_confirmation(&self,request:&protocol::Request)->Result<Value> {
        let p:crate::confirmation::Query=serde_json::from_value(request.params.clone()).map_err(|_|"invalid_params")?;
        let needs_native_confirmation = request.method == "confirm_submission"
            || (!p.allow_generic && p.request_id.is_none());
        if needs_native_confirmation && !cfg!(feature="submission-confirmation") {
            return Err("confirmation_disabled");
        }
        if !matches!(self.action_backend,ActionBackend::Standalone|ActionBackend::Fixture) {return Err("confirmation_backend_unsupported");}
        let ws=self.lock_workspace(&request.workspace_id).await.ok_or("browser_not_launched")?;
        let browser=ws.selected().filter(|b|b.online).ok_or("browser_not_connected")?;
        if ws.binding()!=p.binding_id || browser.id!=p.browser_id {return Err("browser_binding_changed");}
        if !browser.targets.contains(&p.target_id) {return Err("target_not_owned");}
        let original=if request.method=="confirm_submission" || p.request_id.is_some() {
            let id=p.request_id.as_deref().filter(|id|!id.is_empty()&&id.len()<=128).ok_or("invalid_params")?;
            Some(action_journal::Journal::lock(&self.root)?.receipt(&request.workspace_id,id)?)
        } else {None};
        let anchor=original.as_ref().and_then(|r|r.submission_context.as_ref());
        let mut cdp=browser.connect().await?;
        let generic=request.method=="submission_context" && p.allow_generic;
        let read=crate::confirmation::inspect(&mut cdp,&p.target_id,&ws.active,&browser.path,self.action_backend==ActionBackend::Fixture,generic,anchor).await;
        let (context,affirmative)=match read {
            Err("document_changed"|"cdp_invalid_reply"|"cdp_context_unavailable")=>{
                tokio::time::sleep(Duration::from_millis(50)).await;
                crate::confirmation::inspect(&mut cdp,&p.target_id,&ws.active,&browser.path,self.action_backend==ActionBackend::Fixture,generic,anchor).await?
            },
            other=>other?,
        };
        if request.method=="submission_context" {return Ok(json!({"context":context,"confirmation":affirmative.map(|(kind,text)|json!({"kind":kind,"text":text})),"input_sent":false}));}
        let id=p.request_id.as_deref().filter(|id|!id.is_empty()&&id.len()<=128).ok_or("invalid_params")?;
        let mut journal=action_journal::Journal::lock(&self.root)?;
        let original=journal.receipt(&request.workspace_id,id)?;
        // A previously committed confirmation is immutable historical evidence.
        let (kind,text)=if original.resolution.is_some(){(String::new(),String::new())}else{affirmative.ok_or("postcondition_unobserved")?};
        let proof=journal.confirm(request,id,context,kind,text,p.legacy_source.as_ref())?;
        Ok(json!({"receipt":proof,"original_receipt":journal.receipt(&request.workspace_id,id)?,"verification":"independent_site_confirmation","input_sent":false}))
    }

    async fn query_tab(&self, request: &protocol::Request) -> Result<Value> {
        let query: TabQuery =
            serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
        if query.selector.trim().is_empty()
            || query.selector.len() > 512
            || query.offset > 100_000
            || query.limit.is_some_and(|limit| !(1..=12).contains(&limit))
            || query.text.as_ref().is_some_and(|text| text.len() > 512)
            || query.wait_for.as_deref().is_some_and(|state| {
                !matches!(
                    state,
                    "visible" | "hidden" | "attached" | "detached" | "url"
                )
            })
            || (query.wait_for.as_deref() == Some("url")) != query.url.is_some()
            || query.url.as_ref().is_some_and(|url| {
                url.is_empty() || url.len() > 8192 || query.frame_id.is_some() || query.console
            })
            || query.value_probe.as_ref().is_some_and(|probe| {
                !probe.valid() || query.text.is_some() || query.wait_for.is_some() || query.console
            })
        {
            return Err("invalid_params");
        }
        let target = &query.selection;
        let (port, path, document, cached) = {
            let ws = self
                .lock_workspace(&request.workspace_id)
                .await
                .ok_or("browser_not_launched")?;
            let b = ws.selected().ok_or("browser_not_launched")?;
            if ws.binding() != target.binding_id
                || !b.online
                || b.id != target.browser_id
                || !b.targets.contains(&target.target_id)
            {
                return Err("browser_binding_changed");
            }
            (
                b.port,
                b.path.clone(),
                (b.selected == target.target_id && !b.selected_document.is_empty())
                    .then(|| b.selected_document.clone()),
                b.observations
                    .get(&target.target_id)
                    .map(|(_, value)| value.clone()),
            )
        };
        let mut cdp = Cdp::connect(port, &path, true).await?;
        let session = cdp.attach(&target.target_id).await?;
        if let Some(expected) = query.url {
            // The document may change by design. Keep polling the exact tab
            // and reject profile or ownership changes before using a match.
            loop {
                let live = cdp
                    .call(Some(&session), "Page.getFrameTree", json!({}))
                    .await?;
                let url = actions::frame_url(&live["frameTree"]["frame"])?;
                let valid = self
                    .lock_workspace(&request.workspace_id)
                    .await
                    .is_some_and(|ws| {
                        ws.binding() == target.binding_id
                            && ws.selected().is_some_and(|browser| {
                                browser.online
                                    && browser.id == target.browser_id
                                    && browser.targets.contains(&target.target_id)
                            })
                    });
                if !valid {
                    return Err("browser_binding_changed");
                }
                if url == expected {
                    return Ok(json!({"tab_handle": target.target_id, "url": url}));
                }
                tokio::time::sleep(Duration::from_millis(75)).await;
            }
        }
        let (frame, loader) = main_frame(&mut cdp, &session).await?;
        cdp.detach(&session).await?;
        if document.is_some_and(|document| loader != document) {
            return Err("browser_binding_changed");
        }
        let snapshot = if query.value_probe.is_some()
            || query.frame_id.as_deref().is_some_and(|id| id != frame)
        {
            cached.ok_or("frame_scope_unavailable")?
        } else {
            json!({"main_frame_id": frame, "frames": {(frame.clone()): loader}})
        };
        let page = actions::Page::from_scope(
            &mut cdp,
            &target.target_id,
            &snapshot,
            query.frame_id.as_deref(),
        )
        .await?;
        if let Some(probe) = &query.value_probe {
            let result =
                crate::input_evidence::probe(&mut cdp, &page, &snapshot, &query.selector, probe)
                    .await?;
            let valid = self
                .lock_workspace(&request.workspace_id)
                .await
                .is_some_and(|ws| ws.binding() == target.binding_id);
            page.detach(&mut cdp).await?;
            if !valid {
                return Err("browser_binding_changed");
            }
            return Ok(json!({"tab_handle":target.target_id,"value_probe":result}));
        }
        if query.console {
            let messages = cdp.console_messages(&page.session).await?;
            page.check_document(&mut cdp).await?;
            if self
                .lock_workspace(&request.workspace_id)
                .await
                .is_none_or(|ws| ws.binding() != target.binding_id)
            {
                return Err("browser_binding_changed");
            }
            return Ok(json!({"tab_handle": target.target_id, "messages": messages}));
        }
        loop {
            page.check_document(&mut cdp).await?;
            let mut result = page
                .inspect(&mut cdp, &query.selector, query.text.as_deref(), query.offset, query.limit.unwrap_or(12))
                .await?;
            page.check_document(&mut cdp).await?;
            if self
                .lock_workspace(&request.workspace_id)
                .await
                .is_none_or(|ws| ws.binding() != target.binding_id)
            {
                return Err("browser_binding_changed");
            }
            let count = result["count"].as_u64().ok_or("cdp_invalid_reply")?;
            let visible = result["visible"].as_bool().ok_or("cdp_invalid_reply")?;
            let matched = match query.wait_for.as_deref() {
                Some("visible") => visible,
                Some("hidden") => !visible,
                Some("attached") => count > 0,
                Some("detached") => count == 0,
                _ => true,
            };
            if matched {
                let mut observation = snapshot.clone();
                observation["browser_id"] = json!(target.browser_id);
                observation["target_id"] = json!(target.target_id);
                observation["document_id"] = json!(page.document.clone());
                observation["tab_document_id"] = json!(page.tab_document.clone());
                observation["observation_id"] = json!(Uuid::new_v4().simple().to_string());
                if query.frame_id.as_deref().is_none_or(|frame| frame == snapshot["main_frame_id"]) {
                    observation["url"] = json!(actions::frame_url(&page.current_frame(&mut cdp).await?)?);
                }
                observation["dom"] = result.as_object_mut().unwrap().remove("observed_dom").unwrap_or(json!([]));
                observation["ax"] = result.as_object_mut().unwrap().remove("observed_ax").unwrap_or(json!([]));
                page.check_document(&mut cdp).await?;
                let mut _ws_guard = self.lock_workspace(&request.workspace_id).await.ok_or("browser_binding_changed")?;
                let ws: &mut Workspace = &mut *_ws_guard;
                if ws.binding() != target.binding_id { return Err("browser_binding_changed"); }
                let browser = ws.profiles.get_mut(&ws.active).ok_or("browser_binding_changed")?;
                browser.observations.insert(target.target_id.clone(), (Instant::now(), observation.clone()));
                let mut expanded = observe::expanded(observation);
                if let Some(controls) = expanded["controls"].as_array_mut() {
                    for control in controls {
                        control["ref"] = json!(format!("backend={}@{}", control["backend_node_id"], control["document_id"].as_str().unwrap_or("")));
                    }
                }
                return Ok(json!({"tab_handle": target.target_id, "matches": result,
                    "observation_id":expanded["observation_id"],"observation":expanded}));
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    }

    async fn action(&self, request: &protocol::Request, dispatched: &AtomicBool) -> Result<Value> {
        let workspace = &request.workspace_id;
        if request.method == "pending_actions" {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Scope {
                browser_id: String,
                target_id: String,
            }
            let p: Scope =
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
            let journal =
                ActionJournal::open(&self.root, self.action_backend, request, false).await?;
            return Ok(json!({"receipts":journal.pending(request,&p.browser_id,&p.target_id)?}));
        }
        if request.method == "batch_status" {
            let params: actions::ReceiptQuery =
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
            let _ws = self.lock_workspace(workspace).await;
            return crate::batch::status(
                &self.root,
                self.action_backend,
                request,
                &params.request_id,
            )
            .await;
        }
        if request.method == "action_receipt" {
            let params: actions::ReceiptQuery =
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?;
            let journal =
                ActionJournal::open(&self.root, self.action_backend, request, false).await?;
            return Ok(json!({"receipt": journal.receipt(workspace, &params.request_id).await?}));
        }
        enum Operation {
            Click(actions::Click),
            Navigate(actions::Navigate),
            Input(actions::Input),
            Batch(crate::batch::Batch),
            Reconcile(actions::Reconcile),
        }
        let operation = match request.method.as_str() {
            "click_observed" => Operation::Click(
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?,
            ),
            "navigate_tab" => Operation::Navigate(
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?,
            ),
            "fill_observed" | "press_observed" | "select_observed" | "check_observed" => {
                Operation::Input(
                    serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?,
                )
            }
            "batch_observed" => Operation::Batch(
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?,
            ),
            _ => Operation::Reconcile(
                serde_json::from_value(request.params.clone()).map_err(|_| "invalid_params")?,
            ),
        };
        let (binding, target, observation) = match &operation {
            Operation::Click(p) => (&p.browser_id, &p.target_id, &p.observation_id),
            Operation::Navigate(p) => (&p.browser_id, &p.target_id, &p.observation_id),
            Operation::Input(p) => (&p.browser_id, &p.target_id, &p.observation_id),
            Operation::Batch(p) => (&p.browser_id, &p.target_id, &p.observation_id),
            Operation::Reconcile(p) => (&p.browser_id, &p.target_id, &p.observation_id),
        };
        let mut ws_guard = self
            .lock_workspace(workspace)
            .await
            .ok_or("browser_not_launched")?;
        let ws: &mut Workspace = &mut *ws_guard;
        let browser = ws
            .profiles
            .get_mut(&ws.active)
            .ok_or("browser_not_launched")?;
        if &browser.id != binding {
            return Err("browser_binding_changed");
        }
        if !browser.targets.contains(target) {
            return Err("target_not_owned");
        }
        if !browser.online {
            return Err("cdp_unavailable");
        }
        if !browser.alive()? {
            return Err("browser_exited");
        }
        let (observed_at, snapshot) = browser
            .observations
            .get(target)
            .filter(|(_, snapshot)| snapshot["observation_id"].as_str() == Some(observation))
            .ok_or("observation_stale")?;
        if observed_at.elapsed() >= Duration::from_secs(30) {
            return Err("observation_expired");
        }
        let mut cdp = match browser.transport.take() {
            Some(cdp) => cdp,
            None => browser.connect().await?,
        };
        let result = match operation {
            Operation::Click(params) => {
                // Consume observations before starting any potentially dispatching call.
                let (_, snapshot) = browser
                    .observations
                    .remove(&params.target_id)
                    .ok_or("observation_stale")?;
                // Keep the binding locked through input. The outcome check uses
                // its own CDP connection so the preview can read while it waits.
                return actions::click(
                    &mut cdp,
                    &self.root,
                    self.action_backend,
                    request,
                    params,
                    &snapshot,
                    dispatched,
                    || drop(ws_guard),
                )
                .await;
            }
            Operation::Navigate(params) => {
                let (_, snapshot) = browser
                    .observations
                    .remove(&params.target_id)
                    .ok_or("observation_stale")?;
                actions::navigate(
                    &mut cdp,
                    &self.root,
                    self.action_backend,
                    request,
                    params,
                    &snapshot,
                    dispatched,
                )
                .await
            }
            Operation::Input(params) => {
                let (_, snapshot) = browser
                    .observations
                    .remove(&params.target_id)
                    .ok_or("observation_stale")?;
                actions::input(
                    &mut cdp,
                    &self.root,
                    self.action_backend,
                    request,
                    params,
                    &snapshot,
                    dispatched,
                )
                .await
            }
            Operation::Batch(params) => {
                let (_, snapshot) = browser
                    .observations
                    .remove(&params.target_id)
                    .ok_or("observation_stale")?;
                crate::batch::run(
                    &mut cdp,
                    &self.root,
                    self.action_backend,
                    request,
                    params,
                    snapshot,
                    dispatched,
                )
                .await
            }
            Operation::Reconcile(params) => {
                actions::reconcile(
                    &mut cdp,
                    &self.root,
                    self.action_backend,
                    request,
                    params,
                    snapshot,
                )
                .await
            }
        };
        if result
            .as_ref()
            .is_ok_and(|result| result["status"] != "stopped")
        {
            browser.transport = Some(cdp);
        }
        result
    }

    async fn selection(&self, workspace: &str) -> Result<Value> {
        let mut _ws_guard = self.lock_or_create_workspace(workspace).await;
        let ws: &mut Workspace = &mut *_ws_guard;
        if self.standalone_epoch.is_some() && ws.selected().is_none()
            && (ws.active.is_empty() || matches!(ws.active.as_str(), "chrome" | "comet"))
            && MachineAdapter::load(&self.root, workspace).is_none()
        {
            let mut retained = crate::state::load_personal_workspace(&self.root, workspace)
                .map_err(|_| "browser_profile_state_unavailable")?;
            if let Some(profile) = retained.active.filter(|name| matches!(name.as_str(), "chrome" | "comet")) {
                ws.active = profile;
                if let Some(saved) = retained.profiles.remove(&ws.active)
                    .filter(|saved| saved.tabs.port != 0 && cdp::debugger_path(&saved.tabs.debugger_path))
                {
                    let recovered = tokio::time::timeout(PROFILE_PROBE_TIMEOUT, async {
                        let transport = Cdp::connect(saved.tabs.port, &saved.tabs.debugger_path, true).await?;
                        let mut browser = Browser::new(None, saved.tabs.port, saved.tabs.debugger_path.clone(), transport, true);
                        Ok::<_, &'static str>(browser.restore_personal_tabs(saved, true).await?.then_some(browser))
                    }).await;
                    if let Ok(Ok(Some(browser))) = recovered {
                        ws.profiles.insert(ws.active.clone(), browser);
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
        if let Some((active, view)) = ws
            .selected()
            .and_then(|browser| browser.download_view.as_ref())
        {
            if active.strong_count() > 0 && view["binding_id"] == ws.binding() {
                return Ok(view.clone());
            }
        }
        let Some(browser) = ws.profiles.get_mut(&ws.active) else {
            return Ok(ws.disconnected());
        };
        browser.download_view = None;
        if !browser.alive()? {
            ws.profiles.remove(&ws.active);
            ws.revision = self.next_revision();
            return Ok(ws.disconnected());
        }
        let owned = browser.owned();
        let timeout = if browser.machine {
            MACHINE_PROFILE_PROBE_TIMEOUT
        } else {
            PROFILE_PROBE_TIMEOUT
        };
        let timeout = if browser.tab_starting() { timeout + TAB_READ_STARTUP } else { timeout };
        let read_selection = async {
            match browser.read_selection().await {
                Err("cdp_disconnected") => browser.read_selection().await,
                result => result,
            }
        };
        let result = if owned {
            read_selection.await
        } else {
            tokio::time::timeout(timeout, read_selection)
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
                    browser.observations.clear();
                    ws.revision = self.next_revision();
                }
                return Ok(ws.disconnected());
            }
        };
        if !browser.online
            || browser.selected != target
            || browser.selected_document != document
            || browser.viewport != viewport
        {
            if browser.selected != target {
                browser.layout = None;
            }
            browser.online = true;
            browser.selected = target.clone();
            browser.selected_document = document;
            browser.viewport = viewport;
            ws.revision = self.next_revision();
        }
        browser.save_private()?;
        let layout = browser.layout.as_ref().map(|layout| layout.size);
        let document_id = browser.selected_document.clone();
        let private_restore_pending = browser.private_restore.is_some();
        self.save_personal_selection(workspace, &ws.active, browser, &target, false)?;
        Ok(
            json!({"binding_id": ws.binding(), "revision": ws.revision, "profile": ws.active,
            "browser_id": result["browser_id"], "target_id": if target.is_empty() { None } else { Some(target) },
            "private_restore_pending":private_restore_pending,
            "tabs": result["tabs"], "profiles": ws.profiles(), "viewport": viewport, "document_id": document_id,
            "layout": layout}),
        )
    }

    pub fn scripts_available(&self) -> bool {
        cfg!(any(
            target_os = "macos",
            all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        )) && matches!(
            self.action_backend,
            ActionBackend::Application | ActionBackend::Standalone
        )
    }

    pub async fn script_start(
        &self,
        request: &protocol::Request,
        browser_id: &str,
        binding: &str,
        target: Option<&str>,
    ) -> Result<()> {
        let ws = self
            .lock_workspace(&request.workspace_id)
            .await
            .ok_or("browser_not_launched")?;
        let browser = ws.selected().ok_or("browser_not_launched")?;
        if ws.binding() != binding
            || browser.id != browser_id
            || browser.selected != target.unwrap_or("")
            || !browser.online
        {
            return Err("browser_binding_changed");
        }
        let journal = ActionJournal::open(&self.root, self.action_backend, request, true).await?;
        journal.authorize(request).await
    }

    pub async fn script_artifact(
        &self,
        request: &protocol::Request,
        browser_id: &str,
        target: &str,
        name: &str,
        content: script_artifact::Content,
        dispatched: &AtomicBool,
    ) -> Result<script_artifact::Artifact> {
        use script_artifact::Content;
        let mime_type = script_artifact::validate_name(name, &content)?;
        {
            let ws = self
                .lock_workspace(&request.workspace_id)
                .await
                .ok_or("browser_not_launched")?;
            let browser = ws.selected().ok_or("browser_not_launched")?;
            if browser.id != browser_id || browser.selected != target || !browser.online {
                return Err("browser_binding_changed");
            }
        }
        let journal = ActionJournal::open(&self.root, self.action_backend, request, true).await?;
        journal.authorize(request).await?;
        let application = journal.script_artifact_workspace().await?;
        let bytes = match content {
            Content::Text { text } => text.into_bytes(),
            Content::Json { data } => {
                let mut bytes = serde_json::to_vec(&data).map_err(|_| "invalid_script_artifact")?;
                bytes.push(b'\n');
                bytes
            }
            Content::Screenshot => {
                let selection = self.selection(&request.workspace_id).await?;
                if target.is_empty() {
                    return Err("target_not_owned");
                }
                if selection["browser_id"] != browser_id || selection["target_id"] != target {
                    return Err("browser_binding_changed");
                }
                let mut capture = request.clone();
                capture.params = json!({
                    "binding_id": selection["binding_id"], "browser_id": browser_id, "target_id": target,
                });
                self.capture_preview(&capture).await?.1
            }
            Content::Download => return Err("invalid_script_artifact"),
        };
        if mime_type != "image/jpeg" && bytes.len() > script_artifact::MAX_TEXT_BYTES {
            return Err("script_artifact_too_large");
        }
        journal.authorize(request).await?;
        if request.deadline_ms <= protocol::now_ms() {
            return Err("deadline_exceeded");
        }
        let artifact = script_artifact::write(
            &self.root,
            application.as_ref(),
            &request.workspace_id,
            &request.request_id,
            name,
            mime_type,
            &bytes,
        )?;
        dispatched.store(true, Ordering::Relaxed);
        Ok(artifact)
    }

    pub async fn script_download(
        &self,
        request: &protocol::Request,
        run_id: &str,
        browser_id: &str,
        target: &str,
        locator: &str,
        name: &str,
        expected_url: Option<&str>,
        dispatched: &AtomicBool,
        stop: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<script_artifact::Artifact> {
        let mime = script_artifact::validate_name(name, &script_artifact::Content::Download)?;
        let mut ws_guard = self
            .lock_workspace(&request.workspace_id)
            .await
            .ok_or("browser_not_launched")?;
        let ws: &mut Workspace = &mut *ws_guard;
        let browser = ws
            .profiles
            .get_mut(&ws.active)
            .ok_or("browser_not_launched")?;
        if browser.id != browser_id || browser.selected != target || !browser.online {
            return Err("browser_binding_changed");
        }
        let machine = MachineAdapter::load(&self.root, &request.workspace_id);
        if !browser.owned() && machine.is_none() {
            return Err("script_download_requires_private");
        }
        let mut cdp = browser.connect().await?;
        let targets = browser.refresh(&mut cdp).await?;
        if !browser.targets.contains(target) {
            return Err("target_not_owned");
        }
        let snapshot = observe::capture(&mut cdp, browser_id, target, &targets).await?;
        let mut journal =
            ActionJournal::open(&self.root, self.action_backend, request, true).await?;
        let application = journal.script_artifact_workspace().await?;
        let destination = script_artifact::prepare(
            &self.root,
            application.as_ref(),
            &request.workspace_id,
            run_id,
            name,
        )?;
        let mut download = crate::download::Download::new(&self.root, request, machine.as_ref().map(|adapter| &adapter.transfer))?;
        if *stop.borrow() {
            return Err("script_cancelled");
        }
        browser.observations.remove(target);
        let started = download
            .start(
                &mut cdp,
                &mut journal,
                request,
                browser_id,
                target,
                locator,
                expected_url,
                &snapshot,
                dispatched,
                stop,
            )
            .await;
        if started.is_ok() {
            let tabs = browser.owned_tabs(&targets);
            let viewport = browser.viewport;
            let layout = browser.layout.as_ref().map(|layout| layout.size);
            let view = json!({
                "binding_id": ws.binding(), "revision": ws.revision, "profile": ws.active,
                "browser_id": browser_id, "target_id": target, "tabs": tabs,
                "profiles": ws.profiles(), "viewport": viewport, "layout": layout,
            });
            if let Some(browser) = ws.profiles.get_mut(&ws.active) {
                browser.download_view = Some((download.view(), view));
            }
        }
        drop(ws_guard);
        let bytes = match started {
            Ok(trigger) => {
                download
                    .finish(&mut cdp, &mut journal, request, &trigger, stop)
                    .await
            }
            Err(error) => Err(error),
        };
        download.cleanup(&mut cdp, bytes.is_err()).await;
        let bytes = bytes?;
        journal.authorize(request).await?;
        if *stop.borrow() || request.deadline_ms <= protocol::now_ms() {
            return Err(if *stop.borrow() {
                "script_cancelled"
            } else {
                "script_download_timed_out"
            });
        }
        destination.publish(mime, &bytes)
    }

    pub async fn script_upload(
        &self,
        request: &protocol::Request,
        browser_id: &str,
        target: &str,
        locator: &str,
        paths: Vec<String>,
        approval: crate::upload::Approval,
        dispatched: &AtomicBool,
        stop: &tokio::sync::watch::Receiver<bool>,
    ) -> Result<Value> {
        let mut _ws_guard = self
            .lock_workspace(&request.workspace_id)
            .await
            .ok_or("browser_not_launched")?;
        let ws: &mut Workspace = &mut *_ws_guard;
        let machine = MachineAdapter::load(&self.root, &request.workspace_id);
        if hosted_profile(&ws.active) && machine.is_none() {
            return Err("script_upload_adapter_unavailable");
        }
        let browser = ws
            .profiles
            .get_mut(&ws.active)
            .ok_or("browser_not_launched")?;
        if browser.id != browser_id || browser.selected != target || !browser.online {
            return Err("browser_binding_changed");
        }
        let mut cdp = browser.connect().await?;
        let targets = browser.refresh(&mut cdp).await?;
        if !browser.targets.contains(target) {
            return Err("target_not_owned");
        }
        let snapshot = observe::capture(&mut cdp, browser_id, target, &targets).await?;
        let mut journal =
            ActionJournal::open(&self.root, self.action_backend, request, true).await?;
        browser.observations.remove(target);
        let mut result = browser
            .uploads
            .attach(
                &mut cdp,
                &mut journal,
                request,
                &self.root,
                machine.as_ref().map(|adapter| &adapter.transfer),
                browser_id,
                target,
                locator,
                paths,
                approval,
                &snapshot,
                dispatched,
                stop,
            )
            .await?;
        result["tab_handle"] = json!(target);
        Ok(result)
    }

    pub async fn script_step(
        &self,
        request: &protocol::Request,
        browser_id: &str,
        target: &mut String,
        operation: script::Operation,
        dispatched: &AtomicBool,
    ) -> Result<Value> {
        use script::Operation;
        let operation = match operation {
            Operation::FillCredential { target, credential } => Operation::Batch {
                actions: vec![
                    json!({"action":"fill_credential","target":target,"credential":credential}),
                ],
            },
            other => other,
        };
        let attaching = matches!(&operation, Operation::AttachTab { .. });
        let _claim = if attaching { Some(self.claim_lock.lock().await) } else { None };
        let elsewhere = if attaching { self.other_claimed_targets(&request.workspace_id).await? } else { BTreeSet::new() };
        let mut _ws_guard = self
            .lock_workspace(&request.workspace_id)
            .await
            .ok_or("browser_not_launched")?;
        let ws: &mut Workspace = &mut *_ws_guard;
        let browser = ws
            .profiles
            .get_mut(&ws.active)
            .ok_or("browser_not_launched")?;
        if browser.id != browser_id || browser.selected != *target || !browser.online {
            return Err("browser_binding_changed");
        }
        let mut cdp = browser.connect().await?;
        if let Operation::Credential { account, mode, credential } = &operation {
            let journal =
                ActionJournal::open(&self.root, self.action_backend, request, true).await?;
            journal.authorize(request).await?;
            let targets = browser.refresh(&mut cdp).await?;
            if !browser.targets.contains(target) {
                return Err("target_not_owned");
            }
            let snapshot = observe::capture(&mut cdp, browser_id, target, &targets).await?;
            let origin =
                crate::credentials::origin(snapshot["url"].as_str().ok_or("cdp_invalid_reply")?)?;
            let vault = crate::credentials::Vault::configured()?;
            let result = match mode.as_deref().unwrap_or("get") {
                "get" if credential.is_none() => vault.generate(&request.workspace_id, &origin, account)?,
                "stage_rotation" if credential.is_none() => vault.stage_rotation(&request.workspace_id, &origin, account)?,
                "commit_rotation" => vault.commit_rotation(&request.workspace_id, &origin, account, credential.as_deref().ok_or("credential_reference_invalid")?)?,
                _ => return Err("credential_operation_invalid"),
            };
            let mut response = json!({"credential":result,"origin":origin,"stored":true,"operation":mode.as_deref().unwrap_or("get")});
            if mode.as_deref() == Some("commit_rotation") {
                // commit_rotation has durably written the candidate and checked that it
                // is still active. This attests only that local vault operation, not the
                // site's password reset or a future credential state.
                response["commit_receipt"] = json!({"state":"verified","operation":"commit_rotation",
                    "workspace_id":request.workspace_id,"origin":origin,"account":account,
                    "candidate":credential,"active":result});
            }
            return Ok(response);
        }
        if let Operation::Batch { actions } = operation {
            let batch: crate::batch::Batch = serde_json::from_value(json!({
                "browser_id": browser_id, "target_id": target, "observation_id": "", "actions": actions,
            })).map_err(|_| "invalid_batch_actions")?;
            let targets = browser.refresh(&mut cdp).await?;
            if !browser.targets.contains(target) {
                return Err("target_not_owned");
            }
            let snapshot = observe::capture(&mut cdp, browser_id, target, &targets).await?;
            browser.observations.remove(target);
            return crate::batch::run(
                &mut cdp,
                &self.root,
                self.action_backend,
                request,
                batch,
                snapshot,
                dispatched,
            )
            .await;
        }
        if let Operation::Navigate { url } = operation {
            let navigation: actions::Navigate = serde_json::from_value(json!({
                "browser_id": browser_id, "target_id": target, "observation_id": "", "url": url,
            }))
            .map_err(|_| "invalid_params")?;
            let targets = browser.refresh(&mut cdp).await?;
            if !browser.targets.contains(target) {
                return Err("target_not_owned");
            }
            let snapshot = observe::capture(&mut cdp, browser_id, target, &targets).await?;
            browser.observations.remove(target);
            return actions::navigate(
                &mut cdp,
                &self.root,
                self.action_backend,
                request,
                navigation,
                &snapshot,
                dispatched,
            )
            .await;
        }
        let journal = ActionJournal::open(&self.root, self.action_backend, request, true).await?;
        journal.authorize(request).await?;
        let next = match operation {
            Operation::Open { url } => {
                cdp.check_url(&url)?;
                journal
                    .check_navigation(request, browser_id, target)
                    .await?;
                dispatched.store(true, Ordering::Relaxed);
                ws.revision = self.next_revision();
                let browser = ws
                    .profiles
                    .get_mut(&ws.active)
                    .ok_or("browser_not_launched")?;
                let tab = browser
                    .operation(&mut cdp, "open_tab", &url, false)
                    .await
                    .map_err(|_| "script_open_unconfirmed")?;
                field(&tab, "target_id")?.to_owned()
            }
            Operation::Select { tab_handle } => {
                browser.refresh(&mut cdp).await?;
                if !browser.targets.contains(&tab_handle) {
                    return Err("target_not_owned");
                }
                tab_handle
            }
            Operation::AttachTab {
                tab_handle,
                url,
                title,
            } => {
                if elsewhere.contains(&(browser.port,tab_handle.clone())) {return Err("browser_tab_in_use");}
                if !matches!(ws.active.as_str(), "chrome" | "comet" | "cdp") {
                    return Err("browser_profile_not_personal");
                }
                cdp.check_url(&url)?;
                if url == "about:blank" || title.len() > 512 {
                    return Err("browser_tab_changed");
                }
                let targets = cdp.call(None, "Target.getTargets", json!({})).await?;
                if !targets["targetInfos"].as_array().is_some_and(|tabs| {
                    tabs.iter().any(|tab| {
                        personal_tab_identity(tab)
                            == Some((tab_handle.as_str(), url.as_str(), title.as_str()))
                    })
                }) {
                    return Err("browser_tab_changed");
                }
                let new_tab = !browser.targets.contains(&tab_handle);
                if new_tab && browser.targets.len() >= MAX_TABS {
                    return Err("tab_capacity_exceeded");
                }
                journal.authorize(request).await?;
                self.save_personal_selection(&request.workspace_id, &ws.active, browser, &tab_handle, new_tab)?;
                browser.targets.insert(tab_handle.clone());
                tab_handle
            }
            Operation::Tabs => {
                let mut result = browser.operation(&mut cdp, "list_tabs", "", false).await?;
                result["selected"] = json!(target);
                return Ok(result);
            }
            Operation::Snapshot => {
                let mut result = browser
                    .operation(&mut cdp, "observe_tab", target, true)
                    .await?;
                result["tab_handle"] = json!(target);
                return Ok(result);
            }
            Operation::Inspect {
                selector,
                text,
                offset,
                limit,
                frame_id,
            } => {
                if selector.trim().is_empty()
                    || selector.len() > 512
                    || offset > 100_000
                    || limit.is_some_and(|l| !(1..=12).contains(&l))
                    || text.as_ref().is_some_and(|t| t.len() > 512)
                {
                    return Err("invalid_params");
                }
                browser.refresh(&mut cdp).await?;
                if !browser.targets.contains(target) {
                    return Err("target_not_owned");
                }
                let session = cdp.attach(target).await?;
                let (frame, loader) = main_frame(&mut cdp, &session).await?;
                cdp.detach(&session).await?;
                let cached = browser
                    .observations
                    .get(target)
                    .map(|(_, value)| value.clone());
                let snapshot = if frame_id.as_deref().is_some_and(|id| id != frame) {
                    cached.ok_or("frame_scope_unavailable")?
                } else {
                    json!({"main_frame_id": frame, "frames": {(frame.clone()): loader}})
                };
                let page = actions::Page::from_scope(
                    &mut cdp,
                    target,
                    &snapshot,
                    frame_id.as_deref(),
                )
                .await?;
                page.check_document(&mut cdp).await?;
                let mut matches = page
                    .inspect(
                        &mut cdp,
                        &selector,
                        text.as_deref(),
                        offset as usize,
                        limit.unwrap_or(12) as usize,
                    )
                    .await?;
                page.check_document(&mut cdp).await?;
                let mut observation = snapshot.clone();
                observation["browser_id"] = json!(browser_id);
                observation["target_id"] = json!(target.as_str());
                observation["document_id"] = json!(page.document.clone());
                observation["tab_document_id"] = json!(page.tab_document.clone());
                observation["observation_id"] = json!(Uuid::new_v4().simple().to_string());
                if frame_id
                    .as_deref()
                    .is_none_or(|f| f == snapshot["main_frame_id"])
                {
                    observation["url"] =
                        json!(actions::frame_url(&page.current_frame(&mut cdp).await?)?);
                }
                observation["dom"] = matches
                    .as_object_mut()
                    .unwrap()
                    .remove("observed_dom")
                    .unwrap_or(json!([]));
                observation["ax"] = matches
                    .as_object_mut()
                    .unwrap()
                    .remove("observed_ax")
                    .unwrap_or(json!([]));
                browser
                    .observations
                    .insert(target.clone(), (Instant::now(), observation.clone()));
                let mut expanded = observe::expanded(observation);
                if let Some(controls) = expanded["controls"].as_array_mut() {
                    for control in controls {
                        control["ref"] = json!(format!(
                            "backend={}@{}",
                            control["backend_node_id"],
                            control["document_id"].as_str().unwrap_or("")
                        ));
                    }
                }
                return Ok(json!({
                    "tab_handle": target,
                    "matches": matches,
                    "observation_id": expanded["observation_id"],
                    "observation": expanded
                }));
            }
            Operation::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                journal
                    .check_navigation(request, browser_id, target)
                    .await?;
                browser.refresh(&mut cdp).await?;
                if !browser.targets.contains(target) {
                    return Err("target_not_owned");
                }
                let session = cdp.attach(target).await?;
                let (frame_id, _) = main_frame(&mut cdp, &session).await?;
                let viewport = panel::Viewport::read(&mut cdp, &session, &frame_id).await?;
                let cx = if x < 0.0 {
                    (viewport.size.width as f64) * 0.5
                } else {
                    x
                };
                let cy = if y < 0.0 {
                    (viewport.size.height as f64) * 0.5
                } else {
                    y
                };
                browser.observations.remove(target);
                self.note_panel_input(&request.workspace_id);
                let input = panel::Input::Wheel {
                    x: cx,
                    y: cy,
                    delta_x,
                    delta_y,
                };
                input
                    .dispatch(&mut cdp, &session, &viewport, dispatched, None, None, false)
                    .await?;
                return Ok(json!({"tab_handle": target, "scrolled": true}));
            }
            Operation::Mouse {
                kind,
                x,
                y,
                to_x,
                to_y,
                button,
            } => {
                journal
                    .check_navigation(request, browser_id, target)
                    .await?;
                browser.refresh(&mut cdp).await?;
                if !browser.targets.contains(target) {
                    return Err("target_not_owned");
                }
                let btn = match button.as_deref().unwrap_or("left") {
                    "left" => panel::Button::Left,
                    "middle" => panel::Button::Middle,
                    "right" => panel::Button::Right,
                    _ => return Err("invalid_params"),
                };
                let input = match kind.as_str() {
                    "click" => panel::Input::Click { x, y, button: btn },
                    "down" => panel::Input::MouseDown { x, y, button: btn },
                    "up" => panel::Input::MouseUp { x, y, button: btn },
                    "move" => panel::Input::Move {
                        x,
                        y,
                        buttons: match button.as_deref() {
                            Some("left") => 1,
                            Some("right") => 2,
                            Some("middle") => 4,
                            _ => 0,
                        },
                    },
                    "drag" => panel::Input::Drag {
                        x,
                        y,
                        to_x: to_x.ok_or("invalid_params")?,
                        to_y: to_y.ok_or("invalid_params")?,
                    },
                    _ => return Err("invalid_params"),
                };
                let session = cdp.attach(target).await?;
                let (frame_id, _) = main_frame(&mut cdp, &session).await?;
                let viewport = panel::Viewport::read(&mut cdp, &session, &frame_id).await?;
                browser.observations.remove(target);
                self.note_panel_input(&request.workspace_id);
                input
                    .dispatch(&mut cdp, &session, &viewport, dispatched, None, None, false)
                    .await?;
                return Ok(json!({"tab_handle": target, "dispatched": kind}));
            }
            Operation::Type { text } => {
                journal
                    .check_navigation(request, browser_id, target)
                    .await?;
                browser.refresh(&mut cdp).await?;
                if !browser.targets.contains(target) {
                    return Err("target_not_owned");
                }
                let session = cdp.attach(target).await?;
                let (frame_id, _) = main_frame(&mut cdp, &session).await?;
                let viewport = panel::Viewport::read(&mut cdp, &session, &frame_id).await?;
                browser.observations.remove(target);
                self.note_panel_input(&request.workspace_id);
                panel::Input::Type { text }
                    .dispatch(&mut cdp, &session, &viewport, dispatched, None, None, false)
                    .await?;
                return Ok(json!({"tab_handle": target, "typed": true}));
            }
            Operation::Press { key } => {
                journal
                    .check_navigation(request, browser_id, target)
                    .await?;
                browser.refresh(&mut cdp).await?;
                if !browser.targets.contains(target) {
                    return Err("target_not_owned");
                }
                let session = cdp.attach(target).await?;
                let (frame_id, _) = main_frame(&mut cdp, &session).await?;
                let viewport = panel::Viewport::read(&mut cdp, &session, &frame_id).await?;
                browser.observations.remove(target);
                self.note_panel_input(&request.workspace_id);
                panel::Input::Press { key }
                    .dispatch(&mut cdp, &session, &viewport, dispatched, None, None, false)
                    .await?;
                return Ok(json!({"tab_handle": target, "pressed": true}));
            }
            Operation::Evaluate { expression } => {
                if expression.trim().is_empty() || expression.len() > 16_384 {
                    return Err("invalid_params");
                }
                journal
                    .check_navigation(request, browser_id, target)
                    .await?;
                browser.refresh(&mut cdp).await?;
                if !browser.targets.contains(target) {
                    return Err("target_not_owned");
                }
                let session = cdp.attach(target).await?;
                let (_, before_loader) = main_frame(&mut cdp, &session).await?;
                browser.observations.remove(target);
                dispatched.store(true, Ordering::Relaxed);
                self.note_panel_input(&request.workspace_id);
                let reply = cdp
                    .call(
                        Some(&session),
                        "Runtime.evaluate",
                        json!({
                            "expression": expression,
                            "returnByValue": true,
                            "awaitPromise": true,
                            "userGesture": true,
                        }),
                    )
                    .await?;
                if !reply["exceptionDetails"].is_null() {
                    return Ok(json!({
                        "tab_handle": target,
                        "ok": false,
                        "exception": reply["exceptionDetails"],
                    }));
                }
                let value = reply["result"].get("value").cloned().unwrap_or(Value::Null);
                let encoded = serde_json::to_vec(&value).map_err(|_| "cdp_invalid_reply")?;
                if encoded.len() > protocol::limit("message_bytes").saturating_sub(512) {
                    return Err("cdp_reply_too_large");
                }
                if let Ok((_, after_loader)) = main_frame(&mut cdp, &session).await {
                    if after_loader != before_loader || after_loader != browser.selected_document {
                        browser.selected_document = after_loader;
                        browser.viewport = None;
                        browser.layout = None;
                        browser.panel_transport = None;
                        ws.revision = self.next_revision();
                    }
                }
                return Ok(json!({
                    "tab_handle": target,
                    "ok": true,
                    "value": value,
                }));
            }
            Operation::Cdp { method, params } => {
                if !cdp_method_allowed(&method) {
                    return Err("cdp_method_forbidden");
                }
                let params = params.unwrap_or_else(|| json!({}));
                if !params.is_object() {
                    return Err("invalid_params");
                }
                if method == "Page.navigate" {
                    let url = params["url"].as_str().ok_or("invalid_params")?;
                    cdp.check_url(url)?;
                }
                journal
                    .check_navigation(request, browser_id, target)
                    .await?;
                browser.refresh(&mut cdp).await?;
                if !browser.targets.contains(target) {
                    return Err("target_not_owned");
                }
                let session = cdp.attach(target).await?;
                let (_, before_loader) = main_frame(&mut cdp, &session).await?;
                browser.observations.remove(target);
                dispatched.store(true, Ordering::Relaxed);
                self.note_panel_input(&request.workspace_id);
                let result = cdp.call(Some(&session), &method, params).await?;
                let encoded = serde_json::to_vec(&result).map_err(|_| "cdp_invalid_reply")?;
                if encoded.len() > protocol::limit("message_bytes").saturating_sub(512) {
                    return Err("cdp_reply_too_large");
                }
                if let Ok((frame_id, after_loader)) = main_frame(&mut cdp, &session).await {
                    let viewport_changed = matches!(
                        method.as_str(),
                        "Emulation.setDeviceMetricsOverride"
                            | "Emulation.clearDeviceMetricsOverride"
                            | "Emulation.setPageScaleFactor"
                    );
                    if after_loader != before_loader
                        || after_loader != browser.selected_document
                        || viewport_changed
                    {
                        browser.selected_document = after_loader;
                        browser.viewport = panel::Viewport::read(&mut cdp, &session, &frame_id)
                            .await
                            .ok()
                            .map(|v| v.size);
                        browser.layout = None;
                        browser.panel_transport = None;
                        ws.revision = self.next_revision();
                    }
                }
                return Ok(json!({
                    "tab_handle": target,
                    "method": method,
                    "result": result,
                }));
            }
            _ => return Err("invalid_script_operation"),
        };
        let browser = ws
            .profiles
            .get_mut(&ws.active)
            .ok_or("browser_not_launched")?;
        if *target != next {
            browser.selected.clone_from(&next);
            browser.selected_document.clear();
            browser.viewport = None;
            browser.layout = None;
            browser.panel_transport = None;
            if self.standalone_epoch.is_some() {
                self.save_personal_selection(&request.workspace_id, &ws.active, browser, &next, false)?;
            }
            ws.revision = self.next_revision();
            *target = next;
        }
        Ok(json!({"tab_handle": target, "binding_id": ws.binding()}))
    }

    pub async fn script_preview_ready(
        &self,
        request: &protocol::Request,
        browser_id: &str,
        target_id: &str,
    ) -> Result<Value> {
        let journal = ActionJournal::open(&self.root, self.action_backend, request, true).await?;
        journal.authorize(request).await?;
        let selection = self.selection(&request.workspace_id).await?;
        if selection["browser_id"] != browser_id || selection["target_id"] != target_id {
            return Err("browser_binding_changed");
        }
        let mut preview = request.clone();
        preview.method = "preview_tab".into();
        preview.params = json!({
            "binding_id": selection["binding_id"], "browser_id": browser_id, "target_id": target_id,
        });
        let (frame, _) = self.preview(&preview).await?;
        Ok(json!({
            "tab_handle": target_id, "binding_id": selection["binding_id"],
            "profile": selection["profile"], "preview_frame_available": true,
            "width": frame["width"], "height": frame["height"],
        }))
    }

    async fn panel_action(
        &self,
        request: &protocol::Request,
        dispatched: &AtomicBool,
    ) -> Result<Value> {
        if !matches!(
            self.action_backend,
            ActionBackend::Standalone | ActionBackend::Application
        ) {
            return Err("panel_input_unavailable");
        }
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
        let journal = ActionJournal::open_panel(&self.root, self.action_backend, request).await?;
        if !matches!(&p.input, panel::Input::Layout { .. } | panel::Input::Wheel { .. }
            | panel::Input::Move { .. } | panel::Input::Focus | panel::Input::TabNew) {
            journal.check_navigation(request, &browser.id, &browser.selected).await?;
        }
        let open_url = match &p.input {
            panel::Input::TabNew => Some("about:blank"),
            panel::Input::Navigate { url } if browser.selected.is_empty() => Some(url.as_str()),
            _ => None,
        };
        if let Some(url) = open_url {
            let result = {
                let browser = ws.profiles.get_mut(&active).ok_or("browser_not_launched")?;
                let mut cdp = browser.connect().await?;
                cdp.check_url(url)?;
                if !browser.selected.is_empty() {
                    let session = cdp.attach(&browser.selected).await?;
                    if main_frame(&mut cdp, &session).await?.1 != browser.selected_document {
                        return Err("browser_binding_changed");
                    }
                }
                journal.authorize(request).await?;
                dispatched.store(true, Ordering::Relaxed);
                ws.revision = self.next_revision();
                let browser = ws.profiles.get_mut(&active).ok_or("browser_not_launched")?;
                let result = browser.operation(&mut cdp, "open_tab", url, false).await?;
                browser.selected = field(&result, "target_id")?.to_owned();
                browser.selected_document.clear();
                browser.viewport = None;
                browser.layout = None;
                browser.panel_transport = None;
                browser.observations.clear();
                result
            };
            ws.revision = self.next_revision();
            return Ok(result);
        }
        if !browser.targets.contains(&browser.selected) {
            return Err("target_not_owned");
        }
        let private_scroll = browser.owned();
        if matches!(&p.input, panel::Input::Layout { .. } | panel::Input::TabClose) {
            let mut cdp = browser.connect().await?;
            let session = cdp.attach(&browser.selected).await?;
            let (frame_id, loader) = main_frame(&mut cdp, &session).await?;
            let viewport = panel::Viewport::read(&mut cdp, &session, &frame_id).await?;
            if Some(viewport.size) != p.viewport
                || Some(viewport.size) != browser.viewport
                || loader != browser.selected_document
            {
                return Err("browser_binding_changed");
            }
            journal.authorize(request).await?;
            if let panel::Input::Layout { size } = &p.input {
                if browser.layout.as_ref().map(|layout| layout.size) == *size {
                    return Ok(json!({"binding_id": ws.binding()}));
                }
                if let Some((_, snapshot)) = browser.observations.get_mut(&browser.selected) {
                    snapshot["viewport_changed"] = json!(true);
                }
                browser
                    .set_panel_layout(cdp, session, *size, dispatched)
                    .await?;
                ws.revision = self.next_revision();
            } else {
                browser.observations.remove(&browser.selected);
                dispatched.store(true, Ordering::Relaxed);
                let result = cdp
                    .call(
                        None,
                        "Target.closeTarget",
                        json!({"targetId": browser.selected}),
                    )
                    .await?;
                if result["success"] != true {
                    return Err("panel_close_failed");
                }
                browser.targets.remove(&browser.selected);
                browser.uploads.retain(|target| target != browser.selected);
                browser.selected = browser.targets.first().cloned().unwrap_or_default();
                browser.selected_document.clear();
                browser.viewport = None;
                browser.layout = None;
                browser.panel_transport = None;
                ws.revision = self.next_revision();
            }
            return Ok(json!({"binding_id": ws.binding()}));
        }

        let selected = browser.selected.clone();
        let expected_document = browser.selected_document.clone();
        let mut pt = match browser.panel_transport.take() {
            Some(pt) if pt.target_id == selected => pt,
            _ => {
                let mut cdp = browser.connect().await?;
                let session = cdp.attach(&selected).await?;
                PanelTransport {
                    cdp,
                    target_id: selected.clone(),
                    session,
                    document_id: String::new(),
                    context_id: None,
                    front: false,
                }
            }
        };
        let (loader, viewport) = match async {
            let (frame_id, loader) = main_frame(&mut pt.cdp, &pt.session).await?;
            let cached_ctx = if pt.document_id == loader {
                pt.context_id
            } else {
                None
            };
            let viewport =
                panel::Viewport::read_with_context(&mut pt.cdp, &pt.session, &frame_id, cached_ctx)
                    .await?;
            Ok::<_, &'static str>((loader, viewport))
        }
        .await
        {
            Ok(read) => read,
            Err("cdp_disconnected" | "cdp_command_failed") => {
                let mut cdp = browser.connect().await?;
                let session = cdp.attach(&selected).await?;
                pt = PanelTransport {
                    cdp,
                    target_id: selected.clone(),
                    session,
                    document_id: String::new(),
                    context_id: None,
                    front: false,
                };
                let (frame_id, loader) = main_frame(&mut pt.cdp, &pt.session).await?;
                let viewport = panel::Viewport::read(&mut pt.cdp, &pt.session, &frame_id).await?;
                (loader, viewport)
            }
            Err(error) => return Err(error),
        };
        pt.document_id = loader.clone();
        pt.context_id = Some(viewport.context());
        if Some(viewport.size) != p.viewport
            || Some(viewport.size) != browser.viewport
            || loader != expected_document
        {
            browser.panel_transport = Some(pt);
            return Err("browser_binding_changed");
        }
        journal.authorize(request).await?;
        browser.observations.remove(&browser.selected);
        let input = p.input;
        if matches!(
            &input,
            panel::Input::Wheel { .. }
                | panel::Input::Move { .. }
                | panel::Input::MouseDown { .. }
                | panel::Input::MouseUp { .. }
                | panel::Input::Drag { .. }
                | panel::Input::Click { .. }
                | panel::Input::Type { .. }
                | panel::Input::Press { .. }
        ) {
            self.note_panel_input(&request.workspace_id);
        }
        let private_wheel = private_scroll && matches!(&input, panel::Input::Wheel { .. });
        let document = private_wheel.then_some(browser.selected_document.as_str());
        let private_target = private_wheel.then_some(browser.selected.as_str());
        let wheel = matches!(&input, panel::Input::Wheel { .. });
        let bring_to_front = private_wheel && !pt.front;
        let send = input.dispatch(
            &mut pt.cdp,
            &pt.session,
            &viewport,
            dispatched,
            document,
            private_target,
            bring_to_front,
        );
        let outcome = if wheel {
            // Allow the binding and viewport checks to finish before timing
            // the renderer. A stalled wheel must release the workspace.
            tokio::time::timeout(Duration::from_millis(1200), send)
                .await
                .unwrap_or(Err("deadline_exceeded"))
        } else {
            send.await
        };
        outcome?;
        if bring_to_front {
            pt.front = true;
        }
        browser.panel_transport = Some(pt);
        Ok(json!({"binding_id": ws.binding()}))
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
    }
}

struct ScreencastConfig {
    port: u16,
    path: String,
    document: String,
    expected_size: Option<panel::Size>,
    owned: bool,
    binding_id: String,
    browser_id: String,
    target_id: String,
    quality: u8,
    last_poll_ms: Arc<AtomicU64>,
    last_input_ms: Arc<AtomicU64>,
    tx: watch::Sender<ScreencastWatch>,
    stop: watch::Receiver<bool>,
}

async fn run_screencast(mut cfg: ScreencastConfig) {
    let result = run_screencast_inner(&mut cfg).await;
    if let Err(code) = result {
        if !*cfg.stop.borrow() {
            let _ = cfg.tx.send(Some(Err(code)));
        }
    }
}

async fn run_screencast_inner(cfg: &mut ScreencastConfig) -> Result<()> {
    let mut cdp = Cdp::connect(cfg.port, &cfg.path, false).await?;
    let session = cdp.attach(&cfg.target_id).await?;
    let (frame_id, loader) = main_frame(&mut cdp, &session).await?;
    if loader != cfg.document {
        return Err("browser_binding_changed");
    }
    let viewport = panel::Viewport::read(&mut cdp, &session, &frame_id).await?;
    if Some(viewport.size) != cfg.expected_size {
        return Err("browser_binding_changed");
    }
    if cfg.owned {
        let _ = cdp.call(Some(&session), "Page.bringToFront", json!({})).await;
    }
    let _ = cdp.call(Some(&session), "Page.enable", json!({})).await;
    let stream_quality = cfg.quality.min(72);
    let sharp_quality = cfg.quality.max(90);
    let screencast_ok = cdp
        .call(
            Some(&session),
            "Page.startScreencast",
            json!({
                "format": "jpeg",
                "quality": stream_quality,
                "maxWidth": 1600,
                "maxHeight": 1600,
                "everyNthFrame": 1
            }),
        )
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
                _ = interval.tick() => {
                    if protocol::now_ms().saturating_sub(cfg.last_poll_ms.load(Ordering::Relaxed)) > 5000 {
                        break;
                    }
                    if main_frame(&mut cdp, &session).await?.1 != cfg.document {
                        return Err("browser_binding_changed");
                    }
                    let shot = cdp.call(Some(&session), "Page.captureScreenshot", json!({"format": "jpeg", "quality": cfg.quality, "captureBeyondViewport": false})).await?;
                    if let Some(bytes) = decode_valid_jpeg(shot["data"].as_str(), max_bytes) {
                        sequence += 1;
                        let _ = cfg.tx.send(Some(Ok(Arc::new(ScreencastFrame {
                            sequence,
                            binding_id: cfg.binding_id.clone(),
                            browser_id: cfg.browser_id.clone(),
                            target_id: cfg.target_id.clone(),
                            width: viewport.size.width,
                            height: viewport.size.height,
                            bytes,
                        }))));
                    }
                }
            }
        }
        return Ok(());
    }

    let initial_fallback = tokio::time::sleep(Duration::from_millis(45));
    tokio::pin!(initial_fallback);
    let mut initial_capture_id: Option<u64> = None;
    let mut sharp_capture_id: Option<u64> = None;
    let mut last_settled_input: u64 = 0;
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
            _ = idle_tick.tick() => {
                if protocol::now_ms().saturating_sub(cfg.last_poll_ms.load(Ordering::Relaxed)) > 5000 {
                    break;
                }
            }
            _ = settle_tick.tick() => {
                if got_first && sharp_capture_id.is_none() {
                    let input_ms = cfg.last_input_ms.load(Ordering::Relaxed);
                    let now = protocol::now_ms();
                    if input_ms > last_settled_input
                        && now.saturating_sub(input_ms) >= 220
                        && now.saturating_sub(last_frame_ms) >= 120
                    {
                        if let Ok(id) = cdp.send_call(
                            Some(&session),
                            "Page.captureScreenshot",
                            json!({"format": "jpeg", "quality": sharp_quality, "captureBeyondViewport": false}),
                        ).await {
                            sharp_capture_id = Some(id);
                            last_settled_input = input_ms;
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
                                            let current = panel::Viewport::read(&mut cdp, &session, &frame_id).await?;
                                            if Some(current.size) != cfg.expected_size {
                                                return Err("browser_binding_changed");
                                            }
                                            initial_meta = Some((dw, dh));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            if let Some(scale) = meta["pageScaleFactor"].as_f64() {
                                if (scale - 1.0).abs() > 0.01 {
                                    return Err("browser_binding_changed");
                                }
                            }
                            if let Some(bytes) = decode_valid_jpeg(event["params"]["data"].as_str(), max_bytes) {
                                sequence += 1;
                                got_first = true;
                                last_frame_ms = protocol::now_ms();
                                let _ = cfg.tx.send(Some(Ok(Arc::new(ScreencastFrame {
                                    sequence,
                                    binding_id: cfg.binding_id.clone(),
                                    browser_id: cfg.browser_id.clone(),
                                    target_id: cfg.target_id.clone(),
                                    width: viewport.size.width,
                                    height: viewport.size.height,
                                    bytes,
                                }))));
                            }
                        }
                        Some("Page.frameNavigated") if event["params"]["frame"]["parentId"].is_null() => {
                            if let Some(loader) = event["params"]["frame"]["loaderId"].as_str() {
                                if loader != cfg.document {
                                    return Err("browser_binding_changed");
                                }
                            } else {
                                return Err("browser_binding_changed");
                            }
                        }
                        Some("Inspector.detached") => {
                            return Err("browser_binding_changed");
                        }
                        _ => {}
                    }
                }
                let event_id = event["id"].as_u64();
                if initial_capture_id.is_some() && event_id == initial_capture_id {
                    initial_capture_id = None;
                    if !got_first {
                        if let Some(bytes) = decode_valid_jpeg(event["result"]["data"].as_str(), max_bytes) {
                            sequence += 1;
                            got_first = true;
                            last_frame_ms = protocol::now_ms();
                            let _ = cfg.tx.send(Some(Ok(Arc::new(ScreencastFrame {
                                sequence,
                                binding_id: cfg.binding_id.clone(),
                                browser_id: cfg.browser_id.clone(),
                                target_id: cfg.target_id.clone(),
                                width: viewport.size.width,
                                height: viewport.size.height,
                                bytes,
                            }))));
                        }
                    }
                } else if sharp_capture_id.is_some() && event_id == sharp_capture_id {
                    sharp_capture_id = None;
                    if let Some(bytes) = decode_valid_jpeg(event["result"]["data"].as_str(), max_bytes) {
                        sequence += 1;
                        got_first = true;
                        last_frame_ms = protocol::now_ms();
                        let _ = cfg.tx.send(Some(Ok(Arc::new(ScreencastFrame {
                            sequence,
                            binding_id: cfg.binding_id.clone(),
                            browser_id: cfg.browser_id.clone(),
                            target_id: cfg.target_id.clone(),
                            width: viewport.size.width,
                            height: viewport.size.height,
                            bytes,
                        }))));
                    }
                }
            }
        }
    }
    let _ = tokio::time::timeout(
        Duration::from_millis(200),
        cdp.call(Some(&session), "Page.stopScreencast", json!({})),
    )
    .await;
    Ok(())
}

fn cdp_method_allowed(method: &str) -> bool {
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

struct PanelTransport {
    cdp: Cdp,
    target_id: String,
    session: String,
    document_id: String,
    context_id: Option<u64>,
    front: bool,
}

struct Browser {
    id: String,
    process: Option<OwnedChromium>,
    private: Option<(PrivateProfile, PrivateSession)>,
    private_restore: Option<PrivateRestore>,
    machine: bool,
    online: bool,
    allow_web: bool,
    port: u16,
    path: String,
    transport: Option<Cdp>,
    panel_transport: Option<PanelTransport>,
    targets: BTreeSet<String>,
    fixed_target: Option<String>,
    observations: HashMap<String, (Instant, Value)>,
    selected: String,
    selected_document: String,
    viewport: Option<panel::Size>,
    layout: Option<panel::Layout>,
    download_view: Option<(Weak<()>, Value)>,
    uploads: crate::upload::Uploads,
    saved_personal_tabs: Option<crate::state::PersonalTabs>,
    needs_personal_tab_selection: bool,
    /// Tabs whose last read failed or timed out, so later reads skip them for a while.
    unreadable: HashMap<String, Instant>,
}

impl Browser {
    async fn research_page(&self, input: &research::ReadPage, remaining: Duration) -> Result<Value> {
        let mut cdp = self.connect().await?;
        let target = cdp
            .call(None, "Target.createTarget", json!({"url": "about:blank", "background": true}))
            .await?;
        let target_id = field(&target, "targetId")?.to_owned();
        let result = tokio::time::timeout(remaining, async {
        let session = cdp.attach(&target_id).await?;
        let navigation = cdp
            .call(Some(&session), "Page.navigate", json!({"url": input.url}))
            .await?;
        if navigation.get("errorText").is_some() || navigation["isDownload"] == true {
            return Err("research_source_unavailable");
        }
        let mut loader = navigation["loaderId"].as_str().unwrap_or("").to_owned();
        loop {
            let tree = cdp
                .call(Some(&session), "Page.getFrameTree", json!({}))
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
        }).await.unwrap_or(Err("research_unreadable"));
        let _ = cdp.call(None, "Target.closeTarget", json!({"targetId":target_id})).await;
        result
    }

    async fn launch(executable: &Path, root: &Path, allow_web: bool) -> Result<Self> {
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
        let mut transport = Cdp::connect(port, &path, allow_web).await?;
        transport
            .call(None, "Browser.getVersion", json!({}))
            .await?;
        if allow_web {
            transport
                .call(
                    None,
                    "Browser.setDownloadBehavior",
                    json!({"behavior": "deny"}),
                )
                .await?;
        }
        Ok(Self::new(Some(process), port, path, transport, allow_web))
    }

    fn new(
        process: Option<OwnedChromium>,
        port: u16,
        path: String,
        transport: Cdp,
        allow_web: bool,
    ) -> Self {
        Self {
            id: Uuid::new_v4().simple().to_string(),
            process,
            private: None,
            private_restore: None,
            machine: false,
            online: true,
            allow_web,
            port,
            path,
            transport: Some(transport),
            panel_transport: None,
            targets: BTreeSet::new(),
            fixed_target: None,
            observations: HashMap::new(),
            selected: String::new(),
            selected_document: String::new(),
            viewport: None,
            layout: None,
            download_view: None,
            uploads: Default::default(),
            saved_personal_tabs: None,
            needs_personal_tab_selection: false,
            unreadable: HashMap::new(),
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
                    if let Ok(transport) = Cdp::connect(port, &path, true).await {
                        break (port, path, transport);
                    }
                }
            } else if keeper.is_none() {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        transport.call(None, "Browser.setDownloadBehavior", json!({"behavior":"deny"})).await?;
        let mut browser = Self::new(None, port, path, transport, true);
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

    fn alive(&mut self) -> Result<bool> {
        if let Some((profile, _)) = &self.private {
            return profile.running().map_err(|_| "browser_profile_state_unavailable");
        }
        self.process.as_mut().map_or(Ok(true), OwnedChromium::alive)
    }

    async fn connect(&self) -> Result<Cdp> {
        Cdp::connect(self.port, &self.path, self.allow_web).await
    }

    fn save_personal_selection(
        &mut self,
        root: &Path,
        workspace: Option<&str>,
        profile: &str,
        selected: &str,
        include_claim: bool,
    ) -> Result<()> {
        let mut targets = self.targets.clone();
        if include_claim {
            targets.insert(selected.to_owned());
        }
        let selected = if workspace.is_some() && selected.is_empty() {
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
            if let Some(workspace) = workspace {
                let mut state = crate::state::load_personal_workspace(root, workspace)
                    .map_err(|_| "browser_profile_state_unavailable")?;
                state.profiles.insert(profile.to_owned(), crate::state::RetainedPersonalTabs {
                    browser_id: self.id.clone(),
                    tabs: saved.clone(),
                });
                crate::state::save_personal_workspace(root, workspace, &state)
                    .map_err(|_| "browser_profile_state_unavailable")?;
            } else {
                crate::state::save_personal_tabs(root, profile, &saved)
                    .map_err(|_| "browser_profile_state_unavailable")?;
            }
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
        let reply = cdp.call(None, "Target.getTargets", json!({})).await?;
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

    fn retire_selected_document(&mut self, tabs: Value) -> (Value, String, String, Option<panel::Size>) {
        // Retain the exact tab even when its renderer is temporarily unreachable.
        let selected = self.selected.clone();
        self.unreadable.insert(selected.clone(), Instant::now());
        self.observations.remove(&selected);
        self.transport = None;
        self.panel_transport = None;
        self.layout = None;
        (tabs, selected, String::new(), None)
    }

    fn tab_starting(&self) -> bool {
        !self.selected.is_empty() && self.selected_document.is_empty()
            && !self.unreadable.contains_key(&self.selected)
    }

    async fn read_selection(&mut self) -> Result<(Value, String, String, Option<panel::Size>)> {
        let mut cdp = self.connect().await?;
        let result = self.operation(&mut cdp, "list_tabs", "", false).await?;
        if !self.targets.contains(&self.selected) {
            if self.targets.len() != 1 || self.needs_personal_tab_selection {
                return Ok((result, String::new(), String::new(), None));
            }
            self.selected = self.targets.first().cloned().unwrap_or_default();
            self.selected_document.clear();
            self.layout = None;
        }
        // A selected tab that is closed, crashed, discarded or hung is a bad tab, not a bad
        // browser. A hung renderer never answers, so bound the read; the outer probe for an
        // attached browser would otherwise time out and mark the whole profile offline.
        self.unreadable.retain(|target, _| self.targets.contains(target));
        if self.unreadable.get(&self.selected).is_some_and(|at| at.elapsed() < TAB_READ_COOLDOWN) {
            return Ok((result, self.selected.clone(), String::new(), None));
        }
        let limit = if self.tab_starting() {
            TAB_READ_STARTUP
        } else if self.owned() || self.machine {
            TAB_READ_OWNED
        } else {
            TAB_READ_ATTACHED
        };
        let selected = self.selected.clone();
        let deadline = tokio::time::Instant::now() + limit;
        let read = tokio::time::timeout_at(deadline, attach_main_frame(&mut cdp, &selected)).await;
        let (read, deadline) = match read {
            Ok(Err("cdp_command_failed")) | Err(_) => {
                // A renderer can reject the first attach during a transient handoff.
                // Retry the same target over a fresh connection before clearing selection.
                let retry_deadline = tokio::time::Instant::now() + TAB_READ_RETRY;
                let retry = tokio::time::timeout_at(retry_deadline, async {
                    cdp = self.connect().await?;
                    attach_main_frame(&mut cdp, &selected).await
                }).await;
                (retry, retry_deadline)
            }
            _ => (read, deadline),
        };
        let (session, (frame_id, document)) = match read {
            Ok(Ok(read)) => read,
            Ok(Err("cdp_command_failed")) | Err(_) => return Ok(self.retire_selected_document(result)),
            Ok(Err(error)) => return Err(error),
        };
        let viewport = tokio::time::timeout_at(
            deadline,
            panel::Viewport::read(&mut cdp, &session, &frame_id),
        )
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .map(|viewport| viewport.size);
        self.unreadable.remove(&self.selected);
        self.needs_personal_tab_selection = false;
        Ok((result, self.selected.clone(), document, viewport))
    }

    async fn set_panel_layout(
        &mut self,
        cdp: Cdp,
        session: String,
        size: Option<panel::Size>,
        dispatched: &AtomicBool,
    ) -> Result<()> {
        let Some(size) = size else {
            if let Some(mut layout) = self.layout.take() {
                dispatched.store(true, Ordering::Relaxed);
                layout
                    .cdp
                    .call(
                        Some(&layout.session),
                        "Emulation.clearDeviceMetricsOverride",
                        json!({}),
                    )
                    .await?;
            }
            return Ok(());
        };
        // Standalone clients may use small viewports (e.g. MiniWoB 332×214).
        // UI minimum panel sizes belong to the host, not the browser runtime.
        if !(1..=2560).contains(&size.width) || !(1..=2400).contains(&size.height) {
            return Err("invalid_panel_geometry");
        }
        let mut layout = self
            .layout
            .take()
            .unwrap_or(panel::Layout { cdp, session, size });
        dispatched.store(true, Ordering::Relaxed);
        let dpr = size.dpr.clamp(1.0, 3.0);
        layout.cdp.call(Some(&layout.session), "Emulation.setDeviceMetricsOverride", json!({
            "width": size.width, "height": size.height, "deviceScaleFactor": dpr, "mobile": false,
        })).await?;
        layout.size = size;
        self.layout = Some(layout);
        Ok(())
    }

    async fn operation(
        &mut self,
        cdp: &mut Cdp,
        method: &str,
        argument: &str,
        compact: bool,
    ) -> Result<Value> {
        let targets = self.refresh(cdp).await?;
        match method {
            "open_tab" => {
                if self.fixed_target.is_some() {
                    return Err("browser_embedded_single_tab");
                }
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
                self.layout = None;
                self.observations.clear();
                // Native creation starts navigation without attaching a session
                // to a renderer still being initialized. This acknowledges only
                // target creation; snapshots/waits must verify the loaded page.
                Ok(json!({"browser_id": self.id, "target_id": id}))
            }
            "list_tabs" => Ok(json!({"browser_id": self.id, "tabs": self.owned_tabs(&targets), "tab_count": self.targets.len(), "tab_limit": MAX_TABS})),
            "observe_tab" => {
                if !self.targets.contains(argument) {
                    return Err("target_not_owned");
                }
                let mut snapshot = match observe::capture(cdp, &self.id, argument, &targets).await {
                    Ok(snapshot) => snapshot,
                    Err("document_changed") => {
                        // A new target may commit its initial navigation while
                        // its first read is in flight. Only repeat the read on a
                        // fresh connection; no page input is replayed.
                        *cdp = self.connect().await?;
                        let targets = self.refresh(cdp).await?;
                        observe::capture(cdp, &self.id, argument, &targets).await?
                    }
                    Err(error) => return Err(error),
                };
                snapshot["observation_id"] = json!(Uuid::new_v4().simple().to_string());
                self.unreadable.remove(argument);
                self.observations
                    .insert(argument.to_owned(), (Instant::now(), snapshot.clone()));
                Ok(if compact {
                    observe::compact(&snapshot)
                } else {
                    observe::expanded(snapshot)
                })
            }
            _ => Err("unsupported_method"),
        }
    }

    fn owned_tabs(&self, targets: &[Value]) -> Vec<Value> {
        targets
            .iter()
            .filter_map(|target| {
                let id = target["targetId"].as_str()?;
                self.targets.contains(id).then(|| json!({
                "target_id": id,
                "title": observe::bounded_text(&target["title"]),
                // URLs bind observations, credentials and navigation authority.
                // Display clipping must never change that identity.
                "url": target["url"].as_str().unwrap_or(""),
                "opener_id": target["openerId"].as_str().filter(|id| self.targets.contains(*id)),
            }))
            })
            .collect()
    }

    async fn refresh(&mut self, cdp: &mut Cdp) -> Result<Vec<Value>> {
        let mut response = cdp.call(None, "Target.getTargets", json!({})).await?;
        let targets = response["targetInfos"]
            .take()
            .as_array()
            .cloned()
            .ok_or("cdp_invalid_reply")?;
        if let Some(target) = &self.fixed_target {
            if !targets.iter().any(|info| embedded_target(info, target)) {
                return Err("browser_adapter_unavailable");
            }
            return Ok(targets);
        }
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
        self.uploads.retain(|id| self.targets.contains(id));
        self.observations.retain(|id, _| self.targets.contains(id));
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
            let _ = cdp.call(None, "Browser.close", json!({})).await;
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
            let _ = cdp.call(None, "Browser.close", json!({})).await;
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

fn embedded_target(info: &Value, target: &str) -> bool {
    info["targetId"] == target
        && matches!(info["type"].as_str(), Some("page" | "webview"))
        && info["subtype"].is_null()
}

async fn main_frame(cdp: &mut Cdp, session: &str) -> Result<(String, String)> {
    let frame = cdp
        .call(Some(session), "Page.getFrameTree", json!({}))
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
