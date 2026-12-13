//! Host-only CDP relay and browser-binding files for local/SSH Linux sessions.
use std::{
    collections::HashMap,
    io::{self, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{atomic::{AtomicBool, Ordering}, Arc, LazyLock, Mutex},
    time::Duration,
};

const MAX_CONNECTIONS: usize = 16;

#[derive(Default)]
struct Connections {
    stopped: AtomicBool,
    streams: Mutex<HashMap<u64, TcpStream>>,
}

struct Relay {
    port: u16,
    generation: String,
    connections: Arc<Connections>,
}

static RELAYS: LazyLock<Mutex<HashMap<String, Relay>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone)]
struct LinuxTransport(crate::linux_session::Endpoint, String, String);

impl LinuxTransport {
    fn command(&self) -> io::Result<Command> {
        self.0.command(&["cdp", &self.1, &self.2], false)
    }
}

fn cdp_port(key: &str, generation: &str, transport: LinuxTransport) -> io::Result<u16> {
    let mut relays = RELAYS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = relays.get(key).filter(|r| r.generation == generation) { return Ok(r.port); }
    if let Some(old) = relays.remove(key) { close(&old); }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let connections = Arc::new(Connections::default());
    let active = Arc::clone(&connections);
    std::thread::Builder::new().name("machine-cdp".into()).spawn(move || {
        let mut next = 0u64;
        while !active.stopped.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    next += 1;
                    let mut streams = active.streams.lock().unwrap_or_else(|e| e.into_inner());
                    if streams.len() == MAX_CONNECTIONS || active.stopped.load(Ordering::Acquire) { continue; }
                    let Ok(shutdown) = stream.try_clone() else { continue; };
                    streams.insert(next, shutdown);
                    drop(streams);
                    let (conns, tr, id) = (Arc::clone(&active), transport.clone(), next);
                    std::thread::spawn(move || {
                        let _ = relay(&tr, stream);
                        conns.streams.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
    })?;
    relays.insert(key.into(), Relay { port, generation: generation.into(), connections });
    Ok(port)
}

fn relay(transport: &LinuxTransport, mut stream: TcpStream) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let mut reader = stream.try_clone()?;
    let mut child = transport.command()?.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let (mut input, mut output) = (child.stdin.take().expect("piped stdin"), child.stdout.take().expect("piped stdout"));
    std::thread::scope(|s| {
        s.spawn(move || { let _ = io::copy(&mut reader, &mut input); });
        let _ = io::copy(&mut output, &mut stream);
        let _ = stream.shutdown(Shutdown::Both);
    });
    let _ = child.kill();
    child.wait()?;
    Ok(())
}

fn close(relay: &Relay) {
    relay.connections.stopped.store(true, Ordering::Release);
    for stream in relay.connections.streams.lock().unwrap_or_else(|e| e.into_inner()).values() {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

fn registry() -> Option<PathBuf> {
    std::env::var_os("KAGEHA_BROWSER_STATE_DIR").map(|r| PathBuf::from(r).join("machine-bindings"))
}

pub(crate) fn register_linux(
    db: &crate::webui::Database,
    chat: &str,
    session: &crate::linux_session::Session,
    running: &crate::linux_session::Running,
) -> io::Result<()> {
    let port = cdp_port(&format!("linux-{chat}"), &running.epoch, LinuxTransport(session.endpoint.clone(), session.key.clone(), running.epoch.clone()))?;
    let endpoint = format!("ws://127.0.0.1:{port}{}", running.browser);
    let transfer = crate::docker_desktop::private_directory(db, chat, "linux-browser-transfer")?;
    let (guest, remote) = match &session.endpoint {
        crate::linux_session::Endpoint::Local { .. } => (transfer.clone(), serde_json::Value::Null),
        crate::linux_session::Endpoint::Ssh(config) => (running.workspace.join(".kageha-browser-transfer"), serde_json::to_value(config)?),
    };
    write_binding(chat, &serde_json::json!({"endpoint":endpoint,"transfer":transfer,"guest_transfer":guest,"remote":remote}))
}

fn write_binding(chat: &str, binding: &serde_json::Value) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if !crate::server::identifier(chat) { return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid chat ID")); }
    let dir = registry().ok_or_else(|| io::Error::other("The Rust browser service is not configured"))?;
    crate::browser_client::private(dir.parent().expect("browser root"))?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    crate::browser_client::private(&dir)?;
    let (content, path) = (serde_json::to_vec(binding)?, dir.join(chat));
    if std::fs::read(&path).is_ok_and(|old| old == content) { return Ok(()); }
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    tmp.write_all(&content)?;
    tmp.persist(path)?;
    Ok(())
}

pub(crate) fn unregister(chat: &str) -> io::Result<()> {
    if let Some(relay) = RELAYS.lock().unwrap_or_else(|e| e.into_inner()).remove(&format!("linux-{chat}")) {
        close(&relay);
    }
    if let Some(dir) = registry().filter(|_| crate::server::identifier(chat)) {
        if let Err(e) = std::fs::remove_file(dir.join(chat)) {
            if e.kind() != io::ErrorKind::NotFound { return Err(e); }
        }
    }
    Ok(())
}
