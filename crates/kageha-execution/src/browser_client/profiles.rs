//! Read-only discovery of local signed-in browsers (Chromium CDP + macOS AppleScript/JXA).
//! Discovery grants no attachment consent and never launches or restarts a browser.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppleScriptDialect {
    Safari,
    Chromium,
}

impl AppleScriptDialect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Safari => "safari",
            Self::Chromium => "chromium",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    Cdp {
        endpoint: String,
    },
    AppleScript {
        app_name: String,
        dialect: AppleScriptDialect,
    },
    Unavailable {
        hint: String,
    },
}

impl Transport {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Cdp { .. } => "cdp",
            Self::AppleScript { .. } => "applescript",
            Self::Unavailable { .. } => "unavailable",
        }
    }

    pub fn cdp_endpoint(&self) -> Option<&str> {
        match self {
            Self::Cdp { endpoint } => Some(endpoint.as_str()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredBrowser {
    pub id: String,
    pub name: String,
    pub transport: Transport,
    pub running: bool,
    pub cdp_hint: Option<String>,
}

impl DiscoveredBrowser {
    pub fn ready(&self) -> bool {
        !matches!(self.transport, Transport::Unavailable { .. })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "name": self.name,
            "transport": self.transport.kind(),
            "running": self.running,
            "ready": self.ready(),
        });
        match &self.transport {
            Transport::Cdp { .. } => {}
            Transport::AppleScript { app_name, dialect } => {
                obj["app_name"] = json!(app_name);
                obj["dialect"] = json!(dialect.as_str());
            }
            Transport::Unavailable { hint } => {
                obj["hint"] = json!(hint);
            }
        }
        if let Some(hint) = &self.cdp_hint {
            obj["cdp_hint"] = json!(hint);
        }
        obj
    }
}

struct KnownBrowser {
    id: &'static str,
    name: &'static str,
    macos_app: &'static str,
    macos_exe: &'static str,
    macos_data_dir: &'static str,
    linux_exe: &'static str,
    linux_data_dir: &'static str,
}

const KNOWN_CHROMIUM: &[KnownBrowser] = &[
    KnownBrowser {
        id: "chrome",
        name: "Google Chrome",
        macos_app: "Google Chrome",
        macos_exe: "/Google Chrome.app/Contents/MacOS/Google Chrome",
        macos_data_dir: "Google/Chrome",
        linux_exe: "google-chrome",
        linux_data_dir: "google-chrome",
    },
    KnownBrowser {
        id: "chrome-canary",
        name: "Chrome Canary",
        macos_app: "Google Chrome Canary",
        macos_exe: "/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        macos_data_dir: "Google/Chrome Canary",
        linux_exe: "google-chrome-unstable",
        linux_data_dir: "google-chrome-unstable",
    },
    KnownBrowser {
        id: "chrome-beta",
        name: "Chrome Beta",
        macos_app: "Google Chrome Beta",
        macos_exe: "/Google Chrome Beta.app/Contents/MacOS/Google Chrome Beta",
        macos_data_dir: "Google/Chrome Beta",
        linux_exe: "google-chrome-beta",
        linux_data_dir: "google-chrome-beta",
    },
    KnownBrowser {
        id: "comet",
        name: "Comet",
        macos_app: "Comet",
        macos_exe: "/Comet.app/Contents/MacOS/Comet",
        macos_data_dir: "Comet",
        linux_exe: "comet",
        linux_data_dir: "Comet",
    },
    KnownBrowser {
        id: "brave",
        name: "Brave",
        macos_app: "Brave Browser",
        macos_exe: "/Brave Browser.app/Contents/MacOS/Brave Browser",
        macos_data_dir: "BraveSoftware/Brave-Browser",
        linux_exe: "brave-browser",
        linux_data_dir: "BraveSoftware/Brave-Browser",
    },
    KnownBrowser {
        id: "arc",
        name: "Arc",
        macos_app: "Arc",
        macos_exe: "/Arc.app/Contents/MacOS/Arc",
        macos_data_dir: "Arc/User Data",
        linux_exe: "arc",
        linux_data_dir: "arc",
    },
    KnownBrowser {
        id: "edge",
        name: "Microsoft Edge",
        macos_app: "Microsoft Edge",
        macos_exe: "/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        macos_data_dir: "Microsoft Edge",
        linux_exe: "microsoft-edge",
        linux_data_dir: "microsoft-edge",
    },
    KnownBrowser {
        id: "vivaldi",
        name: "Vivaldi",
        macos_app: "Vivaldi",
        macos_exe: "/Vivaldi.app/Contents/MacOS/Vivaldi",
        macos_data_dir: "Vivaldi",
        linux_exe: "vivaldi",
        linux_data_dir: "vivaldi",
    },
    KnownBrowser {
        id: "opera",
        name: "Opera",
        macos_app: "Opera",
        macos_exe: "/Opera.app/Contents/MacOS/Opera",
        macos_data_dir: "com.operasoftware.Opera",
        linux_exe: "opera",
        linux_data_dir: "opera",
    },
    KnownBrowser {
        id: "dia",
        name: "Dia",
        macos_app: "Dia",
        macos_exe: "/Dia.app/Contents/MacOS/Dia",
        macos_data_dir: "Dia/User Data",
        linux_exe: "dia",
        linux_data_dir: "dia",
    },
    KnownBrowser {
        id: "helium",
        name: "Helium",
        macos_app: "Helium",
        macos_exe: "/Helium.app/Contents/MacOS/Helium",
        macos_data_dir: "net.imput.helium",
        linux_exe: "helium",
        linux_data_dir: "helium",
    },
    KnownBrowser {
        id: "chromium",
        name: "Chromium",
        macos_app: "Chromium",
        macos_exe: "/Chromium.app/Contents/MacOS/Chromium",
        macos_data_dir: "Chromium",
        linux_exe: "chromium",
        linux_data_dir: "chromium",
    },
];

const RESERVED_IDS: &[&str] = &[
    "private",
    "alternate",
    "headless",
    "selected",
    "signed_in",
    "signed-in",
    "personal",
    "machine",
    "docker",
    "remote",
    "embedded",
    "lightpanda",
    "http",
    "electron",
    "desktop",
    "webview",
    "webkit",
];

const CDP_HINT: &str =
    "Enable chrome://inspect/#remote-debugging (or launch with --remote-debugging-port) for full CDP and live panel preview.";

pub fn is_valid_slug(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 24
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

fn slugify(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 24 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    (is_valid_slug(&trimmed) && !RESERVED_IDS.contains(&trimmed.as_str())).then_some(trimmed)
}

fn known_by_id(id: &str) -> Option<&'static KnownBrowser> {
    KNOWN_CHROMIUM.iter().find(|entry| entry.id == id)
}

pub fn display_name(id: &str) -> String {
    if id == "safari" {
        return "Safari".into();
    }
    if id == "cdp" {
        return "Custom CDP".into();
    }
    if let Some(known) = known_by_id(id) {
        return known.name.into();
    }
    id.split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Resolves the macOS application bundle name for a discovered browser profile ID.
pub fn macos_app_name(id: &str) -> Option<String> {
    if id == "safari" {
        return Some("Safari".into());
    }
    if let Some(known) = known_by_id(id) {
        return Some(known.macos_app.into());
    }
    discover_all().into_iter().find(|b| b.id == id).and_then(|b| match b.transport {
        Transport::AppleScript { app_name, .. } => Some(app_name),
        _ => None,
    })
}

/// Validates a loopback CDP HTTP or WebSocket endpoint and returns its port.
pub fn loopback_endpoint_port(endpoint: &str) -> Option<u16> {
    let rest = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("ws://"))?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.contains('@') || path.contains('?') {
        return None;
    }
    let (host, port_str) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (h, tail) = bracketed.split_once(']')?;
        (h, tail.strip_prefix(':')?)
    } else {
        authority.rsplit_once(':')?
    };
    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    (port > 0).then_some(port)
}

pub fn loopback_port_listening(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addrs = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
    ];
    addrs
        .iter()
        .any(|addr| TcpStream::connect_timeout(addr, Duration::from_millis(80)).is_ok())
}

pub fn parse_devtools_active_port(content: &str) -> Option<(u16, String)> {
    let mut lines = content.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    if port == 0 || !path.starts_with("/devtools/browser/") || path.len() > 128 {
        return None;
    }
    if path.chars().any(char::is_control) {
        return None;
    }
    Some((port, format!("ws://127.0.0.1:{port}{path}")))
}

fn parse_env_endpoints_from(
    combined: Option<&str>,
    chrome: Option<&str>,
    comet: Option<&str>,
) -> BTreeMap<String, String> {
    let mut endpoints = BTreeMap::new();
    if let Some(raw) = combined.map(str::trim).filter(|v| !v.is_empty()) {
        if raw.starts_with('{') {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
                for (key, value) in map {
                    let id = key.trim().to_ascii_lowercase();
                    if let Some(url) = value.as_str().map(str::trim) {
                        if (is_valid_slug(&id) || id == "cdp") && loopback_endpoint_port(url).is_some() {
                            endpoints.insert(id, url.to_owned());
                        }
                    }
                }
            }
        } else {
            for entry in raw.split(',') {
                if let Some((key, url)) = entry.split_once('=') {
                    let id = key.trim().to_ascii_lowercase();
                    let url = url.trim();
                    if (is_valid_slug(&id) || id == "cdp") && loopback_endpoint_port(url).is_some() {
                        endpoints.insert(id, url.to_owned());
                    }
                }
            }
        }
    }
    for (id, raw) in [("chrome", chrome), ("comet", comet)] {
        if let Some(url) = raw.map(str::trim).filter(|v| !v.is_empty()) {
            if loopback_endpoint_port(url).is_some() {
                endpoints.entry(id.into()).or_insert_with(|| url.to_owned());
            }
        }
    }
    endpoints
}

fn env_endpoints() -> BTreeMap<String, String> {
    parse_env_endpoints_from(
        std::env::var("KAGEHA_BROWSER_ENDPOINTS").ok().as_deref(),
        std::env::var("KAGEHA_CHROME_CDP_ENDPOINT").ok().as_deref(),
        std::env::var("KAGEHA_COMET_CDP_ENDPOINT").ok().as_deref(),
    )
}

fn is_helper_process(executable: &str, line: &str) -> bool {
    executable.contains(".framework/")
        || executable.contains(" Helper")
        || line.contains(" --type=")
}

fn is_kageha_owned_process(line: &str, state_dir: Option<&str>) -> bool {
    if line.contains("--keep-private-chromium") || line.contains("--watch-owned-chromium") {
        return true;
    }
    if let Some(dir) = state_dir.filter(|d| !d.is_empty()) {
        if line.contains(dir) {
            return true;
        }
    }
    line.contains("private-profiles/") && line.contains("--headless")
}

fn extract_debug_port(line: &str) -> Option<u16> {
    let args = line.split_whitespace().collect::<Vec<_>>();
    args.iter()
        .enumerate()
        .find_map(|(i, arg)| {
            arg.strip_prefix("--remote-debugging-port=")
                .or_else(|| {
                    (*arg == "--remote-debugging-port")
                        .then(|| args.get(i + 1).copied())
                        .flatten()
                })
                .and_then(|v| v.parse::<u16>().ok())
        })
        .filter(|port| *port > 0)
}

fn match_known_process(executable: &str) -> Option<&'static KnownBrowser> {
    KNOWN_CHROMIUM.iter().find(|browser| {
        executable.ends_with(browser.macos_exe)
            || executable == browser.linux_exe
            || executable.ends_with(&format!("/{}", browser.linux_exe))
    })
}

fn generic_browser_slug(executable: &str) -> Option<(String, String)> {
    // macOS bundle: /Applications/Foo.app/Contents/MacOS/Foo
    if let Some(pos) = executable.find(".app/Contents/MacOS/") {
        let prefix = &executable[..pos];
        let app_name = prefix.rsplit('/').next()?.trim();
        let slug = slugify(app_name)?;
        return Some((slug, app_name.to_owned()));
    }
    let bin = executable.rsplit('/').next()?.trim();
    if bin.is_empty() || bin.starts_with("kageha") {
        return None;
    }
    let slug = slugify(bin)?;
    let name = display_name(&slug);
    Some((slug, name))
}

struct ProcessScan {
    cdp: BTreeMap<String, (String, String)>, // id -> (name, endpoint)
    running_known: BTreeSet<String>,         // known Chromium ids currently running
    safari_running: bool,
}

fn parse_processes(commands: &str, state_dir: Option<&str>) -> ProcessScan {
    let mut scan = ProcessScan {
        cdp: BTreeMap::new(),
        running_known: BTreeSet::new(),
        safari_running: false,
    };
    for line in commands.lines() {
        let line = line.trim();
        if line.is_empty() || is_kageha_owned_process(line, state_dir) {
            continue;
        }
        let executable = line.split_once(" --").map_or(line, |(exe, _)| exe).trim();
        if is_helper_process(executable, line) {
            continue;
        }
        if executable.ends_with("/Safari.app/Contents/MacOS/Safari") {
            scan.safari_running = true;
            continue;
        }
        if let Some(known) = match_known_process(executable) {
            scan.running_known.insert(known.id.into());
            if let Some(port) = extract_debug_port(line) {
                scan.cdp
                    .entry(known.id.into())
                    .or_insert_with(|| (known.name.into(), format!("http://127.0.0.1:{port}")));
            }
            continue;
        }
        if let Some(port) = extract_debug_port(line) {
            if let Some((slug, name)) = generic_browser_slug(executable) {
                scan.cdp
                    .entry(slug)
                    .or_insert_with(|| (name, format!("http://127.0.0.1:{port}")));
            }
        }
    }
    scan
}

fn scan_devtools_ports_in(
    base: &Path,
    check_listening: bool,
) -> BTreeMap<String, (String, String)> {
    let mut found: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut known_paths: BTreeSet<PathBuf> = BTreeSet::new();

    for browser in KNOWN_CHROMIUM {
        let rel = if cfg!(target_os = "macos") {
            browser.macos_data_dir
        } else {
            browser.linux_data_dir
        };
        let candidate = base.join(rel).join("DevToolsActivePort");
        known_paths.insert(candidate.clone());
        if let Ok(content) = fs::read_to_string(&candidate) {
            if let Some((port, ws)) = parse_devtools_active_port(&content) {
                if !check_listening || loopback_port_listening(port) {
                    found
                        .entry(browser.id.into())
                        .or_insert_with(|| (browser.name.into(), ws));
                }
            }
        }
    }

    // Shallow scan (depth 1 and 2) for any other Chromium-based browser fork.
    let Ok(entries) = fs::read_dir(base) else {
        return found;
    };
    for entry in entries.flatten().take(256) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_string();
        if dir_name.starts_with('.') || dir_name.to_ascii_lowercase().contains("kageha") {
            continue;
        }
        let candidates = [
            (path.join("DevToolsActivePort"), dir_name.clone()),
            (path.join("User Data").join("DevToolsActivePort"), dir_name.clone()),
        ];
        for (file, label) in candidates {
            if known_paths.contains(&file) || !file.is_file() {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&file) {
                if let Some((port, ws)) = parse_devtools_active_port(&content) {
                    if !check_listening || loopback_port_listening(port) {
                        if let Some(slug) = slugify(&label) {
                            found
                                .entry(slug.clone())
                                .or_insert_with(|| (display_name(&slug), ws));
                        }
                    }
                }
            }
        }
    }
    found
}

fn data_root() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support"))
    } else {
        Some(
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config")),
        )
    }
}

fn ps_commands() -> String {
    Command::new("/bin/ps")
        .args([
            "-ww",
            "-u",
            &unsafe { libc::geteuid() }.to_string(),
            "-o",
            "command=",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success() && o.stdout.len() < 2 * 1024 * 1024)
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Discovers all local signed-in browsers (CDP Chromium + macOS Safari & JXA fallback).
/// Cached for 3 seconds so browser preview polling stays fast.
pub fn discover_all() -> Vec<DiscoveredBrowser> {
    static CACHE: OnceLock<Mutex<Option<(Instant, Vec<DiscoveredBrowser>)>>> = OnceLock::new();
    let Ok(mut cache) = CACHE.get_or_init(Default::default).lock() else {
        return Vec::new();
    };
    if let Some((at, list)) = &*cache {
        if at.elapsed() < Duration::from_secs(20) {
            return list.clone();
        }
    }

    let state_dir = std::env::var("KAGEHA_BROWSER_STATE_DIR").ok();
    let scan = parse_processes(&ps_commands(), state_dir.as_deref());
    let mut by_id: BTreeMap<String, DiscoveredBrowser> = BTreeMap::new();

    // 1. Explicit env overrides (highest priority).
    for (id, endpoint) in env_endpoints() {
        let listening = loopback_endpoint_port(&endpoint).is_some_and(loopback_port_listening);
        let running = listening || scan.running_known.contains(&id);
        let name = display_name(&id);
        let transport = if listening {
            Transport::Cdp { endpoint }
        } else {
            Transport::Unavailable {
                hint: format!("Configured endpoint for {name} is not listening."),
            }
        };
        by_id.insert(
            id.clone(),
            DiscoveredBrowser {
                id,
                name,
                transport,
                running,
                cdp_hint: None,
            },
        );
    }

    // 2. Running processes with explicit --remote-debugging-port.
    for (id, (name, endpoint)) in scan.cdp {
        if by_id.contains_key(&id) {
            continue;
        }
        if loopback_endpoint_port(&endpoint).is_some_and(loopback_port_listening) {
            by_id.insert(
                id.clone(),
                DiscoveredBrowser {
                    id,
                    name,
                    transport: Transport::Cdp { endpoint },
                    running: true,
                    cdp_hint: None,
                },
            );
        }
    }

    // 3. DevToolsActivePort scan (Chrome 136+ chrome://inspect/#remote-debugging, Comet, Brave, Arc, Edge, forks).
    if let Some(root) = data_root() {
        for (id, (name, endpoint)) in scan_devtools_ports_in(&root, true) {
            if by_id.contains_key(&id) {
                continue;
            }
            by_id.insert(
                id.clone(),
                DiscoveredBrowser {
                    id,
                    name,
                    transport: Transport::Cdp { endpoint },
                    running: true,
                    cdp_hint: None,
                },
            );
        }
    }

    // 4. macOS Tier 2: Safari & running non-CDP Chromium browsers via AppleScript/JXA.
    #[cfg(target_os = "macos")]
    {
        if Path::new("/Applications/Safari.app").exists() {
            by_id.entry("safari".into()).or_insert(DiscoveredBrowser {
                id: "safari".into(),
                name: "Safari".into(),
                transport: Transport::AppleScript {
                    app_name: "Safari".into(),
                    dialect: AppleScriptDialect::Safari,
                },
                running: scan.safari_running,
                cdp_hint: None,
            });
        }
        for id in &scan.running_known {
            if by_id.contains_key(id) {
                continue;
            }
            if let Some(known) = known_by_id(id) {
                by_id.insert(
                    id.clone(),
                    DiscoveredBrowser {
                        id: id.clone(),
                        name: known.name.into(),
                        transport: Transport::AppleScript {
                            app_name: known.macos_app.into(),
                            dialect: AppleScriptDialect::Chromium,
                        },
                        running: true,
                        cdp_hint: Some(CDP_HINT.into()),
                    },
                );
            }
        }
    }

    let mut list: Vec<DiscoveredBrowser> = by_id.into_values().collect();
    // Sort: CDP first, then running AppleScript, then non-running, then alphabetically by id.
    list.sort_by(|a, b| {
        let rank = |item: &DiscoveredBrowser| -> u8 {
            match (&item.transport, item.running) {
                (Transport::Cdp { .. }, true) => 0,
                (Transport::Cdp { .. }, false) => 1,
                (Transport::AppleScript { .. }, true) => 2,
                (Transport::AppleScript { .. }, false) => 3,
                (Transport::Unavailable { .. }, _) => 4,
            }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.id.cmp(&b.id))
    });

    *cache = Some((Instant::now(), list.clone()));
    list
}

/// Look up a single discovered browser by id (case-insensitive).
pub fn find(id: &str) -> Option<DiscoveredBrowser> {
    let needle = id.trim().to_ascii_lowercase();
    discover_all().into_iter().find(|b| b.id == needle)
}

/// Backwards-compatible map of CDP-ready profile id -> loopback endpoint.
pub fn discover() -> BTreeMap<String, String> {
    discover_all()
        .into_iter()
        .filter_map(|b| Some((b.id, b.transport.cdp_endpoint()?.to_owned())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_known_and_generic_chromium_ports_while_skipping_helpers_and_owned() {
        let ps = "\
/Applications/Comet.app/Contents/MacOS/Comet --remote-debugging-port=9411 --foo
/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --remote-debugging-port 9512 --foo
/Applications/Brave Browser.app/Contents/MacOS/Brave Browser --remote-debugging-port=9333
/Applications/Thorium.app/Contents/MacOS/Thorium --remote-debugging-port=9444
/Applications/Arc.app/Contents/MacOS/Arc --foo
/Applications/Safari.app/Contents/MacOS/Safari
/Applications/Comet.app/Contents/Frameworks/Comet Helper --remote-debugging-port=1234
/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --type=renderer --remote-debugging-port=5555
/Applications/Chromium.app/Contents/MacOS/Chromium --headless --user-data-dir=/tmp/kageha-state/private-profiles/abc --remote-debugging-port=9666
";
        let scan = parse_processes(ps, Some("/tmp/kageha-state"));
        assert_eq!(scan.cdp.get("comet").unwrap().1, "http://127.0.0.1:9411");
        assert_eq!(scan.cdp.get("chrome").unwrap().1, "http://127.0.0.1:9512");
        assert_eq!(scan.cdp.get("brave").unwrap().1, "http://127.0.0.1:9333");
        assert_eq!(scan.cdp.get("thorium").unwrap().1, "http://127.0.0.1:9444");
        assert_eq!(scan.cdp.len(), 4);
        assert!(scan.running_known.contains("arc"));
        assert!(scan.safari_running);
    }

    #[test]
    fn normal_pipes_and_zero_ports_are_not_cdp_attachable() {
        let ps = "\
/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --remote-debugging-pipe
/Applications/Comet.app/Contents/MacOS/Comet --remote-debugging-port=0
";
        let scan = parse_processes(ps, None);
        assert!(scan.cdp.is_empty());
        assert!(scan.running_known.contains("chrome"));
        assert!(scan.running_known.contains("comet"));
    }

    #[test]
    fn scans_devtools_active_port_for_known_and_custom_chromium_forks() {
        let dir = tempfile::tempdir().unwrap();
        let brave_rel = if cfg!(target_os = "macos") {
            "BraveSoftware/Brave-Browser"
        } else {
            "BraveSoftware/Brave-Browser"
        };
        let brave = dir.path().join(brave_rel);
        fs::create_dir_all(&brave).unwrap();
        fs::write(
            brave.join("DevToolsActivePort"),
            "9222\n/devtools/browser/11111111-2222-3333-4444-555555555555\n",
        )
        .unwrap();

        let custom = dir.path().join("MyFork").join("User Data");
        fs::create_dir_all(&custom).unwrap();
        fs::write(
            custom.join("DevToolsActivePort"),
            "9229\n/devtools/browser/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee\n",
        )
        .unwrap();

        let found = scan_devtools_ports_in(dir.path(), false);
        assert_eq!(
            found.get("brave").unwrap().1,
            "ws://127.0.0.1:9222/devtools/browser/11111111-2222-3333-4444-555555555555"
        );
        assert_eq!(
            found.get("myfork").unwrap().1,
            "ws://127.0.0.1:9229/devtools/browser/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        );
    }

    #[test]
    fn parses_json_and_csv_env_endpoints_loopback_only() {
        let json_map = parse_env_endpoints_from(
            Some(r#"{"brave":"http://127.0.0.1:9222","bad":"http://example.com:9222"}"#),
            Some("http://127.0.0.1:9555"),
            None,
        );
        assert_eq!(json_map.get("brave").unwrap(), "http://127.0.0.1:9222");
        assert_eq!(json_map.get("chrome").unwrap(), "http://127.0.0.1:9555");
        assert!(!json_map.contains_key("bad"));

        let csv_map = parse_env_endpoints_from(
            Some("edge=http://localhost:9333,dia=ws://127.0.0.1:9444/devtools/browser/11111111-2222-3333-4444-555555555555"),
            None,
            None,
        );
        assert_eq!(csv_map.get("edge").unwrap(), "http://localhost:9333");
        assert!(csv_map.contains_key("dia"));
    }
}
