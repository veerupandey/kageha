//! Token-scoped app previews served through the WebUI listener. Responses enforce
//! an opaque sandbox origin, including when opened outside the inspector iframe.
use crate::{
    ui_uploads, ui_workspace,
    webui::{self, Database},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock},
    time::Duration,
};
use crate::http::{Header, Method, Request, Response};

const RESERVED_PORTS: &[u16] = &[5173, 5174, 8788, 8792, 8795, 19891];
const STRIP_PROXY_HEADERS: &[&str] = &["host", "cookie", "authorization", "accept-encoding", "content-length", "transfer-encoding", "connection"];
const MAX_STATIC_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PROXY_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
enum Target {
    Static { root: PathBuf },
    Proxy { port: u16 },
}

#[derive(Clone, Debug)]
struct LiveEntry {
    chat: String,
    target: Target,
}

fn lock_db(db: &Database) -> io::Result<MutexGuard<'_, Connection>> {
    db.lock().map_err(|_| io::Error::other("database unavailable"))
}

fn registry() -> &'static Mutex<HashMap<String, LiveEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, LiveEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn proxy_client() -> &'static reqwest::blocking::Client {
    static PROXY_CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    PROXY_CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("preview proxy client")
    })
}

fn insert_live(token: String, chat: &str, target: Target) {
    if let Ok(mut reg) = registry().lock() {
        reg.retain(|_, e| e.chat != chat);
        reg.insert(token, LiveEntry { chat: chat.to_owned(), target });
    }
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_previews(
            chat_id TEXT PRIMARY KEY, token TEXT NOT NULL UNIQUE, mode TEXT NOT NULL,
            title TEXT, dir_path TEXT, port INTEGER, job_id TEXT, updated_at REAL NOT NULL
        );",
    )
}

pub(crate) fn erase_chat(db: &Connection, chat: &str) -> rusqlite::Result<()> {
    if let Ok(mut reg) = registry().lock() {
        reg.retain(|_, entry| entry.chat != chat);
    }
    db.execute("DELETE FROM ui_previews WHERE chat_id=?", [chat])?;
    Ok(())
}

pub(crate) fn validate_preview_port(port: u16) -> io::Result<u16> {
    if port < 1024 || RESERVED_PORTS.contains(&port) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("preview_port {port} is reserved or privileged; use an ephemeral port >= 1024"),
        ));
    }
    Ok(port)
}

pub(crate) fn allocate_free_port() -> Option<u16> {
    for _ in 0..8 {
        if let Ok(port) = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
        {
            if validate_preview_port(port).is_ok() {
                return Some(port);
            }
        }
    }
    None
}

fn normalize_relative_dir(raw: &str) -> io::Result<String> {
    let trimmed = raw.trim().trim_matches('/');
    let stripped = trimmed.strip_prefix("workspace/").unwrap_or(trimmed);
    if stripped.is_empty() || stripped.len() > 512 || stripped.contains(['\\', '\0', '?', '#']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "preview_dir must be a safe relative directory path inside the workspace",
        ));
    }
    if stripped.split('/').any(|seg| matches!(seg, "" | "." | "..") || seg.starts_with(".env")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "preview_dir contains an invalid path segment",
        ));
    }
    Ok(stripped.to_owned())
}

fn resolve_static_root(db: &Database, chat: &str, rel_dir: &str) -> io::Result<(PathBuf, String)> {
    let ws_root = ui_workspace::open_for_chat(db, chat)?.root().canonicalize()?;
    let candidate = ws_root.join(rel_dir);
    let target = if candidate.is_file() {
        let name = candidate.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !matches!(name.to_ascii_lowercase().as_str(), "index.html" | "index.htm") {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "preview_dir must be a directory (or index.html); to open a single file, GIF, or video use path instead"));
        }
        candidate.parent().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Preview directory not found"))?.to_path_buf()
    } else { candidate };
    let canonical = target.canonicalize().map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("Preview directory '{rel_dir}' does not exist in this chat workspace")))?;
    if !canonical.starts_with(&ws_root) || !canonical.is_dir() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Preview directory must be a directory inside this chat workspace"));
    }
    let rel_clean = canonical.strip_prefix(&ws_root).ok().map(|p| p.to_string_lossy().replace('\\', "/")).filter(|s| !s.is_empty())
        .unwrap_or_else(|| rel_dir.to_owned());
    Ok((canonical, rel_clean))
}

fn build_descriptor(
    mode: &str,
    token: &str,
    title: Option<&str>,
    dir_path: Option<&str>,
    port: Option<u16>,
    job_id: Option<&str>,
    updated_at: f64,
) -> io::Result<Value> {
    Ok(json!({
        "token": token,
        "mode": mode,
        "title": title,
        "dir_path": dir_path,
        "port": port,
        "job_id": job_id,
        "url": format!("/api/preview/p/{token}/"),
        "updated_at": updated_at,
    }))
}

#[allow(clippy::too_many_arguments)]
fn save_preview(
    db: &Database,
    chat: &str,
    mode: &str,
    title: String,
    dir_path: Option<&str>,
    port: Option<u16>,
    job_id: Option<&str>,
    target: Target,
) -> io::Result<Value> {
    let token = uuid::Uuid::new_v4().simple().to_string();
    let now = webui::now();
    lock_db(db)?
        .execute(
            "INSERT INTO ui_previews(chat_id, token, mode, title, dir_path, port, job_id, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(chat_id) DO UPDATE SET
                token=excluded.token, mode=excluded.mode, title=excluded.title,
                dir_path=excluded.dir_path, port=excluded.port, job_id=excluded.job_id,
                updated_at=excluded.updated_at",
            params![chat, token, mode, title, dir_path, port.map(i64::from), job_id, now],
        )
        .map_err(io::Error::other)?;
    insert_live(token.clone(), chat, target);
    build_descriptor(mode, &token, Some(&title), dir_path, port, job_id, now)
}

pub(crate) fn register_static(
    db: &Database,
    chat: &str,
    raw_dir: &str,
    title: Option<&str>,
) -> io::Result<Value> {
    let rel = normalize_relative_dir(raw_dir)?;
    let (canonical, clean_rel) = resolve_static_root(db, chat, &rel)?;
    let default_title = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .map(|name| {
            if matches!(name, "dist" | "build" | "out" | "public") {
                canonical.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()).unwrap_or(name)
            } else {
                name
            }
        })
        .unwrap_or("App Preview");
    let final_title = title.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(default_title).to_owned();
    save_preview(db, chat, "static", final_title, Some(&clean_rel), None, None, Target::Static { root: canonical })
}

pub(crate) fn register_proxy(
    db: &Database,
    chat: &str,
    port: u16,
    job_id: Option<&str>,
    title: Option<&str>,
) -> io::Result<Value> {
    let port = validate_preview_port(port)?;
    let final_title = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Live Server :{port}"));
    let clean_job = job_id.map(str::trim).filter(|s| !s.is_empty() && s.len() <= 64);
    save_preview(db, chat, "proxy", final_title, None, Some(port), clean_job, Target::Proxy { port })
}

pub(crate) fn current(db: &Database, chat: &str) -> io::Result<Option<Value>> {
    let row: Option<(String, String, Option<String>, Option<String>, Option<i64>, Option<String>, f64)> =
        lock_db(db)?
            .query_row(
                "SELECT token, mode, title, dir_path, port, job_id, updated_at FROM ui_previews WHERE chat_id=?",
                [chat],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()
            .map_err(io::Error::other)?;
    let Some((token, mode, title, dir_path, port, job_id, updated_at)) = row else {
        return Ok(None);
    };
    let port_u16 = port.and_then(|v| u16::try_from(v).ok());
    // Rehydrate in-memory registry after backend restart if missing
    if registry().lock().is_ok_and(|reg| !reg.contains_key(&token)) {
        let target = match mode.as_str() {
            "static" => {
                let Some(rel) = dir_path.as_deref() else { return Ok(None) };
                let Ok((root, _)) = resolve_static_root(db, chat, rel) else { return Ok(None) };
                Target::Static { root }
            }
            "proxy" => {
                let Some(p) = port_u16.filter(|p| validate_preview_port(*p).is_ok()) else {
                    return Ok(None);
                };
                Target::Proxy { port: p }
            }
            _ => return Ok(None),
        };
        insert_live(token.clone(), chat, target);
    }
    Ok(Some(build_descriptor(
        &mode,
        &token,
        title.as_deref(),
        dir_path.as_deref(),
        port_u16,
        job_id.as_deref(),
        updated_at,
    )?))
}

pub(crate) fn clear(db: &Database, chat: &str, stop_job: bool) -> io::Result<Value> {
    let job_id: Option<String> = {
        let conn = lock_db(db)?;
        let jid = conn
            .query_row("SELECT job_id FROM ui_previews WHERE chat_id=?", [chat], |r| r.get(0))
            .optional()
            .map_err(io::Error::other)?
            .flatten();
        erase_chat(&conn, chat).map_err(io::Error::other)?;
        jid
    };
    let stopped_job = stop_job
        && job_id.as_deref().is_some_and(|jid| {
            let call = json!({"id": "preview-stop", "name": "shell_job", "arguments": {"action": "stop", "job_id": jid}});
            crate::ui_shell::tool(db, chat, "preview-stop", &call, &std::sync::atomic::AtomicBool::new(false)).is_ok()
        });
    Ok(json!({ "ok": true, "stopped_job": stopped_job }))
}

pub(crate) fn summary_for_meter(conn: &Connection, chat: &str) -> Option<String> {
    let row: Option<(String, Option<String>, Option<i64>)> = conn
        .query_row("SELECT mode, dir_path, port FROM ui_previews WHERE chat_id=?", [chat], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()
        .ok()
        .flatten();
    match row {
        Some((mode, Some(dir), _)) if mode == "static" => Some(format!("preview=static({dir})")),
        Some((mode, _, Some(port))) if mode == "proxy" => Some(format!("preview=port:{port}")),
        _ => None,
    }
}

/// Rewrites root-relative HTML asset paths (`src="/..."`, `href="/..."`) that are not
/// protocol-relative (`//`) so built Vite/Webpack bundles with `base: '/'` resolve cleanly
/// under `/api/preview/p/<token>/`.
pub(crate) fn rewrite_html_root_paths(html: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(html.len() + 64);
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &html[i..];
        let matched = ["src=\"/", "href=\"/", "src='/", "href='/"].iter().find(|pat| {
            rest.as_bytes()
                .get(..pat.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(pat.as_bytes()))
        });
        if let Some(pat) = matched {
            let after_idx = i + pat.len();
            // Do not rewrite protocol-relative URLs like src="//cdn..." or already-prefixed paths
            if bytes.get(after_idx) != Some(&b'/') && !html[after_idx..].starts_with("api/preview/p/") {
                out.push_str(&html[i..after_idx - 1]);
                out.push_str(prefix);
                i = after_idx;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn respond_bytes(
    request: Request,
    status: u16,
    content_type: &str,
    body: impl Into<Vec<u8>>,
) -> io::Result<()> {
    let mut resp = Response::from_data(body.into()).with_status_code(status);
    for (k, v) in [
        ("Content-Type", content_type),
        ("Access-Control-Allow-Origin", "*"),
        ("Cache-Control", "no-store"),
        ("Content-Security-Policy", "sandbox allow-scripts allow-forms allow-downloads allow-pointer-lock allow-modals allow-popups"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
    ] {
        resp.add_header(Header::from_bytes(k, v).unwrap());
    }
    request.respond(resp)
}

const PREVIEW_STORAGE_SHIM: &str = r#"<script data-kageha-storage-shim>(function(){function m(){var d=Object.create(null);return{getItem:function(k){k=String(k);return Object.prototype.hasOwnProperty.call(d,k)?d[k]:null;},setItem:function(k,v){d[String(k)]=String(v);},removeItem:function(k){delete d[String(k)];},clear:function(){d=Object.create(null);},key:function(i){return Object.keys(d)[i]||null;},get length(){return Object.keys(d).length;}};}['localStorage','sessionStorage'].forEach(function(n){try{void window[n];}catch(_){try{Object.defineProperty(window,n,{configurable:true,value:m()});}catch(__){}}});})();</script>"#;

fn inject_storage_shim(html: &str) -> String {
    if html.contains("data-kageha-storage-shim") {
        return html.to_owned();
    }
    let lower = html.to_ascii_lowercase();
    if let Some(pos) = lower.find("<head") {
        if let Some(end) = html[pos..].find('>') {
            let insert_at = pos + end + 1;
            let mut out = String::with_capacity(html.len() + PREVIEW_STORAGE_SHIM.len());
            out.push_str(&html[..insert_at]);
            out.push_str(PREVIEW_STORAGE_SHIM);
            out.push_str(&html[insert_at..]);
            return out;
        }
    }
    format!("{PREVIEW_STORAGE_SHIM}{html}")
}

fn maybe_rewrite_html(content_type: &str, token: &str, bytes: Vec<u8>) -> Vec<u8> {
    if content_type.to_ascii_lowercase().starts_with("text/html") {
        let rewritten = rewrite_html_root_paths(&String::from_utf8_lossy(&bytes), &format!("/api/preview/p/{token}/"));
        inject_storage_shim(&rewritten).into_bytes()
    } else {
        bytes
    }
}

pub(crate) fn handle_request(request: Request) -> io::Result<()> {
    let raw_url = request.url().to_owned();
    let (path_only, query) = raw_url.split_once('?').map_or((raw_url.as_str(), None), |(p, q)| (p, Some(q)));
    let Some(rest) = path_only.strip_prefix("/api/preview/p/") else {
        return respond_bytes(request, 404, "text/plain; charset=utf-8", "Preview not found");
    };
    let Some((token, sub_path)) = rest.split_once('/') else {
        // Redirect /api/preview/p/<token> -> /api/preview/p/<token>/ so relative ./assets/ work
        let mut resp = Response::from_string("").with_status_code(302);
        resp.add_header(Header::from_bytes("Location", format!("/api/preview/p/{rest}/")).unwrap());
        return request.respond(resp);
    };
    let Some(entry) = registry().lock().ok().and_then(|reg| reg.get(token).cloned()) else {
        return respond_bytes(request, 404, "text/plain; charset=utf-8", "Preview session expired or closed");
    };
    match entry.target {
        Target::Static { root } => serve_static(request, &root, token, sub_path),
        Target::Proxy { port } => serve_proxy(request, port, token, sub_path, query),
    }
}

pub(crate) fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn safe_sub_path(raw: &str) -> Option<PathBuf> {
    let decoded = percent_decode_path(raw);
    let mut out = PathBuf::new();
    for comp in Path::new(&decoded).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.starts_with(".env") || s == ".git" {
                    return None;
                }
                out.push(seg);
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn serve_static(request: Request, root: &Path, token: &str, sub_path: &str) -> io::Result<()> {
    if !matches!(request.method(), Method::Get | Method::Head | Method::Options) {
        return respond_bytes(request, 405, "text/plain; charset=utf-8", "Method not allowed");
    }
    if *request.method() == Method::Options {
        return respond_bytes(request, 204, "text/plain; charset=utf-8", "");
    }
    let Some(rel) = safe_sub_path(sub_path) else {
        return respond_bytes(request, 403, "text/plain; charset=utf-8", "Forbidden path");
    };
    let direct = if rel.as_os_str().is_empty() { root.join("index.html") } else { root.join(&rel) };
    let mut candidate = if direct.is_dir() { direct.join("index.html") } else { direct };
    if !candidate.exists() && rel.extension().is_none() {
        let spa = root.join("index.html");
        if spa.exists() {
            candidate = spa;
        }
    }
    let Ok(canonical) = candidate.canonicalize() else {
        return respond_bytes(request, 404, "text/plain; charset=utf-8", "Asset not found");
    };
    if !canonical.starts_with(root) || !canonical.is_file() {
        return respond_bytes(request, 403, "text/plain; charset=utf-8", "Forbidden");
    }
    if fs::metadata(&canonical)?.len() > MAX_STATIC_BYTES {
        return respond_bytes(request, 413, "text/plain; charset=utf-8", "File exceeds preview size limit");
    }
    let mime = ui_uploads::mime(canonical.file_name().and_then(|s| s.to_str()).unwrap_or(""));
    let body = if *request.method() == Method::Head {
        Vec::new()
    } else {
        maybe_rewrite_html(mime, token, fs::read(&canonical)?)
    };
    respond_bytes(request, 200, mime, body)
}

fn serve_proxy(
    mut request: Request,
    port: u16,
    token: &str,
    sub_path: &str,
    query: Option<&str>,
) -> io::Result<()> {
    let target_url = match query.filter(|q| !q.is_empty()) {
        Some(q) => format!("http://127.0.0.1:{port}/{sub_path}?{q}"),
        None => format!("http://127.0.0.1:{port}/{sub_path}"),
    };
    let req_method = match request.method() {
        Method::Get => reqwest::Method::GET,
        Method::Head => reqwest::Method::HEAD,
        Method::Post => reqwest::Method::POST,
        Method::Put => reqwest::Method::PUT,
        Method::Patch => reqwest::Method::PATCH,
        Method::Delete => reqwest::Method::DELETE,
        Method::Options => reqwest::Method::OPTIONS,
        _ => return respond_bytes(request, 405, "text/plain; charset=utf-8", "Method not allowed"),
    };
    let mut builder = proxy_client().request(req_method.clone(), &target_url);
    for header in request.headers() {
        let name = header.field.as_str();
        if !STRIP_PROXY_HEADERS.iter().any(|h| name.eq_ignore_ascii_case(h)) {
            builder = builder.header(name, header.value.as_str());
        }
    }
    if matches!(req_method, reqwest::Method::POST | reqwest::Method::PUT | reqwest::Method::PATCH) {
        let mut body = Vec::new();
        let _ = request.as_reader().take((MAX_PROXY_BODY_BYTES + 1) as u64).read_to_end(&mut body);
        if body.len() > MAX_PROXY_BODY_BYTES {
            return respond_bytes(request, 413, "text/plain; charset=utf-8", "Request body too large");
        }
        builder = builder.body(body);
    }
    let upstream = match builder.send() {
        Ok(resp) => resp,
        Err(err) => {
            return respond_bytes(
                request,
                502,
                "text/plain; charset=utf-8",
                format!("Preview server on 127.0.0.1:{port} is unreachable: {err}"),
            );
        }
    };
    let status = upstream.status().as_u16();
    let content_type = upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let body = maybe_rewrite_html(&content_type, token, upstream.bytes().map_err(io::Error::other)?.to_vec());
    respond_bytes(request, status, &content_type, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_vite_root_relative_assets_without_touching_protocol_relative_urls() {
        let html = r#"<script type="module" crossorigin src="/assets/index-123.js"></script>
<link rel="stylesheet" href="/assets/index-456.css">
<script src="//cdn.example.com/lib.js"></script>"#;
        let rewritten = rewrite_html_root_paths(html, "/api/preview/p/abc123/");
        assert!(rewritten.contains(r#"src="/api/preview/p/abc123/assets/index-123.js""#));
        assert!(rewritten.contains(r#"href="/api/preview/p/abc123/assets/index-456.css""#));
        assert!(rewritten.contains(r#"src="//cdn.example.com/lib.js""#));
        assert_eq!(rewrite_html_root_paths(&rewritten, "/api/preview/p/abc123/"), rewritten);
    }

    #[test]
    fn rewrites_html_containing_multibyte_unicode_without_panicking() {
        let html = "<title>Earfirst — learn music by ear</title><span class=\"mark\">◗</span><link href=\"/styles.css\">";
        let rewritten = rewrite_html_root_paths(html, "/api/preview/p/abc123/");
        assert!(rewritten.contains("Earfirst — learn music by ear"));
        assert!(rewritten.contains("◗"));
        assert!(rewritten.contains("href=\"/api/preview/p/abc123/styles.css\""));
    }

    #[test]
    fn injects_storage_shim_inside_head_and_preserves_plus_ampersand_paths() {
        let out = String::from_utf8(maybe_rewrite_html(
            "text/html; charset=utf-8",
            "tok",
            b"<html><head><title>App</title></head><body><script>localStorage.getItem('k')</script></body></html>".to_vec(),
        ))
        .unwrap();
        let shim_pos = out.find("data-kageha-storage-shim").expect("shim injected");
        let body_script_pos = out.find("localStorage.getItem").unwrap();
        assert!(shim_pos < body_script_pos);
        assert_eq!(safe_sub_path("assets/c++/a&b%20file.js"), Some(PathBuf::from("assets/c++/a&b file.js")));
    }

    #[test]
    fn rejects_reserved_and_privileged_preview_ports() {
        assert!(validate_preview_port(80).is_err());
        assert!(validate_preview_port(5173).is_err());
        assert!(validate_preview_port(8788).is_err());
        assert_eq!(validate_preview_port(43121).unwrap(), 43121);
    }

    #[test]
    fn static_preview_serves_index_and_blocks_traversal_and_env() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = Connection::open(tmp.path().join("db.sqlite")).unwrap();
        crate::ui_uploads::initialize(&conn).unwrap();
        crate::native_media::initialize(&conn).unwrap();
        crate::ui_workspace::initialize(&conn).unwrap();
        initialize(&conn).unwrap();
        conn.execute_batch("CREATE TABLE ui_sessions(id TEXT PRIMARY KEY); INSERT INTO ui_sessions VALUES ('chat');")
            .unwrap();
        let db = crate::agent_host::DatabaseState::open(conn).unwrap();
        let ws = crate::ui_workspace::open_for_chat(&db, "chat").unwrap();
        let dist = ws.root().join("outputs/demo/dist");
        fs::create_dir_all(dist.join("assets")).unwrap();
        fs::write(
            dist.join("index.html"),
            r#"<!doctype html><script type="module" src="/assets/app.js"></script>"#,
        )
        .unwrap();
        fs::write(dist.join("assets/app.js"), "console.log('ok');").unwrap();
        fs::write(dist.join(".env"), "SECRET=1").unwrap();

        let desc = register_static(&db, "chat", "outputs/demo/dist", Some("Demo App")).unwrap();
        assert_eq!(desc["mode"], "static");
        assert_eq!(desc["title"], "Demo App");
        assert_eq!(desc["url"], format!("/api/preview/p/{}/", desc["token"].as_str().unwrap()));
        let server = crate::http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}{}", server.server_addr(), desc["url"].as_str().unwrap());
        let worker = std::thread::spawn(move || {
            for request in server.incoming_requests().take(3) { handle_request(request).unwrap(); }
        });
        let client = reqwest::blocking::Client::new();
        let index_res = client.get(&url).send().unwrap();
        assert_eq!(index_res.status().as_u16(), 200);
        assert!(index_res.headers()["content-security-policy"].to_str().unwrap().starts_with("sandbox allow-scripts"));
        assert!(!index_res.headers()["content-security-policy"].to_str().unwrap().contains("allow-same-origin"));
        let html = index_res.text().unwrap();
        assert!(html.contains("/assets/app.js"));
        assert!(html.contains("/api/preview/p/"));

        let js_res = client.get(format!("{url}assets/app.js")).send().unwrap();
        assert_eq!(js_res.status().as_u16(), 200);
        assert!(js_res.text().unwrap().contains("console.log('ok')"));

        let env_res = client.get(format!("{url}.env")).send().unwrap();
        assert_eq!(env_res.status().as_u16(), 403);
        worker.join().unwrap();
    }

    #[test]
    fn proxy_preview_uses_webui_origin_and_strips_webui_credentials() {
        let conn = Connection::open_in_memory().unwrap();
        initialize(&conn).unwrap();
        let db = crate::agent_host::DatabaseState::open(conn).unwrap();
        let upstream = crate::http::Server::http("127.0.0.1:0").unwrap();
        let port = upstream.server_addr().to_ip().unwrap().port();
        let upstream_worker = std::thread::spawn(move || {
            for mut request in upstream.incoming_requests().take(2) {
                assert_eq!(request.url(), "/page?q=1");
                assert!(!request.headers().iter().any(|h| h.field.equiv("Cookie") || h.field.equiv("Authorization")));
                if request.method() == &Method::Post {
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    assert_eq!(body, "payload");
                }
                request.respond(Response::from_string("<script src='/assets/app.js'></script>")
                    .with_header(Header::from_bytes("Content-Type", "text/html").unwrap())).unwrap();
            }
        });
        let descriptor = register_proxy(&db, "proxy-contract", port, None, None).unwrap();
        let webui = crate::http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}{}", webui.server_addr(), descriptor["url"].as_str().unwrap());
        let worker = std::thread::spawn(move || {
            for request in webui.incoming_requests().take(3) {
                assert!(crate::webui::public(request, "webui-secret").unwrap().is_none());
            }
        });
        let client = reqwest::blocking::Client::new();
        for method in [reqwest::Method::GET, reqwest::Method::POST] {
            let response = client.request(method, format!("{url}page?q=1"))
                .header("Cookie", "kageha_auth=private").bearer_auth("private").body("payload").send().unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(response.headers()["access-control-allow-origin"], "*");
            assert!(response.text().unwrap().contains(&format!("src='{}assets/app.js'", descriptor["url"].as_str().unwrap())));
        }
        clear(&db, "proxy-contract", false).unwrap();
        assert_eq!(client.get(url).send().unwrap().status(), 404);
        worker.join().unwrap();
        upstream_worker.join().unwrap();
    }

}
