//! Compact cross-platform desktop overlay engine (native Linux X11 HUD + WebUI stage).
use crate::{ui_global_events, ui_store::ApiResult, webui::Database};
use serde_json::{json, Value};
use std::{collections::HashMap, io, path::{Path, PathBuf}, sync::{mpsc, Mutex, OnceLock}, time::{Duration, Instant}};

const MAX_SHAPES: usize = 128;

#[derive(Clone)]
struct Entry { id: String, spec: Value, exp: Option<Instant> }
#[derive(Clone)]
struct Caption { role: String, state: String, text: String, exp: Instant }
#[derive(Clone)]
struct Doc { rev: u64, w: u32, h: u32, pill: bool, items: Vec<Entry>, cap: Option<Caption> }

impl Default for Doc {
    fn default() -> Self { Self { rev: 0, w: 1440, h: 900, pill: true, items: Vec::new(), cap: None } }
}

impl Doc {
    fn purge(&mut self) {
        let now = Instant::now();
        self.items.retain(|e| e.exp.is_none_or(|t| t > now));
        if self.cap.as_ref().is_some_and(|c| c.exp <= now) { self.cap = None; }
    }
    fn to_json(&self) -> Value {
        let now = Instant::now();
        let cap = self.cap.as_ref().filter(|c| c.exp > now).map(|c| {
            json!({"role": c.role, "state": c.state, "text": c.text, "remaining_ms": c.exp.saturating_duration_since(now).as_millis() as u64})
        });
        json!({
            "revision": self.rev, "width": self.w, "height": self.h, "dismiss_pill": self.pill,
            "shapes": self.items.iter().map(|e| e.spec.clone()).collect::<Vec<_>>(),
            "live_caption": cap,
        })
    }
}

static STORE: OnceLock<Mutex<HashMap<String, Doc>>> = OnceLock::new();
fn store() -> &'static Mutex<HashMap<String, Doc>> { STORE.get_or_init(|| Mutex::new(HashMap::new())) }

pub(crate) fn stage_html() -> &'static str { include_str!("../assets/overlay_stage.html") }

pub(crate) fn state_for_chat(chat: &str) -> Value {
    let mut map = store().lock().unwrap_or_else(|e| e.into_inner());
    let host_cap = map.get("__host__").and_then(|h| h.cap.as_ref()).filter(|c| c.exp > Instant::now()).cloned();
    let doc = map.entry(chat.to_owned()).or_default();
    doc.purge();
    if doc.cap.is_none() && host_cap.is_some() {
        let mut merged = doc.clone();
        merged.cap = host_cap;
        return merged.to_json();
    }
    doc.to_json()
}

pub(crate) fn clear_chat(chat: &str) -> Value {
    let state = {
        let mut map = store().lock().unwrap_or_else(|e| e.into_inner());
        let doc = map.entry(chat.to_owned()).or_default();
        doc.items.clear(); doc.cap = None; doc.rev = doc.rev.wrapping_add(1).max(1);
        doc.to_json()
    };
    ui_global_events::publish("overlay_update", Some(chat), state.clone());
    #[cfg(target_os = "linux")]
    native_x11::sync(&state, None);
    state
}

fn ttl(v: &Value, def_ms: Option<u64>) -> Option<Instant> {
    v["ttl_ms"].as_u64().or(def_ms).filter(|&ms| ms > 0).map(|ms| Instant::now() + Duration::from_millis(ms.clamp(250, 3_600_000)))
}

fn apply_draw(doc: &mut Doc, args: &Value, size: Option<(u32, u32)>) -> (usize, usize) {
    doc.purge();
    if let Some((w, h)) = size.filter(|(w, h)| *w > 0 && *h > 0) { doc.w = w; doc.h = h; }
    else if doc.rev == 0 { if let Some((w, h)) = crate::computer_host::display_dimensions() { doc.w = w; doc.h = h; } }
    if let Some(p) = args["dismiss_pill"].as_bool() { doc.pill = p; }
    if args["shape"].as_str() == Some("live_caption") {
        let t = args["text"].as_str().unwrap_or("").trim();
        doc.cap = (!t.is_empty()).then(|| Caption {
            role: args["role"].as_str().unwrap_or("assistant").into(),
            state: args["state"].as_str().unwrap_or("speaking").into(),
            text: t.chars().take(240).collect(),
            exp: ttl(args, Some(6000)).unwrap_or_else(|| Instant::now() + Duration::from_secs(6)),
        });
        doc.rev = doc.rev.wrapping_add(1).max(1);
        return (1, doc.items.len());
    }
    if args["replace"] == true { doc.items.clear(); }
    for id in args["erase_ids"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if id == "__live_caption" { doc.cap = None; } else { doc.items.retain(|e| e.id != id); }
    }
    let stagger = args["stagger_ms"].as_u64().unwrap_or(0).min(2000);
    let raw = args["shapes"].as_array().cloned().unwrap_or_else(|| if args["shape"].is_string() { vec![args.clone()] } else { vec![] });
    let mut drawn = 0;
    for (idx, mut item) in raw.into_iter().take(MAX_SHAPES).enumerate() {
        if !item["shape"].is_string() { continue; }
        if let Some(obj) = item.as_object_mut() {
            for k in ["window_id", "fit_window", "presentation", "fullscreen", "style", "ttl_ms"] {
                if !obj.contains_key(k) && !args[k].is_null() { obj.insert(k.into(), args[k].clone()); }
            }
            if stagger > 0 && !obj.contains_key("delay_ms") { obj.insert("delay_ms".into(), json!((idx as u64) * stagger)); }
            let id = obj.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                .map(str::to_owned).unwrap_or_else(|| format!("ov-{}-{}", doc.rev + 1, idx));
            obj.insert("id".into(), json!(id));
            if let Some(b) = obj.get("window_id").and_then(Value::as_u64).and_then(crate::computer_host::window_bounds) {
                obj.insert("window_bounds".into(), b);
            }
            let spec = Value::Object(obj.clone());
            let exp = ttl(&spec, None);
            if let Some(pos) = doc.items.iter().position(|e| e.id == id) { doc.items[pos] = Entry { id, spec, exp }; }
            else { if doc.items.len() >= MAX_SHAPES { doc.items.remove(0); } doc.items.push(Entry { id, spec, exp }); }
            drawn += 1;
        }
    }
    doc.rev = doc.rev.wrapping_add(1).max(1);
    (drawn, doc.items.len())
}

fn snapshot_path(chat: &str, args: &Value) -> PathBuf {
    if let Some(p) = args["snapshot_path"].as_str().filter(|s| !s.is_empty()) { return PathBuf::from(p); }
    let dir = crate::computer_host::captures_dir().unwrap_or_else(|| std::env::temp_dir().join("kageha-overlay"));
    let _ = std::fs::create_dir_all(&dir);
    let safe: String = chat.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(40).collect();
    dir.join(format!("overlay-{}.png", if safe.is_empty() { "preview" } else { &safe }))
}

pub(crate) fn tool(chat: &str, name: &str, args: &Value, size: Option<(u32, u32)>) -> io::Result<String> {
    if name == "overlay_clear" {
        let s = clear_chat(chat);
        return Ok(json!({"status": "ok", "result": {"ok": true, "cleared": true, "revision": s["revision"]}}).to_string());
    }
    let (drawn, active, state) = {
        let mut map = store().lock().unwrap_or_else(|e| e.into_inner());
        let doc = map.entry(chat.to_owned()).or_default();
        let (d, a) = apply_draw(doc, args, size);
        (d, a, doc.to_json())
    };
    ui_global_events::publish("overlay_update", Some(chat), state.clone());
    let snap = snapshot_path(chat, args);
    #[cfg(target_os = "linux")]
    let native = native_x11::sync(&state, Some(&snap));
    #[cfg(not(target_os = "linux"))]
    let native = false;
    let mut res = json!({"ok": true, "drawn": drawn, "active_shapes": active, "revision": state["revision"], "native_overlay": native});
    if native && snap.is_file() { res["snapshot_path"] = json!(snap); }
    Ok(json!({"status": "ok", "result": res}).to_string())
}

#[cfg(all(feature = "computer", not(target_os = "macos")))]
pub(crate) fn project_host(payload: Value) -> io::Result<Value> {
    let state = {
        let mut map = store().lock().unwrap_or_else(|e| e.into_inner());
        let doc = map.entry("__host__".into()).or_default();
        let _ = apply_draw(doc, &payload, None);
        doc.to_json()
    };
    ui_global_events::publish("overlay_update", None, state.clone());
    #[cfg(target_os = "linux")]
    native_x11::sync(&state, None);
    Ok(json!({"ok": true, "revision": state["revision"]}))
}

#[cfg(all(feature = "computer", not(target_os = "macos")))]
pub(crate) fn clear_host(id: &str) -> io::Result<()> {
    project_host(json!({"erase_ids": [id]})).map(|_| ())
}

struct CaptureSlot { req_id: String, chat: String, tx: mpsc::Sender<Value> }
static CAPTURE_SLOT: OnceLock<Mutex<Option<CaptureSlot>>> = OnceLock::new();
fn capture_slot() -> &'static Mutex<Option<CaptureSlot>> { CAPTURE_SLOT.get_or_init(|| Mutex::new(None)) }
pub(crate) fn capture_active() -> bool { capture_slot().lock().is_ok_and(|g| g.is_some()) }

pub(crate) fn deliver_desktop_point(item: Value) -> bool {
    let Some(req_id) = item["request_id"].as_str() else { return false; };
    let tx = capture_slot().lock().unwrap_or_else(|e| e.into_inner())
        .take_if(|s| s.req_id == req_id).map(|s| s.tx);
    tx.is_some_and(|s| s.send(item).is_ok())
}

pub(crate) fn cancel_desktop_capture(chat: &str, req_id: Option<&str>) -> Value {
    let prev = capture_slot().lock().unwrap_or_else(|e| e.into_inner())
        .take_if(|s| s.chat == chat && req_id.is_none_or(|id| s.req_id == id));
    let Some(slot) = prev else { return json!({"ok": true, "cancelled": false}); };
    let _ = slot.tx.send(json!({"kind": "desktop_point", "request_id": slot.req_id, "cancelled": true}));
    let _ = crate::computer_host::overlay_capture_rpc(json!({"cancel": true, "request_id": slot.req_id}));
    #[cfg(target_os = "linux")]
    native_x11::cancel_capture(&slot.req_id);
    json!({"ok": true, "cancelled": true, "request_id": slot.req_id})
}

fn read_verified_png(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path).ok()?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > 16 * 1024 * 1024 { return None; }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= 16 * 1024 * 1024 && bytes.starts_with(b"\x89PNG\r\n\x1a\n")).then_some(bytes)
}

fn finalize_desktop_point(db: &Database, chat: &str, raw: &Value, expected_snap: &Path) -> ApiResult<Value> {
    if raw["cancelled"] == true { return Ok(json!({"ok": true, "cancelled": true})); }
    let id = format!("dp-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
    let rect: Vec<i64> = raw["rect"].as_array().map(|a| a.iter().filter_map(Value::as_i64).take(4).collect())
        .filter(|v: &Vec<i64>| v.len() == 4).unwrap_or_else(|| vec![0, 0, 0, 0]);
    let (attachment, preview_url) = match read_verified_png(expected_snap) {
        Some(bytes) => {
            let saved = crate::ui_uploads::save_input(db, chat, &format!("desktop-point-{id}.png"), &bytes)
                .map_err(|e| (500, format!("Could not store desktop capture: {e}")))?;
            let url = saved["path"].as_str().map(|p| json!(format!("/api/sessions/{chat}/files/{p}"))).unwrap_or(Value::Null);
            (saved, url)
        }
        None => (Value::Null, Value::Null),
    };
    let capture = json!({
        "id": id, "window_id": raw["window_id"].as_u64().unwrap_or(0),
        "app": raw["app"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Desktop").chars().take(80).collect::<String>(),
        "title": raw["title"].as_str().map(str::trim).unwrap_or("").chars().take(120).collect::<String>(),
        "rect": rect, "attachment": attachment, "preview_url": preview_url,
    });
    ui_global_events::publish("desktop_point_ready", Some(chat), capture.clone());
    Ok(json!({"ok": true, "cancelled": false, "capture": capture}))
}

pub(crate) fn capture_desktop_point(db: &Database, chat: &str, body: &Value) -> ApiResult<Value> {
    if body["cancel"] == true { return Ok(cancel_desktop_capture(chat, body["request_id"].as_str())); }
    let req_id = format!("cap-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let (tx, rx) = mpsc::channel::<Value>();
    {
        let mut g = capture_slot().lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some() { return Err((409, "Desktop capture already in progress".into())); }
        *g = Some(CaptureSlot { req_id: req_id.clone(), chat: chat.to_owned(), tx });
    }
    let dir = crate::computer_host::captures_dir().unwrap_or_else(|| std::env::temp_dir().join("kageha-overlay"));
    let _ = std::fs::create_dir_all(&dir);
    let snap = dir.join(format!("spatial-{req_id}.png"));
    struct Guard(String, PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = capture_slot().lock().unwrap_or_else(|e| e.into_inner()).take_if(|s| s.req_id == self.0);
            let _ = std::fs::remove_file(&self.1);
        }
    }
    let _guard = Guard(req_id.clone(), snap.clone());

    #[cfg(target_os = "macos")]
    {
        crate::computer_host::overlay_capture_rpc(json!({"request_id": req_id, "snapshot_path": snap}))
            .map_err(|e| (503, format!("Desktop capture unavailable: {e}")))?;
        crate::ui_surfaces::ensure_overlay_watcher(db.clone());
    }
    #[cfg(target_os = "linux")]
    native_x11::start_capture(&req_id, &snap).ok_or_else(|| (503, "Linux X11 overlay helper unavailable for desktop capture".into()))?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    { let _ = rx; return Err((501, "Desktop spatial capture is supported on macOS and Linux X11".into())); }

    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(raw) => finalize_desktop_point(db, chat, &raw, &snap),
        Err(_) => {
            let _ = crate::computer_host::overlay_capture_rpc(json!({"cancel": true, "request_id": req_id}));
            #[cfg(target_os = "linux")]
            native_x11::cancel_capture(&req_id);
            Ok(json!({"ok": true, "cancelled": true, "timed_out": true}))
        }
    }
}

#[cfg(target_os = "linux")]
mod native_x11 {
    use super::*;
    use std::{collections::BTreeSet, io::{BufRead, BufReader, Write}, path::Path, process::{Child, ChildStdin, Command, Stdio}, sync::Arc};
    struct Helper { stdin: Mutex<ChildStdin>, sync_mu: Mutex<()>, sync_rx: Mutex<mpsc::Receiver<String>>, child: Mutex<Child>, _dir: tempfile::TempDir }
    static HELPER: OnceLock<Mutex<Option<Arc<Helper>>>> = OnceLock::new();

    fn helper() -> Option<Arc<Helper>> {
        let mut g = HELPER.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|h| h.child.lock().ok().and_then(|mut c| c.try_wait().ok().flatten()).is_some()) { *g = None; }
        if g.is_none() {
            if std::env::var("DISPLAY").ok().is_none_or(|d| !d.starts_with(':')) || kageha_computer::backends::linux::is_wayland_session() { return None; }
            let bin = [std::env::var_os("KAGEHA_LINUX_OVERLAY_BIN").map(PathBuf::from), std::env::current_exe().ok()?.parent().map(|d| d.join("kageha-linux-overlay")),
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin/kageha-linux-overlay"))].into_iter().flatten().find(|p| p.is_file())?;
            let dir = tempfile::Builder::new().prefix("kageha-ov-").tempdir().ok()?;
            let stage = dir.path().join("stage.html");
            std::fs::write(&stage, super::stage_html()).ok()?;
            let mut child = Command::new(bin).arg(&stage).env("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
            let (stdin, stdout, (sync_tx, sync_rx)) = (child.stdin.take()?, BufReader::new(child.stdout.take()?), mpsc::channel());
            std::thread::spawn(move || {
                for line in stdout.lines().map_while(Result::ok) {
                    if let Ok(v) = serde_json::from_str::<Value>(line.trim()) { if v["kind"] == "desktop_point" { super::deliver_desktop_point(v); continue; } }
                    let _ = sync_tx.send(line);
                }
                // Wake any pending capture immediately if helper exits unexpectedly.
                if let Some(slot) = super::capture_slot().lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = slot.tx.send(json!({"kind": "desktop_point", "request_id": slot.req_id, "cancelled": true}));
                }
            });
            *g = Some(Arc::new(Helper { stdin: Mutex::new(stdin), sync_mu: Mutex::new(()), sync_rx: Mutex::new(sync_rx), child: Mutex::new(child), _dir: dir }));
        }
        g.clone()
    }
    fn kill(h: &Arc<Helper>) {
        if let Ok(mut c) = h.child.lock() { let _ = c.kill(); let _ = c.wait(); }
        if let Ok(mut g) = HELPER.get_or_init(|| Mutex::new(None)).lock() { let _ = g.take_if(|cur| Arc::ptr_eq(cur, h)); }
    }
    fn send(h: &Arc<Helper>, line: &str) -> bool {
        let ok = h.stdin.lock().ok().is_some_and(|mut s| writeln!(s, "{line}").and_then(|_| s.flush()).is_ok());
        if !ok { kill(h); }
        ok
    }
    pub(super) fn sync(state: &Value, snap: Option<&Path>) -> bool {
        let Some(h) = helper() else { return false };
        let _seq = h.sync_mu.lock().unwrap_or_else(|e| e.into_inner());
        let wids: String = state["shapes"].as_array().into_iter().flatten().filter_map(|s| s["window_id"].as_u64())
            .collect::<BTreeSet<_>>().into_iter().map(|id| id.to_string()).collect::<Vec<_>>().join(",");
        let snap_s = snap.and_then(Path::to_str).unwrap_or("").replace(['\t', '\n', '\r'], "");
        if !send(&h, &format!("SYNC\t{wids}\t{snap_s}\t{state}")) { return false; }
        match h.sync_rx.lock().ok().and_then(|rx| rx.recv_timeout(Duration::from_secs(3)).ok()) {
            Some(line) => line.contains("\"ok\":true"),
            None => { kill(&h); false }
        }
    }
    pub(super) fn start_capture(req_id: &str, snap: &Path) -> Option<()> {
        let h = helper()?;
        send(&h, &format!("CAPTURE\t{req_id}\t{}", snap.to_str().unwrap_or("").replace(['\t', '\n', '\r'], ""))).then_some(())
    }
    pub(super) fn cancel_capture(req_id: &str) {
        let h = HELPER.get_or_init(|| Mutex::new(None)).lock().ok().and_then(|g| g.clone());
        if let Some(h) = h { let _ = send(&h, &format!("CAPTURE_CANCEL\t{req_id}")); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn draw_replace_preserves_live_caption_and_inherits_fit_window() {
        let mut doc = Doc::default();
        apply_draw(&mut doc, &json!({"shape":"live_caption","role":"assistant","state":"speaking","text":"Scanning","ttl_ms":5000}), Some((1280, 720)));
        apply_draw(&mut doc, &json!({"window_id":42,"fit_window":true,"stagger_ms":100,"shapes":[{"id":"a","shape":"reticle","x":200,"y":150},{"id":"b","shape":"html","presentation":"scene","html":"<div>AR</div>"}]}), None);
        let s = doc.to_json();
        assert_eq!((s["width"].as_u64(), s["shapes"].as_array().unwrap().len(), s["shapes"][1]["window_id"].as_u64(), s["shapes"][1]["fit_window"].as_bool(), s["shapes"][1]["delay_ms"].as_u64(), s["live_caption"]["text"].as_str()), (Some(1280), 2, Some(42), Some(true), Some(100), Some("Scanning")));
        apply_draw(&mut doc, &json!({"replace":true,"shape":"callout","id":"c","x":50,"y":60,"text":"Hi"}), None);
        assert_eq!((doc.items.len(), doc.cap.as_ref().map(|c| c.text.as_str())), (1, Some("Scanning")));
        apply_draw(&mut doc, &json!({"erase_ids":["__live_caption","c"]}), None);
        assert!(doc.items.is_empty() && doc.cap.is_none());
    }

    #[test]
    fn desktop_point_finalize_saves_verified_png_and_rejects_bad_paths() {
        let f = crate::audited_session_tests::Fixture::new();
        let chat = crate::audited_session_tests::CHAT;
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("cap.png");
        let png = [137u8, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13];
        std::fs::write(&snap, png).unwrap();

        let cancelled = finalize_desktop_point(&f.db, chat, &json!({"cancelled": true}), &snap).unwrap();
        assert_eq!(cancelled["cancelled"], true);

        let res = finalize_desktop_point(&f.db, chat, &json!({
            "cancelled": false, "window_id": 88, "app": "Chrome", "title": "Pricing Table",
            "rect": [10, 20, 640, 400], "snapshot_path": "/etc/passwd",
        }), &snap).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["capture"]["window_id"], 88);
        assert_eq!(res["capture"]["app"], "Chrome");
        let url = res["capture"]["preview_url"].as_str().unwrap();
        assert!(url.starts_with(&format!("/api/sessions/{chat}/files/")), "{url}");
        assert!(res["capture"]["attachment"]["path"].as_str().is_some_and(|p| p.contains("desktop-point-")));
    }

    #[test]
    fn desktop_point_delivery_matches_request_id() {
        let (tx, rx) = mpsc::channel();
        *capture_slot().lock().unwrap() = Some(CaptureSlot { req_id: "cap-test-1".into(), chat: "s1".into(), tx });
        assert!(!deliver_desktop_point(json!({"request_id": "cap-other", "cancelled": true})));
        assert!(deliver_desktop_point(json!({"request_id": "cap-test-1", "window_id": 7})));
        assert_eq!(rx.recv().unwrap()["window_id"], 7);
    }
}
