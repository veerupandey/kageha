#[cfg(not(unix))]
compile_error!("The isolated browser daemon currently supports Unix only");

mod browser;
mod cdp;
mod credentials;
mod http_api;
mod keyboard;
mod lean;
mod panel;
mod private_idle;
mod private_profile;
mod protocol;
mod research;
mod state;
mod watchdog;

use protocol::{limit, Reply, Request};
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;

async fn read_message(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> io::Result<Option<Vec<u8>>> {
    read_message_limit(reader, limit("message_bytes")).await
}

async fn read_message_limit(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    maximum: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut message = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if message.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated_message",
                ))
            };
        }
        let end = available.iter().position(|b| *b == b'\n');
        let size = end.map(|i| i + 1).unwrap_or(available.len());
        if message.len() + size > maximum {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "message_too_large",
            ));
        }
        message.extend_from_slice(&available[..size]);
        reader.consume(size);
        if end.is_some() {
            return Ok(Some(message));
        }
    }
}

fn constant_time_equal(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

type RequestKey = (String, String, String);

/// Request IDs seen recently. Duplicates are refused within the window; the
/// oldest ID is forgotten once the window is full, so long sessions keep working.
#[derive(Default)]
struct RecentRequests {
    set: HashSet<RequestKey>,
    order: VecDeque<RequestKey>,
}

impl RecentRequests {
    fn insert(&mut self, key: RequestKey) -> bool {
        if self.set.contains(&key) {
            return false;
        }
        while self.order.len() >= limit("remembered_requests") {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        self.set.insert(key.clone());
        self.order.push_back(key);
        true
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.order.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

struct Service {
    state: state::State,
    seen: Mutex<RecentRequests>,
    active_reads: Mutex<HashSet<(String, String, String)>>,
    shutdown: watch::Sender<bool>,
    browsers: Option<browser::Browsers>,
    canary_workspace: Option<String>,
}

struct ActiveRead<'a> {
    reads: &'a Mutex<HashSet<(String, String, String)>>,
    key: (String, String, String),
}

impl Drop for ActiveRead<'_> {
    fn drop(&mut self) {
        self.reads.lock().unwrap().remove(&self.key);
    }
}

impl Service {
    fn reply(&self, request: Option<&Request>) -> Reply {
        Reply::new(
            request,
            &self.state.instance_id,
            &self.state.application_id,
            &self.state.epoch,
        )
    }

    async fn handle(
        &self,
        request: &Request,
        authenticated: &mut Option<(String, String)>,
    ) -> (Reply, bool) {
        let reply = self.reply(Some(request));
        if let Err(code) = request.validate() {
            return (reply.reject(code), false);
        }
        if request.instance_id != self.state.instance_id
            || request.application_id != self.state.application_id
            || request.state_root != self.state.root.to_string_lossy()
        {
            return (reply.reject("instance_mismatch"), false);
        }
        if self
            .canary_workspace
            .as_ref()
            .is_some_and(|workspace| workspace != &request.workspace_id)
        {
            return (reply.reject("browser_workspace_mismatch"), false);
        }
        if request.method == "handshake" {
            if authenticated.is_some() {
                return (reply.reject("already_authenticated"), false);
            }
            let params = request.params.as_object().unwrap();
            if params.len() != 1
                || !constant_time_equal(
                    params.get("token").and_then(Value::as_str).unwrap_or(""),
                    &self.state.token,
                )
            {
                return (reply.reject("authentication_failed"), false);
            }
            if request.service_epoch.is_some() {
                return (reply.reject("invalid_request"), false);
            }
        } else {
            if authenticated.as_ref()
                != Some(&(request.client_id.clone(), request.workspace_id.clone()))
            {
                return (reply.reject("authentication_required"), false);
            }
            if request.service_epoch.as_deref() != Some(self.state.epoch.as_str()) {
                return (reply.reject("stale_service_epoch"), false);
            }
        }
        let _read = if request.method == "read_page" {
            let mut reads = self.active_reads.lock().unwrap();
            let key = (request.client_id.clone(), request.workspace_id.clone(), request.request_id.clone());
            if reads.contains(&key) {
                return (reply.reject("duplicate_request"), false);
            }
            if reads.len() >= limit("remembered_requests") {
                return (reply.reject("request_capacity_exceeded"), false);
            }
            reads.insert(key.clone());
            Some(ActiveRead { reads: &self.active_reads, key })
        } else {
            None
        };
        if !matches!(
            request.method.as_str(),
            "handshake"
                | "health"
                | "cancel"
                | "shutdown"
                | "browser_selection"
                | private_idle::CANDIDATES
                | private_idle::VIEW
                | "browser_adapters"
                | "list_tabs"
                | "list_user_tabs"
                | "preview_tab"
                | "capture_tab"
                | "headless_capture"
                | "read_page"
                | "credential_vault_status"
        ) {
            let mut seen = self.seen.lock().unwrap();
            let key = (
                request.client_id.clone(),
                request.workspace_id.clone(),
                request.request_id.clone(),
            );
            if !seen.insert(key) {
                return (reply.reject("duplicate_request"), false);
            }
        }
        match request.method.as_str() {
            "credential_vault_status" | "credential_vault_authorize" => {
                if request.params != json!({}) { return (reply.reject("invalid_params"), false); }
                // The host exposes authorization only through an authenticated,
                // user-initiated settings action. Agent and script clients may
                // never trigger a macOS Keychain prompt.
                if request.method == "credential_vault_authorize"
                    && (request.workspace_id != "settings" || request.client_id != "native-user-settings") {
                    return (reply.reject("credential_authorization_requires_user"), false);
                }
                let authorization = request.method == "credential_vault_authorize";
                let result = tokio::task::spawn_blocking(move || if authorization {
                    credentials::credential_vault_authorize()
                } else {
                    credentials::credential_vault_status()
                }).await;
                match result {
                    Ok(Ok(result)) => { let mut reply = reply; reply.result = result; (reply, false) }
                    Ok(Err(code)) => (reply.reject(code), false),
                    Err(_) => (reply.reject("credential_store_unavailable"), false),
                }
            }
            "handshake" => {
                *authenticated = Some((request.client_id.clone(), request.workspace_id.clone()));
                let mut reply = reply;
                let mut methods = vec!["handshake", "health", "cancel", "shutdown"];
                methods.extend_from_slice(&["credential_vault_status", "credential_vault_authorize"]);
                if let Some(browsers) = &self.browsers {
                    methods.extend_from_slice(browser::METHODS);
                    methods.extend_from_slice(browser::CONTROL_METHODS);
                    if browsers.private_session_retention() {
                        methods.extend_from_slice(private_idle::LOCAL_METHODS);
                    }
                }
                reply.result = json!({"state_root": self.state.root, "browser_execution": false,
                    "methods": methods, "limits": {
                        "message_bytes": limit("message_bytes"), "connections": limit("connections") }});
                if self.browsers.is_some() {
                    reply.result["action_backend"] = json!("standalone");
                }
                (reply, false)
            }
            "health" | "shutdown" => {
                if request.params != json!({}) {
                    return (reply.reject("invalid_params"), false);
                }
                let mut reply = reply;
                reply.result = json!({"ready": true, "browser_execution": false,
                    "research_http_transport": self.browsers.as_ref().and_then(browser::Browsers::research_http_transport),
                    "shutting_down": request.method == "shutdown"});
                (reply, request.method == "shutdown")
            }
            "cancel" => {
                if request.params.as_object().unwrap().len() != 1
                    || !request
                        .params
                        .get("request_id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| !id.is_empty() && id.len() <= limit("id_bytes"))
                {
                    return (reply.reject("invalid_params"), false);
                }
                (reply.reject("cancellation_target_unknown"), false)
            }
            "preview_tab" | "capture_tab" => {
                let Some(browsers) = &self.browsers else {
                    return (reply.reject("browser_driver_unavailable"), false);
                };
                match browsers.preview(request).await {
                    Ok((result, binary)) => {
                        let mut reply = reply;
                        reply.result = result;
                        reply.binary = binary;
                        (reply, false)
                    }
                    Err(code) => (reply.reject(code), false),
                }
            }
            "headless_capture" => {
                let Some(browsers) = &self.browsers else {
                    return (reply.reject("browser_driver_unavailable"), false);
                };
                match browsers.headless_capture(request).await {
                    Ok((result, binary)) => {
                        let mut reply = reply;
                        reply.result = result;
                        reply.binary = binary;
                        (reply, false)
                    }
                    Err(code) => (reply.reject(code), false),
                }
            }
            method
                if browser::METHODS.contains(&method)
                    || browser::CONTROL_METHODS.contains(&method)
                    || private_idle::LOCAL_METHODS.contains(&method) =>
            {
                let Some(browsers) = &self.browsers else {
                    return (reply.reject("browser_driver_unavailable"), false);
                };
                match browsers.dispatch(request).await {
                    Ok(result) => {
                        let mut reply = reply;
                        reply.result = result;
                        if matches!(request.method.as_str(), "panel_action" | "direct_exec" | "headless_exec") {
                            reply.execution_phase = "verified".into();
                        }
                        // Retained public text travels only to its host, which
                        // publishes a small window to the model. Other JSON
                        // replies and all requests retain the normal IPC cap.
                        let response_limit = if request.method == "read_page" && request.params["retain_text"] == true {
                            limit("frame_bytes")
                        } else { limit("message_bytes") };
                        let fits = |reply: &Reply| {
                            serde_json::to_vec(reply).is_ok_and(|bytes| bytes.len() < response_limit)
                        };
                        if fits(&reply) {
                            return (reply, false);
                        }
                        reply.result = json!({});
                        (reply.reject("observation_too_large"), false)
                    }
                    Err(code) => {
                        let mut reply = reply.reject(code);
                        if code == "action_outcome_uncertain" {
                            reply.execution_phase = "uncertain".into();
                        }
                        (reply, false)
                    }
                }
            }
            _ => (reply.reject("unsupported_method"), false),
        }
    }
}

async fn connection(
    stream: UnixStream,
    service: Arc<Service>,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    if stream.peer_cred()?.uid() != state::uid() {
        return Ok(());
    }
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut authenticated = None;
    for _ in 0..limit("requests_per_connection") {
        let read = tokio::select! {
            _ = stop.changed() => break,
            value = tokio::time::timeout(Duration::from_millis(limit("idle_ms") as u64), read_message(&mut reader)) => value,
        };
        let (reply, shutdown, close) = match read {
            Ok(Ok(Some(bytes))) => match serde_json::from_slice::<Request>(&bytes) {
                Ok(request) => {
                    let (reply, shutdown) = service.handle(&request, &mut authenticated).await;
                    (reply, shutdown, false)
                }
                Err(_) => (service.reply(None).reject("invalid_request"), false, true),
            },
            Ok(Ok(None)) => break,
            Ok(Err(error)) => (service.reply(None).reject(&error.to_string()), false, true),
            Err(_) => (
                service.reply(None).reject("connection_timeout"),
                false,
                true,
            ),
        };
        let mut bytes = serde_json::to_vec(&reply)?;
        bytes.push(b'\n');
        tokio::time::timeout(Duration::from_secs(1), async {
            write.write_all(&bytes).await?;
            write.write_all(&reply.binary).await
        })
        .await??;
        if shutdown {
            let _ = service.shutdown.send(true);
            break;
        }
        if close {
            break;
        }
    }
    Ok(())
}

async fn serve(
    state: state::State,
    chromium: Option<PathBuf>,
    standalone: bool,
    adapters: browser::Adapters,
    canary_workspace: Option<String>,
    initial_profile: &str,
    http_config: Option<http_api::Config>,
    persist_private: bool,
) -> io::Result<()> {
    let managed = canary_workspace
        .as_ref()
        .map(|_| {
            state::managed_profile(&state.root, initial_profile)
                .map(|profile| (state.epoch.clone(), profile))
        })
        .transpose()?;
    let listener = UnixListener::bind(&state.socket)?;
    state.publish()?;
    {
        let root = state.root.clone();
        // Scanning the state root touches many files; keep it off the request path.
        tokio::task::spawn_blocking(move || {
            let Some(processes) = state::running_commands() else {
                return;
            };
            let removed = state::sweep_stale_profiles(&root, &processes, std::time::SystemTime::now());
            if removed > 0 {
                eprintln!("removed {removed} stale browser profile director{}", if removed == 1 { "y" } else { "ies" });
            }
        });
    }
    let (shutdown, mut stop) = watch::channel(false);
    let service = Arc::new(Service {
        browsers: (chromium.is_some() || standalone).then(|| {
            browser::Browsers::new(
                chromium,
                state.root.clone(),
                adapters,
                managed,
                persist_private.then(|| state.epoch.clone()),
                standalone.then(|| state.epoch.clone()),
            )
        }),
        state,
        seen: Mutex::new(RecentRequests::default()),
        active_reads: Mutex::new(HashSet::new()),
        shutdown,
        canary_workspace,
    });
    let permits = Arc::new(Semaphore::new(limit("connections")));
    let mut tasks = JoinSet::new();
    if let Some(config) = http_config {
        let (http_listener, router) = http_api::bind(config, service.clone()).await?;
        let mut http_stop = stop.clone();
        tasks.spawn(async move {
            if let Err(error) = axum::serve(http_listener, router)
                .with_graceful_shutdown(async move {
                    let _ = http_stop.changed().await;
                })
                .await
            {
                eprintln!("kageha-browser HTTP: {error}");
            }
        });
    }
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let result = loop {
        tokio::select! {
            _ = stop.changed() => break Ok(()),
            _ = terminate.recv() => break Ok(()),
            _ = tokio::signal::ctrl_c() => break Ok(()),
            Some(_) = tasks.join_next(), if !tasks.is_empty() => (),
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        if let Ok(permit) = permits.clone().try_acquire_owned() {
                            let service = service.clone();
                            let stop = stop.clone();
                            tasks.spawn(async move { let _permit = permit; let _ = connection(stream, service, stop).await; });
                        }
                        // A saturated instance drops new clients immediately;
                        // it does not create an unbounded queue of sockets.
                    }
                    Err(error) => break Err(error),
                }
            }
        }
    };
    let _ = service.shutdown.send(true);
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    if let Some(browsers) = &service.browsers {
        browsers.shutdown().await;
    }
    drop(listener);
    result
}

fn main() {
    run();
}

#[tokio::main]
async fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, executable, root] = args.as_slice() {
        if mode == "--keep-private-chromium" {
            let result = private_profile::keep(std::path::Path::new(executable), std::path::Path::new(root)).await;
            std::process::exit(if result.is_ok() { 0 } else { 1 });
        }
        if mode == "--watch-owned-chromium" {
            let result =
                watchdog::watch(std::path::Path::new(executable), std::path::Path::new(root)).await;
            // Tokio stdin is backed by a blocking read. All owned resources
            // have been dropped by watch before this worker exits.
            std::process::exit(if result.is_ok() { 0 } else { 1 });
        }
    }
    if args == ["--schema"] {
        println!("{}", protocol::SCHEMA);
        return;
    }
    if args == ["--help"] {
        println!("kageha-browser --state-dir ABSOLUTE_PRIVATE_DIR --instance-id ID --application-id ID [--chromium ABSOLUTE_EXECUTABLE] [--curl ABSOLUTE_EXECUTABLE] [--standalone on | --fixture-actions on | --application-bridge on]\nStandalone private profile retention: --persist-private on\nStandalone HTTP: --http-listen IP:PORT --http-token-file ABSOLUTE_PRIVATE_FILE\nUse --canary-workspace ID with application mode to restrict the daemon to one workspace and private Chromium. --schema prints the contract.");
        return;
    }
    let mut root = None;
    let mut instance = None;
    let mut application = None;
    let mut chromium = None;
    let mut curl = None;
    let mut fixture_actions = None;
    let mut application_bridge = None;
    let mut standalone = None;
    let mut persist_private = None;
    let mut canary_workspace = None;
    let mut initial_profile = None;
    let mut http_listen = None;
    let mut http_token_file = None;
    let mut decision_config = None;
    for pair in args.chunks(2) {
        if pair.len() != 2 {
            eprintln!("expected explicit state, instance and application flags");
            std::process::exit(2);
        }
        let slot = match pair[0].as_str() {
            "--state-dir" => &mut root,
            "--instance-id" => &mut instance,
            "--application-id" => &mut application,
            "--chromium" => &mut chromium,
            "--curl" => &mut curl,
            "--fixture-actions" => &mut fixture_actions,
            "--application-bridge" => &mut application_bridge,
            "--standalone" => &mut standalone,
            "--persist-private" => &mut persist_private,
            "--canary-workspace" => &mut canary_workspace,
            "--initial-profile" => &mut initial_profile,
            "--http-listen" => &mut http_listen,
            "--http-token-file" => &mut http_token_file,
            "--decision-config" => &mut decision_config,
            _ => {
                eprintln!("unsupported argument");
                std::process::exit(2);
            }
        };
        if slot.replace(pair[1].clone()).is_some() {
            eprintln!("duplicate argument");
            std::process::exit(2);
        }
    }
    let chromium = chromium.map(PathBuf::from);
    let curl = curl.map(PathBuf::from);
    for (flag, path) in [
        ("--chromium", &chromium),
        ("--curl", &curl),
    ] {
        if path
            .as_ref()
            .is_some_and(|path| !path.is_absolute() || !path.is_file())
        {
            eprintln!("{flag} requires an absolute executable path");
            std::process::exit(2);
        }
    }
    let adapters = browser::Adapters { curl };
    let is_standalone = standalone.as_deref() == Some("on");
    let _ = (&fixture_actions, &application_bridge, &decision_config);
    let persist_private = match persist_private.as_deref() {
        None => false,
        Some("on") if is_standalone && chromium.is_some() => true,
        _ => {
            eprintln!("--persist-private on requires standalone mode and a Chromium executable");
            std::process::exit(2);
        }
    };
    if canary_workspace.as_ref().is_some_and(|workspace| {
        workspace.is_empty()
            || workspace.len() > limit("id_bytes")
            || workspace.chars().any(char::is_control)
    }) {
        eprintln!("invalid --canary-workspace");
        std::process::exit(2);
    }
    if initial_profile.as_deref().is_some_and(|profile| {
        canary_workspace.is_none() || !matches!(profile, "private" | "chrome" | "comet")
    }) {
        eprintln!("--initial-profile requires --canary-workspace and private, chrome, or comet");
        std::process::exit(2);
    }
    let http_config = match (http_listen.as_deref(), http_token_file.as_deref()) {
        (None, None) => None,
        (Some(address), Some(file)) if is_standalone && canary_workspace.is_none() => {
            match http_api::Config::load(address, std::path::Path::new(file)) {
                Ok(config) => Some(config),
                Err(error) => {
                    eprintln!("kageha-browser HTTP: {error}");
                    std::process::exit(2);
                }
            }
        }
        _ => {
            eprintln!("HTTP requires --standalone on, --http-listen and --http-token-file");
            std::process::exit(2);
        }
    };
    let result = match (root, instance, application) {
        (Some(root), Some(instance), Some(application)) => {
            match state::State::open(&PathBuf::from(root), instance, application) {
                Ok(state) => {
                    let backend = if canary_workspace.is_some() {
                        Some("private-canary")
                    } else if is_standalone {
                        Some("standalone")
                    } else {
                        None
                    };
                    if let Some(backend) = backend {
                        if let Err(error) = state.claim_action_backend(backend) {
                            eprintln!("kageha-browser: {error}");
                            std::process::exit(1);
                        }
                    }
                    serve(
                        state,
                        chromium,
                        is_standalone,
                        adapters,
                        canary_workspace,
                        initial_profile.as_deref().unwrap_or("private"),
                        http_config,
                        persist_private,
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "explicit --state-dir, --instance-id and --application-id are required",
        )),
    };
    if let Err(error) = result {
        eprintln!("kageha-browser: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn credential_authorization_requires_the_settings_user_client() {
        let root = PathBuf::from("/tmp").join(format!("kbr-auth-{}", uuid::Uuid::new_v4().simple()));
        let state = state::State::open(&root, "auth-test".into(), "test-app".into()).unwrap();
        let (shutdown, _) = watch::channel(false);
        let service = Service { state, seen: Mutex::new(RecentRequests::default()), active_reads: Mutex::new(HashSet::new()), shutdown,
            browsers: None, canary_workspace: None };
        let fixtures: Value = serde_json::from_str(include_str!("../protocol/fixtures.json")).unwrap();
        let mut request: Request = serde_json::from_value(fixtures["Request"][0].clone()).unwrap();
        request.instance_id = service.state.instance_id.clone();
        request.application_id = service.state.application_id.clone();
        request.state_root = service.state.root.to_string_lossy().to_string();
        request.deadline_ms = protocol::now_ms() + 10000;
        request.client_id = "native-agent-chat".into();
        request.workspace_id = "chat".into();
        request.params = json!({"token": service.state.token});
        let mut authenticated = None;
        assert_eq!(service.handle(&request, &mut authenticated).await.0.status, "ok");
        request.method = "credential_vault_authorize".into();
        request.request_id = "authorize".into();
        request.service_epoch = Some(service.state.epoch.clone());
        request.params = json!({});
        let response = service.handle(&request, &mut authenticated).await.0;
        assert_eq!(response.error.unwrap()["code"], "credential_authorization_requires_user");
        drop(service);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn polling_and_recovery_remain_available_when_mutation_capacity_is_full() {
        let root = PathBuf::from("/tmp").join(format!("kbr-{}", uuid::Uuid::new_v4().simple()));
        let state = state::State::open(&root, "quota-test".into(), "test-app".into()).unwrap();
        let (shutdown, _) = watch::channel(false);
        let service = Service {
            state,
            seen: Mutex::new(RecentRequests::default()),
            active_reads: Mutex::new(HashSet::new()),
            shutdown,
            browsers: None,
            canary_workspace: None,
        };
        let fixtures: Value =
            serde_json::from_str(include_str!("../protocol/fixtures.json")).unwrap();
        let mut request: Request = serde_json::from_value(fixtures["Request"][0].clone()).unwrap();
        request.instance_id = service.state.instance_id.clone();
        request.application_id = service.state.application_id.clone();
        request.state_root = service.state.root.to_string_lossy().to_string();
        request.deadline_ms = protocol::now_ms() + 10000;
        request.request_id = "handshake".into();
        request.params = json!({"token": service.state.token});
        let mut authenticated = None;
        assert_eq!(
            service.handle(&request, &mut authenticated).await.0.status,
            "ok"
        );
        request.method = "health".into();
        request.params = json!({});
        request.service_epoch = Some(service.state.epoch.clone());
        for index in 0..limit("remembered_requests") + 1 {
            request.request_id = format!("request-{index}");
            assert_eq!(
                service.handle(&request, &mut authenticated).await.0.status,
                "ok"
            );
        }
        assert!(service.seen.lock().unwrap().is_empty());
        {
            let mut seen = service.seen.lock().unwrap();
            for index in 0..limit("remembered_requests") {
                seen.insert((
                    request.client_id.clone(),
                    request.workspace_id.clone(),
                    format!("mutation-{index}"),
                ));
            }
        }
        request.request_id = "healthy-at-capacity".into();
        assert_eq!(
            service.handle(&request, &mut authenticated).await.0.status,
            "ok"
        );
        request.method = "read_page".into();
        for index in 0..limit("remembered_requests") + 1 {
            request.request_id = format!("read-{index}");
            let (reply, _) = service.handle(&request, &mut authenticated).await;
            assert_eq!(reply.error.unwrap()["code"], "browser_driver_unavailable");
        }
        assert!(service.active_reads.lock().unwrap().is_empty());
        request.method = "open_tab".into();
        request.request_id = "mutation-0".into();
        assert_eq!(
            service
                .handle(&request, &mut authenticated)
                .await
                .0
                .error
                .unwrap()["code"],
            "duplicate_request"
        );
        request.request_id = "over-capacity".into();
        let (reply, shutdown) = service.handle(&request, &mut authenticated).await;
        assert_ne!(reply.error.unwrap()["code"], "request_capacity_exceeded");
        assert!(!shutdown);
        assert_eq!(
            service.seen.lock().unwrap().len(),
            limit("remembered_requests")
        );
        request.request_id = "mutation-0".into();
        assert_ne!(
            service.handle(&request, &mut authenticated).await.0.error.unwrap()["code"],
            "duplicate_request",
            "the oldest request ID is forgotten once the window is full"
        );
        request.request_id = "over-capacity".into();
        assert_eq!(
            service.handle(&request, &mut authenticated).await.0.error.unwrap()["code"],
            "duplicate_request"
        );
        request.method = "cancel".into();
        request.params = json!({"request_id": "unknown-action"});
        assert_eq!(
            service
                .handle(&request, &mut authenticated)
                .await
                .0
                .error
                .unwrap()["code"],
            "cancellation_target_unknown"
        );
        request.method = "shutdown".into();
        request.params = json!({});
        let (reply, shutdown) = service.handle(&request, &mut authenticated).await;
        assert_eq!(reply.status, "ok");
        assert!(shutdown);
        drop(service);
        std::fs::remove_dir_all(root).unwrap();
    }
}
