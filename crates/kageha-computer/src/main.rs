use kageha_computer::dispatch;
#[cfg(test)]
use kageha_computer::instance_nonce;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
const LIMIT: usize = 8 * 1024 * 1024;

fn read_frame<R: BufRead>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    let size = io::Read::take(reader, LIMIT as u64 + 1).read_until(b'\n', &mut frame)?;
    match frame.last() {
        None => Ok(None),
        _ if size > LIMIT => Err(io::Error::new(io::ErrorKind::InvalidData, "request exceeds 8 MiB")),
        Some(b'\n') => Ok(Some(frame)),
        _ => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unterminated JSON frame")),
    }
}

fn valid_control(frame: &Value, shared: bool) -> bool {
    frame["id"].is_u64() && frame["method"] == "control" && frame["args"].is_object()
        && frame.as_object().is_some_and(|m| m.keys().all(|k| match k.as_str() {
            "id" | "method" | "args" => true,
            "allow_input" | "resume_control" => shared,
            _ => false,
        }))
}

fn invalid_control() -> Value {
    json!({"id":null,"error":{"code":"invalid_request","message":"control mode requires {id:unsigned,method:control,args:object}; legacy operations are not permitted"}})
}

fn write_json_frame<W: Write>(writer: &mut W, response: &Value, oversize_msg: &str) -> io::Result<()> {
    let mut encoded = serde_json::to_vec(response)?;
    if encoded.len() >= LIMIT {
        encoded = serde_json::to_vec(&json!({"id": response["id"], "error": {"code": "response_too_large", "message": oversize_msg}}))?;
    }
    writer.write_all(&encoded)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn serve<R: BufRead, W: Write>(mut reader: R, mut writer: W) -> io::Result<()> {
    let mut generation = 0;
    while let Some(frame) = read_frame(&mut reader)? {
        let response = match serde_json::from_slice(&frame) {
            Ok(v) => dispatch(v, &mut generation),
            Err(e) => json!({"id":null,"error":{"code":"invalid_json","message":e.to_string()}}),
        };
        write_json_frame(&mut writer, &response, "native response exceeds 8 MiB; request fewer elements")?;
    }
    Ok(())
}

fn serve_control(
    path: &str,
    allow_input: bool,
    resume_control: bool,
    socket: Option<&str>,
) -> io::Result<()> {
    use kageha_computer::{backends::default_backend, control::Controller};
    let path = std::path::Path::new(path);
    if !path.is_absolute() {
        return Err(io::Error::other("journal path must be absolute"));
    }
    let (mut reader, mut writer): (Box<dyn BufRead>, Box<dyn Write>) = if let Some(socket) = socket
    {
        let stream = accept_socket(socket)?;
        (
            Box::new(io::BufReader::new(stream.try_clone()?)),
            Box::new(stream),
        )
    } else {
        (
            Box::new(io::BufReader::new(io::stdin())),
            Box::new(io::stdout()),
        )
    };
    let mut controller = match Controller::open(default_backend(), path).and_then(|mut c| {
        if allow_input {
            c.set_authorizer(|_, _, _| Ok(()));
        }
        if resume_control {
            c.resume_control()?;
        }
        Ok(c)
    }) {
        Ok(controller) => controller,
        Err(message) => {
            // Surface startup errors (such as journal/desktop lock contention) over the
            // protocol channel before exiting; macOS LaunchServices discards stderr.
            let id = read_frame(&mut reader)
                .ok()
                .flatten()
                .and_then(|frame| serde_json::from_slice::<Value>(&frame).ok())
                .and_then(|req| req["id"].as_u64())
                .unwrap_or(1);
            let reply = json!({"id":id, "error":{"code":"startup_failed","message":message}});
            let _ = write_json_frame(&mut writer, &reply, "startup failed");
            return Err(io::Error::other(message));
        }
    };
    while let Some(frame) = read_frame(&mut reader)? {
        let response = match serde_json::from_slice::<Value>(&frame) {
            Ok(request) if valid_control(&request, false) =>
                json!({"id":request["id"],"result":controller.handle(request["args"].clone())}),
            _ => invalid_control(),
        };
        write_json_frame(&mut writer, &response, "reduce observation scope; do not replay input")?;
    }
    Ok(())
}

#[cfg(unix)]
enum DaemonMsg {
    Request { conn_id: u64, frame: Value, reply: std::sync::mpsc::Sender<Value> },
    Disconnect { conn_id: u64 },
}

#[cfg(unix)]
fn handle_shared_client(
    conn_id: u64,
    stream: std::os::unix::net::UnixStream,
    tx: &std::sync::mpsc::Sender<DaemonMsg>,
) {
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = io::BufReader::new(stream);
    while let Ok(Some(bytes)) = read_frame(&mut reader) {
        let response = match serde_json::from_slice::<Value>(&bytes) {
            // A separate local connection must be able to interrupt an in-flight batch.
            Ok(frame) if frame["method"] == "input_generation" => {
                #[cfg(all(target_os = "macos", feature = "native-macos"))]
                {
                    extern "C" { fn kageha_input_generation(interrupt: bool) -> u64; }
                    let generation = unsafe { kageha_input_generation(frame["interrupt"] == true) };
                    if let Some(working) = frame["working"].as_bool() {
                        extern "C" {
                            fn kageha_hud_state(
                                working: bool,
                                stopped: *mut bool,
                                yielding: *mut bool,
                                quiet_ms: *mut f64,
                            ) -> f64;
                        }
                        let (mut stopped, mut yielding, mut quiet_ms) = (false, false, 0.0f64);
                        let elapsed = unsafe {
                            kageha_hud_state(working, &mut stopped, &mut yielding, &mut quiet_ms)
                        };
                        json!([generation, stopped, elapsed, yielding, quiet_ms])
                    } else { json!(generation) }
                }
                #[cfg(not(all(target_os = "macos", feature = "native-macos")))]
                {
                    let generation = kageha_computer::input_generation(frame["interrupt"] == true);
                    if frame["working"].is_boolean() {
                        json!([generation, false, 0.0, false, 0.0])
                    } else { json!(generation) }
                }
            }
            Ok(frame) => {
                let (reply, rx) = std::sync::mpsc::channel();
                if tx.send(DaemonMsg::Request { conn_id, frame, reply }).is_err() { break; }
                match rx.recv() { Ok(resp) => resp, Err(_) => break }
            }
            Err(_) => invalid_control(),
        };
        if write_json_frame(&mut writer, &response, "reduce observation scope; do not replay input").is_err() {
            break;
        }
    }
}

#[cfg(unix)]
fn serve_shared_control(
    path: &str,
    daemon_allow_input: bool,
    resume_control: bool,
    socket_path: &str,
) -> io::Result<()> {
    use kageha_computer::{backends::default_backend, control::Controller};
    use std::collections::HashMap;
    use std::os::unix::{fs::{MetadataExt, PermissionsExt}, net::{UnixListener, UnixStream}};
    use std::sync::{atomic::{AtomicU64, AtomicUsize, Ordering}, mpsc, Arc};
    use std::time::{Duration, Instant};

    let (journal_path, sock) = (std::path::Path::new(path), std::path::Path::new(socket_path));
    if !journal_path.is_absolute() || !sock.is_absolute() {
        return Err(io::Error::other("journal and shared socket paths must be absolute"));
    }
    let parent = sock.parent().ok_or_else(|| io::Error::other("socket parent required"))?;
    let parent_meta = std::fs::symlink_metadata(parent)?;
    if !parent_meta.is_dir() || parent_meta.permissions().mode() & 0o077 != 0 || parent_meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("socket directory must be owned and private"));
    }

    let err_path = std::path::PathBuf::from(format!("{socket_path}.startup-error"));
    let _ = std::fs::remove_file(&err_path);
    let mut controller = Controller::open(default_backend(), journal_path)
        .and_then(|mut c| {
            if daemon_allow_input { c.set_authorizer(|_, _, _| Ok(())); }
            if resume_control { c.resume_control()?; }
            Ok(c)
        })
        .map_err(|message| {
            let _ = std::fs::write(&err_path, &message);
            let _ = std::fs::set_permissions(&err_path, std::fs::Permissions::from_mode(0o600));
            io::Error::other(message)
        })?;

    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock)?;
    std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o600))?;
    struct SocketCleanup(std::path::PathBuf);
    impl Drop for SocketCleanup { fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); } }
    let _cleanup = SocketCleanup(sock.to_path_buf());

    let (tx, rx) = mpsc::channel::<DaemonMsg>();
    let active_clients = Arc::new(AtomicUsize::new(0));
    let next_conn_id = Arc::new(AtomicU64::new(1));
    {
        let (tx, active, ids) = (tx.clone(), Arc::clone(&active_clients), Arc::clone(&next_conn_id));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let conn_id = ids.fetch_add(1, Ordering::Relaxed);
                active.fetch_add(1, Ordering::SeqCst);
                let (conn_tx, conn_active) = (tx.clone(), Arc::clone(&active));
                std::thread::spawn(move || {
                    handle_shared_client(conn_id, stream, &conn_tx);
                    conn_active.fetch_sub(1, Ordering::SeqCst);
                    let _ = conn_tx.send(DaemonMsg::Disconnect { conn_id });
                });
            }
        });
    }

    let idle_timeout = Duration::from_secs(
        std::env::var("KAGEHA_COMPUTER_DAEMON_IDLE_SECS").ok()
            .and_then(|v| v.parse::<u64>().ok()).filter(|s| (1..=3600).contains(s)).unwrap_or(60),
    );
    let mut idle_since: Option<Instant> = Some(Instant::now());
    let mut conn_owners: HashMap<u64, String> = HashMap::new();

    loop {
        #[cfg(all(target_os = "macos", feature = "native-macos"))]
        unsafe {
            extern "C" { fn kageha_overlay_tick(); }
            kageha_overlay_tick();
        }
        match rx.recv_timeout(Duration::from_millis(if cfg!(target_os = "macos") { 16 } else { 1000 })) {
            Ok(DaemonMsg::Request { conn_id, frame, reply }) => {
                idle_since = None;
                let response = if !valid_control(&frame, true) {
                    invalid_control()
                } else {
                    let req_allow = frame.get("allow_input").and_then(Value::as_bool).unwrap_or(daemon_allow_input);
                    let req_resume = frame.get("resume_control").and_then(Value::as_bool).unwrap_or(false);
                    if req_allow && !daemon_allow_input {
                        json!({"id": frame["id"], "error": {"code": "input_disabled", "message": "shared computer daemon was started without input authority"}})
                    } else if let Err(msg) = if req_resume { controller.resume_control() } else { Ok(()) } {
                        json!({"id": frame["id"], "error": {"code": "resume_failed", "message": msg}})
                    } else {
                        if daemon_allow_input && req_allow { controller.set_authorizer(|_, _, _| Ok(())); } else { controller.clear_authorizer(); }
                        let args = frame["args"].clone();
                        if let (Some(ws), Some(cid)) = (args["workspace_id"].as_str(), args["client_id"].as_str()) {
                            conn_owners.insert(conn_id, json!([ws, cid]).to_string());
                        }
                        json!({"id": frame["id"], "result": controller.handle(args)})
                    }
                };
                let _ = reply.send(response);
            }
            Ok(DaemonMsg::Disconnect { conn_id }) => {
                if let Some(owner) = conn_owners.remove(&conn_id) {
                    controller.release_owner_if_held(&owner);
                }
                if active_clients.load(Ordering::SeqCst) == 0 && !controller.has_live_lease() {
                    idle_since = Some(Instant::now());
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if active_clients.load(Ordering::SeqCst) == 0 && !controller.has_live_lease() {
                    if idle_since.get_or_insert_with(Instant::now).elapsed() >= idle_timeout { break; }
                } else {
                    idle_since = None;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = UnixStream::connect(sock);
    Ok(())
}

#[cfg(unix)]
fn accept_socket(path: &str) -> io::Result<std::os::unix::net::UnixStream> {
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};
    use std::time::{Duration, Instant};
    let path = std::path::Path::new(path);
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("socket parent required"))?;
    if std::fs::metadata(parent)?.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other("socket directory must be private"));
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = std::fs::remove_file(path);
                return Err(e);
            }
        }
    };
    drop(listener);
    let _ = std::fs::remove_file(path);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

#[cfg(unix)]
fn serve_socket(path: &str) -> io::Result<()> {
    let stream = accept_socket(path)?;
    serve(io::BufReader::new(stream.try_clone()?), stream)
}

#[cfg(target_os = "macos")]
fn proxy_app(args: &[String], app: &std::path::Path) -> io::Result<()> {
    use std::os::unix::{fs::DirBuilderExt, net::UnixStream};
    use std::time::{Duration, Instant};
    let dir =
        std::path::Path::new("/tmp").join(format!("kg-app-{}", kageha_computer::instance_nonce()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let socket = dir.join("ipc");
    let opened = std::process::Command::new("/usr/bin/open")
        .args(["-n", "-g", "-a"])
        .arg(app)
        .arg("--args")
        .args(args)
        .arg("--socket")
        .arg(&socket)
        .status()?;
    if !opened.success() {
        return Err(io::Error::other(
            "LaunchServices refused the computer helper",
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut stream = loop {
        match UnixStream::connect(&socket) {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e),
        }
    };
    let mut input = stream.try_clone()?;
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut input);
        let _ = input.shutdown(std::net::Shutdown::Write);
    });
    io::copy(&mut stream, &mut io::stdout().lock())?;
    Ok(())
}

fn take_flag_value(args: &mut Vec<String>, flag: &str) -> io::Result<Option<String>> {
    let Some(i) = args.iter().position(|s| s == flag) else { return Ok(None) };
    if i + 1 >= args.len() {
        return Err(io::Error::other(format!("{flag} path required")));
    }
    let value = args.remove(i + 1);
    args.remove(i);
    Ok(Some(value))
}

#[cfg(target_os = "macos")]
fn enclosing_app_bundle() -> io::Result<Option<std::path::PathBuf>> {
    let exe = std::env::current_exe()?;
    Ok(exe
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .map(std::path::Path::to_path_buf))
}

fn main() -> io::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let socket = take_flag_value(&mut args, "--socket")?;
    let shared_socket = take_flag_value(&mut args, "--shared-socket")?;
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    let daemon_ready = args.iter().position(|s| s == "--daemon-ready").map(|i| { args.remove(i); }).is_some();
    if socket.is_some() && shared_socket.is_some() {
        return Err(io::Error::other("cannot combine --socket and --shared-socket"));
    }
    #[cfg(target_os = "macos")]
    if let Some(app) = enclosing_app_bundle()? {
        if let Some(ref shared) = shared_socket {
            if !daemon_ready {
                let opened = std::process::Command::new("/usr/bin/open")
                    .args(["-n", "-g", "-a"]).arg(&app).arg("--args").args(&args)
                    .args(["--shared-socket", shared, "--daemon-ready"])
                    .status()?;
                return opened.success().then_some(()).ok_or_else(|| io::Error::other("LaunchServices refused the shared computer daemon"));
            }
        } else if socket.is_none() {
            return proxy_app(&args, &app);
        }
    }
    if (args.len() == 2 || (args.len() == 3 && args[2] == "--open-settings"))
        && args[0] == "permissions"
    {
        let kind = match args[1].as_str() {
            "--request-screen-recording" => "screen_recording",
            "--request-accessibility" => "accessibility",
            "--request-input-monitoring" => "input_monitoring",
            _ => return Err(io::Error::other("Unsupported permission request")),
        };
        let open_settings = args.len() == 3;
        let mut channel = socket.as_deref().map(accept_socket).transpose()?;
        let reply = kageha_computer::request_permission_with_options(kind, open_settings)
            .map_err(io::Error::other)?;
        if let Some(stream) = channel.as_mut() {
            writeln!(stream, "{}", reply)?;
        } else {
            println!("{}", reply);
        }
        return Ok(());
    }
    if args.len() >= 3 && args[0] == "control" && args[1] == "--journal" {
        let mut input = false;
        let mut resume_control = false;
        let mut at = 3;
        while at < args.len() {
            match args[at].as_str() {
                "--allow-input" if !input => input = true,
                "--resume-control" if !resume_control => resume_control = true,
                _ => return Err(io::Error::other("invalid or duplicate control argument")),
            }
            at += 1;
        }
        if let Some(shared) = shared_socket.as_deref() {
            #[cfg(unix)]
            return serve_shared_control(&args[2], input, resume_control, shared);
            #[cfg(not(unix))]
            return Err(io::Error::other("shared socket daemon requires unix"));
        }
        return serve_control(&args[2], input, resume_control, socket.as_deref());
    }
    #[cfg(unix)]
    if args.len() == 3 && args[0] == "serve" && args[1] == "--socket" {
        return serve_socket(&args[2]);
    }
    if args != ["serve", "--stdio"] && args != ["serve"] && args != ["--stdio"] {
        eprintln!("usage: kageha-computer serve [--stdio | --socket PATH]\n       kageha-computer control --journal ABSOLUTE_PRIVATE_DB_PATH [--allow-input]");
        std::process::exit(2);
    }
    if let Some(socket) = socket {
        return serve_socket(&socket);
    }
    serve(io::stdin().lock(), io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn owned_socket_serves_one_connection_and_exits_on_eof() {
        use std::os::unix::{fs::DirBuilderExt, net::UnixStream};
        let directory = std::env::temp_dir().join(format!("kg-socket-test-{}", instance_nonce()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .unwrap();
        let path = directory.join("ipc");
        let server_path = path.clone();
        let worker = std::thread::spawn(move || serve_socket(server_path.to_str().unwrap()));
        let connect_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut stream = loop {
            assert!(
                std::time::Instant::now() < connect_deadline,
                "socket startup timed out"
            );
            match UnixStream::connect(&path) {
                Ok(stream) => break stream,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        };
        stream
            .write_all(b"{\"id\":1,\"method\":\"hello\",\"args\":{}}\n")
            .unwrap();
        let mut reader = io::BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["result"]["backend"], "kageha-rust");
        assert!(!path.exists());
        drop(reader);
        worker.join().unwrap().unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn hello_reports_protocol() {
        let r = dispatch(json!({"id":1,"method":"hello"}), &mut 0);
        assert_eq!(r["result"]["protocol"], 1);
    }
    #[test]
    fn unknown_method_fails_closed() {
        assert_eq!(
            dispatch(json!({"id":3,"method":"shell"}), &mut 0)["error"]["code"],
            "unsupported_method"
        );
    }
    #[test]
    fn malformed_id_rejected() {
        assert_eq!(
            dispatch(json!({"method":"hello"}), &mut 0)["error"]["code"],
            "invalid_request"
        );
    }
    #[test]
    fn frame_requires_newline() {
        assert!(read_frame(&mut &b"{}"[..]).is_err());
    }
    #[test]
    fn frames_do_not_merge() {
        let mut input = &b"{}\n{}\n"[..];
        assert_eq!(read_frame(&mut input).unwrap().unwrap(), b"{}\n");
        assert_eq!(read_frame(&mut input).unwrap().unwrap(), b"{}\n");
    }
    #[test]
    fn oversized_frame_rejected() {
        let bytes = vec![b'x'; LIMIT + 1];
        assert!(read_frame(&mut bytes.as_slice()).is_err());
    }
}
