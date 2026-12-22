//! Synchronous, framework-independent protocol-2 child-process client.
//!
//! The client owns exactly one explicit executable and serializes calls through
//! `&mut self`. It never reconnects or replays a request. Unix pipe I/O has
//! a bounded request deadline; timeout closes the owned connection. Inspect
//! the durable receipt before any new input after an uncertain result.
//! A transport error once writing starts conservatively means outcome unknown.
use serde_json::{json, Value};
use std::{
    fmt,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

const FRAME_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub enum ClientError {
    InvalidArgument(&'static str),
    Start(io::Error),
    Closed,
    NotDispatched(&'static str),
    OutcomeUnknown(&'static str),
    IncompatibleProtocol,
    /// A valid outer transport error, preserved without flattening its code.
    Server(Value),
}
impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(message) | Self::NotDispatched(message) => f.write_str(message),
            Self::Start(error) => write!(f, "computer helper could not start: {error}"),
            Self::Closed => f.write_str("computer helper is closed; no request was sent"),
            Self::OutcomeUnknown(message) => write!(
                f,
                "{message}; recover the receipt before considering further input; do not replay"
            ),
            Self::IncompatibleProtocol => {
                f.write_str("computer helper did not advertise protocol 2")
            }
            Self::Server(error) => {
                let code = error["code"].as_str().unwrap_or("unknown");
                match error["message"].as_str().filter(|m| !m.is_empty()) {
                    Some(message) => {
                        write!(f, "computer helper transport error ({code}): {message}")
                    }
                    None => write!(f, "computer helper transport error: {code}"),
                }
            }
        }
    }
}
impl std::error::Error for ClientError {}

/// Host configuration, never a model-controlled protocol field.
#[derive(Clone, Copy, Debug)]
pub struct ClientOptions {
    pub allow_input: bool,
    /// Set only for an explicit operator return-control gesture.
    pub resume_control: bool,
    pub request_timeout: Duration,
}
impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            allow_input: false,
            resume_control: false,
            request_timeout: Duration::from_secs(10),
        }
    }
}
enum Transport {
    Child {
        child: Child,
        input: ChildStdin,
        output: BufReader<ChildStdout>,
    },
    #[cfg(unix)]
    Socket {
        writer: std::os::unix::net::UnixStream,
        reader: BufReader<std::os::unix::net::UnixStream>,
    },
}

pub struct ComputerClient {
    transport: Option<Transport>,
    shared: bool,
    allow_input: bool,
    next_id: u64,
    workspace_id: String,
    client_id: String,
    epoch: String,
    info: Value,
    request_timeout: Duration,
}

#[cfg(unix)]
fn is_private_owned(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    meta.uid() == unsafe { libc::geteuid() } && meta.permissions().mode() & 0o077 == 0
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
pub struct LivePoll {
    pub generation: u64,
    pub stopped: bool,
    pub elapsed_ms: f64,
    pub yielding: bool,
    pub quiet_ms: f64,
}

#[cfg(unix)]
pub struct InputMonitor(std::io::BufReader<std::os::unix::net::UnixStream>);
#[cfg(unix)]
impl InputMonitor {
    pub fn connect(journal: &Path) -> io::Result<Self> {
        let path = ComputerClient::shared_socket_path(journal).map_err(io::Error::other)?;
        if !is_private_owned(&std::fs::symlink_metadata(&path)?) { return Err(io::Error::other("Unsafe monitor socket")); }
        let socket = std::os::unix::net::UnixStream::connect(path)?;
        socket.set_read_timeout(Some(Duration::from_millis(250)))?;
        socket.set_write_timeout(Some(Duration::from_millis(250)))?;
        Ok(Self(std::io::BufReader::new(socket)))
    }
    pub fn live_poll(&mut self, working: bool, interrupt: bool) -> io::Result<LivePoll> {
        writeln!(self.0.get_mut(), "{}", json!({"method":"input_generation","working":working,"interrupt":interrupt}))?;
        let reply: Value = serde_json::from_slice(&read_frame(&mut self.0)?)?;
        if let Some(generation) = reply.as_u64() {
            return Ok(LivePoll { generation, stopped: false, elapsed_ms: 0.0, yielding: false, quiet_ms: 0.0 });
        }
        if let Some(arr) = reply.as_array() {
            if arr.len() >= 3 {
                let generation = arr[0].as_u64().ok_or_else(|| io::Error::other("Invalid generation"))?;
                let stopped = arr[1].as_bool().unwrap_or(false);
                let elapsed_ms = arr[2].as_f64().unwrap_or(0.0);
                let yielding = arr.get(3).and_then(Value::as_bool).unwrap_or(false);
                let quiet_ms = arr.get(4).and_then(Value::as_f64).unwrap_or(0.0);
                return Ok(LivePoll { generation, stopped, elapsed_ms, yielding, quiet_ms });
            }
        }
        Err(io::Error::other("Invalid live_poll reply"))
    }
    pub fn generation(&mut self, interrupt: bool) -> io::Result<u64> {
        writeln!(self.0.get_mut(), "{}", json!({"method":"input_generation","interrupt":interrupt}))?;
        serde_json::from_slice(&read_frame(&mut self.0)?).map_err(io::Error::other)
    }
}

impl ComputerClient {
    pub fn overlay_draw(&mut self, args: Value, id: &str) -> Result<Value, ClientError> {
        self.call("overlay_draw", args, id)
    }
    pub fn overlay_clear(&mut self, id: &str) -> Result<Value, ClientError> {
        self.call("overlay_clear", json!({}), id)
    }
    pub fn overlay_actions(&mut self, id: &str) -> Result<Value, ClientError> {
        self.call("overlay_actions", json!({}), id)
    }

    /// Start an explicit executable, never a PATH lookup or shell command.
    /// The journal must belong to this desktop controller; distinct untrusted
    /// tenants need distinct OS sessions, not merely different scope strings.
    pub fn launch(
        binary: &Path,
        journal: &Path,
        workspace_id: &str,
        client_id: &str,
    ) -> Result<Self, ClientError> {
        Self::launch_with_options(binary, journal, workspace_id, client_id, ClientOptions::default())
    }

    /// Host-only opt-in for a desktop whose input authority has already been
    /// granted. Never expose this constructor as a model-controlled operation.
    /// This does not grant macOS Accessibility or Screen Recording permission.
    pub fn launch_with_input(
        binary: &Path,
        journal: &Path,
        workspace_id: &str,
        client_id: &str,
    ) -> Result<Self, ClientError> {
        let options = ClientOptions { allow_input: true, ..Default::default() };
        Self::launch_with_options(binary, journal, workspace_id, client_id, options)
    }

    fn validate_args(
        binary: &Path,
        journal: &Path,
        workspace_id: &str,
        client_id: &str,
        options: ClientOptions,
    ) -> Result<(), ClientError> {
        if options.request_timeout.is_zero() || options.request_timeout > Duration::from_secs(120) {
            return Err(ClientError::InvalidArgument(
                "request timeout must be greater than zero and at most 120 seconds",
            ));
        }
        if !binary.is_absolute() || !binary.is_file() {
            return Err(ClientError::InvalidArgument(
                "an existing absolute helper executable is required",
            ));
        }
        if !journal.is_absolute() || journal.file_name().is_none() {
            return Err(ClientError::InvalidArgument(
                "an absolute journal file path is required",
            ));
        }
        if !valid_identifier(workspace_id) || !valid_identifier(client_id) {
            return Err(ClientError::InvalidArgument(
                "workspace and client identifiers must be 1..128 safe ASCII bytes",
            ));
        }
        #[cfg(unix)]
        {
            let metadata = std::fs::symlink_metadata(journal.parent().unwrap()).map_err(ClientError::Start)?;
            if !metadata.is_dir() || !is_private_owned(&metadata) {
                return Err(ClientError::InvalidArgument("journal parent must be an owned private directory"));
            }
        }
        Ok(())
    }

    fn handshake(transport: Transport, workspace_id: &str, client_id: &str, options: ClientOptions) -> Result<Self, ClientError> {
        #[cfg(unix)]
        let shared = matches!(&transport, Transport::Socket { .. });
        #[cfg(not(unix))]
        let shared = false;
        let mut client = Self {
            transport: Some(transport), shared, allow_input: options.allow_input, next_id: 1,
            workspace_id: workspace_id.into(), client_id: client_id.into(),
            epoch: String::new(), info: Value::Null, request_timeout: options.request_timeout,
        };
        client.refresh_info(shared && options.resume_control)?;
        Ok(client)
    }

    /// Host-only operator gesture. Keep the shared socket and its owner identity alive.
    pub fn resume_control(&mut self) -> Result<(), ClientError> {
        if !self.shared { return Err(ClientError::InvalidArgument("Resume requires a shared helper")); }
        self.refresh_info(true)
    }

    fn refresh_info(&mut self, resume_control: bool) -> Result<(), ClientError> {
        let info = self
            .exchange_with_host(
                json!({"protocol":2,"workspace_id":self.workspace_id,"client_id":self.client_id,
                "request_id":"connect","operation":"info","args":{}}),
                resume_control,
            )
            .map_err(|error| match error {
                // No desktop action can be in flight during the initial info handshake.
                ClientError::OutcomeUnknown(message) => {
                    ClientError::Start(io::Error::other(message))
                }
                other => other,
            })?;
        if info["status"] != "ok"
            || info["protocol"] != 2
            || info["service_epoch"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .is_none()
            || !info["operations"].is_array()
        {
            return Err(ClientError::IncompatibleProtocol);
        }
        self.epoch = info["service_epoch"].as_str().unwrap().to_owned();
        self.info = info;
        Ok(())
    }

    #[cfg(unix)]
    pub fn shared_socket_path(journal: &Path) -> Result<std::path::PathBuf, ClientError> {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::DirBuilderExt;
        let file_name = journal.file_name().ok_or(ClientError::InvalidArgument("journal file name required"))?.to_string_lossy();
        let sibling = journal.with_file_name(format!("{file_name}.sock"));
        if sibling.as_os_str().len() <= 92 { return Ok(sibling); }
        let dir = Path::new("/tmp").join(format!("kg-comp-{}", unsafe { libc::geteuid() }));
        if let Err(err) = std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            if err.kind() != io::ErrorKind::AlreadyExists { return Err(ClientError::Start(err)); }
        }
        let meta = std::fs::symlink_metadata(&dir).map_err(ClientError::Start)?;
        if !meta.is_dir() || !is_private_owned(&meta) {
            return Err(ClientError::InvalidArgument("shared computer socket directory must be owned and private"));
        }
        let digest = format!("{:x}", Sha256::digest(journal.to_string_lossy().as_bytes()));
        Ok(dir.join(format!("{}.sock", &digest[..16])))
    }

    /// Connect to a shared per-journal `kageha-computer` daemon, spawning it on demand.
    /// Falls back to owned child launch for older helpers without `--shared-socket`.
    pub fn connect_or_launch_shared(
        binary: &Path,
        journal: &Path,
        workspace_id: &str,
        client_id: &str,
        options: ClientOptions,
    ) -> Result<Self, ClientError> {
        Self::validate_args(binary, journal, workspace_id, client_id, options)?;
        #[cfg(not(unix))]
        return Self::launch_with_options(binary, journal, workspace_id, client_id, options);
        #[cfg(unix)]
        {
            use fs2::FileExt;
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let file_name = journal.file_name().ok_or(ClientError::InvalidArgument("journal file name required"))?.to_string_lossy();
            let socket_path = Self::shared_socket_path(journal)?;
            if let Some(client) = Self::try_connect_shared(&socket_path, workspace_id, client_id, options)? {
                return Ok(client);
            }
            let lock_file = std::fs::OpenOptions::new()
                .read(true).write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW)
                .open(journal.with_file_name(format!("{file_name}.daemon.lock")))
                .map_err(ClientError::Start)?;
            let lock_meta = lock_file.metadata().map_err(ClientError::Start)?;
            if !lock_meta.is_file() || !is_private_owned(&lock_meta) || lock_meta.nlink() != 1 {
                return Err(ClientError::InvalidArgument("daemon startup lock must be an owned private regular file"));
            }
            lock_file.lock_exclusive().map_err(ClientError::Start)?;
            if let Some(client) = Self::try_connect_shared(&socket_path, workspace_id, client_id, options)? {
                return Ok(client);
            }
            let startup_err_path = std::path::PathBuf::from(format!("{}.startup-error", socket_path.to_string_lossy()));
            let _ = std::fs::remove_file(&startup_err_path);
            let mut command = Command::new(binary);
            command.arg("control").arg("--journal").arg(journal).arg("--allow-input").arg("--shared-socket").arg(&socket_path);
            if options.resume_control { command.arg("--resume-control"); }
            let mut spawned = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn().map_err(ClientError::Start)?;
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if let Some(client) = Self::try_connect_shared(&socket_path, workspace_id, client_id, options)? {
                    return Ok(client);
                }
                if let Ok(msg) = std::fs::read_to_string(&startup_err_path) {
                    let _ = std::fs::remove_file(&startup_err_path);
                    if !msg.trim().is_empty() {
                        return Err(ClientError::Server(json!({"code": "startup_failed", "message": msg.trim()})));
                    }
                }
                if spawned.try_wait().ok().flatten().is_some_and(|s| !s.success()) {
                    drop(lock_file);
                    return Self::launch_with_options(binary, journal, workspace_id, client_id, options);
                }
                if Instant::now() >= deadline {
                    return Err(ClientError::Start(io::Error::new(io::ErrorKind::TimedOut, "shared computer daemon did not accept connections in time")));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    #[cfg(unix)]
    fn try_connect_shared(
        socket_path: &Path,
        workspace_id: &str,
        client_id: &str,
        options: ClientOptions,
    ) -> Result<Option<Self>, ClientError> {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        let meta = match std::fs::symlink_metadata(socket_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(ClientError::Start(err)),
        };
        if !is_private_owned(&meta) {
            return Err(ClientError::InvalidArgument("shared computer socket must be owned and private"));
        }
        let writer = match UnixStream::connect(socket_path) {
            Ok(stream) => stream,
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset) => return Ok(None),
            Err(err) => return Err(ClientError::Start(err)),
        };
        let reader_stream = writer.try_clone().map_err(ClientError::Start)?;
        nonblocking(writer.as_raw_fd()).map_err(ClientError::Start)?;
        nonblocking(reader_stream.as_raw_fd()).map_err(ClientError::Start)?;
        let socket = Transport::Socket { writer, reader: BufReader::new(reader_stream) };
        Self::handshake(socket, workspace_id, client_id, options).map(Some)
    }

    pub fn launch_with_options(
        binary: &Path,
        journal: &Path,
        workspace_id: &str,
        client_id: &str,
        options: ClientOptions,
    ) -> Result<Self, ClientError> {
        Self::validate_args(binary, journal, workspace_id, client_id, options)?;
        let mut command = Command::new(binary);
        command.arg("control").arg("--journal").arg(journal);
        if options.resume_control {
            command.arg("--resume-control");
        }
        if options.allow_input {
            command.arg("--allow-input");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(ClientError::Start)?;
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            for fd in [input.as_raw_fd(), output.get_ref().as_raw_fd()] {
                nonblocking(fd).map_err(ClientError::Start)?;
            }
        }
        Self::handshake(Transport::Child { child, input, output }, workspace_id, client_id, options)
    }

    pub fn is_closed(&self) -> bool {
        self.transport.is_none()
    }
    /// Whether the helper process has exited, without sending a request. An exited helper
    /// is closed, so [`ComputerClient::is_closed`] is true afterwards.
    pub fn exited(&mut self) -> bool {
        let gone = match self.transport.as_mut() {
            None => return true,
            Some(Transport::Child { child, .. }) => !matches!(child.try_wait(), Ok(None)),
            #[cfg(unix)]
            Some(Transport::Socket { reader, .. }) => {
                use std::os::fd::AsRawFd;
                let fd = reader.get_ref().as_raw_fd();
                let mut item = libc::pollfd {
                    fd,
                    events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
                    revents: 0,
                };
                let polled = unsafe { libc::poll(&mut item, 1, 0) };
                if polled > 0 && (item.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    true
                } else if polled > 0 && (item.revents & libc::POLLIN) != 0 && reader.buffer().is_empty() {
                    let mut byte = [0u8; 1];
                    let n = unsafe {
                        libc::recv(
                            fd,
                            byte.as_mut_ptr() as *mut libc::c_void,
                            1,
                            libc::MSG_PEEK | libc::MSG_DONTWAIT,
                        )
                    };
                    n == 0
                } else {
                    false
                }
            }
        };
        if gone {
            self.close();
        }
        gone
    }

    pub fn service_epoch(&self) -> &str {
        &self.epoch
    }
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Send once using fixed scope and the epoch pinned by launch. The caller
    /// owns the durable request ID; use receipt lookup after an uncertain result.
    /// Native operation errors remain structured values, not transport errors.
    pub fn call(
        &mut self,
        operation: &str,
        args: Value,
        request_id: &str,
    ) -> Result<Value, ClientError> {
        if !valid_identifier(request_id) || !args.is_object() {
            return Err(ClientError::InvalidArgument(
                "a safe request identifier and object args are required",
            ));
        }
        if operation == "info" {
            return Err(ClientError::InvalidArgument(
                "info is pinned at launch; construct a new client to reconnect",
            ));
        }
        if !self.info["operations"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(operation)))
        {
            return Err(ClientError::InvalidArgument(
                "operation is not advertised by this helper",
            ));
        }
        self.exchange(
            json!({"protocol":2,"workspace_id":self.workspace_id,"client_id":self.client_id,
            "request_id":request_id,"service_epoch":self.epoch,"operation":operation,"args":args}),
        )
    }

    fn exchange(&mut self, request: Value) -> Result<Value, ClientError> {
        self.exchange_with_host(request, false)
    }

    fn exchange_with_host(
        &mut self,
        request: Value,
        resume_control: bool,
    ) -> Result<Value, ClientError> {
        if self.transport.is_none() {
            return Err(ClientError::Closed);
        }
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(ClientError::NotDispatched(
                "transport request IDs exhausted",
            ))?;
        let mut envelope = json!({"id":id,"method":"control","args":request});
        if self.shared {
            envelope["allow_input"] = json!(self.allow_input);
            if resume_control {
                envelope["resume_control"] = json!(true);
            }
        }
        let mut frame = serde_json::to_vec(&envelope)
            .map_err(|_| ClientError::NotDispatched("request could not be encoded"))?;
        frame.push(b'\n');
        if frame.len() > FRAME_LIMIT {
            return Err(ClientError::NotDispatched("request exceeds 8 MiB"));
        }
        // Once write_all starts, even an error may follow a partial/full write.
        let deadline = Instant::now() + self.request_timeout;
        let write = match self.transport.as_mut().unwrap() {
            Transport::Child { input, .. } => write_frame(input, &frame, deadline),
            #[cfg(unix)]
            Transport::Socket { writer, .. } => write_frame(writer, &frame, deadline),
        };
        if write.is_err() {
            self.close();
            return Err(ClientError::OutcomeUnknown(
                "helper transport failed or its deadline expired while sending a request",
            ));
        }
        let reply = match self.transport.as_mut().unwrap() {
            Transport::Child { output, .. } => read_frame_deadline(output, deadline),
            #[cfg(unix)]
            Transport::Socket { reader, .. } => read_frame_deadline(reader, deadline),
        }
        .and_then(|bytes| {
            serde_json::from_slice::<Value>(&bytes)
                .map_err(|_| io::Error::other("invalid JSON response"))
        });
        let reply = match reply {
            Ok(value) => value,
            Err(error) => {
                self.close();
                let message = match error.kind() {
                    io::ErrorKind::TimedOut => {
                        "helper returned no complete valid response before its deadline"
                    }
                    io::ErrorKind::UnexpectedEof => {
                        "helper closed its connection before returning a response"
                    }
                    _ => "helper returned an invalid or incomplete response",
                };
                return Err(ClientError::OutcomeUnknown(message));
            }
        };
        let has_result = reply.get("result").is_some();
        let has_error = reply.get("error").is_some();
        if !reply.is_object()
            || reply["id"].as_u64() != Some(id)
            || has_result == has_error
            || (has_result && !reply["result"].is_object())
            || (has_error && !reply["error"].is_object())
            || reply
                .as_object()
                .unwrap()
                .keys()
                .any(|key| !["id", "result", "error"].contains(&key.as_str()))
        {
            self.close();
            return Err(ClientError::OutcomeUnknown(
                "helper response identity or envelope is invalid",
            ));
        }
        if has_error {
            return Err(ClientError::Server(reply["error"].clone()));
        }
        Ok(reply["result"].clone())
    }

    /// Close this client's connection (and reap an owned child if not connected
    /// to a shared daemon). Never shuts down a shared daemon used by other hosts.
    /// An already-dispatched effect remains unknown until receipt inspection.
    pub fn close(&mut self) {
        if let Some(Transport::Child {
            mut child,
            input,
            output,
        }) = self.transport.take()
        {
            drop(input);
            drop(output);
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
            }
            let deadline = Instant::now() + Duration::from_millis(250);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) if Instant::now() >= deadline => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }
    }
}
impl Drop for ComputerClient {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(unix)]
fn nonblocking(fd: std::os::fd::RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(unix)]
fn wait_ready(fd: std::os::fd::RawFd, events: libc::c_short, deadline: Instant) -> io::Result<()> {
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "computer request deadline expired")
            })?;
        let millis = remaining
            .as_millis()
            .saturating_add(1)
            .min(i32::MAX as u128) as i32;
        let mut item = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut item, 1, millis) };
        if result > 0 {
            return Ok(());
        } // Read/write exposes EOF/HUP/ERR without waiting again.
        if result == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "computer request deadline expired",
            ));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
fn write_frame<W: Write + MaybeRawFd>(
    writer: &mut W,
    mut frame: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !frame.is_empty() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "computer send deadline expired"));
        }
        match writer.write(frame) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "computer pipe closed")),
            Ok(n) => frame = &frame[n..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => writer.wait_write(deadline)?,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

trait MaybeRawFd {
    fn wait_write(&self, deadline: Instant) -> io::Result<()>;
}
#[cfg(unix)]
impl<T: std::os::fd::AsRawFd> MaybeRawFd for T {
    fn wait_write(&self, deadline: Instant) -> io::Result<()> {
        wait_ready(self.as_raw_fd(), libc::POLLOUT, deadline)
    }
}
#[cfg(not(unix))]
impl<T> MaybeRawFd for T {
    fn wait_write(&self, _deadline: Instant) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::WouldBlock))
    }
}

#[cfg(any(test, unix))]
fn read_frame<R: BufRead>(reader: &mut R) -> io::Result<Vec<u8>> {
    read_frame_with(reader, Instant::now() + Duration::from_secs(60), || {
        Err(io::Error::from(io::ErrorKind::WouldBlock))
    })
}
#[cfg(unix)]
fn read_frame_deadline<S: io::Read + std::os::fd::AsRawFd>(
    reader: &mut BufReader<S>,
    deadline: Instant,
) -> io::Result<Vec<u8>> {
    let fd = reader.get_ref().as_raw_fd();
    read_frame_with(reader, deadline, || wait_ready(fd, libc::POLLIN, deadline))
}
#[cfg(not(unix))]
fn read_frame_deadline<S: io::Read>(
    reader: &mut BufReader<S>,
    deadline: Instant,
) -> io::Result<Vec<u8>> {
    read_frame_with(reader, deadline, || {
        Err(io::Error::from(io::ErrorKind::WouldBlock))
    })
}
fn read_frame_with<R: BufRead>(
    reader: &mut R,
    deadline: Instant,
    mut wait: impl FnMut() -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "computer response deadline expired",
            ));
        }
        let part = match reader.fill_buf() {
            Ok(part) => part,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                #[cfg(unix)]
                {
                    wait()?;
                }
                #[cfg(not(unix))]
                {
                    return Err(error);
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        if part.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete response",
            ));
        }
        let count = part
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|i| i + 1)
            .unwrap_or(part.len());
        if frame.len() + count > FRAME_LIMIT {
            return Err(io::Error::other("response exceeds 8 MiB"));
        }
        let complete = part[count - 1] == b'\n';
        frame.extend_from_slice(&part[..count]);
        reader.consume(count);
        if complete {
            return Ok(frame);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, PermissionsExt},
        path::PathBuf,
    };
    struct Fixture {
        root: PathBuf,
        executable: PathBuf,
    }
    impl Fixture {
        fn new(after_info: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "kg-client-{}-{}",
                crate::instance_nonce(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let executable = root.join("helper");
            let script = format!("#!/bin/sh\n[ \"$1\" = control ] && [ \"$2\" = --journal ] || exit 2\nIFS= read -r request || exit 3\nprintf '%s\\n' '{{\"id\":1,\"result\":{{\"status\":\"ok\",\"protocol\":2,\"service_epoch\":\"fixture-epoch\",\"operations\":[\"execute\",\"receipt\",\"permissions\"]}}}}'\n{after_info}\n");
            fs::write(&executable, script).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            Self { root, executable }
        }
        fn launch(&self) -> ComputerClient {
            for attempt in 0..8 {
                match ComputerClient::launch(&self.executable, &self.root.join("journal"), "workspace", "agent") {
                    Ok(client) => return client,
                    Err(ClientError::Start(err)) if err.raw_os_error() == Some(26) && attempt < 7 => {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    Err(err) => panic!("fixture launch failed: {err:?}"),
                }
            }
            unreachable!()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn pins_scope_and_epoch_preserves_native_errors() {
        let fixture = Fixture::new("IFS= read -r request || exit 3\ncase \"$request\" in *'\"client_id\":\"agent\"'*'\"service_epoch\":\"fixture-epoch\"'*'\"workspace_id\":\"workspace\"'*) ;; *) exit 4;; esac\nprintf '%s\\n' '{\"id\":2,\"result\":{\"status\":\"error\",\"error\":{\"code\":\"observation_stale\"},\"execution_phase\":\"not_dispatched\"}}'");
        let mut client = fixture.launch();
        assert_eq!(client.service_epoch(), "fixture-epoch");
        let reply = client.call("execute", json!({}), "action-1").unwrap();
        assert_eq!(reply["error"]["code"], "observation_stale");
        assert_eq!(reply["execution_phase"], "not_dispatched");
    }
    #[test]
    fn lost_response_is_unknown_never_retried_and_closes_owned_helper() {
        let fixture =
            Fixture::new("IFS= read -r request || exit 3\nprintf '%s' once > \"$3.sent\"\nexit 0");
        let mut client = fixture.launch();
        assert!(matches!(
            client.call("execute", json!({}), "a"),
            Err(ClientError::OutcomeUnknown(_))
        ));
        assert!(matches!(
            client.call("execute", json!({}), "a"),
            Err(ClientError::Closed)
        ));
        assert_eq!(
            fs::read_to_string(fixture.root.join("journal.sent")).unwrap(),
            "once"
        );
    }
    #[test]
    fn mismatched_identity_is_unknown() {
        let fixture = Fixture::new(
            "IFS= read -r request\nprintf '%s\\n' '{\"id\":9,\"result\":{\"status\":\"ok\"}}'",
        );
        assert!(matches!(
            fixture.launch().call("permissions", json!({}), "a"),
            Err(ClientError::OutcomeUnknown(_))
        ));
    }
    #[test]
    fn validates_before_dispatch_and_keeps_transport_usable() {
        let fixture = Fixture::new(
            "IFS= read -r request\nprintf '%s\\n' '{\"id\":2,\"result\":{\"status\":\"ok\"}}'",
        );
        let mut client = fixture.launch();
        assert!(matches!(
            client.call("info", json!({}), "a"),
            Err(ClientError::InvalidArgument(_))
        ));
        assert!(matches!(
            client.call("shutdown", json!({}), "a"),
            Err(ClientError::InvalidArgument(_))
        ));
        assert!(matches!(
            client.call("execute", json!([]), "a"),
            Err(ClientError::InvalidArgument(_))
        ));
        assert_eq!(
            client.call("permissions", json!({}), "a").unwrap()["status"],
            "ok"
        );
    }
    #[test]
    fn enforces_frame_boundary_without_merging_responses() {
        let mut reader = io::Cursor::new(b"{}\n[]\n");
        assert_eq!(read_frame(&mut reader).unwrap(), b"{}\n");
        assert_eq!(read_frame(&mut reader).unwrap(), b"[]\n");
        assert!(read_frame(&mut io::Cursor::new(b"{}")).is_err());
        assert!(read_frame(&mut io::Cursor::new(vec![b'a'; FRAME_LIMIT + 1])).is_err());
    }
    #[test]
    fn input_authority_is_host_launch_flag_only() {
        let fixture = Fixture::new("[ \"$4\" = --allow-input ] || exit 4\nIFS= read -r request\nprintf '%s\\n' '{\"id\":2,\"result\":{\"status\":\"ok\"}}'");
        let mut client = ComputerClient::launch_with_input(
            &fixture.executable,
            &fixture.root.join("journal"),
            "workspace",
            "agent",
        )
        .unwrap();
        assert_eq!(
            client.call("permissions", json!({}), "a").unwrap()["status"],
            "ok"
        );
    }

    #[test]
    fn oversized_request_never_reaches_helper() {
        let fixture = Fixture::new(
            "IFS= read -r request\nprintf '%s\\n' '{\"id\":3,\"result\":{\"status\":\"ok\"}}'",
        );
        let mut client = fixture.launch();
        assert!(matches!(
            client.call("execute", json!({"text":"x".repeat(FRAME_LIMIT)}), "a"),
            Err(ClientError::NotDispatched(_))
        ));
        assert_eq!(
            client.call("permissions", json!({}), "b").unwrap()["status"],
            "ok"
        );
    }

    #[test]
    fn stalled_response_and_backpressure_are_bounded_and_never_replayed() {
        for (body, args) in [
            (
                "IFS= read -r request\nprintf once > \"$3.sent\"\nexec /bin/sleep 5",
                json!({}),
            ),
            ("exec /bin/sleep 5", json!({"text":"x".repeat(1024*1024)})),
        ] {
            let fixture = Fixture::new(body);
            let mut client = ComputerClient::launch_with_options(
                &fixture.executable,
                &fixture.root.join("journal"),
                "workspace",
                "agent",
                ClientOptions {
                    request_timeout: Duration::from_secs(2),
                    ..Default::default()
                },
            )
            .unwrap();
            client.request_timeout = Duration::from_millis(100);
            let started = Instant::now();
            assert!(matches!(
                client.call("execute", args, "once"),
                Err(ClientError::OutcomeUnknown(_))
            ));
            assert!(started.elapsed() < Duration::from_secs(2));
            assert!(client.is_closed());
            assert!(matches!(
                client.call("execute", json!({}), "once"),
                Err(ClientError::Closed)
            ));
        }
    }
    #[test]
    fn stalled_handshake_is_bounded() {
        let fixture = Fixture::new("exit 0");
        fs::write(&fixture.executable, "#!/bin/sh\nexec /bin/sleep 5\n").unwrap();
        let started = Instant::now();
        assert!(ComputerClient::launch_with_options(
            &fixture.executable,
            &fixture.root.join("journal"),
            "workspace",
            "agent",
            ClientOptions {
                request_timeout: Duration::from_millis(100),
                ..Default::default()
            }
        )
        .is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn refuses_relative_executable_and_journal() {
        assert!(matches!(
            ComputerClient::launch(Path::new("helper"), Path::new("/tmp/journal"), "a", "b"),
            Err(ClientError::InvalidArgument(_))
        ));
        let fixture = Fixture::new("exit 0");
        assert!(matches!(
            ComputerClient::launch(&fixture.executable, Path::new("journal"), "a", "b"),
            Err(ClientError::InvalidArgument(_))
        ));
    }

    #[test]
    fn startup_eof_and_server_errors_report_cause_without_receipt_replay_advice() {
        let eof_fixture = Fixture::new("exit 0");
        fs::write(&eof_fixture.executable, "#!/bin/sh\nexit 0\n").unwrap();
        let err = ComputerClient::launch(
            &eof_fixture.executable,
            &eof_fixture.root.join("journal"),
            "workspace",
            "agent",
        )
        .err()
        .expect("startup EOF must fail");
        assert!(matches!(err, ClientError::Start(_)), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("closed its connection"), "{msg}");
        assert!(!msg.contains("recover the receipt"), "{msg}");

        let lock_fixture = Fixture::new("exit 0");
        fs::write(
            &lock_fixture.executable,
            "#!/bin/sh\nIFS= read -r request\nprintf '%s\\n' '{\"id\":1,\"error\":{\"code\":\"startup_failed\",\"message\":\"journal already has a live controller\"}}'\n",
        )
        .unwrap();
        let err = ComputerClient::launch(
            &lock_fixture.executable,
            &lock_fixture.root.join("journal"),
            "workspace",
            "agent",
        )
        .err()
        .expect("startup error must fail");
        assert!(matches!(err, ClientError::Server(_)), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("startup_failed"), "{msg}");
        assert!(msg.contains("journal already has a live controller"), "{msg}");
        assert!(!msg.contains("recover the receipt"), "{msg}");
    }

    #[test]
    fn shared_socket_serves_multiple_clients_and_closing_one_keeps_daemon_alive() {
        use std::os::unix::net::UnixListener;
        let fixture = Fixture::new("exit 1");
        let journal = fixture.root.join("actions.sqlite");
        let sock = ComputerClient::shared_socket_path(&journal).unwrap();
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();

        let server = std::thread::spawn(move || {
            let mut handles = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                handles.push(std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut writer = stream;
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let req: Value = serde_json::from_str(line.trim()).unwrap();
                        let id = req["id"].as_u64().unwrap();
                        let op = req["args"]["operation"].as_str().unwrap_or("");
                        let cid = req["args"]["client_id"].as_str().unwrap_or("");
                        let result = if op == "info" {
                            json!({"status":"ok","protocol":2,"service_epoch":"shared-epoch-1","operations":["info","list_apps"]})
                        } else {
                            json!({"status":"ok","result":{"caller":cid,"allow_input":req["allow_input"]}})
                        };
                        let encoded = serde_json::to_vec(&json!({"id":id,"result":result})).unwrap();
                        writer.write_all(&encoded).unwrap();
                        writer.write_all(b"\n").unwrap();
                        writer.flush().unwrap();
                        line.clear();
                    }
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
        });

        let mut c1 = ComputerClient::connect_or_launch_shared(
            &fixture.executable,
            &journal,
            "workspace",
            "host-1",
            ClientOptions {
                allow_input: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut c2 = ComputerClient::connect_or_launch_shared(
            &fixture.executable,
            &journal,
            "workspace",
            "host-2",
            ClientOptions {
                allow_input: false,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(c1.service_epoch(), "shared-epoch-1");
        assert_eq!(c2.service_epoch(), "shared-epoch-1");
        let r1 = c1.call("list_apps", json!({}), "r1").unwrap();
        assert_eq!(r1["result"]["caller"], "host-1");
        assert_eq!(r1["result"]["allow_input"], true);

        // Closing c1 must NOT terminate the shared server; c2 continues working.
        c1.close();
        assert!(c1.is_closed());
        assert!(!c2.exited());
        let r2 = c2.call("list_apps", json!({}), "r2").unwrap();
        assert_eq!(r2["result"]["caller"], "host-2");
        assert_eq!(r2["result"]["allow_input"], false);

        c2.close();
        server.join().unwrap();
        let _ = fs::remove_file(&sock);
    }

    #[test]
    fn shared_connect_falls_back_to_owned_child_for_legacy_helper() {
        // Fixture ignores --shared-socket if we make it exit 1 on --shared-socket and succeed on stdio.
        let fixture = Fixture::new("exit 0");
        fs::write(
            &fixture.executable,
            concat!(
                "#!/bin/sh\n",
                "for arg in \"$@\"; do [ \"$arg\" = \"--shared-socket\" ] && exit 2; done\n",
                "IFS= read -r request\n",
                "printf '%s\\n' '{\"id\":1,\"result\":{\"status\":\"ok\",\"protocol\":2,\"service_epoch\":\"legacy-ep\",\"operations\":[\"info\"]}}'\n",
                "sleep 2\n",
            ),
        )
        .unwrap();
        let mut client = ComputerClient::connect_or_launch_shared(
            &fixture.executable,
            &fixture.root.join("actions.sqlite"),
            "workspace",
            "host-legacy",
            ClientOptions::default(),
        )
        .unwrap();
        assert_eq!(client.service_epoch(), "legacy-ep");
        client.close();
    }
}
