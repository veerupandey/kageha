//! Compact cross-platform desktop overlay engine (native Linux X11 HUD + WebUI stage).
use crate::ui_global_events;
use serde_json::{json, Value};
use std::{collections::HashMap, io, path::PathBuf, sync::{Mutex, OnceLock}, time::{Duration, Instant}};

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

#[cfg(not(target_os = "macos"))]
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

#[cfg(not(target_os = "macos"))]
pub(crate) fn clear_host(id: &str) -> io::Result<()> {
    project_host(json!({"erase_ids": [id]})).map(|_| ())
}

#[cfg(target_os = "linux")]
mod native_x11 {
    use super::*;
    use std::{collections::BTreeSet, io::{BufRead, BufReader, Write}, path::Path, process::{Child, ChildStdin, ChildStdout, Command, Stdio}};
    struct Helper { child: Child, stdin: ChildStdin, stdout: BufReader<ChildStdout> }
    static HELPER: OnceLock<Mutex<Option<Helper>>> = OnceLock::new();

    fn spawn() -> Option<Helper> {
        if std::env::var("DISPLAY").ok().is_none_or(|d| !d.starts_with(':'))
            || kageha_computer::backends::linux::is_wayland_session() { return None; }
        let bin = [
            std::env::var_os("KAGEHA_LINUX_OVERLAY_BIN").map(PathBuf::from),
            std::env::current_exe().ok()?.parent().map(|d| d.join("kageha-linux-overlay")),
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin/kageha-linux-overlay")),
        ].into_iter().flatten().find(|p| p.is_file())?;
        let stage = std::env::temp_dir().join(format!("kageha-overlay-stage-{}.html", unsafe { libc::geteuid() }));
        std::fs::write(&stage, super::stage_html()).ok()?;
        let mut child = Command::new(bin).arg(&stage).env("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        Some(Helper { stdin: child.stdin.take()?, stdout: BufReader::new(child.stdout.take()?), child })
    }

    pub(super) fn sync(state: &Value, snap: Option<&Path>) -> bool {
        let mut g = HELPER.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner());
        if g.as_mut().is_some_and(|h| h.child.try_wait().ok().flatten().is_some()) { *g = None; }
        if g.is_none() { *g = spawn(); }
        let Some(h) = g.as_mut() else { return false };
        let wids: String = state["shapes"].as_array().into_iter().flatten()
            .filter_map(|s| s["window_id"].as_u64()).collect::<BTreeSet<_>>()
            .into_iter().map(|id| id.to_string()).collect::<Vec<_>>().join(",");
        let snap_s = snap.and_then(Path::to_str).unwrap_or("").replace(['\t', '\n', '\r'], "");
        let ok = writeln!(h.stdin, "SYNC\t{wids}\t{snap_s}\t{state}").and_then(|_| h.stdin.flush()).is_ok();
        let mut line = String::new();
        if !ok || h.stdout.read_line(&mut line).ok().filter(|n| *n > 0).is_none() {
            let _ = h.child.kill(); *g = None; return false;
        }
        line.contains("\"ok\":true")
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
}
