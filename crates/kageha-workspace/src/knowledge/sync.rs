//! Durable source provenance & background synchronization (SSRF-hardened HTTPS + confined folders).
use crate::documents;
use crate::knowledge::store::{Store, WriteFence, MAX_KB_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_REDIRECTS: usize = 5;
const MAX_FETCH_BYTES: usize = 16 * 1024 * 1024;
const MAX_FOLDER_FILES: usize = 512;
const SKIP_DIRS: &[&str] = &[".git", ".hg", ".svn", ".kageha", "node_modules", "target", ".venv", "venv", "__pycache__", "dist", "build"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceBinding {
    pub source_id: String,
    pub binding_version: u64,
    pub workspace: String,
    pub kb: String,
    pub generation: u64,
    pub name: String,
    pub kind: String,
    pub locator: String,
    pub sync_interval_secs: Option<i64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub last_checked: Option<i64>,
    pub last_success: Option<i64>,
    pub next_attempt: Option<i64>,
    pub failure_count: i64,
    pub last_error: Option<String>,
}

#[derive(Debug)]
pub enum FetchOutcome {
    NotModified,
    Fetched { bytes: Vec<u8>, content_type: String, etag: Option<String>, last_modified: Option<String> },
}

fn now_secs() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0) }
fn denied(m: &str) -> io::Error { io::Error::new(io::ErrorKind::PermissionDenied, m) }

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip { IpAddr::V4(v4) => is_public_v4(v4), IpAddr::V6(v6) => is_public_v6(v6) }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let special = (o[0] == 100 && (64..=127).contains(&o[1]))
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] == 0 || o[0] >= 240;
    !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_broadcast() || ip.is_multicast() || ip.is_unspecified() || special)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() { return is_public_v4(v4); }
    let s = ip.segments();
    !(ip.is_loopback() || ip.is_unspecified() || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 || (s[0] == 0x2001 && s[1] == 0x0db8))
}

pub fn validate_and_resolve_public_url(raw: &str) -> io::Result<(reqwest::Url, String, SocketAddr)> {
    let url = reqwest::Url::parse(raw).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid URL"))?;
    if url.scheme() != "https" { return Err(denied("Only public HTTPS URLs are permitted")); }
    if !url.username().is_empty() || url.password().is_some() { return Err(denied("Embedded credentials are not permitted")); }
    let host = url.host_str().filter(|h| !h.is_empty()).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "URL missing host"))?.to_owned();
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".local") || host.ends_with(".internal") {
        return Err(denied("Private or local hostnames are blocked"));
    }
    let addrs: Vec<SocketAddr> = (host.as_str(), url.port_or_known_default().unwrap_or(443))
        .to_socket_addrs().map_err(|e| io::Error::other(format!("DNS failed: {e}")))?.collect();
    if addrs.is_empty() { return Err(io::Error::other("Host resolved to no IPs")); }
    if addrs.iter().any(|a| !is_public_ip(a.ip())) { return Err(denied("Non-public IP address blocked (SSRF)")); }
    Ok((url, host, addrs[0]))
}

pub fn fetch_public_url(raw_url: &str, etag: Option<&str>, last_modified: Option<&str>) -> io::Result<FetchOutcome> {
    tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(io::Error::other)?
        .block_on(fetch_public_url_async(raw_url, etag, last_modified))
}

async fn fetch_public_url_async(raw_url: &str, etag: Option<&str>, last_modified: Option<&str>) -> io::Result<FetchOutcome> {
    use futures_util::StreamExt;
    let mut current = raw_url.to_owned();
    for hop in 0..=MAX_REDIRECTS {
        let (url, host, pinned) = validate_and_resolve_public_url(&current)?;
        let client = reqwest::Client::builder().timeout(Duration::from_secs(15)).no_proxy()
            .redirect(reqwest::redirect::Policy::none()).resolve(&host, pinned).build().map_err(io::Error::other)?;
        let mut req = client.get(url.clone()).header("User-Agent", concat!("Kageha-Knowledge-Sync/", env!("CARGO_PKG_VERSION")));
        if hop == 0 {
            if let Some(t) = etag.filter(|s| !s.is_empty()) { req = req.header("If-None-Match", t); }
            if let Some(m) = last_modified.filter(|s| !s.is_empty()) { req = req.header("If-Modified-Since", m); }
        }
        let resp = req.send().await.map_err(io::Error::other)?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_MODIFIED { return Ok(FetchOutcome::NotModified); }
        if status.is_redirection() {
            if hop == MAX_REDIRECTS { return Err(io::Error::other("Too many redirects")); }
            let loc = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).ok_or_else(|| io::Error::other("Redirect missing Location"))?;
            current = url.join(loc).map_err(|_| io::Error::other("Invalid redirect URL"))?.to_string();
            continue;
        }
        if !status.is_success() { return Err(io::Error::other(format!("HTTP error {status}"))); }
        let hdr = |k: reqwest::header::HeaderName| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let content_type = hdr(reqwest::header::CONTENT_TYPE).and_then(|v| v.split(';').next().map(|s| s.trim().to_owned())).unwrap_or_else(|| "text/plain".into());
        let (next_etag, next_lm) = (hdr(reqwest::header::ETAG), hdr(reqwest::header::LAST_MODIFIED));
        if resp.content_length().is_some_and(|n| n > MAX_FETCH_BYTES as u64) { return Err(io::Error::other("Remote document exceeds 16 MiB")); }
        let (mut bytes, mut stream) = (Vec::new(), resp.bytes_stream());
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(io::Error::other)?;
            if bytes.len() + chunk.len() > MAX_FETCH_BYTES { return Err(io::Error::other("Remote document exceeds 16 MiB")); }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(FetchOutcome::Fetched { bytes, content_type, etag: next_etag, last_modified: next_lm });
    }
    Err(io::Error::other("Redirect limit reached"))
}

fn is_sensitive(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.starts_with(".env") || l.ends_with(".pem") || l.ends_with(".key") || l.ends_with(".p12") || l.ends_with(".pfx")
        || matches!(l.as_str(), "id_rsa" | "id_ed25519") || l.contains("credentials") || l.contains("secret")
}

/// Collision-free, binding-scoped source name preserving file extension and <= 240 bytes.
pub fn scoped_folder_source_name(source_id: &str, rel_path: &str) -> String {
    let mut h = Sha256::new();
    h.update(source_id.as_bytes());
    h.update([0u8]);
    h.update(rel_path.as_bytes());
    let tag = format!("{:x}", h.finalize());
    let prefix = &tag[..8];
    let clean: String = rel_path.chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c })
        .collect();
    let max_clean = 240 - 2 - prefix.len();
    let body = if clean.len() <= max_clean {
        clean
    } else if let Some(ext) = Path::new(&clean).extension().and_then(|e| e.to_str()).filter(|e| e.len() <= 12) {
        let mut end = max_clean.saturating_sub(ext.len() + 1).min(clean.len());
        while !clean.is_char_boundary(end) { end -= 1; }
        format!("{}.{ext}", &clean[..end])
    } else {
        let mut end = max_clean.min(clean.len());
        while !clean.is_char_boundary(end) { end -= 1; }
        clean[..end].to_owned()
    };
    format!("{prefix}__{body}")
}

/// Lists supported confined folder paths without loading file contents into memory.
pub fn list_confined_folder_paths(root: &Path) -> io::Result<Vec<String>> {
    let _ = crate::ReadWorkspace::new(root)?;
    let (mut found, mut stack) = (Vec::new(), vec![String::new()]);
    while let Some(rel_dir) = stack.pop() {
        let dir = if rel_dir.is_empty() { root.to_path_buf() } else { root.join(&rel_dir) };
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if meta.file_type().is_symlink() || name.is_empty() || is_sensitive(&name) { continue; }
            let rel = if rel_dir.is_empty() { name.clone() } else { format!("{rel_dir}/{name}") };
            if meta.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) && !name.starts_with('.') { stack.push(rel); }
            } else if meta.is_file() && meta.len() > 0 && meta.len() <= MAX_FETCH_BYTES as u64 && documents::is_supported_source(&name) {
                found.push(rel);
                if found.len() >= MAX_FOLDER_FILES { break; }
            }
        }
        if found.len() >= MAX_FOLDER_FILES { break; }
    }
    found.sort();
    Ok(found)
}

fn apply_url_fetch(store: &mut Store, b: &SourceBinding, lease: &str, outcome: FetchOutcome, chunking: &str, now: i64, interval: i64) -> io::Result<usize> {
    let existing = store.source(&b.workspace, &b.kb, &b.name).ok();
    let rev = existing.as_ref().map(|s| s.revision).unwrap_or(0);
    match outcome {
        FetchOutcome::NotModified => {
            store.complete_binding_sync(&b.source_id, b.binding_version, lease, b.etag.as_deref(), b.last_modified.as_deref(), now, now + interval)?;
            Ok(0)
        }
        FetchOutcome::Fetched { bytes, content_type, etag, last_modified } => {
            if !store.binding_lease_valid(&b.source_id, b.binding_version, lease)? {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Sync binding changed or lost lease"));
            }
            let prep = crate::knowledge::prepare_source(&b.name, &bytes, &content_type, chunking)?;
            let saved = store.put_prepared(&b.workspace, &b.kb, &b.name, &bytes, &prep, Some(WriteFence { generation: b.generation, expected_revision: Some(rev) }))?;
            let changed = existing.as_ref().is_none_or(|s| s.revision != saved.revision);
            store.complete_binding_sync(&b.source_id, b.binding_version, lease, etag.as_deref(), last_modified.as_deref(), now, now + interval)?;
            Ok(usize::from(changed))
        }
    }
}

pub fn sync_binding(store: &mut Store, b: &SourceBinding, lease: &str) -> io::Result<usize> {
    let (now, interval) = (now_secs(), b.sync_interval_secs.unwrap_or(3600).max(60));
    let fail = |store: &mut Store, err: io::Error| {
        let backoff = (60 * (1i64 << b.failure_count.min(6))).min(3600);
        let _ = store.fail_binding_sync(&b.source_id, b.binding_version, lease, &err.to_string(), now, now + backoff);
        Err(err)
    };
    let check_gen = |store: &Store| -> io::Result<String> {
        let base = store.base(&b.workspace, &b.kb)?;
        if base.generation != b.generation { return Err(io::Error::new(io::ErrorKind::AlreadyExists, "KB generation changed")); }
        Ok(base.chunking)
    };
    match b.kind.as_str() {
        "url" => {
            let chunking = check_gen(store)?;
            match fetch_public_url(&b.locator, b.etag.as_deref(), b.last_modified.as_deref()) {
                Ok(outcome) => apply_url_fetch(store, b, lease, outcome, &chunking, now, interval),
                Err(e) => fail(store, e),
            }
        }
        "folder" => {
            let chunking = check_gen(store)?;
            let root = Path::new(&b.locator);
            let rw = match crate::ReadWorkspace::new(root) { Ok(r) => r, Err(e) => return fail(store, e) };
            let rels = match list_confined_folder_paths(root) { Ok(f) => f, Err(e) => return fail(store, e) };
            let (mut updated, mut total_bytes) = (0usize, 0u64);
            for rel in rels {
                if !store.binding_lease_valid(&b.source_id, b.binding_version, lease)? {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Folder sync binding changed or lost lease"));
                }
                let bytes = match rw.read_bytes_confined(&rel, MAX_FETCH_BYTES) { Ok(d) => d, Err(e) => return fail(store, e) };
                total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                if total_bytes > MAX_KB_BYTES { break; }
                let name = scoped_folder_source_name(&b.source_id, &rel);
                let existing = store.source(&b.workspace, &b.kb, &name).ok();
                let prep = crate::knowledge::prepare_source(&name, &bytes, "application/octet-stream", &chunking)?;
                if existing.as_ref().is_some_and(|s| s.sha256 == prep.sha256) { continue; }
                let rev = existing.map(|s| s.revision).unwrap_or(0);
                store.put_prepared(&b.workspace, &b.kb, &name, &bytes, &prep, Some(WriteFence { generation: b.generation, expected_revision: Some(rev) }))?;
                updated += 1;
            }
            store.complete_binding_sync(&b.source_id, b.binding_version, lease, None, None, now, now + interval)?;
            Ok(updated)
        }
        _ => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ssrf_validator_blocks_loopback_private_metadata_and_non_https() {
        for bad in ["127.0.0.1", "10.0.0.1", "172.16.5.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "::1", "fe80::1", "fc00::1", "::ffff:127.0.0.1"] {
            assert!(!is_public_ip(bad.parse().unwrap()), "{bad}");
        }
        assert!(is_public_ip("93.184.216.34".parse().unwrap()));
        assert!(is_public_ip("2606:2800:220:1:248:1893:25c8:1946".parse().unwrap()));
        for url in ["http://example.com/a.md", "https://u:p@example.com/a", "https://127.0.0.1/s", "https://169.254.169.254/latest", "https://localhost/s"] {
            assert!(validate_and_resolve_public_url(url).is_err(), "{url}");
        }
    }
    #[test]
    fn confined_folder_scan_skips_symlinks_secrets_and_is_idempotent_on_sync() {
        let (dir, outside, store_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(outside.path().join("escaped.txt"), "top secret").unwrap();
        std::fs::write(dir.path().join("guide.md"), "# Guide\nHello world").unwrap();
        std::fs::write(dir.path().join(".env"), "API_KEY=secret").unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/notes.txt"), "nested notes").unwrap();
        #[cfg(unix)] std::os::unix::fs::symlink(outside.path().join("escaped.txt"), dir.path().join("link.txt")).unwrap();
        assert_eq!(list_confined_folder_paths(dir.path()).unwrap(), vec!["guide.md", "sub/notes.txt"]);

        let mut store = Store::open(&store_dir.path().join("kb/store.sqlite")).unwrap();
        store.create("w", "docs", "hierarchical").unwrap();
        store.upsert_binding("folder:docs:1", "w", "docs", 1, "folder-root", "folder", &dir.path().to_string_lossy(), Some(300)).unwrap();
        let c1 = store.claim_due_binding(100, 60, "l1", Some("folder:docs:1")).unwrap().unwrap();
        assert_eq!(sync_binding(&mut store, &c1, "l1").unwrap(), 2);
        let c2 = store.claim_due_binding(200, 60, "l2", Some("folder:docs:1")).unwrap().unwrap();
        assert_eq!(sync_binding(&mut store, &c2, "l2").unwrap(), 0);
        let guide_name = scoped_folder_source_name("folder:docs:1", "guide.md");
        assert_eq!(store.source("w", "docs", &guide_name).unwrap().revision, 1);
        let c3 = store.claim_due_binding(300, 60, "l3", Some("folder:docs:1")).unwrap().unwrap();
        store.delete_binding("w", "docs", "folder:docs:1").unwrap();
        assert!(!store.binding_lease_valid("folder:docs:1", c3.binding_version, "l3").unwrap());
    }
    #[test]
    fn folder_sync_scopes_names_across_bindings_and_nested_separators() {
        let (dir_a, dir_b, store_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::create_dir_all(dir_a.path().join("a")).unwrap();
        std::fs::write(dir_a.path().join("a/b.md"), "nested path content").unwrap();
        std::fs::write(dir_a.path().join("a_b.md"), "underscore path content").unwrap();
        std::fs::write(dir_a.path().join("report.md"), "folder A report").unwrap();
        std::fs::write(dir_b.path().join("report.md"), "folder B report").unwrap();

        let mut store = Store::open(&store_dir.path().join("kb/store.sqlite")).unwrap();
        store.create("w", "docs", "hierarchical").unwrap();
        store.upsert_binding("folder:a", "w", "docs", 1, "a", "folder", &dir_a.path().to_string_lossy(), Some(300)).unwrap();
        store.upsert_binding("folder:b", "w", "docs", 1, "b", "folder", &dir_b.path().to_string_lossy(), Some(300)).unwrap();
        let ba = store.claim_due_binding(100, 60, "la", Some("folder:a")).unwrap().unwrap();
        assert_eq!(sync_binding(&mut store, &ba, "la").unwrap(), 3);
        let bb = store.claim_due_binding(100, 60, "lb", Some("folder:b")).unwrap().unwrap();
        assert_eq!(sync_binding(&mut store, &bb, "lb").unwrap(), 1);

        assert_eq!(store.source("w", "docs", &scoped_folder_source_name("folder:a", "a/b.md")).unwrap().bytes, b"nested path content");
        assert_eq!(store.source("w", "docs", &scoped_folder_source_name("folder:a", "a_b.md")).unwrap().bytes, b"underscore path content");
        assert_eq!(store.source("w", "docs", &scoped_folder_source_name("folder:a", "report.md")).unwrap().bytes, b"folder A report");
        assert_eq!(store.source("w", "docs", &scoped_folder_source_name("folder:b", "report.md")).unwrap().bytes, b"folder B report");
    }
    #[test]
    fn unchanged_url_http_200_reports_zero_updates() {
        let store_dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&store_dir.path().join("kb/store.sqlite")).unwrap();
        store.create("w", "web", "hierarchical").unwrap();
        store.upsert_binding("url:web:1", "w", "web", 1, "notes.md", "url", "https://example.com/notes.md", Some(300)).unwrap();
        let b1 = store.claim_due_binding(100, 60, "l1", Some("url:web:1")).unwrap().unwrap();
        let first = FetchOutcome::Fetched { bytes: b"# Notes\nsame body".to_vec(), content_type: "text/markdown".into(), etag: None, last_modified: None };
        assert_eq!(apply_url_fetch(&mut store, &b1, "l1", first, "hierarchical", 100, 300).unwrap(), 1);
        let b2 = store.claim_due_binding(500, 60, "l2", Some("url:web:1")).unwrap().unwrap();
        let second = FetchOutcome::Fetched { bytes: b"# Notes\nsame body".to_vec(), content_type: "text/markdown".into(), etag: None, last_modified: None };
        assert_eq!(apply_url_fetch(&mut store, &b2, "l2", second, "hierarchical", 500, 300).unwrap(), 0);
        let b3 = store.claim_due_binding(900, 60, "l3", Some("url:web:1")).unwrap().unwrap();
        let third = FetchOutcome::Fetched { bytes: b"# Notes\nupdated body".to_vec(), content_type: "text/markdown".into(), etag: None, last_modified: None };
        assert_eq!(apply_url_fetch(&mut store, &b3, "l3", third, "hierarchical", 900, 300).unwrap(), 1);
    }
}
