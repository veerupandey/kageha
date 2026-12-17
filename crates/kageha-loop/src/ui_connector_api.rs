//! Local connector API (design section 3, Requirement 1.4).
//!
//! While a chat turn is active the Host listens on `workspace/.kageha/api.sock`, a Unix
//! socket with mode 0600, so scripts in the Task_Workspace can read connected accounts
//! (Gmail, GitHub, LinkedIn) without connector tokens ever entering the shell.
//!
//! Protocol: one JSON object per line in each direction. A request is
//! `{"token", "integration", "operation", "query"?, "id"?, "path"?, "refresh"?}`; the reply
//! is `{"ok":true,"result":...}` or `{"ok":false,"error":{"code","message"}}`. Only the
//! read operations `status`, `search`, `message`, `thread` and `path` are accepted; any
//! other operation is `operation_not_allowed`.
//!
//! The capability token is per turn. It is written to `workspace/.kageha/api-token`
//! (mode 0600), because the shell environment drops every `*_TOKEN` variable; the shell only
//! gets the non-secret `KAGEHA_API_SOCKET` path. When the turn ends the token is revoked in
//! memory, its file is removed and the socket is closed and unlinked.
//!
//! Every read goes through [`crate::ui_tools::integration_read`], the body of the
//! `integration_read` tool, after the same specialist and managed-policy gates the tool
//! dispatch applies. So access checks, agent assignment and connector revisions are
//! identical for scripts and the tool.
use crate::webui::Database;
use kageha_workspace::task::{TaskWorkspace, API_TOKEN};
#[cfg(test)]
use kageha_workspace::task::{API_SOCKET, STATE_DIR};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// The operations the API accepts. All are reads.
pub(crate) const READ_OPERATIONS: [&str; 5] = ["status", "search", "message", "thread", "path"];
/// Longest accepted request line.
const REQUEST_BYTES: usize = 64 * 1024;
/// Replies larger than this are written to `.kageha/tool-output/` and the reply names the file.
pub(crate) const RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Simultaneous client connections.
const MAX_CONNECTIONS: usize = 16;
/// Maximum normalized operation receipts kept in memory per turn.
const MAX_RECEIPTS: usize = 256;
const READ_POLL: Duration = Duration::from_millis(250);

/// Typed descriptor for one Personal OS operation exposed over `kg` / `.kageha/api.sock`.
#[derive(Clone, Copy)]
struct OperationSpec {
    name: &'static str,
    effect: &'static str,
    tool: Option<&'static str>,
    cli: &'static str,
    summary: &'static str,
}

const OPERATIONS: &[OperationSpec] = &[
    OperationSpec { name: "ops.list", effect: "read", tool: None, cli: "kg ops", summary: "List available Personal OS operations" },
    OperationSpec { name: "artifact.list", effect: "read", tool: Some("list_workspace_files"), cli: "kg artifact list", summary: "List task workspace files, inputs, and outputs" },
    OperationSpec { name: "artifact.lineage", effect: "read", tool: Some("list_workspace_files"), cli: "kg artifact lineage <path>", summary: "Inspect provenance edges and freshness for one artifact" },
    OperationSpec { name: "artifact.freshness", effect: "read", tool: Some("list_workspace_files"), cli: "kg artifact freshness <path>", summary: "Check whether an artifact's consumed sources are fresh or stale" },
    OperationSpec { name: "memory.search", effect: "read", tool: Some("memory_search"), cli: "kg memory search <query>", summary: "Search durable personal memory and owner profile" },
    OperationSpec { name: "memory.get", effect: "read", tool: Some("memory_get"), cli: "kg memory get <id>", summary: "Fetch one durable memory note by ID" },
    OperationSpec { name: "memory.put", effect: "write", tool: Some("memory_put"), cli: "kg memory put <id> <body>", summary: "Save or update a durable memory note (secret-scanned)" },
    OperationSpec { name: "ui.apply", effect: "ui", tool: Some("ui"), cli: "kg ui <open|focus|toast> ...", summary: "Open files, focus surfaces, adjust layout, or show toasts in Kageha UI" },
    OperationSpec { name: "goal.list", effect: "read", tool: Some("scheduled_jobs"), cli: "kg goal list", summary: "List durable goals and scheduled jobs" },
    OperationSpec { name: "goal.status", effect: "read", tool: Some("scheduled_jobs"), cli: "kg goal status <id>", summary: "Inspect one durable goal or scheduled job by ID" },
    OperationSpec { name: "goal.create", effect: "write", tool: Some("scheduled_jobs"), cli: "kg goal create <title> [--id ID] [--checkpoint JSON]", summary: "Create a crash-resumable durable goal with optional handoff checkpoint" },
    OperationSpec { name: "goal.update", effect: "write", tool: Some("scheduled_jobs"), cli: "kg goal update <id> --rev N --checkpoint JSON", summary: "Update a durable goal checkpoint using optimistic CAS revision" },
    OperationSpec { name: "goal.resolve", effect: "write", tool: Some("scheduled_jobs"), cli: "kg goal resolve <id> --rev N [--cancel]", summary: "Resolve or cancel a durable goal and deactivate pending wakeups" },
    OperationSpec { name: "skill.compile", effect: "write", tool: Some("skill_author"), cli: "kg skill compile <name> [--turn ID] [--title TEXT] [--rev N]", summary: "Compile verified turn receipts into a reusable parameterized skill" },
    OperationSpec { name: "skill.decompile", effect: "write", tool: Some("skill_author"), cli: "kg skill decompile <name> --error MSG [--step N]", summary: "Mark drift and build a structured Decompilation Package for frontier repair" },
    OperationSpec { name: "skill.run", effect: "write", tool: Some("skill_read"), cli: "kg skill run <name> [--dry-run] [--vars JSON]", summary: "Execute compiled kg skill steps locally; auto-decompiles on failure" },
    OperationSpec { name: "computer.invoke", effect: "external", tool: Some("computer"), cli: "kg computer <status|observe|act|release>", summary: "Inspect or drive desktop apps through Kageha computer control" },
    OperationSpec { name: "receipt.list", effect: "read", tool: None, cli: "kg receipt list [--limit N]", summary: "List normalized operation receipts recorded in this turn" },
    OperationSpec { name: "receipt.show", effect: "read", tool: None, cli: "kg receipt show <id>", summary: "Inspect one normalized operation receipt by ID" },
    OperationSpec { name: "eval.report", effect: "read", tool: None, cli: "kg eval report [--limit N]", summary: "Report verified outcomes per attention event and Freehand/Lean/Guided footprints" },
    OperationSpec { name: "eval.insights", effect: "read", tool: None, cli: "kg eval insights", summary: "Compute evidence-backed counterfactual workflow insights" },
];

/// Normalized receipt recorded for every Personal OS, browser, and connector operation.
#[derive(Clone, Debug, serde::Serialize)]
struct OperationReceipt {
    id: String,
    operation: String,
    effect: &'static str,
    ok: bool,
    duration_ms: u64,
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Whose access the API reads with: the turn's chat, agent and cancel flag. `turn` selects
/// the request whose read cache the API shares with the `integration_read` tool.
pub(crate) struct Scope {
    pub db: Database,
    pub chat: String,
    pub turn: String,
    pub persona: Value,
    pub cancel: Arc<AtomicBool>,
}

struct Shared {
    scope: Scope,
    workspace: TaskWorkspace,
    /// The current capability; `None` once revoked.
    token: Mutex<Option<String>>,
    stop: AtomicBool,
    connections: AtomicUsize,
    spills: AtomicUsize,
    receipt_seq: AtomicUsize,
    receipts: Mutex<Vec<OperationReceipt>>,
}

/// A running connector API for one turn. Dropping it (or [`ConnectorApi::stop`]) revokes
/// the token, removes its file, stops the listener and unlinks the socket.
pub(crate) struct ConnectorApi {
    shared: Arc<Shared>,
    socket: PathBuf,
    /// `(dev, ino)` of the bound socket; only that file is unlinked at the end.
    identity: (u64, u64),
    thread: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct ApiError {
    code: &'static str,
    message: String,
}

fn api_error(code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError { code, message: message.into() }
}

/// Starts the API for the chat's Task_Workspace. Fails, leaving any existing socket alone,
/// when a live server is already bound there or the path is not a socket.
pub(crate) fn start(workspace: TaskWorkspace, scope: Scope) -> io::Result<ConnectorApi> {
    let token = new_token();
    let (listener, socket, identity) = bind(workspace.state_dir())?;
    if let Err(error) = workspace.write_host_file(API_TOKEN, token.as_bytes()) {
        let _ = fs::remove_file(&socket);
        return Err(error.into());
    }
    let shared = Arc::new(Shared {
        scope,
        workspace,
        token: Mutex::new(Some(token)),
        stop: AtomicBool::new(false),
        connections: AtomicUsize::new(0),
        spills: AtomicUsize::new(0),
        receipt_seq: AtomicUsize::new(0),
        receipts: Mutex::new(Vec::new()),
    });
    let worker = shared.clone();
    let thread = std::thread::Builder::new()
        .name("kageha-connector-api".into())
        .spawn(move || accept_loop(&listener, &worker))?;
    Ok(ConnectorApi { shared, socket, identity, thread: Some(thread) })
}

impl ConnectorApi {
    /// Root of the workspace this API serves.
    #[cfg(test)]
    fn root(&self) -> &Path {
        self.shared.workspace.root()
    }

    /// Revokes the token and shuts the server down. Idempotent.
    pub(crate) fn stop(&mut self) {
        *self.shared.token.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = self.shared.workspace.remove_host_file(API_TOKEN);
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Ok(alias) = Alias::new(self.shared.workspace.state_dir()) {
            let _ = UnixStream::connect(alias.base.join(SOCKET_NAME));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // Unlink only the socket this server bound, inside a real `.kageha` directory.
        let state = self.shared.workspace.state_dir();
        let real_dir = fs::symlink_metadata(&state).is_ok_and(|meta| meta.is_dir());
        if real_dir && fs::symlink_metadata(&self.socket).is_ok_and(|meta| (meta.dev(), meta.ino()) == self.identity) {
            let _ = fs::remove_file(&self.socket);
        }
    }
}

impl Drop for ConnectorApi {
    fn drop(&mut self) {
        self.stop();
    }
}

struct LazyConnectorState {
    scope: Option<Scope>,
    api: Option<ConnectorApi>,
    attempts: u8,
}

/// Turn-scoped lazy connector API: avoids workspace/socket/token fsync and thread
/// startup on turns that never execute a local shell command, while still revoking
/// the token and cleaning up the socket on drop when started. Transient startup
/// failures are retried up to 3 times instead of permanently disabling `kg`.
pub(crate) struct LazyConnectorApi {
    state: Mutex<LazyConnectorState>,
}

impl LazyConnectorApi {
    const MAX_ATTEMPTS: u8 = 3;

    pub(crate) fn for_turn(scope: Option<Scope>) -> Self {
        Self {
            state: Mutex::new(LazyConnectorState { scope, api: None, attempts: 0 }),
        }
    }

    pub(crate) fn ensure_started(&self) {
        let Ok(mut state) = self.state.lock() else { return };
        if state.api.is_some() || state.attempts >= Self::MAX_ATTEMPTS {
            return;
        }
        let cloned = match state.scope.as_ref() {
            Some(scope) => Scope {
                db: scope.db.clone(),
                chat: scope.chat.clone(),
                turn: scope.turn.clone(),
                persona: scope.persona.clone(),
                cancel: scope.cancel.clone(),
            },
            None => return,
        };
        state.attempts += 1;
        if let Some(api) = start_for_turn(cloned) {
            state.api = Some(api);
            state.scope = None;
        }
    }
}

/// Starts the API for a local turn, or returns `None` (with a log line) when it can't run.
/// The turn continues without the API in that case; the `integration_read` tool still works.
pub(crate) fn start_for_turn(scope: Scope) -> Option<ConnectorApi> {
    if !crate::ui_shell::available() {
        return None;
    }
    let started = crate::ui_workspace::open_for_chat(&scope.db, &scope.chat)
        .and_then(|workspace| start(workspace, scope));
    match started {
        Ok(api) => Some(api),
        Err(error) => {
            eprintln!("kageha: local connector API unavailable for this turn: {error}");
            None
        }
    }
}

/// 256 random bits as hex.
fn new_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

fn same_token(expected: &str, given: &str) -> bool {
    expected.len() == given.len()
        && expected.bytes().zip(given.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// Binds `.kageha/api.sock` with mode 0600. The socket is bound inside a fresh 0700
/// directory, set to 0600, then renamed into place, so it is never reachable with a wider
/// mode and no process-wide umask change is needed. A stale socket (nobody listening) is
/// replaced; a live one or a non-socket file is refused.
fn bind(state: &Path) -> io::Result<(UnixListener, PathBuf, (u64, u64))> {
    if !fs::symlink_metadata(state)?.is_dir() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Workspace state directory is not a real directory"));
    }
    let alias = Alias::new(state)?;
    let socket = state.join(SOCKET_NAME);
    match fs::symlink_metadata(&socket) {
        Ok(meta) if !meta.file_type().is_socket() => {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "The connector API path exists and is not a socket"));
        }
        Ok(_) => match UnixStream::connect(alias.base.join(SOCKET_NAME)) {
            Ok(_) => return Err(io::Error::new(io::ErrorKind::AddrInUse, "A connector API is already serving this workspace")),
            Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => fs::remove_file(&socket)?,
            Err(error) => return Err(error),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let name = (0..8)
        .map(|_| format!(".a{}", &uuid::Uuid::new_v4().simple().to_string()[..8]))
        .find(|name| fs::DirBuilder::new().mode(0o700).create(state.join(name)).is_ok())
        .ok_or_else(|| io::Error::other("Could not create a private directory for the connector API socket"))?;
    let private = state.join(&name);
    let bound = (|| {
        let staged = private.join("s");
        let listener = UnixListener::bind(alias.base.join(&name).join("s"))?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o600))?;
        fs::rename(&staged, &socket)?;
        let meta = fs::symlink_metadata(&socket)?;
        if !meta.file_type().is_socket() || meta.permissions().mode() & 0o777 != 0o600 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Connector API socket has an unexpected mode"));
        }
        Ok((listener, socket.clone(), (meta.dev(), meta.ino())))
    })();
    let _ = fs::remove_file(private.join("s"));
    let _ = fs::remove_dir(&private);
    bound
}

/// File name of `task::API_SOCKET` inside the state directory.
const SOCKET_NAME: &str = "api.sock";
/// `sockaddr_un` path capacity, including the terminating NUL.
const SUN_PATH: usize = if cfg!(target_os = "macos") { 104 } else { 108 };
/// Room needed below the state directory for the staged socket path (`/.aXXXXXXXX/s`).
const STAGED_SUFFIX: usize = 16;

/// A short path to the state directory for socket calls. Socket addresses are limited to
/// [`SUN_PATH`] bytes, which a deep workspace path can exceed. Then a symlink to the
/// directory is made inside a fresh 0700 directory under the system temp directory, and
/// is removed when this is dropped. Otherwise `base` is the directory itself.
struct Alias {
    dir: Option<PathBuf>,
    base: PathBuf,
}

impl Alias {
    fn new(state: &Path) -> io::Result<Self> {
        if state.as_os_str().len() + STAGED_SUFFIX < SUN_PATH {
            return Ok(Self { dir: None, base: state.to_path_buf() });
        }
        let dir = (0..8)
            .map(|_| std::env::temp_dir().join(format!("kg-{}", &uuid::Uuid::new_v4().simple().to_string()[..10])))
            .find(|dir| fs::DirBuilder::new().mode(0o700).create(dir).is_ok())
            .ok_or_else(|| io::Error::other("Could not create a private directory for the connector API socket"))?;
        let alias = Self { dir: Some(dir.clone()), base: dir.join("w") };
        std::os::unix::fs::symlink(state, &alias.base)?;
        if alias.base.as_os_str().len() + STAGED_SUFFIX >= SUN_PATH {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "The temp directory path is too long for a socket"));
        }
        Ok(alias)
    }
}

impl Drop for Alias {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            let _ = fs::remove_file(&self.base);
            let _ = fs::remove_dir(dir);
        }
    }
}

/// Connects to a workspace's connector API socket from the Host process, whatever the
/// length of its path.
#[cfg(test)]
fn connect(workspace_root: &Path) -> io::Result<UnixStream> {
    let alias = Alias::new(&workspace_root.join(STATE_DIR))?;
    UnixStream::connect(alias.base.join(SOCKET_NAME))
}

fn accept_loop(listener: &UnixListener, shared: &Arc<Shared>) {
    while !shared.stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                if shared.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    shared.connections.fetch_sub(1, Ordering::SeqCst);
                    let mut stream = stream;
                    let _ = reply(&mut stream, &failure(&api_error("busy", "Too many open connector API connections. Retry after others close.")));
                    continue;
                }
                let worker = shared.clone();
                let spawned = std::thread::Builder::new()
                    .name("kageha-connector-api-conn".into())
                    .spawn(move || {
                        let _ = serve(stream, &worker);
                        worker.connections.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    shared.connections.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) if shared.stop.load(Ordering::SeqCst) => break,
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Serves request lines on one connection until the client closes or the server stops.
fn serve(stream: UnixStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_POLL))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return Ok(()),
            Ok(_) if line.last() != Some(&b'\n') && line.len() <= REQUEST_BYTES => continue,
            Ok(_) => {}
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {
                if line.len() <= REQUEST_BYTES {
                    continue;
                }
            }
            Err(error) => return Err(error),
        }
        if line.len() > REQUEST_BYTES {
            reply(&mut writer, &failure(&api_error("request_too_large", "Connector API requests are limited to 64 KB")))?;
            return Ok(());
        }
        let response = match serde_json::from_slice::<Value>(&line) {
            Ok(request) if request.is_object() => respond(shared, &request),
            _ => failure(&api_error("invalid_request", "Send one JSON object per line")),
        };
        line.clear();
        reply(&mut writer, &response)?;
    }
}

fn reply(stream: &mut UnixStream, response: &Value) -> io::Result<()> {
    let mut text = response.to_string();
    text.push('\n');
    stream.write_all(text.as_bytes())?;
    stream.flush()
}

fn failure(error: &ApiError) -> Value {
    json!({"ok":false,"error":{"code":error.code,"message":error.message}})
}

fn receipt_source_and_revision(shared: &Shared, request: &Value, op: &str, outcome: &Result<Value, ApiError>) -> (Option<String>, Option<String>) {
    let args = request.get("arguments");
    if let Some(integration) = op.strip_prefix("connector.").and_then(|s| s.split('.').next()) {
        let rev = crate::ui_read_cache::connector_revision(
            &shared.scope.db,
            shared.scope.persona["id"].as_str().unwrap_or("main"),
            &json!({"integration": integration}),
        ).ok();
        let src = request["id"].as_str().or_else(|| request["path"].as_str()).or_else(|| request["query"].as_str())
            .map(|detail| format!("{integration}:{detail}"))
            .unwrap_or_else(|| integration.to_owned());
        return (Some(src), rev);
    }
    if op == "memory.get" || op == "memory.put" {
        let id = args.and_then(|a| a["id"].as_str()).map(|s| format!("memory:{s}"));
        let rev = outcome.as_ref().ok().and_then(|v| v["value"]["revision"].as_i64().or_else(|| v["revision"].as_i64())).map(|r| r.to_string());
        return (id, rev);
    }
    if op == "memory.search" {
        return (args.and_then(|a| a["query"].as_str()).map(|q| format!("memory:search:{q}")), None);
    }
    if op == "ui.apply" {
        return (args.and_then(|a| a["path"].as_str().or_else(|| a["surface"].as_str())).map(str::to_owned), None);
    }
    (None, None)
}

fn record_receipt(
    shared: &Shared,
    request: &Value,
    operation: &str,
    effect: &'static str,
    started: Instant,
    outcome: &Result<Value, ApiError>,
    summary: String,
) -> Value {
    let seq = shared.receipt_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let id = format!("rcpt-{seq}");
    let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let (source, revision) = receipt_source_and_revision(shared, request, operation, outcome);
    let _ = crate::ui_workspace::record_receipt(
        &shared.scope.db,
        &shared.scope.chat,
        &shared.scope.turn,
        operation,
        effect,
        source.as_deref(),
        revision.as_deref(),
        outcome.is_ok(),
        duration_ms,
        &summary,
    );
    let receipt = OperationReceipt {
        id: id.clone(),
        operation: operation.to_owned(),
        effect,
        ok: outcome.is_ok(),
        duration_ms,
        summary,
        error: outcome.as_ref().err().map(|e| format!("{}: {}", e.code, e.message)),
    };
    let mut list = shared.receipts.lock().unwrap_or_else(|e| e.into_inner());
    if list.len() >= MAX_RECEIPTS {
        list.remove(0);
    }
    list.push(receipt);
    json!({"id": id, "operation": operation, "effect": effect, "duration_ms": duration_ms})
}

/// Handles one request: token, then op, browser, or connector read dispatch.
fn respond(shared: &Shared, request: &Value) -> Value {
    if let Err(error) = authorize(shared, request) {
        return failure(&error);
    }
    let started = Instant::now();
    let (op_name, effect, track_receipt, result) = match request["kind"].as_str() {
        Some("op") => {
            let op = request["op"].as_str().unwrap_or("").to_owned();
            let spec = OPERATIONS.iter().find(|spec| spec.name == op);
            let effect = spec.map(|s| s.effect).unwrap_or("read");
            let track = !matches!(op.as_str(), "ops.list" | "receipt.list" | "receipt.show" | "artifact.lineage" | "artifact.freshness" | "eval.report" | "eval.insights");
            let res = respond_op(shared, request, &op);
            (op, effect, track, res)
        }
        Some("browser") => {
            let action = request["arguments"]["action"].as_str().unwrap_or("invoke");
            let effect = if matches!(action, "status" | "observe") { "read" } else { "external" };
            (format!("browser.{action}"), effect, true, respond_browser(shared, request))
        }
        _ => {
            let integration = request["integration"].as_str().unwrap_or("connector");
            let operation = request["operation"].as_str().unwrap_or("read");
            let res = (|| -> Result<Value, ApiError> {
                let (args, refresh) = read_arguments(request)?;
                gate_tool(&shared.scope, "integration_read")?;
                let text = connector_read(&shared.scope, &args, refresh)
                    .map_err(|error| api_error("read_failed", error.to_string()))?;
                let result = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
                Ok(result)
            })();
            (format!("connector.{integration}.{operation}"), "read", true, res)
        }
    };
    let receipt_meta = track_receipt.then(|| {
        let summary = match &result {
            Ok(_) => format!("{op_name} ok"),
            Err(err) => format!("{op_name} failed ({})", err.code),
        };
        record_receipt(shared, request, &op_name, effect, started, &result, summary)
    });
    let response = match result {
        Ok(value) => match receipt_meta {
            Some(receipt) => json!({"ok": true, "result": value, "receipt": receipt}),
            None => json!({"ok": true, "result": value}),
        },
        Err(error) => return failure(&error),
    };
    bounded(shared, response)
}

fn respond_op(shared: &Shared, request: &Value, op: &str) -> Result<Value, ApiError> {
    if shared.scope.cancel.load(Ordering::SeqCst) {
        return Err(api_error("cancelled", "The turn was cancelled"));
    }
    let Some(spec) = OPERATIONS.iter().find(|entry| entry.name == op) else {
        return Err(api_error("unknown_operation", format!("Unknown operation '{op}'. Run 'kg ops' to list available operations.")));
    };
    let args = request.get("arguments").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    if let Some(tool) = spec.tool {
        gate_tool(&shared.scope, tool)?;
    }
    let actor = shared.scope.persona["id"].as_str().unwrap_or("main");
    match op {
        "ops.list" => Ok(json!({
            "operations": OPERATIONS.iter().map(|entry| json!({
                "name": entry.name,
                "effect": entry.effect,
                "cli": entry.cli,
                "summary": entry.summary,
            })).collect::<Vec<_>>()
        })),
        "artifact.list" => crate::ui_tools::workspace_listing(&shared.scope.db, &shared.scope.chat, &shared.scope.cancel)
            .map_err(|error| api_error("artifact_failed", error.to_string())),
        "artifact.lineage" | "artifact.freshness" => {
            let path = args["path"].as_str().filter(|s| !s.trim().is_empty())
                .ok_or_else(|| api_error("invalid_request", "artifact lineage/freshness requires a path"))?;
            let full = crate::ui_workspace::lineage(&shared.scope.db, &shared.scope.chat, path)
                .map_err(|error| api_error("artifact_failed", error.to_string()))?;
            if op == "artifact.freshness" {
                let stale: Vec<Value> = full["sources"].as_array().into_iter().flatten()
                    .filter(|s| matches!(s["status"].as_str(), Some("stale" | "missing")))
                    .cloned().collect();
                Ok(json!({
                    "path": full["path"],
                    "sha256": full["sha256"],
                    "freshness": full["freshness"],
                    "stale_count": full["stale_count"],
                    "source_count": full["source_count"],
                    "stale_sources": stale,
                }))
            } else {
                Ok(full)
            }
        }
        "memory.search" | "memory.get" | "memory.put" => {
            let tool_name = spec.tool.expect("memory tool name");
            let call = json!({
                "id": format!("kg-{}", uuid::Uuid::new_v4().simple()),
                "name": tool_name,
                "arguments": args,
            });
            let text = crate::service_host::tool(
                &shared.scope.db,
                shared.workspace.root(),
                &shared.scope.chat,
                actor,
                &shared.scope.turn,
                &call,
                &shared.scope.cancel,
            )
            .map_err(|error| api_error("memory_failed", error.to_string()))?;
            Ok(serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text)))
        }
        "ui.apply" => crate::ui_control::apply(&shared.scope.db, &shared.scope.chat, &shared.scope.turn, &args, None)
            .map_err(|error| api_error("ui_failed", error.to_string())),
        "goal.list" => crate::ui_schedules::goal_list(&shared.scope.db)
            .map_err(|(_, msg)| api_error("goal_failed", msg)),
        "goal.status" => {
            let id = args["id"].as_str().filter(|s| !s.is_empty())
                .ok_or_else(|| api_error("invalid_request", "goal.status requires an id"))?;
            crate::ui_schedules::goal_status(&shared.scope.db, id)
                .map_err(|(_, msg)| api_error("goal_failed", msg))
        }
        "goal.create" => {
            let title = args["title"].as_str().filter(|s| !s.trim().is_empty())
                .ok_or_else(|| api_error("invalid_request", "goal.create requires a title"))?;
            crate::ui_schedules::goal_create(&shared.scope.db, &shared.scope.chat, title, args["id"].as_str(), args.get("checkpoint"))
                .map_err(|(_, msg)| api_error("goal_failed", msg))
        }
        "goal.update" => {
            let id = args["id"].as_str().filter(|s| !s.is_empty())
                .ok_or_else(|| api_error("invalid_request", "goal.update requires an id"))?;
            let rev = args["expected_revision"].as_i64()
                .ok_or_else(|| api_error("invalid_request", "goal.update requires expected_revision"))?;
            let cp = args.get("checkpoint").filter(|v| v.is_object())
                .ok_or_else(|| api_error("invalid_request", "goal.update requires a checkpoint object"))?;
            crate::ui_schedules::goal_update(&shared.scope.db, id, rev, cp)
                .map_err(|(code, msg)| api_error(if code == 409 { "conflict" } else { "goal_failed" }, msg))
        }
        "goal.resolve" => {
            let id = args["id"].as_str().filter(|s| !s.is_empty())
                .ok_or_else(|| api_error("invalid_request", "goal.resolve requires an id"))?;
            let rev = args["expected_revision"].as_i64()
                .ok_or_else(|| api_error("invalid_request", "goal.resolve requires expected_revision"))?;
            let cancel = args["cancel"].as_bool().unwrap_or(false);
            crate::ui_schedules::goal_resolve(&shared.scope.db, id, rev, cancel, args.get("checkpoint"))
                .map_err(|(code, msg)| api_error(if code == 409 { "conflict" } else { "goal_failed" }, msg))
        }
        "skill.compile" => {
            let name = args["name"].as_str().filter(|s| !s.is_empty())
                .ok_or_else(|| api_error("invalid_request", "skill.compile requires a name"))?;
            crate::ui_skills::compile_from_receipts(
                &shared.scope.db,
                &shared.scope.chat,
                &shared.scope.turn,
                name,
                args["title"].as_str(),
                args["turn"].as_str(),
                args["expected_revision"].as_u64(),
            )
            .map_err(|(code, msg)| api_error(if code == 409 { "conflict" } else { "skill_failed" }, msg))
        }
        "skill.decompile" => {
            let name = args["name"].as_str().filter(|s| !s.is_empty())
                .ok_or_else(|| api_error("invalid_request", "skill.decompile requires a name"))?;
            let err_msg = args["error"].as_str().filter(|s| !s.trim().is_empty())
                .ok_or_else(|| api_error("invalid_request", "skill.decompile requires an error description"))?;
            crate::ui_skills::decompile_for_repair(&shared.scope.db, &shared.scope.chat, name, err_msg, args["step"].as_u64())
                .map_err(|(code, msg)| api_error(if code == 404 { "not_found" } else { "skill_failed" }, msg))
        }
        "skill.run" => {
            let name = args["name"].as_str().filter(|s| !s.is_empty())
                .ok_or_else(|| api_error("invalid_request", "skill.run requires a name"))?;
            let (rev, steps) = crate::ui_skills::extract_kg_steps(&shared.scope.db, name, args.get("vars"))
                .map_err(|(code, msg)| api_error(if code == 404 { "not_found" } else { "skill_failed" }, msg))?;
            if args["dry_run"].as_bool().unwrap_or(false) {
                return Ok(json!({"ok": true, "dry_run": true, "name": name, "revision": rev, "steps": steps}));
            }
            let mut results = Vec::with_capacity(steps.len());
            for (i, step) in steps.iter().enumerate() {
                let step_num = (i + 1) as u64;
                match run_skill_step(shared, step) {
                    Ok(value) => results.push(json!({"step": step_num, "command": step.join(" "), "ok": true, "result": value})),
                    Err(err) => {
                        let decomp = crate::ui_skills::decompile_for_repair(
                            &shared.scope.db, &shared.scope.chat, name, &format!("{}: {}", err.code, err.message), Some(step_num),
                        ).ok();
                        return Ok(json!({"ok": false, "auto_decompiled": true, "name": name, "revision": rev, "failed_step": step_num, "error": err.message, "completed_steps": results, "decompilation": decomp}));
                    }
                }
            }
            Ok(json!({"ok": true, "name": name, "revision": rev, "steps_executed": results.len(), "results": results}))
        }
        "computer.invoke" => {
            let action = args["action"].as_str()
                .ok_or_else(|| api_error("invalid_request", "computer.invoke requires action: status, observe, act, or release"))?;
            let target = crate::ui_tools::computer_route_target(action, args["op"].as_str(), false)
                .ok_or_else(|| api_error("invalid_request", "Unsupported computer action/op combination"))?;
            let mut forwarded = args.as_object().cloned().unwrap_or_default();
            forwarded.remove("action");
            forwarded.remove("op");
            let call = json!({
                "id": format!("kg-{}", uuid::Uuid::new_v4().simple()),
                "name": target,
                "arguments": Value::Object(forwarded),
            });
            let text = crate::computer_host::tool(
                &shared.scope.db,
                &shared.scope.chat,
                &shared.scope.turn,
                &call,
                &shared.scope.cancel,
            )
            .map_err(|error| api_error("computer_failed", error.to_string()))?;
            Ok(serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text)))
        }
        "receipt.list" => {
            let limit = args["limit"].as_u64().unwrap_or(50).clamp(1, MAX_RECEIPTS as u64) as usize;
            let list = shared.receipts.lock().unwrap_or_else(|e| e.into_inner());
            let start = list.len().saturating_sub(limit);
            Ok(json!({ "total": list.len(), "receipts": &list[start..] }))
        }
        "receipt.show" => {
            let id = args["id"].as_str().filter(|s| !s.is_empty())
                .ok_or_else(|| api_error("invalid_request", "receipt.show requires a receipt id"))?;
            let list = shared.receipts.lock().unwrap_or_else(|e| e.into_inner());
            let found = list.iter().find(|r| r.id == id)
                .ok_or_else(|| api_error("not_found", format!("No receipt with id '{id}' in this turn")))?;
            Ok(serde_json::to_value(found).unwrap_or(Value::Null))
        }
        "eval.report" => {
            let limit = args["limit"].as_u64().unwrap_or(50).clamp(1, 500) as usize;
            crate::ui_eval::summary(&shared.scope.db, limit).map_err(|(_, msg)| api_error("eval_failed", msg))
        }
        "eval.insights" => crate::ui_eval::insights(&shared.scope.db).map_err(|(_, msg)| api_error("eval_failed", msg)),
        _ => Err(api_error("unknown_operation", format!("Unknown operation '{op}'"))),
    }
}

fn run_skill_step(shared: &Shared, step: &[String]) -> Result<Value, ApiError> {
    if let Some(p) = step.iter().find(|t| t.starts_with('<') && t.ends_with('>') && t.len() > 2) {
        return Err(api_error("missing_var", format!("Unresolved skill variable {p}; pass --vars JSON")));
    }
    match kageha_workspace::api_cli::parse(step).map_err(|m| api_error("invalid_step", m))? {
        kageha_workspace::api_cli::Invocation::Op { op, arguments_json, .. } => {
            if matches!(op.as_str(), "skill.run" | "skill.decompile") {
                return Err(api_error("invalid_step", format!("Recursive skill step '{op}' is not allowed")));
            }
            let args: Value = serde_json::from_str(&arguments_json).map_err(|e| api_error("invalid_step", e.to_string()))?;
            respond_op(shared, &json!({"op": op, "arguments": args}), &op)
        }
        kageha_workspace::api_cli::Invocation::Browser { arguments_json, .. } => {
            let args: Value = serde_json::from_str(&arguments_json).map_err(|e| api_error("invalid_step", e.to_string()))?;
            respond_browser(shared, &json!({"arguments": args}))
        }
        kageha_workspace::api_cli::Invocation::Read { request, .. } => {
            let req = json!({"integration": request.integration, "operation": request.operation, "account": request.account, "query": request.query, "id": request.id, "path": request.path, "refresh": request.refresh});
            let (args, refresh) = read_arguments(&req)?;
            gate_tool(&shared.scope, "integration_read")?;
            let text = connector_read(&shared.scope, &args, refresh).map_err(|e| api_error("read_failed", e.to_string()))?;
            Ok(serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text)))
        }
        kageha_workspace::api_cli::Invocation::Help => Err(api_error("invalid_step", "help is not an executable skill step")),
    }
}

fn respond_browser(shared: &Shared, request: &Value) -> Result<Value, ApiError> {
    let args = request
        .get("arguments")
        .filter(|v| v.is_object())
        .ok_or_else(|| api_error("invalid_request", "browser request requires an arguments object"))?;
    gate_tool(&shared.scope, "browser")?;
    let ctx = crate::lean_browser::Context {
        db: &shared.scope.db,
        chat: &shared.scope.chat,
        turn: &shared.scope.turn,
        cancel: &shared.scope.cancel,
        interactive: true,
        depth: 0,
    };
    crate::lean_browser::invoke(&ctx, args)
        .map_err(|error| api_error("browser_failed", error.to_string()))
}

fn authorize(shared: &Shared, request: &Value) -> Result<(), ApiError> {
    let current = shared.token.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let given = request["token"].as_str().unwrap_or("");
    match current {
        Some(token) if same_token(&token, given) => Ok(()),
        _ => Err(api_error("unauthorized", "Missing, wrong or expired token. Read the current token from .kageha/api-token.")),
    }
}

/// The `integration_read` arguments for a request, and its `refresh` flag.
fn read_arguments(request: &Value) -> Result<(Value, bool), ApiError> {
    let integration = request["integration"].as_str()
        .filter(|name| (1..=64).contains(&name.len()))
        .ok_or_else(|| api_error("invalid_request", "Name the integration, for example gmail or github"))?;
    let operation = request["operation"].as_str()
        .ok_or_else(|| api_error("invalid_request", "Name the operation: status, search, message, thread or path"))?;
    if !READ_OPERATIONS.contains(&operation) {
        return Err(api_error("operation_not_allowed", format!(
            "The local connector API is read-only and accepts status, search, message, thread or path, not {operation}. Sends and other actions go through the Host's action tools."
        )));
    }
    let refresh = match &request["refresh"] {
        Value::Null => false,
        Value::Bool(value) => *value,
        _ => return Err(api_error("invalid_request", "refresh must be true or false")),
    };
    let mut args = json!({"integration":integration});
    if let Some(account) = request.get("account") {
        args["account"] = account.clone();
    }
    if operation == "path" {
        args["path"] = json!(request["path"].as_str()
            .ok_or_else(|| api_error("invalid_request", "The path operation needs a path"))?);
    } else {
        args["operation"] = json!(operation);
        for field in ["query", "id"] {
            if !request[field].is_null() {
                args[field] = request[field].clone();
            }
        }
    }
    Ok((args, refresh))
}

/// The checks tool dispatch applies before executing an operation:
/// cancellation, specialist tool policy, and managed approval policy. Calls that would
/// need a manual review prompt are refused, because a script cannot answer one.
fn gate_tool(scope: &Scope, tool: &str) -> Result<(), ApiError> {
    if scope.cancel.load(Ordering::SeqCst) {
        return Err(api_error("cancelled", "The turn was cancelled"));
    }
    let policies = kageha_core::policy::specialist::policies(&scope.persona)
        .map_err(|error| api_error("policy_denied", error.to_string()))?;
    let decision = kageha_core::policy::specialist::evaluate(&policies, tool)
        .map_err(|error| api_error("policy_denied", error.to_string()))?;
    if !decision.allowed {
        return Err(api_error("tool_not_allowed", format!("{tool} is excluded by this specialist or its delegating agent")));
    }
    let policy = {
        let db = scope.db.lock().map_err(|_| api_error("unavailable", "Database unavailable"))?;
        crate::ui_approvals::owned(&db).map_err(|error| api_error("unavailable", error.to_string()))?
    };
    policy.profile(&scope.chat)
        .map_err(|_| api_error("policy_denied", "Permission scope is no longer available"))?;
    policy.check_action(tool).map_err(|error| api_error("policy_denied", error.to_string()))?;
    if decision.review || policy.requires_manual(tool) {
        return Err(api_error("approval_required", format!("{tool} needs approval for this agent. Call the {tool} tool instead.")));
    }
    Ok(())
}

/// The single read path for API requests, through the request's read cache: the key is
/// the one the `integration_read` tool uses for the same arguments, so reads by scripts
/// and by the tool share entries. `refresh` reads again and overwrites the entry.
fn connector_read(scope: &Scope, args: &Value, refresh: bool) -> io::Result<String> {
    let agent = scope.persona["id"].as_str().unwrap_or("main");
    let read = || crate::ui_tools::integration_read(&scope.db, agent, args, &scope.cancel);
    if crate::native_auth::account_search::unscoped(args) || crate::native_auth::account_label_argument(args).is_some() {
        return read();
    }
    let request = crate::ui_persistence::scope(&scope.db, &scope.turn);
    let revision = crate::ui_read_cache::connector_revision(&scope.db, agent, args);
    let (Ok(request), Ok(revision)) = (request, revision) else { return read() };
    let mut keyed = args.clone();
    if refresh {
        keyed["refresh"] = Value::Bool(true);
    }
    crate::ui_read_cache::Lookup::new(&scope.db, &request, "integration_read", &keyed, &revision).read(read)
}

/// A reply within [`RESPONSE_BYTES`]; a larger one is saved to `.kageha/tool-output/` and
/// the reply names the file.
fn bounded(shared: &Shared, response: Value) -> Value {
    let text = response.to_string();
    if text.len() <= RESPONSE_BYTES {
        return response;
    }
    let n = shared.spills.fetch_add(1, Ordering::SeqCst);
    let path = format!(".kageha/tool-output/api-{}-{n}.json", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    match shared.workspace.write_host_file(&path, text.as_bytes()) {
        Ok(_) => json!({"ok":true,"spilled_path":path,"original_bytes":text.len(),
            "note":"The reply was larger than 4 MB. The full reply JSON is saved at spilled_path, relative to the workspace."}),
        Err(error) => failure(&api_error("response_too_large", format!("The reply was larger than 4 MB and could not be saved: {error}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webui;

    const CHAT: &str = "chatapi00001";
    const TURN: &str = "chatapi00001/request-1";

    struct Fixture {
        _directory: tempfile::TempDir,
        db: Database,
        cancel: Arc<AtomicBool>,
    }

    fn fixture() -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let connection = rusqlite::Connection::open(directory.path().join("native.sqlite")).unwrap();
        connection.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        webui::initialize(&connection).unwrap();
        connection.execute("INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,0,0)", [CHAT, "API"]).unwrap();
        crate::ui_approvals::main_default(&connection, CHAT, "main").unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        Fixture { _directory: directory, db, cancel: Arc::new(AtomicBool::new(false)) }
    }

    impl Fixture {
        fn workspace(&self) -> TaskWorkspace {
            crate::ui_workspace::open_for_chat(&self.db, CHAT).unwrap()
        }
        fn start(&self, persona: Value) -> io::Result<ConnectorApi> {
            start(self.workspace(), Scope { db: self.db.clone(), chat: CHAT.into(), turn: TURN.into(), persona, cancel: self.cancel.clone() })
        }
        fn token(&self) -> String {
            fs::read_to_string(self.workspace().root().join(API_TOKEN)).unwrap()
        }
    }

    /// One request and its reply over a fresh connection.
    fn call(api: &ConnectorApi, request: Value) -> Value {
        let mut stream = connect(api.root()).unwrap();
        stream.write_all(format!("{request}\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn socket_and_token_file_are_private_and_removed_when_the_turn_ends() {
        let fixture = fixture();
        let mut api = fixture.start(json!({"id":"main"})).unwrap();
        let root = fixture.workspace().root().to_path_buf();
        let socket = fs::symlink_metadata(root.join(API_SOCKET)).unwrap();
        assert!(socket.file_type().is_socket());
        assert_eq!(socket.permissions().mode() & 0o777, 0o600);
        let token = fs::metadata(root.join(API_TOKEN)).unwrap();
        assert_eq!(token.permissions().mode() & 0o777, 0o600);
        assert_eq!(fixture.token().len(), 64);
        // No staging directory is left behind and host files are not workspace changes.
        assert!(fs::read_dir(root.join(STATE_DIR)).unwrap().flatten()
            .all(|entry| !entry.file_name().to_string_lossy().starts_with(".a")));
        assert!(fixture.workspace().scan_changes().unwrap().is_empty());
        // A second server for the same workspace is refused and leaves the live one alone.
        let second = fixture.start(json!({"id":"main"})).err().unwrap();
        assert_eq!(second.kind(), io::ErrorKind::AddrInUse);
        let old = fixture.token();
        assert_eq!(call(&api, json!({"token":old,"integration":"gmail","operation":"status"}))["ok"], true);
        api.stop();
        assert!(!root.join(API_TOKEN).exists());
        assert!(!root.join(API_SOCKET).exists());
        // A new turn gets a new token; the old one no longer works.
        let api = fixture.start(json!({"id":"main"})).unwrap();
        assert_ne!(fixture.token(), old);
        assert_eq!(call(&api, json!({"token":old,"integration":"gmail","operation":"status"}))["error"]["code"], "unauthorized");
    }

    #[test]
    fn a_stale_socket_is_replaced_but_other_files_are_not() {
        let fixture = fixture();
        let root = fixture.workspace().root().to_path_buf();
        let alias = Alias::new(&root.join(STATE_DIR)).unwrap();
        drop(UnixListener::bind(alias.base.join(SOCKET_NAME)).unwrap());
        assert!(fs::symlink_metadata(root.join(API_SOCKET)).unwrap().file_type().is_socket());
        let api = fixture.start(json!({"id":"main"})).unwrap();
        drop(api);
        fs::write(root.join(API_SOCKET), b"not a socket").unwrap();
        assert_eq!(fixture.start(json!({"id":"main"})).err().unwrap().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(root.join(API_SOCKET)).unwrap(), b"not a socket");
        assert!(!root.join(API_TOKEN).exists());
    }

    #[test]
    fn wrong_or_missing_tokens_and_write_operations_are_rejected() {
        let fixture = fixture();
        let api = fixture.start(json!({"id":"main"})).unwrap();
        let token = fixture.token();
        for request in [
            json!({"integration":"gmail","operation":"status"}),
            json!({"token":"","integration":"gmail","operation":"status"}),
            json!({"token":format!("{}x", &token[..63]),"integration":"gmail","operation":"status"}),
            json!({"token":42,"integration":"gmail","operation":"send"}),
        ] {
            let reply = call(&api, request.clone());
            assert_eq!(reply["ok"], false, "{request}");
            assert_eq!(reply["error"]["code"], "unauthorized", "{request}");
        }
        for operation in ["send", "draft", "delete", "modify", "write", "STATUS"] {
            let reply = call(&api, json!({"token":token,"integration":"gmail","operation":operation,"id":"m1"}));
            assert_eq!(reply["error"]["code"], "operation_not_allowed", "{operation}");
        }
        assert_eq!(call(&api, json!({"token":token,"integration":"gmail"}))["error"]["code"], "invalid_request");
        // Malformed lines get an error and the connection keeps serving.
        let mut stream = connect(api.root()).unwrap();
        stream.write_all(format!("not json\n{}\n", json!({"token":token,"integration":"gmail","operation":"status"})).as_bytes()).unwrap();
        let mut lines = BufReader::new(stream).lines();
        let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        let second: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(first["error"]["code"], "invalid_request");
        assert_eq!(second["ok"], true);
    }

    #[test]
    fn reads_go_through_the_integration_read_tool_body() {
        let fixture = fixture();
        let api = fixture.start(json!({"id":"main"})).unwrap();
        let token = fixture.token();
        let cancel = AtomicBool::new(false);
        // Gmail is not connected: the same recovery envelope as the tool, including the
        // connector revision and outcome.
        for (request, args) in [
            (json!({"operation":"search","query":"Seequent interview"}), json!({"operation":"search","query":"Seequent interview"})),
            (json!({"operation":"status"}), json!({"operation":"status"})),
            (json!({"operation":"thread","id":"t1"}), json!({"operation":"thread","id":"t1"})),
        ] {
            let mut request = request;
            request["token"] = json!(token);
            request["integration"] = json!("gmail");
            let mut args = args;
            args["integration"] = json!("gmail");
            let expected: Value = serde_json::from_str(&crate::ui_tools::integration_read(&fixture.db, "main", &args, &cancel).unwrap()).unwrap();
            assert_eq!(expected["status"], "disconnected");
            let reply = call(&api, request.clone());
            assert_eq!(reply["ok"], true, "{request}");
            assert_eq!(reply["result"], expected, "{request}");
            assert_eq!(reply["receipt"]["effect"], "read", "{reply}");
            assert_eq!(reply["result"]["connector_outcome"]["recovery"], "manage_access");
        }
        // The tool's own argument errors and access refusals come back as read failures.
        let expected = crate::ui_tools::integration_read(&fixture.db, "main", &json!({"integration":"github","path":"repos/o/r/issues"}), &cancel).unwrap_err().to_string();
        let reply = call(&api, json!({"token":token,"integration":"github","operation":"path","path":"repos/o/r/issues"}));
        assert_eq!(reply["error"], json!({"code":"read_failed","message":expected}));
        let expected = crate::ui_tools::integration_read(&fixture.db, "main", &json!({"integration":"gmail","operation":"message","id":"../profile"}), &cancel).unwrap_err().to_string();
        let reply = call(&api, json!({"token":token,"integration":"gmail","operation":"message","id":"../profile"}));
        assert_eq!(reply["error"], json!({"code":"read_failed","message":expected}));
    }

    #[test]
    fn reads_share_the_tools_read_cache_and_refresh_reads_again() {
        let fixture = fixture();
        let api = fixture.start(json!({"id":"main"})).unwrap();
        let token = fixture.token();
        // An entry stored by the integration_read tool for the same request and arguments.
        let args = json!({"integration":"gmail","operation":"message","id":"m1"});
        let revision = crate::ui_read_cache::connector_revision(&fixture.db, "main", &json!({"integration":"gmail"})).unwrap();
        let scope = crate::ui_persistence::scope(&fixture.db, TURN).unwrap();
        crate::ui_read_cache::Lookup::new(&fixture.db, &scope, "integration_read", &args, &revision)
            .store(&json!({"status":"ok","data":{"id":"m1","subject":"Interview"}}).to_string());
        let request = json!({"token":token,"integration":"gmail","operation":"message","id":"m1"});
        let reply = call(&api, request.clone());
        assert_eq!(reply["result"]["data"]["subject"], "Interview", "{reply}");
        assert_eq!(reply["result"]["cached"], true);
        // refresh reads through: Gmail is not connected here, so the live envelope comes back
        // and, being a blocked outcome, does not replace the entry.
        let mut refresh = request.clone();
        refresh["refresh"] = json!(true);
        let reply = call(&api, refresh);
        assert_eq!(reply["result"]["status"], "disconnected", "{reply}");
        assert!(reply["result"]["cached"].is_null());
        assert_eq!(call(&api, request)["result"]["cached"], true);
    }

    #[test]
    fn the_agents_tool_policy_applies_to_the_api() {
        let fixture = fixture();
        let api = fixture.start(json!({"id":"research","tool_policy":{"deny":["integration_read"]}})).unwrap();
        let reply = call(&api, json!({"token":fixture.token(),"integration":"gmail","operation":"status"}));
        assert_eq!(reply["error"]["code"], "tool_not_allowed");
    }

    #[test]
    fn a_sandboxed_shell_session_can_call_the_api() {
        use kageha_workspace::shell::{ShellPaths, ShellSession};
        if !kageha_workspace::shell::sandbox_available() {
            eprintln!("skipping: OS process sandbox unavailable");
            return;
        }
        let fixture = fixture();
        let _api = fixture.start(json!({"id":"main"})).unwrap();
        let workspace = fixture.workspace();
        let toolchains = fixture._directory.path().join("toolchains");
        let paths = ShellPaths::prepare(workspace.root(), &toolchains).unwrap();
        let mut shell = ShellSession::open(paths).unwrap();
        let output = shell.run(
            r#"test "$KAGEHA_API_SOCKET" = "$PWD/.kageha/api.sock" && kageha --json gmail status"#,
            "api-call",
            Duration::from_secs(30),
        ).unwrap();
        assert_eq!(output.exit_code, 0, "{output:?}");
        let result: Value = serde_json::from_str(output.stdout.trim()).expect("connector CLI must return JSON");
        assert_eq!(result["status"], "disconnected");

        let kg_ops = shell.run(
            r#"kg --json ops && kg --json --with-receipt ui toast "Wave 1 live" && kg --json receipt list"#,
            "kg-pipeline",
            Duration::from_secs(30),
        ).unwrap();
        assert_eq!(kg_ops.exit_code, 0, "{kg_ops:?}");
        let lines: Vec<Value> = kg_ops.stdout.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0]["operations"].as_array().unwrap().iter().any(|o| o["name"] == "ui.apply"));
        assert_eq!(lines[1]["result"]["ok"], true);
        assert_eq!(lines[1]["receipt"]["operation"], "ui.apply");
        assert_eq!(lines[1]["receipt"]["effect"], "ui");
        assert!(lines[2]["total"].as_u64().unwrap() >= 2);
    }

    #[test]
    fn kg_personal_os_operations_record_receipts_and_enforce_policy() {
        let fixture = fixture();
        let api = fixture.start(json!({"id":"main"})).unwrap();
        let token = fixture.token();

        let ops = call(&api, json!({"token":token,"kind":"op","op":"ops.list","arguments":{}}));
        assert_eq!(ops["ok"], true, "{ops}");
        assert!(ops["receipt"].is_null(), "meta ops.list should not record a receipt");
        assert!(ops["result"]["operations"].as_array().unwrap().iter().any(|o| o["name"] == "memory.search"));

        let artifacts = call(&api, json!({"token":token,"kind":"op","op":"artifact.list","arguments":{}}));
        assert_eq!(artifacts["ok"], true, "{artifacts}");
        assert_eq!(artifacts["receipt"]["operation"], "artifact.list");
        assert_eq!(artifacts["receipt"]["effect"], "read");
        let first_id = artifacts["receipt"]["id"].as_str().unwrap().to_owned();

        let put = call(&api, json!({"token":token,"kind":"op","op":"memory.put","arguments":{"id":"owner.tz","body":"America/Los_Angeles"}}));
        assert_eq!(put["ok"], true, "{put}");
        assert_eq!(put["receipt"]["operation"], "memory.put");
        assert_eq!(put["receipt"]["effect"], "write");

        let get = call(&api, json!({"token":token,"kind":"op","op":"memory.get","arguments":{"id":"owner.tz"}}));
        assert_eq!(get["ok"], true, "{get}");
        assert_eq!(get["result"]["value"]["body"], "America/Los_Angeles");

        let search = call(&api, json!({"token":token,"kind":"op","op":"memory.search","arguments":{"query":"Los_Angeles"}}));
        assert_eq!(search["ok"], true, "{search}");
        assert!(!search["result"]["value"].as_array().unwrap().is_empty());

        // Wave 5: compile 4 verified steps and execute them locally via skill.run --vars (zero LLM calls).
        let fast = call(&api, json!({"token":token,"kind":"op","op":"skill.compile","arguments":{"name":"fast-mem"}}));
        assert_eq!(fast["ok"], true, "{fast}");
        let ran = call(&api, json!({"token":token,"kind":"op","op":"skill.run","arguments":{"name":"fast-mem","vars":{"id":"owner.tz","body":"UTC","query":"UTC"}}}));
        assert_eq!(ran["result"]["ok"], true, "{ran}");
        assert_eq!(ran["result"]["steps_executed"], 4, "{ran}");
        let verified = call(&api, json!({"token":token,"kind":"op","op":"memory.get","arguments":{"id":"owner.tz"}}));
        assert_eq!(verified["result"]["value"]["body"], "UTC");

        let demo = fixture.workspace().root().join("outputs/demo.mp4");
        fs::create_dir_all(demo.parent().unwrap()).unwrap();
        fs::write(&demo, b"ftyp").unwrap();
        let ui = call(&api, json!({"token":token,"kind":"op","op":"ui.apply","arguments":{"action":"open","path":"outputs/demo.mp4","panel_size":"wide"}}));
        assert_eq!(ui["ok"], true, "{ui}");
        assert_eq!(ui["result"]["applied"]["action"], "open");
        assert_eq!(ui["receipt"]["effect"], "ui");

        let goals = call(&api, json!({"token":token,"kind":"op","op":"goal.list","arguments":{}}));
        assert_eq!(goals["ok"], true, "{goals}");

        // Wave 3: Durable Goals CAS lifecycle + Self-Decompiling Skills compile -> decompile -> CAS v2!
        let created = call(&api, json!({"token":token,"kind":"op","op":"goal.create","arguments":{"id":"g-wave3","title":"Ship Wave 3","checkpoint":{"next_action":"compile"}}}));
        assert_eq!(created["ok"], true, "{created}");
        assert_eq!(created["result"]["revision"], 1);
        let stale_update = call(&api, json!({"token":token,"kind":"op","op":"goal.update","arguments":{"id":"g-wave3","expected_revision":99,"checkpoint":{"step":2}}}));
        assert_eq!(stale_update["error"]["code"], "conflict");
        let updated = call(&api, json!({"token":token,"kind":"op","op":"goal.update","arguments":{"id":"g-wave3","expected_revision":1,"checkpoint":{"next_action":"resolve"}}}));
        assert_eq!(updated["ok"], true, "{updated}");
        assert_eq!(updated["result"]["revision"], 2);
        let resolved = call(&api, json!({"token":token,"kind":"op","op":"goal.resolve","arguments":{"id":"g-wave3","expected_revision":2}}));
        assert_eq!(resolved["ok"], true, "{resolved}");
        assert_eq!(resolved["result"]["state"], "resolved");

        let compiled = call(&api, json!({"token":token,"kind":"op","op":"skill.compile","arguments":{"name":"wave3-flow","title":"Wave 3 Flow"}}));
        assert_eq!(compiled["ok"], true, "{compiled}");
        assert_eq!(compiled["result"]["revision"], 1);
        assert!(compiled["result"]["step_count"].as_u64().unwrap() >= 3);
        let dry = call(&api, json!({"token":token,"kind":"op","op":"skill.run","arguments":{"name":"wave3-flow","dry_run":true}}));
        assert_eq!(dry["result"]["dry_run"], true, "{dry}");
        assert!(dry["result"]["steps"].as_array().unwrap().len() >= 3);
        let auto_decomp = call(&api, json!({"token":token,"kind":"op","op":"skill.run","arguments":{"name":"wave3-flow"}}));
        assert_eq!(auto_decomp["result"]["auto_decompiled"], true, "{auto_decomp}");
        assert_eq!(auto_decomp["result"]["decompilation"]["failed_revision"], 1, "{auto_decomp}");
        assert_eq!(auto_decomp["result"]["decompilation"]["degraded"], true, "{auto_decomp}");
        let decompiled = call(&api, json!({"token":token,"kind":"op","op":"skill.decompile","arguments":{"name":"wave3-flow","error":"UI selector changed","step":2}}));
        assert_eq!(decompiled["ok"], true, "{decompiled}");
        assert_eq!(decompiled["result"]["failed_revision"], 2);
        assert_eq!(decompiled["result"]["degraded"], true);
        assert!(decompiled["result"]["instructions"].as_str().unwrap().contains("kg memory"));

        let list = call(&api, json!({"token":token,"kind":"op","op":"receipt.list","arguments":{"limit":25}}));
        assert_eq!(list["ok"], true, "{list}");
        assert_eq!(list["result"]["total"], 17, "{list}");

        let shown = call(&api, json!({"token":token,"kind":"op","op":"receipt.show","arguments":{"id":first_id}}));
        assert_eq!(shown["ok"], true, "{shown}");
        assert_eq!(shown["result"]["operation"], "artifact.list");
        assert_eq!(shown["result"]["ok"], true);

        let unknown = call(&api, json!({"token":token,"kind":"op","op":"does.not.exist","arguments":{}}));
        assert_eq!(unknown["ok"], false);
        assert_eq!(unknown["error"]["code"], "unknown_operation");

        drop(api);
        // Specialist policy applies equally to kg operations.
        let denied_api = fixture.start(json!({"id":"research","tool_policy":{"deny":["memory_put"]}})).unwrap();
        let denied = call(&denied_api, json!({"token":fixture.token(),"kind":"op","op":"memory.put","arguments":{"id":"x","body":"blocked"}}));
        assert_eq!(denied["ok"], false);
        assert_eq!(denied["error"]["code"], "tool_not_allowed");
    }
}
