//! Lean zero-ceremony browser execution (`headless_exec`, `headless_capture`, `direct_exec`).
//!
//! - `HeadlessPool`: one lazy-launched shared headless Chromium watched by `OwnedChromium`,
//!   giving each workspace an ephemeral incognito `BrowserContext` (<50ms start, parallel-safe,
//!   zero impact on `ws.active` or `BrowserPanel`, auto-reaped on idle or shutdown).
//! - `observe_live` & `direct_run`: shared CDP helpers used by both `headless` and visual
//!   (`private` / signed-in CDP) tabs with zero `observation_id` consumption ceremony.
use crate::cdp::{field, Cdp, Result};
use crate::panel;
use crate::watchdog::OwnedChromium;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

#[derive(Clone, Copy)]
pub(crate) struct CursorContext<'a> {
    pub live: &'a crate::browser::WorkspaceLiveState,
    pub default_viewport: (u64, u64),
}

impl CursorContext<'_> {
    fn emit(
        &self,
        x: f64,
        y: f64,
        vw: u64,
        vh: u64,
        phase: &str,
        is_click: bool,
        intent: &str,
        label: &str,
    ) {
        let vw = if vw > 0 { vw } else { self.default_viewport.0 };
        let vh = if vh > 0 { vh } else { self.default_viewport.1 };
        self.live
            .emit_cursor(true, x, y, vw, vh, phase, is_click, intent, label);
    }
}

const HEADLESS_IDLE: Duration = Duration::from_secs(5 * 60);
const MAX_HEADLESS_TABS: usize = 16;
const MAX_JSON_REPLY_BYTES: usize = 52 * 1024;
const MAX_SCREENSHOT_BYTES: usize = 5 * 1024 * 1024;
const MAX_DIAG_ENTRIES: usize = 50;

/// Compact in-page DOM/interactive snapshot that tags visible controls with `data-kageha-ref="eN"`,
/// traversing open Shadow DOM roots and accessible same-origin iframes.
const OBSERVE_LIVE_JS: &str = r#"(() => {
  const MAX_CONTROLS = 120;
  const MAX_TEXT = 8000;
  const MAX_ROOTS = 256;
  const isVisible = el => {
    if (!el || el.nodeType !== 1) return false;
    const win = el.ownerDocument?.defaultView || window;
    const style = win.getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const isSensitive = el => el.type === 'password' || el.hasAttribute('data-kageha-secret') || (el.getAttribute('autocomplete') || '').toLowerCase() === 'one-time-code';
  const labelFor = el => {
    const aria = el.getAttribute('aria-label');
    if (aria && aria.trim()) return aria.trim();
    const rn = el.getRootNode ? el.getRootNode() : document;
    const labelledBy = el.getAttribute('aria-labelledby');
    if (labelledBy) {
      const txt = labelledBy.split(/\s+/).map(id => (rn.getElementById ? rn.getElementById(id) : document.getElementById(id))?.innerText || '').join(' ').trim();
      if (txt) return txt;
    }
    if (el.id) {
      const lbl = (rn.querySelector ? rn.querySelector(`label[for="${CSS.escape(el.id)}"]`) : null)
        || document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
      if (lbl && lbl.innerText.trim()) return lbl.innerText.trim();
    }
    const parentLabel = el.closest ? el.closest('label') : null;
    if (parentLabel && parentLabel.innerText.trim()) return parentLabel.innerText.trim();
    return (el.getAttribute('placeholder') || el.getAttribute('title') || el.innerText || (isSensitive(el) ? '' : el.value) || '').trim().replace(/\s+/g, ' ').slice(0, 120);
  };
  const selectorFor = (el, inShadow) => {
    const refSel = `[data-kageha-ref="${el.getAttribute('data-kageha-ref')}"]`;
    if (inShadow) return refSel;
    const doc = el.ownerDocument || document;
    if (el.id) return '#' + CSS.escape(el.id);
    const name = el.getAttribute('name');
    const tag = el.tagName.toLowerCase();
    if (name && doc.querySelectorAll(`${tag}[name="${CSS.escape(name)}"]`).length === 1) {
      return `${tag}[name="${CSS.escape(name)}"]`;
    }
    const dt = el.getAttribute('data-testid') || el.getAttribute('data-test-id');
    if (dt) return `[data-testid="${CSS.escape(dt)}"]`;
    return refSel;
  };
  let rootCount = 0;
  const clearRefs = root => {
    if (!root || rootCount >= MAX_ROOTS) return;
    rootCount += 1;
    root.querySelectorAll('[data-kageha-ref]').forEach(el => el.removeAttribute('data-kageha-ref'));
    for (const el of root.querySelectorAll('*')) {
      if (el.shadowRoot) clearRefs(el.shadowRoot);
      if (el.tagName === 'IFRAME') {
        try { if (el.contentDocument) clearRefs(el.contentDocument); } catch (_) {}
      }
    }
  };
  clearRefs(document);
  const selector = 'a[href],button,input,textarea,select,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="radio"],[role="switch"],[role="combobox"],[role="tab"],[role="menuitem"],[contenteditable="true"]';
  const controls = [];
  const seen = new Set();
  let idx = 0;
  let visitedRoots = 0;
  const collectFromRoot = (root, framePrefix, inShadow) => {
    if (!root || controls.length >= MAX_CONTROLS || visitedRoots >= MAX_ROOTS) return;
    visitedRoots += 1;
    for (const el of root.querySelectorAll('*')) {
      if (controls.length >= MAX_CONTROLS) break;
      if (el.matches && el.matches(selector) && !seen.has(el)) {
        seen.add(el);
        if (!(el.tagName === 'INPUT' && el.type === 'hidden') && isVisible(el)) {
          idx += 1;
          const ref = 'e' + idx;
          el.setAttribute('data-kageha-ref', ref);
          const tag = el.tagName.toLowerCase();
          const role = el.getAttribute('role') || (tag === 'a' ? 'link' : tag === 'button' ? 'button' : tag === 'select' ? 'combobox' : tag === 'textarea' ? 'textbox' : tag === 'input' ? (el.type || 'textbox') : tag);
          const item = { ref, role, tag, name: labelFor(el), selector: selectorFor(el, inShadow) };
          if (framePrefix) item.in_iframe = framePrefix;
          if (inShadow) item.in_shadow = true;
          if (tag === 'a' && el.href) item.href = el.href.slice(0, 300);
          if (tag === 'input' && (el.type === 'checkbox' || el.type === 'radio')) {
            item.checked = !!el.checked;
          } else if (tag === 'input' || tag === 'textarea' || tag === 'select') {
            if (!isSensitive(el)) item.value = String(el.value || '').slice(0, 200);
          }
          if (el.disabled || el.getAttribute('aria-disabled') === 'true') item.disabled = true;
          controls.push(item);
        }
      }
      if (el.shadowRoot && controls.length < MAX_CONTROLS) {
        collectFromRoot(el.shadowRoot, framePrefix, true);
      }
      if (el.tagName === 'IFRAME' && controls.length < MAX_CONTROLS) {
        try {
          if (el.contentDocument) {
            collectFromRoot(el.contentDocument, el.name || el.src || 'iframe', false);
          }
        } catch (_) {}
      }
    }
  };
  collectFromRoot(document, null, false);
  const rawText = (document.body?.innerText || '').replace(/\n{3,}/g, '\n\n').trim();
  return {
    url: location.href,
    title: document.title || '',
    text: rawText.slice(0, MAX_TEXT),
    text_truncated: rawText.length > MAX_TEXT,
    controls,
  };
})()"#;

struct HeadlessWorkspace {
    browser_context_id: String,
    targets: BTreeSet<String>,
    selected: String,
    last_used: Instant,
}

#[derive(Default)]
pub struct HeadlessPool {
    process: Option<OwnedChromium>,
    port: u16,
    path: String,
    transport: Option<Cdp>,
    workspaces: HashMap<String, HeadlessWorkspace>,
}

impl HeadlessPool {
    async fn ensure_running(&mut self, executable: &Path, root: &Path) -> Result<(u16, String)> {
        if let Some(proc) = self.process.as_mut() {
            if proc.alive().unwrap_or(false) && self.port > 0 && !self.path.is_empty() {
                return Ok((self.port, self.path.clone()));
            }
            let _ = proc.stop().await;
            self.process = None;
            self.transport = None;
            self.workspaces.clear();
        }
        let mut process = OwnedChromium::spawn(executable, root).await?;
        let discovery = process.profile.join("DevToolsActivePort");
        let started = Instant::now();
        let (port, path) = loop {
            if !process.alive()? || started.elapsed() > Duration::from_secs(10) {
                let _ = process.stop().await;
                return Err("browser_launch_failed");
            }
            if let Ok(file) = tokio::fs::File::open(&discovery).await {
                let mut data = String::new();
                file.take(512)
                    .read_to_string(&mut data)
                    .await
                    .map_err(|_| "cdp_invalid_endpoint")?;
                if let Some(ep) = crate::browser::endpoint(&data) {
                    break ep;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let mut cdp = Cdp::connect(port, &path).await?;
        cdp.command(None, "Browser.getVersion").await?;
        let _ = cdp
            .call(None, "Browser.setDownloadBehavior", json!({"behavior": "deny"}))
            .await;
        self.process = Some(process);
        self.port = port;
        self.path = path.clone();
        self.transport = Some(cdp);
        Ok((port, path))
    }

    async fn take_cdp(&mut self, executable: &Path, root: &Path) -> Result<Cdp> {
        let (port, path) = self.ensure_running(executable, root).await?;
        if let Some(cdp) = self.transport.take() {
            return Ok(cdp);
        }
        Cdp::connect(port, &path).await
    }

    fn return_cdp(&mut self, cdp: Cdp) {
        self.transport = Some(cdp);
    }

    async fn reap_idle(&mut self, cdp: &mut Cdp, keep_workspace: &str) {
        let expired: Vec<String> = self
            .workspaces
            .iter()
            .filter(|(id, ws)| id.as_str() != keep_workspace && ws.last_used.elapsed() >= HEADLESS_IDLE)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            if let Some(ws) = self.workspaces.remove(&id) {
                let _ = cdp
                    .call(
                        None,
                        "Target.disposeBrowserContext",
                        json!({"browserContextId": ws.browser_context_id}),
                    )
                    .await;
            }
        }
    }

    async fn ensure_context(&mut self, cdp: &mut Cdp, workspace: &str) -> Result<String> {
        if let Some(ws) = self.workspaces.get_mut(workspace) {
            ws.last_used = Instant::now();
            return Ok(ws.browser_context_id.clone());
        }
        let created = cdp.command(None, "Target.createBrowserContext")
            .await?;
        let context_id = field(&created, "browserContextId")?.to_owned();
        self.workspaces.insert(
            workspace.to_owned(),
            HeadlessWorkspace {
                browser_context_id: context_id.clone(),
                targets: BTreeSet::new(),
                selected: String::new(),
                last_used: Instant::now(),
            },
        );
        Ok(context_id)
    }

    async fn list_workspace_tabs(&mut self, cdp: &mut Cdp, workspace: &str) -> Result<Vec<Value>> {
        let Some(ws) = self.workspaces.get_mut(workspace) else {
            return Ok(Vec::new());
        };
        let reply = cdp.command(None, "Target.getTargets").await?;
        let infos = reply["targetInfos"].as_array().ok_or("cdp_invalid_reply")?;
        let live: HashMap<String, (&str, &str)> = infos
            .iter()
            .filter(|info| {
                info["type"] == "page"
                    && info["browserContextId"].as_str() == Some(ws.browser_context_id.as_str())
            })
            .filter_map(|info| {
                Some((
                    info["targetId"].as_str()?.to_owned(),
                    (
                        info["url"].as_str().unwrap_or(""),
                        info["title"].as_str().unwrap_or(""),
                    ),
                ))
            })
            .collect();
        ws.targets.retain(|id| live.contains_key(id));
        if !ws.targets.contains(&ws.selected) {
            ws.selected = ws.targets.iter().next().cloned().unwrap_or_default();
        }
        let selected = ws.selected.clone();
        Ok(ws
            .targets
            .iter()
            .filter_map(|id| {
                let (url, title) = live.get(id)?;
                Some(json!({
                    "tab_handle": id,
                    "url": url,
                    "title": title,
                    "active": *id == selected,
                }))
            })
            .collect())
    }

    async fn open_tab(&mut self, cdp: &mut Cdp, workspace: &str, url: &str) -> Result<String> {
        cdp.check_url(url)?;
        let context_id = self.ensure_context(cdp, workspace).await?;
        let existing_count = self
            .workspaces
            .get(workspace)
            .map_or(0, |ws| ws.targets.len());
        if existing_count >= MAX_HEADLESS_TABS {
            return Err("tab_capacity_exceeded");
        }
        let created = cdp
            .call(
                None,
                "Target.createTarget",
                json!({"url": url, "browserContextId": context_id}),
            )
            .await?;
        let target_id = field(&created, "targetId")?.to_owned();
        if let Some(ws) = self.workspaces.get_mut(workspace) {
            ws.targets.insert(target_id.clone());
            ws.selected = target_id.clone();
            ws.last_used = Instant::now();
        }
        wait_for_ready(cdp, &target_id).await;
        Ok(target_id)
    }

    async fn resolve_or_open_tab(
        &mut self,
        cdp: &mut Cdp,
        workspace: &str,
        url: Option<&str>,
        tab: Option<&str>,
    ) -> Result<String> {
        if let Some(tab_id) = tab.filter(|t| !t.is_empty()) {
            let owned = self
                .workspaces
                .get(workspace)
                .is_some_and(|ws| ws.targets.contains(tab_id));
            if !owned {
                return Err("target_not_owned");
            }
            if let Some(ws) = self.workspaces.get_mut(workspace) {
                ws.selected = tab_id.to_owned();
                ws.last_used = Instant::now();
            }
            if let Some(url) = url.filter(|u| !u.is_empty()) {
                navigate_tab_live(cdp, tab_id, url).await?;
            }
            return Ok(tab_id.to_owned());
        }
        if let Some(url) = url.filter(|u| !u.is_empty()) {
            return self.open_tab(cdp, workspace, url).await;
        }
        let selected = self
            .workspaces
            .get(workspace)
            .map(|ws| ws.selected.clone())
            .filter(|id| !id.is_empty());
        selected.ok_or("no_open_tab")
    }

    fn selected(&self, workspace: &str) -> Option<String> {
        self.workspaces.get(workspace).map(|ws| ws.selected.clone()).filter(|s| !s.is_empty())
    }

    fn owned_target(&self, workspace: &str, tab: Option<&str>) -> Result<String> {
        let target = tab.filter(|s| !s.is_empty()).map(str::to_owned)
            .or_else(|| self.selected(workspace)).ok_or("no_open_tab")?;
        if !self.workspaces.get(workspace).is_some_and(|ws| ws.targets.contains(&target)) {
            return Err("target_not_owned");
        }
        Ok(target)
    }

    async fn dispose_workspace(&mut self, cdp: &mut Cdp, workspace: &str) {
        if let Some(ws) = self.workspaces.remove(workspace) {
            let _ = cdp.call(None, "Target.disposeBrowserContext",
                json!({"browserContextId": ws.browser_context_id})).await;
        }
    }

    pub async fn exec(
        &mut self,
        executable: &Path,
        root: &Path,
        workspace: &str,
        params: &Value,
    ) -> Result<Value> {
        let action = params["action"].as_str().ok_or("invalid_params")?;
        if action == "status" && !self.workspaces.contains_key(workspace) {
            return Ok(json!({
                "mode": "headless",
                "selected": Value::Null,
                "tabs": [],
            }));
        }
        let mut cdp = self.take_cdp(executable, root).await?;
        let result = self.exec_with_cdp(&mut cdp, workspace, action, params).await;
        if result.is_ok() {
            self.return_cdp(cdp);
        }
        result
    }

    async fn exec_with_cdp(
        &mut self,
        cdp: &mut Cdp,
        workspace: &str,
        action: &str,
        params: &Value,
    ) -> Result<Value> {
        self.reap_idle(cdp, workspace).await;

        match action {
            "status" | "tab" if action == "status" || params["tab_op"].as_str().unwrap_or("list") == "list" => {
                let tabs = self.list_workspace_tabs(cdp, workspace).await?;
                Ok(json!({"mode": "headless", "selected": self.selected(workspace), "tabs": tabs}))
            }
            "tab" => {
                let op = params["tab_op"].as_str().unwrap_or("list");
                match op {
                    "open" => {
                        let url = params["url"].as_str().ok_or("invalid_params")?;
                        let target_id = self.open_tab(cdp, workspace, url).await?;
                        let tabs = self.list_workspace_tabs(cdp, workspace).await?;
                        let meta = tabs.iter().find(|t| t["tab_handle"] == target_id);
                        Ok(json!({
                            "mode": "headless",
                            "tab_handle": target_id,
                            "url": meta.and_then(|m| m["url"].as_str()).unwrap_or(url),
                            "title": meta.and_then(|m| m["title"].as_str()).unwrap_or(""),
                            "tabs": tabs,
                        }))
                    }
                    "navigate" => {
                        let url = params["url"].as_str().ok_or("invalid_params")?;
                        let tab = params["tab"].as_str();
                        let target_id = self.owned_target(workspace, tab)?;
                        navigate_tab_live(cdp, &target_id, url).await?;
                        let tabs = self.list_workspace_tabs(cdp, workspace).await?;
                        let meta = tabs.iter().find(|t| t["tab_handle"] == target_id);
                        Ok(json!({
                            "mode": "headless",
                            "tab_handle": target_id,
                            "url": meta.and_then(|m| m["url"].as_str()).unwrap_or(url),
                            "title": meta.and_then(|m| m["title"].as_str()).unwrap_or(""),
                        }))
                    }
                    "select" => {
                        let tab = params["tab"].as_str().filter(|s| !s.is_empty()).ok_or("invalid_params")?;
                        let ws = self.workspaces.get_mut(workspace).ok_or("target_not_owned")?;
                        if !ws.targets.contains(tab) {
                            return Err("target_not_owned");
                        }
                        ws.selected = tab.to_owned();
                        ws.last_used = Instant::now();
                        let tabs = self.list_workspace_tabs(cdp, workspace).await?;
                        Ok(json!({"mode": "headless", "tab_handle": tab, "tabs": tabs}))
                    }
                    "close" => {
                        let tab = params["tab"].as_str();
                        if tab == Some("all") {
                            self.dispose_workspace(cdp, workspace).await;
                            return Ok(json!({"mode": "headless", "closed": "all", "tabs": []}));
                        }
                        let target_id = self.owned_target(workspace, tab)?;
                        let _ = cdp
                            .call(None, "Target.closeTarget", json!({"targetId": target_id}))
                            .await;
                        if let Some(ws) = self.workspaces.get_mut(workspace) {
                            ws.targets.remove(&target_id);
                            if ws.selected == target_id {
                                ws.selected = ws.targets.iter().next().cloned().unwrap_or_default();
                            }
                        }
                        let empty = self
                            .workspaces
                            .get(workspace)
                            .is_some_and(|ws| ws.targets.is_empty());
                        if empty {
                            self.dispose_workspace(cdp, workspace).await;
                        }
                        let tabs = self.list_workspace_tabs(cdp, workspace).await?;
                        Ok(json!({"mode": "headless", "closed": target_id, "tabs": tabs}))
                    }
                    "back" | "forward" | "reload" => {
                        let target_id = self.owned_target(workspace, params["tab"].as_str())?;
                        let (ok, url, title) = if op == "reload" {
                            let (u, t) = reload_tab_live(cdp, &target_id, params["ignore_cache"] == true).await?;
                            (true, u, t)
                        } else {
                            history_nav_live(cdp, &target_id, if op == "back" { -1 } else { 1 }).await?
                        };
                        let mut out = json!({"mode": "headless", "tab_handle": target_id, "url": url, "title": title});
                        out[if op == "reload" { "reloaded" } else { "navigated" }] = json!(ok);
                        Ok(out)
                    }
                    _ => Err("invalid_params"),
                }
            }
            "observe" => {
                let target_id = self
                    .resolve_or_open_tab(
                        cdp,
                        workspace,
                        params["url"].as_str(),
                        params["tab"].as_str(),
                    )
                    .await?;
                let session = cdp.attach(&target_id).await?;
                let mut result = observe_live(
                    cdp,
                    &session,
                    &target_id,
                    params["frame"].as_str(),
                    params["console"] == true,
                    params["network"] == true,
                    None,
                )
                .await?;
                let _ = cdp.detach(&session).await;
                result["mode"] = json!("headless");
                Ok(result)
            }
            "run" => {
                let target_id = self
                    .resolve_or_open_tab(
                        cdp,
                        workspace,
                        params["url"].as_str(),
                        params["tab"].as_str(),
                    )
                    .await?;
                if let Some(dir_raw) = params["download_dir"].as_str().filter(|s| !s.is_empty()) {
                    let dir = validate_download_dir(dir_raw)?;
                    let ctx_id = self
                        .workspaces
                        .get(workspace)
                        .map(|ws| ws.browser_context_id.clone());
                    let mut dl = json!({
                        "behavior": "allow",
                        "downloadPath": dir.to_string_lossy(),
                        "eventsEnabled": true,
                    });
                    if let Some(cid) = ctx_id {
                        dl["browserContextId"] = json!(cid);
                    }
                    cdp.call(None, "Browser.setDownloadBehavior", dl).await?;
                }
                let session = cdp.attach(&target_id).await?;
                if let Some(vp) = params.get("viewport").filter(|v| !v.is_null()) {
                    let parsed = parse_viewport_param(vp)?;
                    match parsed {
                        Some(size) => {
                            let _ = cdp
                                .call(
                                    Some(&session),
                                    "Emulation.setDeviceMetricsOverride",
                                    json!({
                                        "width": size.width,
                                        "height": size.height,
                                        "deviceScaleFactor": size.dpr.clamp(1.0, 3.0),
                                        "mobile": size.mobile,
                                    }),
                                )
                                .await?;
                        }
                        None => {
                            let _ = cdp.command(Some(&session), "Emulation.clearDeviceMetricsOverride")
                                .await;
                        }
                    }
                }
                let has_exec = has_execution(params);
                let mut result = if has_exec {
                    direct_run(cdp, &session, &target_id, params, None, true).await?
                } else if params.get("viewport").is_some() || params.get("download_dir").is_some() {
                    json!({"tab_handle": target_id, "ok": true})
                } else {
                    let _ = cdp.detach(&session).await;
                    return Err("invalid_params");
                };
                let _ = cdp.detach(&session).await;
                result["mode"] = json!("headless");
                Ok(result)
            }
            _ => Err("invalid_params"),
        }
    }

    pub async fn capture(
        &mut self,
        executable: &Path,
        root: &Path,
        workspace: &str,
        params: &Value,
    ) -> Result<(Value, Vec<u8>)> {
        let mut cdp = self.take_cdp(executable, root).await?;
        let result = self.capture_with_cdp(&mut cdp, workspace, params).await;
        if result.is_ok() {
            self.return_cdp(cdp);
        }
        result
    }

    async fn capture_with_cdp(
        &mut self,
        cdp: &mut Cdp,
        workspace: &str,
        params: &Value,
    ) -> Result<(Value, Vec<u8>)> {
        self.reap_idle(cdp, workspace).await;
        let target_id = self
            .resolve_or_open_tab(
                cdp,
                workspace,
                params["url"].as_str(),
                params["tab"].as_str(),
            )
            .await?;
        let format = match params["format"].as_str().unwrap_or("jpeg") {
            "png" => "png",
            _ => "jpeg",
        };
        let quality = params["quality"].as_u64().unwrap_or(82).clamp(1, 100);
        let full_page = params["full_page"] == true;
        let clip = params.get("clip").filter(|v| v.is_object());
        if full_page && clip.is_some() {
            return Err("invalid_params");
        }
        let session = cdp.attach(&target_id).await?;
        let mut shot_params = json!({"format": format, "captureBeyondViewport": full_page});
        if format == "jpeg" {
            shot_params["quality"] = json!(quality);
        }
        if full_page {
            if let Ok(metrics) = cdp.command(Some(&session), "Page.getLayoutMetrics").await {
                let cw = metrics["cssContentSize"]["width"].as_f64().unwrap_or(0.0);
                let ch = metrics["cssContentSize"]["height"].as_f64().unwrap_or(0.0);
                if cw > 0.0 && ch > 0.0 && cw <= 32_768.0 && ch <= 32_768.0 {
                    let scale = (4096.0 / cw).min(4096.0 / ch).min(1.0);
                    shot_params["clip"] = json!({"x": 0.0, "y": 0.0, "width": cw, "height": ch, "scale": scale});
                }
            }
        } else if let Some(c) = clip {
            let x = c["x"].as_f64().filter(|v| v.is_finite() && *v >= 0.0).ok_or("invalid_screenshot_clip")?;
            let y = c["y"].as_f64().filter(|v| v.is_finite() && *v >= 0.0).ok_or("invalid_screenshot_clip")?;
            let w = c["width"].as_f64().filter(|v| v.is_finite() && *v >= 1.0 && *v <= 32_768.0).ok_or("invalid_screenshot_clip")?;
            let h = c["height"].as_f64().filter(|v| v.is_finite() && *v >= 1.0 && *v <= 32_768.0).ok_or("invalid_screenshot_clip")?;
            shot_params["clip"] = json!({"x": x, "y": y, "width": w, "height": h, "scale": 1.0});
        }
        let shot = cdp
            .call(Some(&session), "Page.captureScreenshot", shot_params)
            .await?;
        let _ = cdp.detach(&session).await;
        let encoded = shot["data"].as_str().ok_or("invalid_preview")?;
        let bytes = data_encoding::BASE64
            .decode(encoded.as_bytes())
            .map_err(|_| "invalid_preview")?;
        if bytes.is_empty() || bytes.len() > MAX_SCREENSHOT_BYTES {
            return Err("invalid_preview");
        }
        let content_type = if format == "png" { "image/png" } else { "image/jpeg" };
        Ok((
            json!({
                "tab_handle": target_id,
                "content_type": content_type,
                "byte_length": bytes.len(),
            }),
            bytes,
        ))
    }

    pub async fn shutdown(&mut self) {
        self.transport = None;
        if let Some(mut process) = self.process.take() {
            let _ = process.stop().await;
        }
        self.workspaces.clear();
        self.port = 0;
        self.path.clear();
    }
}

pub(crate) async fn wait_for_ready(cdp: &mut Cdp, target_id: &str) {
    let Ok(session) = cdp.attach(target_id).await else {
        return;
    };
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        let state = cdp
            .evaluate(
                &session,
                None,
                "JSON.stringify([document.readyState, location.href])",
                json!({}),
            )
            .await
            .ok()
            .and_then(|v| v["result"]["value"].as_str().map(str::to_owned))
            .and_then(|s| serde_json::from_str::<(String, String)>(&s).ok());
        if let Some((ready, url)) = state {
            if matches!(ready.as_str(), "interactive" | "complete") && url != "about:blank" {
                // Brief settle for SPA hydration on non-blank pages.
                tokio::time::sleep(Duration::from_millis(50)).await;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let _ = cdp.detach(&session).await;
}

pub(crate) async fn navigate_tab_live(cdp: &mut Cdp, target_id: &str, url: &str) -> Result<()> {
    cdp.check_url(url)?;
    let session = cdp.attach(target_id).await?;
    let nav = cdp
        .call(Some(&session), "Page.navigate", json!({"url": url}))
        .await;
    let _ = cdp.detach(&session).await;
    let nav = nav?;
    if nav["errorText"].as_str().is_some_and(|e| !e.is_empty()) {
        return Err("navigation_failed");
    }
    wait_for_ready(cdp, target_id).await;
    Ok(())
}

pub(crate) async fn history_nav_live(
    cdp: &mut Cdp,
    target_id: &str,
    offset: i64,
) -> Result<(bool, String, String)> {
    let session = cdp.attach(target_id).await?;
    let history = cdp.command(Some(&session), "Page.getNavigationHistory")
        .await;
    let history = match history {
        Ok(h) => h,
        Err(e) => {
            let _ = cdp.detach(&session).await;
            return Err(e);
        }
    };
    let current = history["currentIndex"].as_i64().unwrap_or(0);
    let next_index = current + offset;
    let entry_id = if next_index >= 0 {
        history["entries"]
            .get(next_index as usize)
            .and_then(|e| e["id"].as_i64())
    } else {
        None
    };
    let Some(entry_id) = entry_id else {
        let (url, title) = page_meta(cdp, &session).await;
        let _ = cdp.detach(&session).await;
        return Ok((false, url, title));
    };
    let nav = cdp
        .call(
            Some(&session),
            "Page.navigateToHistoryEntry",
            json!({"entryId": entry_id}),
        )
        .await;
    let _ = cdp.detach(&session).await;
    nav?;
    wait_for_ready(cdp, target_id).await;
    let session = cdp.attach(target_id).await?;
    let (url, title) = page_meta(cdp, &session).await;
    let _ = cdp.detach(&session).await;
    Ok((true, url, title))
}

pub(crate) async fn reload_tab_live(
    cdp: &mut Cdp,
    target_id: &str,
    ignore_cache: bool,
) -> Result<(String, String)> {
    let session = cdp.attach(target_id).await?;
    let res = cdp
        .call(
            Some(&session),
            "Page.reload",
            json!({"ignoreCache": ignore_cache}),
        )
        .await;
    let _ = cdp.detach(&session).await;
    res?;
    wait_for_ready(cdp, target_id).await;
    let session = cdp.attach(target_id).await?;
    let (url, title) = page_meta(cdp, &session).await;
    let _ = cdp.detach(&session).await;
    Ok((url, title))
}

pub(crate) fn validate_download_dir(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() || raw.len() > 1024 || raw.chars().any(char::is_control) {
        return Err("invalid_params");
    }
    let path = Path::new(raw);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("invalid_params");
    }
    if std::fs::create_dir_all(path).is_err() {
        return Err("download_dir_unavailable");
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| "download_dir_unavailable")?;
    if !meta.is_dir() {
        return Err("download_dir_unavailable");
    }
    Ok(path.to_path_buf())
}

pub(crate) fn parse_viewport_param(value: &Value) -> Result<Option<panel::Size>> {
    let obj = value.as_object().ok_or("invalid_params")?;
    if let Some(mode) = obj.get("mode").and_then(Value::as_str) {
        return match mode {
            "desktop" => Ok(Some(panel::Size {
                width: obj.get("width").and_then(Value::as_u64).unwrap_or(1280),
                height: obj.get("height").and_then(Value::as_u64).unwrap_or(800),
                dpr: obj.get("dpr").and_then(Value::as_f64).unwrap_or(2.0).clamp(1.0, 3.0),
                mobile: false,
            })),
            "mobile" => Ok(Some(panel::Size {
                width: obj.get("width").and_then(Value::as_u64).unwrap_or(390),
                height: obj.get("height").and_then(Value::as_u64).unwrap_or(844),
                dpr: obj.get("dpr").and_then(Value::as_f64).unwrap_or(2.0).clamp(1.0, 3.0),
                mobile: true,
            })),
            "panel" => Ok(None),
            _ => Err("invalid_params"),
        };
    }
    let width = obj.get("width").and_then(Value::as_u64).ok_or("invalid_params")?;
    let height = obj.get("height").and_then(Value::as_u64).ok_or("invalid_params")?;
    if !(1..=3840).contains(&width) || !(1..=2400).contains(&height) {
        return Err("invalid_panel_geometry");
    }
    let dpr = obj
        .get("dpr")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(1.0)
        .clamp(1.0, 3.0);
    let mobile = obj.get("mobile").and_then(Value::as_bool).unwrap_or(false);
    Ok(Some(panel::Size {
        width,
        height,
        dpr,
        mobile,
    }))
}

/// Wraps user JS so both single expressions (`document.title`, `1 + 1`) AND multi-statement /
/// `async` snippets (`const a = ...; return a;`, `await fetch(...)`) evaluate cleanly.
pub(crate) fn wrap_js_for_eval(source: &str) -> String {
    let trimmed = source.trim();
    let looks_like_statements = trimmed.contains('\n')
        || trimmed.contains(';')
        || trimmed.starts_with("return ")
        || trimmed.starts_with("const ")
        || trimmed.starts_with("let ")
        || trimmed.starts_with("var ")
        || trimmed.starts_with("if ")
        || trimmed.starts_with("if(")
        || trimmed.starts_with("for ")
        || trimmed.starts_with("for(")
        || trimmed.starts_with("while ")
        || trimmed.starts_with("while(")
        || trimmed.starts_with("try ")
        || trimmed.starts_with("try{")
        || trimmed.contains("await ");
    if looks_like_statements && !trimmed.starts_with("(()") && !trimmed.starts_with("(async") && !trimmed.starts_with("(function") {
        format!("(async () => {{\n{trimmed}\n}})()")
    } else {
        trimmed.to_owned()
    }
}

fn collect_child_frames(node: &Value, main_id: &str, out: &mut Vec<Value>) {
    if let Some(frame) = node.get("frame") {
        let id = frame["id"].as_str().unwrap_or("");
        if !id.is_empty() && id != main_id {
            let url = frame["url"].as_str().unwrap_or("");
            if !url.is_empty() && url != "about:blank" {
                out.push(json!({
                    "id": id,
                    "url": url,
                    "name": frame["name"].as_str().unwrap_or(""),
                }));
            }
        }
    }
    if let Some(children) = node["childFrames"].as_array() {
        for child in children {
            if out.len() >= 16 {
                break;
            }
            collect_child_frames(child, main_id, out);
        }
    }
}

/// Resolves an optional `frame` ID to either an execution context ID (same-process iframe)
/// or an attached OOPIF CDP session ID.
async fn resolve_frame_eval_target(
    cdp: &mut Cdp,
    main_session: &str,
    frame_id: Option<&str>,
) -> Result<(String, Option<u64>, bool)> {
    let Some(fid) = frame_id.filter(|f| !f.is_empty()) else {
        return Ok((main_session.to_owned(), None, false));
    };
    // Try creating an isolated world on the main session first (same-process child frame).
    if let Ok(world) = cdp
        .call(
            Some(main_session),
            "Page.createIsolatedWorld",
            json!({"frameId": fid, "worldName": "kageha", "grantUniveralAccess": false}),
        )
        .await
    {
        if let Some(ctx_id) = world["executionContextId"].as_u64() {
            return Ok((main_session.to_owned(), Some(ctx_id), false));
        }
    }
    // Fall back to OOPIF target attachment (`targetId == frameId` in Chromium).
    if let Ok(oopif_session) = cdp.attach(fid).await {
        return Ok((oopif_session, None, true));
    }
    Err("frame_not_found")
}

fn redact_diagnostic_url(raw: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(raw) else {
        return raw.chars().take(300).collect();
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("***");
        let _ = parsed.set_password(None);
    }
    if parsed.query().is_some() {
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| {
                let lower = k.to_ascii_lowercase();
                let sensitive = lower.contains("token")
                    || lower.contains("secret")
                    || lower.contains("pass")
                    || lower.contains("auth")
                    || lower.contains("cookie")
                    || lower.contains("key")
                    || lower == "sig"
                    || lower == "signature"
                    || lower == "code";
                if sensitive {
                    (k.into_owned(), "[redacted]".to_owned())
                } else {
                    (k.into_owned(), v.into_owned())
                }
            })
            .collect();
        parsed.query_pairs_mut().clear().extend_pairs(pairs);
    }
    parsed.to_string().chars().take(400).collect()
}

fn redact_diagnostic_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(500));
    let mut words = raw.split_whitespace().peekable();
    let mut redact_next = false;
    while let Some(word) = words.next() {
        if !out.is_empty() {
            out.push(' ');
        }
        let lower = word.to_ascii_lowercase();
        if redact_next {
            out.push_str("[redacted]");
            redact_next = false;
        } else if lower == "bearer" || lower == "authorization:" || lower == "cookie:" || lower == "set-cookie:" {
            out.push_str(word);
            redact_next = true;
        } else if let Some((k, _)) = word.split_once('=') {
            let kl = k.to_ascii_lowercase();
            if kl.contains("token")
                || kl.contains("secret")
                || kl.contains("password")
                || kl.contains("cookie")
                || kl.contains("auth")
                || kl.contains("api_key")
                || kl.contains("apikey")
            {
                out.push_str(k);
                out.push_str("=[redacted]");
            } else {
                out.push_str(word);
            }
        } else {
            out.push_str(word);
        }
        if out.len() >= 500 {
            break;
        }
    }
    out.chars().take(500).collect()
}

fn format_console_events(events: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for ev in events.into_iter().rev().take(MAX_DIAG_ENTRIES).collect::<Vec<_>>().into_iter().rev() {
        match ev["method"].as_str() {
            Some("Runtime.consoleAPICalled") => {
                let level = ev["params"]["type"].as_str().unwrap_or("log");
                if !matches!(level, "warning" | "error" | "assert" | "log" | "info") {
                    continue;
                }
                let text = ev["params"]["args"]
                    .as_array()
                    .map(|args| {
                        args.iter()
                            .filter_map(|a| {
                                a["value"]
                                    .as_str()
                                    .map(str::to_owned)
                                    .or_else(|| a["description"].as_str().map(str::to_owned))
                                    .or_else(|| (!a["value"].is_null()).then(|| a["value"].to_string()))
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let mut item = json!({
                    "level": level,
                    "text": redact_diagnostic_text(&text),
                });
                if let Some(frame) = ev["params"]["stackTrace"]["callFrames"].get(0) {
                    if let Some(url) = frame["url"].as_str().filter(|u| !u.is_empty()) {
                        item["url"] = json!(redact_diagnostic_url(url));
                    }
                    if let Some(line) = frame["lineNumber"].as_u64() {
                        item["line"] = json!(line + 1);
                    }
                }
                out.push(item);
            }
            Some("Runtime.exceptionThrown") => {
                let details = &ev["params"]["exceptionDetails"];
                let desc = details["exception"]["description"]
                    .as_str()
                    .or_else(|| details["text"].as_str())
                    .unwrap_or("Uncaught exception");
                let mut item = json!({
                    "level": "exception",
                    "text": redact_diagnostic_text(desc),
                });
                if let Some(url) = details["url"].as_str().filter(|u| !u.is_empty()) {
                    item["url"] = json!(redact_diagnostic_url(url));
                }
                if let Some(line) = details["lineNumber"].as_u64() {
                    item["line"] = json!(line + 1);
                }
                out.push(item);
            }
            _ => {}
        }
    }
    out
}

const NETWORK_DIAG_JS: &str = r#"(() => {
  const out = [];
  for (const nav of performance.getEntriesByType('navigation').slice(-2)) {
    out.push({
      url: nav.name || location.href,
      type: 'document',
      status: Number(nav.responseStatus || 0),
      duration_ms: Math.round(Number(nav.duration || 0)),
      transfer_bytes: Number(nav.transferSize || 0),
    });
  }
  const resources = performance.getEntriesByType('resource').slice(-50);
  for (const r of resources) {
    out.push({
      url: r.name || '',
      type: r.initiatorType || 'other',
      status: Number(r.responseStatus || 0),
      duration_ms: Math.round(Number(r.duration || 0)),
      transfer_bytes: Number(r.transferSize || 0),
    });
  }
  return out.slice(-50);
})()"#;

pub(crate) async fn observe_live(
    cdp: &mut Cdp,
    session: &str,
    target_id: &str,
    frame_id: Option<&str>,
    include_console: bool,
    include_network: bool,
    active_dialog: Option<Value>,
) -> Result<Value> {
    let (eval_session, ctx_id, detach_after) =
        resolve_frame_eval_target(cdp, session, frame_id).await?;
    if include_console {
        cdp.start_console_capture();
        let _ = tokio::time::timeout(
            Duration::from_millis(800),
            cdp.command(Some(&eval_session), "Runtime.enable"),
        )
        .await;
    }
    let eval_outcome = tokio::time::timeout(
        Duration::from_secs(4),
        cdp.evaluate(&eval_session, ctx_id, OBSERVE_LIVE_JS, json!({"awaitPromise":true})),
    )
    .await;
    let console_entries = if include_console {
        let _ = tokio::time::timeout(
            Duration::from_millis(400),
            cdp.command(Some(&eval_session), "Runtime.disable"),
        )
        .await;
        Some(format_console_events(cdp.take_console_events()))
    } else {
        None
    };

    let dialog_info = cdp.javascript_dialog.clone().or(active_dialog);
    let reply = match eval_outcome.unwrap_or(Err("observe_failed")) {
        Ok(reply) => reply,
        Err(error) => {
            if detach_after { let _ = cdp.detach(&eval_session).await; }
            if let Some(dialog) = dialog_info {
                return Ok(json!({"tab_handle": target_id, "dialog": dialog,
                    "dialog_blocking": true, "controls": [], "text": ""}));
            }
            return Err(error);
        }
    };

    let network_entries = if include_network {
        tokio::time::timeout(
            Duration::from_millis(1200),
            cdp.evaluate(&eval_session, ctx_id, NETWORK_DIAG_JS, json!({})),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .and_then(|v| v["result"]["value"].as_array().cloned())
        .map(|entries| {
            entries
                .into_iter()
                .take(MAX_DIAG_ENTRIES)
                .map(|mut e| {
                    if let Some(u) = e["url"].as_str() {
                        e["url"] = json!(redact_diagnostic_url(u));
                    }
                    let status = e["status"].as_u64().unwrap_or(0);
                    if status >= 400 {
                        e["failed"] = json!(true);
                    }
                    e
                })
                .collect::<Vec<_>>()
        })
    } else {
        None
    };

    if detach_after {
        let _ = cdp.detach(&eval_session).await;
    }
    if !reply["exceptionDetails"].is_null() {
        return Err("observe_failed");
    }
    let mut val = reply["result"].get("value").cloned().unwrap_or_else(|| json!({}));
    if !val.is_object() {
        val = json!({});
    }
    val["tab_handle"] = json!(target_id);
    if let Some(dialog) = dialog_info {
        val["dialog"] = dialog;
    }
    if let Some(console) = console_entries {
        val["console"] = json!(console);
    }
    if let Some(network) = network_entries {
        val["network"] = json!(network);
    }
    if let Some(fid) = frame_id.filter(|f| !f.is_empty()) {
        val["frame"] = json!(fid);
    } else if let Ok(tree) = cdp.command(Some(session), "Page.getFrameTree").await {
        let main_id = tree["frameTree"]["frame"]["id"].as_str().unwrap_or("");
        let mut frames = Vec::new();
        collect_child_frames(&tree["frameTree"], main_id, &mut frames);
        if !frames.is_empty() {
            val["frames"] = json!(frames);
        }
    }
    // Keep strictly within IPC envelope limit.
    if serde_json::to_vec(&val).map_or(true, |b| b.len() > MAX_JSON_REPLY_BYTES) {
        if let Some(text) = val["text"].as_str().map(str::to_owned) {
            let mut end = 2500.min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            val["text"] = json!(&text[..end]);
            val["text_truncated"] = json!(true);
        }
        if let Some(controls) = val["controls"].as_array_mut() {
            controls.truncate(60);
        }
        if let Some(net) = val["network"].as_array_mut() {
            net.truncate(25);
        }
        if let Some(con) = val["console"].as_array_mut() {
            con.truncate(25);
        }
    }
    Ok(val)
}

pub(crate) fn resolve_target_js(target: &str) -> String {
    let encoded = serde_json::to_string(target).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  const t = {encoded};
  // Fast path: direct light-DOM lookup avoids walking every DOM node for shadow/iframe roots.
  if (/^e\d+$/.test(t)) {{
    const direct = document.querySelector(`[data-kageha-ref="${{t}}"]`);
    if (direct) return direct;
  }} else if (!t.startsWith('role=')) {{
    try {{ const direct = document.querySelector(t); if (direct) return direct; }} catch {{}}
  }}
  const roots = [];
  const collectRoots = root => {{
    if (!root || roots.length >= 256) return;
    roots.push(root);
    for (const el of root.querySelectorAll('*')) {{
      if (el.shadowRoot) collectRoots(el.shadowRoot);
      if (el.tagName === 'IFRAME') {{
        try {{ if (el.contentDocument) collectRoots(el.contentDocument); }} catch (_) {{}}
      }}
    }}
  }};
  collectRoots(document);
  if (/^e\d+$/.test(t)) {{
    for (const r of roots) {{
      const byRef = r.querySelector(`[data-kageha-ref="${{t}}"]`);
      if (byRef) return byRef;
    }}
  }}
  if (t.startsWith('role=')) {{
    const rest = t.slice(5);
    const sep = rest.indexOf(':');
    const role = (sep >= 0 ? rest.slice(0, sep) : rest).trim().toLowerCase();
    const want = (sep >= 0 ? rest.slice(sep + 1) : '').trim().toLowerCase();
    for (const r of roots) {{
      for (const el of r.querySelectorAll('a,button,input,textarea,select,[role]')) {{
        const rl = (el.getAttribute('role') || (el.tagName === 'A' ? 'link' : el.tagName === 'BUTTON' ? 'button' : el.tagName === 'SELECT' ? 'combobox' : el.tagName === 'TEXTAREA' ? 'textbox' : el.tagName === 'INPUT' ? (el.type || 'textbox') : '')).toLowerCase();
        if (rl !== role) continue;
        const label = (el.getAttribute('aria-label') || el.innerText || el.value || el.getAttribute('placeholder') || '').trim().toLowerCase();
        if (!want || label === want || label.includes(want)) return el;
      }}
    }}
    return null;
  }}
  for (const r of roots) {{
    try {{ const found = r.querySelector(t); if (found) return found; }} catch {{}}
  }}
  return null;
}})()"#
    )
}

async fn settle_after_interaction(cdp: &mut Cdp, session: &str, before_loader: Option<&str>) {
    tokio::time::sleep(Duration::from_millis(25)).await;
    let after_loader = tokio::time::timeout(
        Duration::from_millis(600),
        cdp.command(Some(session), "Page.getFrameTree"),
    )
    .await
    .ok()
    .and_then(|r| r.ok())
    .and_then(|t| t["frameTree"]["frame"]["loaderId"].as_str().map(str::to_owned));
    let nav_started = before_loader.is_some() && after_loader.as_deref() != before_loader;
    let ready = tokio::time::timeout(
        Duration::from_millis(600),
        cdp.evaluate(session, None, "document.readyState", json!({})),
    )
    .await
    .ok()
    .and_then(|r| r.ok())
    .and_then(|v| v["result"]["value"].as_str().map(str::to_owned));
    if !nav_started && ready.as_deref() == Some("complete") {
        return;
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        let state = tokio::time::timeout(
            Duration::from_millis(600),
            cdp.evaluate(session, None, "document.readyState", json!({})),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .and_then(|v| v["result"]["value"].as_str().map(str::to_owned));
        if matches!(state.as_deref(), Some("interactive" | "complete")) {
            tokio::time::sleep(Duration::from_millis(40)).await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub(crate) fn has_execution(params: &Value) -> bool {
    params["js"].is_string() || ["cdp", "input", "wait", "dialog"].iter()
        .any(|key| params.get(*key).is_some_and(Value::is_object))
}

pub(crate) async fn direct_run(
    cdp: &mut Cdp,
    session: &str,
    target_id: &str,
    params: &Value,
    cursor: Option<CursorContext<'_>>,
    bring_to_front: bool,
) -> Result<Value> {
    let frame_id = params["frame"].as_str().filter(|f| !f.is_empty());

    if let Some(dialog) = params.get("dialog").filter(|v| v.is_object()) {
        let accept = dialog["accept"].as_bool().ok_or("invalid_params")?;
        let mut dp = json!({"accept": accept});
        if let Some(prompt) = dialog["prompt_text"].as_str() {
            dp["promptText"] = json!(prompt);
        }
        cdp.call(Some(session), "Page.handleJavaScriptDialog", dp)
            .await?;
        cdp.javascript_dialog = None;
        if let Some(ctx) = cursor {
            ctx.live.set_dialog(None);
        }
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "dialog_handled": true,
            "accept": accept,
        }));
    }

    if let Some(wait_req) = params.get("wait").filter(|v| v.is_object()) {
        let (eval_session, ctx_id, detach_after) =
            resolve_frame_eval_target(cdp, session, frame_id).await?;
        let res = run_wait(cdp, &eval_session, ctx_id, target_id, wait_req).await;
        if detach_after {
            let _ = cdp.detach(&eval_session).await;
        }
        return res;
    }

    if let Some(expression) = params["js"].as_str() {
        let (eval_session, ctx_id, detach_after) =
            resolve_frame_eval_target(cdp, session, frame_id).await?;
        let wrapped = wrap_js_for_eval(expression);
        let reply = cdp.evaluate(&eval_session, ctx_id, wrapped,
            json!({"awaitPromise":true, "userGesture":true})).await;
        if detach_after {
            let _ = cdp.detach(&eval_session).await;
        }
        let reply = reply?;
        if !reply["exceptionDetails"].is_null() {
            return Ok(json!({
                "tab_handle": target_id,
                "ok": false,
                "exception": reply["exceptionDetails"],
            }));
        }
        let value = reply["result"].get("value").cloned().unwrap_or(Value::Null);
        let encoded = serde_json::to_string(&value).unwrap_or_default();
        if encoded.len() > MAX_JSON_REPLY_BYTES {
            let mut end = (MAX_JSON_REPLY_BYTES / 2).min(encoded.len());
            while !encoded.is_char_boundary(end) {
                end -= 1;
            }
            return Ok(json!({
                "tab_handle": target_id,
                "ok": true,
                "truncated": true,
                "total_bytes": encoded.len(),
                "preview": &encoded[..end],
            }));
        }
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "value": value,
        }));
    }

    if let Some(cdp_req) = params.get("cdp").filter(|v| v.is_object()) {
        let method = cdp_req["method"].as_str().ok_or("invalid_params")?;
        if !crate::browser::cdp_method_allowed(method) {
            return Err("cdp_method_forbidden");
        }
        let mut method_params = cdp_req
            .get("params")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !method_params.is_object() {
            return Err("invalid_params");
        }
        if method == "Page.navigate" {
            let url = method_params["url"].as_str().ok_or("invalid_params")?;
            cdp.check_url(url)?;
        }
        let (call_session, ctx_id, detach_after) =
            resolve_frame_eval_target(cdp, session, frame_id).await?;
        if !detach_after {
            if let Some(cid) = ctx_id {
                if method == "Runtime.evaluate" && method_params.get("contextId").is_none() {
                    method_params["contextId"] = json!(cid);
                }
            }
            if let Some(fid) = frame_id {
                if method == "Page.navigate" && method_params.get("frameId").is_none() {
                    method_params["frameId"] = json!(fid);
                }
            }
        }
        let result = cdp.call(Some(&call_session), method, method_params).await;
        if detach_after {
            let _ = cdp.detach(&call_session).await;
        }
        let result = result?;
        let encoded = serde_json::to_string(&result).unwrap_or_default();
        if encoded.len() > MAX_JSON_REPLY_BYTES {
            return Err("cdp_reply_too_large");
        }
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "method": method,
            "result": result,
        }));
    }

    if let Some(input) = params.get("input").filter(|v| v.is_object()) {
        if let Some(upload) = input.get("upload").filter(|v| v.is_object()) {
            let target = upload["target"].as_str().ok_or("invalid_params")?;
            let paths = parse_upload_paths(upload)?;
            let (eval_session, ctx_id, detach_after) =
                resolve_frame_eval_target(cdp, session, frame_id).await?;
            let result =
                direct_upload(cdp, &eval_session, ctx_id, target_id, target, &paths, cursor).await;
            if detach_after {
                let _ = cdp.detach(&eval_session).await;
            }
            return result;
        }
        let (eval_session, ctx_id, detach_after) =
            resolve_frame_eval_target(cdp, session, frame_id).await?;
        let res = dispatch_direct_input(cdp, &eval_session, ctx_id, target_id, input, cursor, bring_to_front).await;
        if detach_after {
            let _ = cdp.detach(&eval_session).await;
        }
        return res;
    }

    Err("invalid_params")
}

fn parse_upload_paths(upload: &Value) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    if let Some(arr) = upload.get("paths").and_then(Value::as_array) {
        if arr.is_empty() || arr.len() > 20 {
            return Err("invalid_params");
        }
        for item in arr {
            let s = item.as_str().filter(|p| !p.is_empty()).ok_or("invalid_params")?;
            paths.push(s.to_owned());
        }
    } else if let Some(single) = upload["path"].as_str().filter(|p| !p.is_empty()) {
        paths.push(single.to_owned());
    } else {
        return Err("invalid_params");
    }
    Ok(paths)
}

async fn run_wait(
    cdp: &mut Cdp,
    session: &str,
    ctx_id: Option<u64>,
    target_id: &str,
    wait_req: &Value,
) -> Result<Value> {
    let selector = wait_req["selector"].as_str().filter(|s| !s.is_empty());
    let text = wait_req["text"].as_str().filter(|s| !s.is_empty());
    let url_sub = wait_req["url"].as_str().filter(|s| !s.is_empty());
    if selector.is_none() && text.is_none() && url_sub.is_none() {
        return Err("invalid_params");
    }
    let timeout_ms = wait_req["timeout_ms"]
        .as_u64()
        .unwrap_or(5000)
        .clamp(100, 30_000);
    let sel_check = match selector {
        Some(sel) => format!("Boolean({})", resolve_target_js(sel)),
        None => "true".to_owned(),
    };
    let text_json = serde_json::to_string(text.unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
    let url_json = serde_json::to_string(url_sub.unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
    let has_text = text.is_some();
    let has_url = url_sub.is_some();
    let check_js = format!(
        r#"(() => {{
  const selOk = {sel_check};
  if (!selOk) return false;
  if ({has_url} && !location.href.includes({url_json})) return false;
  if ({has_text}) {{
    const want = {text_json};
    let txt = document.body?.innerText || '';
    if (!txt.includes(want)) {{
      const roots = [];
      const walk = r => {{
        if (!r || roots.length >= 128) return;
        for (const el of r.querySelectorAll('*')) {{
          if (el.shadowRoot) {{
            roots.push(el.shadowRoot);
            walk(el.shadowRoot);
          }}
        }}
      }};
      walk(document);
      if (!roots.some(sr => (sr.textContent || '').includes(want))) return false;
    }}
  }}
  return true;
}})()"#
    );
    let started = Instant::now();
    loop {
        let matched = eval_in(cdp, session, ctx_id, check_js.clone())
            .await
            .ok()
            .is_some_and(|v| v["result"]["value"] == true);
        if matched {
            let state = page_meta(cdp, session).await;
            return Ok(json!({
                "tab_handle": target_id,
                "ok": true,
                "matched": true,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "url": state.0,
                "title": state.1,
            }));
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            let state = page_meta(cdp, session).await;
            return Ok(json!({
                "tab_handle": target_id,
                "ok": false,
                "matched": false,
                "timed_out": true,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "url": state.0,
                "title": state.1,
            }));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn eval_in(cdp: &mut Cdp, session: &str, ctx_id: Option<u64>, expression: String) -> Result<Value> {
    cdp.evaluate(session, ctx_id, expression, json!({"userGesture":true})).await
}

struct LocatedPoint {
    x: f64,
    y: f64,
    vw: u64,
    vh: u64,
    label: String,
}

async fn locate_target_point(
    cdp: &mut Cdp,
    session: &str,
    ctx_id: Option<u64>,
    target: &str,
) -> Result<LocatedPoint> {
    let locate = format!(
        r#"(() => {{
  const el = {resolver};
  if (!el) return {{ found: false }};
  el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
  const r = el.getBoundingClientRect();
  let ox = 0, oy = 0;
  try {{
    if (el.ownerDocument !== document && el.ownerDocument.defaultView?.frameElement) {{
      const fr = el.ownerDocument.defaultView.frameElement.getBoundingClientRect();
      ox = fr.left; oy = fr.top;
    }}
  }} catch (_) {{}}
  const lbl = (el.getAttribute('aria-label') || el.innerText || el.getAttribute('placeholder') || el.getAttribute('title') || el.tagName || '').trim().replace(/\s+/g, ' ').slice(0, 48);
  return {{
    found: true,
    x: ox + r.left + r.width / 2,
    y: oy + r.top + r.height / 2,
    vw: Math.round(window.innerWidth || 0),
    vh: Math.round(window.innerHeight || 0),
    label: lbl
  }};
}})()"#,
        resolver = resolve_target_js(target)
    );
    let reply = eval_in(cdp, session, ctx_id, locate).await?;
    let info = &reply["result"]["value"];
    if info["found"] != true {
        return Err("element_not_found");
    }
    Ok(LocatedPoint {
        x: info["x"].as_f64().unwrap_or(0.0),
        y: info["y"].as_f64().unwrap_or(0.0),
        vw: info["vw"].as_u64().unwrap_or(0),
        vh: info["vh"].as_u64().unwrap_or(0),
        label: info["label"].as_str().unwrap_or("").to_owned(),
    })
}

fn extract_target_selector(spec: &Value) -> Option<&str> {
    spec.as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| spec.get("target").and_then(Value::as_str).filter(|s| !s.is_empty()))
}

fn click_probe_arm_js(target: &str) -> String {
    format!(
        r#"(() => {{
  try {{ window.__kagehaClickProbe?.cleanup?.(); }} catch (_) {{}}
  const el = {resolver};
  if (!el) return false;
  const win = el.ownerDocument?.defaultView || window;
  const state = {{ el, win, seen: false, cleanup: () => {{}} }};
  const onEvent = (ev) => {{
    if (state.seen) return;
    const t = ev.target;
    if (t === el) {{ state.seen = true; return; }}
    try {{
      if (t && typeof el.contains === 'function' && el.contains(t)) {{ state.seen = true; return; }}
      if (t && typeof t.contains === 'function' && t.contains(el)) {{ state.seen = true; return; }}
      if (typeof ev.composedPath === 'function' && ev.composedPath().includes(el)) {{ state.seen = true; return; }}
    }} catch (_) {{}}
  }};
  for (const kind of ['pointerdown', 'mousedown', 'click']) {{
    win.addEventListener(kind, onEvent, true);
  }}
  state.cleanup = () => {{
    for (const kind of ['pointerdown', 'mousedown', 'click']) {{
      try {{ win.removeEventListener(kind, onEvent, true); }} catch (_) {{}}
    }}
    if (window.__kagehaClickProbe === state) delete window.__kagehaClickProbe;
  }};
  window.__kagehaClickProbe = state;
  return true;
}})()"#,
        resolver = resolve_target_js(target)
    )
}

fn click_probe_finish_js(allow_fallback: bool) -> &'static str {
    if allow_fallback {
        r#"(() => {
  const state = window.__kagehaClickProbe;
  if (!state) return false;
  try {
    state.cleanup();
    if (state.seen || !state.el || !state.el.isConnected) return false;
    try { state.el.focus?.({ preventScroll: true }); } catch (_) {}
    if (typeof state.el.click === 'function') {
      state.el.click();
    } else {
      state.el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, view: state.win || window }));
    }
    return true;
  } finally {
    try { state.cleanup(); } catch (_) {}
  }
})()"#
    } else {
        r#"(() => {
  try { window.__kagehaClickProbe?.cleanup?.(); } catch (_) {}
  return false;
})()"#
    }
}

async fn resolve_target_or_xy(
    cdp: &mut Cdp,
    session: &str,
    ctx_id: Option<u64>,
    spec: &Value,
    default_vp: (u64, u64),
) -> Result<(LocatedPoint, String)> {
    if let Some(target) = extract_target_selector(spec) {
        let pt = locate_target_point(cdp, session, ctx_id, target).await?;
        return Ok((pt, target.to_owned()));
    }
    let obj = spec.as_object().ok_or("invalid_params")?;
    let x = obj.get("x").and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or("invalid_params")?;
    let y = obj.get("y").and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or("invalid_params")?;
    Ok((
        LocatedPoint {
            x,
            y,
            vw: default_vp.0,
            vh: default_vp.1,
            label: format!("({}, {})", x.round() as i64, y.round() as i64),
        },
        format!("({},{})", x.round() as i64, y.round() as i64),
    ))
}

fn parse_mouse_button(raw: Option<&str>) -> Result<(&'static str, u64)> {
    match raw.unwrap_or("left") {
        "left" => Ok(("left", 1)),
        "right" => Ok(("right", 2)),
        "middle" => Ok(("middle", 4)),
        _ => Err("invalid_params"),
    }
}

fn short_action_label(prefix: &str, label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        prefix.to_owned()
    } else {
        let clipped: String = trimmed.chars().take(36).collect();
        format!("{prefix} {clipped}")
    }
}

async fn loader_id(cdp: &mut Cdp, session: &str) -> Option<String> {
    cdp.command(Some(session), "Page.getFrameTree").await.ok()
        .and_then(|t| t["frameTree"]["frame"]["loaderId"].as_str().map(str::to_owned))
}

async fn dispatch_mouse_click(
    cdp: &mut Cdp,
    session: &str,
    x: f64,
    y: f64,
    button: &str,
    button_mask: u64,
    click_count: u64,
) -> Result<()> {
    cdp.call(Some(session), "Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y})).await?;
    for c in 1..=click_count {
        for (kind, buttons) in [("mousePressed", button_mask), ("mouseReleased", 0)] {
            let params = panel::mouse_button_event(kind, x, y, button, c, buttons, 0);
            cdp.call(Some(session), "Input.dispatchMouseEvent", params).await?;
        }
    }
    Ok(())
}

async fn tap_key(cdp: &mut Cdp, session: &str, key: &str) -> Result<()> {
    let parsed = crate::keyboard::Key::parse(key)?;
    parsed.send(cdp, session, true).await?;
    parsed.send(cdp, session, false).await
}

async fn perform_click(
    cdp: &mut Cdp,
    session: &str,
    ctx_id: Option<u64>,
    target_id: &str,
    spec: &Value,
    default_button: &str,
    default_count: u64,
    intent: &str,
    label_prefix: &str,
    cursor: Option<CursorContext<'_>>,
    bring_to_front: bool,
) -> Result<Value> {
    if bring_to_front {
        let _ = cdp.command(Some(session), "Page.bringToFront").await;
    }
    let before_loader = loader_id(cdp, session).await;
    let (button_name, button_mask) =
        parse_mouse_button(spec.get("button").and_then(Value::as_str).or(Some(default_button)))?;
    let click_count = spec
        .get("click_count")
        .and_then(Value::as_u64)
        .unwrap_or(default_count)
        .clamp(1, 3);
    let default_vp = cursor.map_or((1280, 800), |c| c.default_viewport);
    let (pt, desc) = resolve_target_or_xy(cdp, session, ctx_id, spec, default_vp).await?;
    let target_selector = extract_target_selector(spec);
    // Background/unfocused headed-private Chrome windows (`!bring_to_front`) can silently swallow
    // raw CDP mouse events without dispatching pointer/click events. Arm a target-scoped probe on
    // the element's owner window (supporting same-origin iframes) only when a known document is loaded.
    let armed = if !bring_to_front && button_name == "left" && click_count == 1 && before_loader.is_some() {
        if let Some(target) = target_selector {
            eval_in(cdp, session, ctx_id, click_probe_arm_js(target))
                .await
                .ok()
                .is_some_and(|v| v["result"]["value"] == true)
        } else {
            false
        }
    } else {
        false
    };
    if let Some(ctx) = cursor {
        let lbl = short_action_label(label_prefix, &pt.label);
        ctx.emit(pt.x, pt.y, pt.vw, pt.vh, "clicking", true, intent, &lbl);
    }
    let dispatch_res = dispatch_mouse_click(cdp, session, pt.x, pt.y, button_name, button_mask, click_count).await;
    if armed {
        if let Err(err) = dispatch_res {
            let _ = eval_in(cdp, session, ctx_id, click_probe_finish_js(false).into()).await;
            return Err(err);
        }
        let after_loader = loader_id(cdp, session).await;
        let same_doc = before_loader.is_some() && after_loader == before_loader;
        if same_doc {
            eval_in(cdp, session, ctx_id, click_probe_finish_js(true).into()).await?;
        } else {
            let _ = eval_in(cdp, session, ctx_id, click_probe_finish_js(false).into()).await;
        }
    } else {
        dispatch_res?;
    }
    settle_after_interaction(cdp, session, before_loader.as_deref()).await;
    let state = page_meta(cdp, session).await;
    Ok(json!({
        "tab_handle": target_id,
        "ok": true,
        "clicked": desc,
        "x": pt.x,
        "y": pt.y,
        "button": button_name,
        "click_count": click_count,
        "url": state.0,
        "title": state.1,
    }))
}

async fn dispatch_direct_input(
    cdp: &mut Cdp,
    session: &str,
    ctx_id: Option<u64>,
    target_id: &str,
    input: &Value,
    cursor: Option<CursorContext<'_>>,
    bring_to_front: bool,
) -> Result<Value> {
    for (key, button, count, label) in [
        ("click", "left", 1, "Clicking"),
        ("double_click", "left", 2, "Double-clicking"),
        ("right_click", "right", 1, "Right-clicking"),
    ] {
        if let Some(spec) = input.get(key).filter(|v| v.is_string() || v.is_object()) {
            return perform_click(cdp, session, ctx_id, target_id, spec, button, count, key, label, cursor, bring_to_front).await;
        }
    }

    if let Some(hover) = input.get("hover").filter(|v| v.is_string() || v.is_object()) {
        if bring_to_front {
            let _ = cdp.command(Some(session), "Page.bringToFront").await;
        }
        let default_vp = cursor.map_or((1280, 800), |c| c.default_viewport);
        let (pt, desc) = resolve_target_or_xy(cdp, session, ctx_id, hover, default_vp).await?;
        if let Some(ctx) = cursor {
            let lbl = short_action_label("Hovering", &pt.label);
            ctx.emit(pt.x, pt.y, pt.vw, pt.vh, "browsing", false, "hover", &lbl);
        }
        cdp.call(
            Some(session),
            "Input.dispatchMouseEvent",
            json!({"type": "mouseMoved", "x": pt.x, "y": pt.y}),
        )
        .await?;
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "hovered": desc,
            "x": pt.x,
            "y": pt.y,
        }));
    }

    if let Some(drag) = input.get("drag").filter(|v| v.is_object()) {
        let from_spec = drag.get("from").filter(|v| v.is_string() || v.is_object()).ok_or("invalid_params")?;
        let to_spec = drag.get("to").filter(|v| v.is_string() || v.is_object()).ok_or("invalid_params")?;
        let steps = drag["steps"].as_u64().unwrap_or(8).clamp(2, 40) as u32;
        if bring_to_front {
            let _ = cdp.command(Some(session), "Page.bringToFront").await;
        }
        let default_vp = cursor.map_or((1280, 800), |c| c.default_viewport);
        let (from_pt, _) = resolve_target_or_xy(cdp, session, ctx_id, from_spec, default_vp).await?;
        let (to_pt, _) = resolve_target_or_xy(cdp, session, ctx_id, to_spec, default_vp).await?;
        let vw = if from_pt.vw > 0 { from_pt.vw } else { to_pt.vw };
        let vh = if from_pt.vh > 0 { from_pt.vh } else { to_pt.vh };
        if let Some(ctx) = cursor {
            ctx.emit(from_pt.x, from_pt.y, vw, vh, "clicking", true, "drag", "Dragging");
        }
        cdp.call(
            Some(session),
            "Input.dispatchMouseEvent",
            json!({"type": "mouseMoved", "x": from_pt.x, "y": from_pt.y}),
        )
        .await?;
        cdp.call(
            Some(session),
            "Input.dispatchMouseEvent",
            json!({"type": "mousePressed", "x": from_pt.x, "y": from_pt.y, "button": "left", "buttons": 1, "clickCount": 1}),
        )
        .await?;
        let mid_step = steps / 2;
        for step in 1..=steps {
            let progress = step as f64 / steps as f64;
            let ix = from_pt.x + (to_pt.x - from_pt.x) * progress;
            let iy = from_pt.y + (to_pt.y - from_pt.y) * progress;
            if let Some(ctx) = cursor {
                if step == mid_step || step == steps {
                    ctx.emit(ix, iy, vw, vh, "browsing", false, "drag", "Dragging");
                }
            }
            cdp.call(
                Some(session),
                "Input.dispatchMouseEvent",
                json!({"type": "mouseMoved", "x": ix, "y": iy, "button": "left", "buttons": 1}),
            )
            .await?;
        }
        cdp.call(
            Some(session),
            "Input.dispatchMouseEvent",
            json!({"type": "mouseReleased", "x": to_pt.x, "y": to_pt.y, "button": "left", "buttons": 0, "clickCount": 1}),
        )
        .await?;
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "from": {"x": from_pt.x, "y": from_pt.y},
            "to": {"x": to_pt.x, "y": to_pt.y},
        }));
    }

    if let Some(fill) = input.get("fill").filter(|v| v.is_object()) {
        let target = fill["target"].as_str().ok_or("invalid_params")?;
        let text = fill["text"].as_str().ok_or("invalid_params")?;
        if text.len() > 16_384 {
            return Err("invalid_params");
        }
        if let Some(ctx) = cursor {
            if let Ok(pt) = locate_target_point(cdp, session, ctx_id, target).await {
                let lbl = short_action_label("Typing into", &pt.label);
                ctx.emit(pt.x, pt.y, pt.vw, pt.vh, "typing", false, "fill", &lbl);
            }
        }
        let text_json = serde_json::to_string(text).map_err(|_| "invalid_params")?;
        let script = format!(
            r#"(() => {{
  const el = {resolver};
  if (!el) return {{ found: false }};
  el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
  el.focus();
  const val = {text_json};
  if (el.isContentEditable) {{
    el.innerText = val;
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
    return {{ found: true, value: el.innerText }};
  }}
  const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
  if (setter) setter.call(el, val); else el.value = val;
  el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return {{ found: true, value: (el.type === 'password' || el.hasAttribute('data-kageha-secret')) ? '***' : String(el.value || '') }};
}})()"#,
            resolver = resolve_target_js(target)
        );
        let reply = eval_in(cdp, session, ctx_id, script).await?;
        let info = &reply["result"]["value"];
        if info["found"] != true {
            return Err("element_not_found");
        }
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "target": target,
            "value": info["value"],
        }));
    }

    if let Some(ty) = input.get("type").filter(|v| v.is_object()) {
        let text = ty["text"].as_str().ok_or("invalid_params")?;
        if text.len() > 16_384 {
            return Err("invalid_params");
        }
        let target = ty["target"].as_str().filter(|s| !s.is_empty());
        let clear = ty["clear"].as_bool().unwrap_or(false);
        let submit = ty["submit"].as_bool().unwrap_or(false);
        if bring_to_front {
            let _ = cdp.command(Some(session), "Page.bringToFront").await;
        }
        let before_loader = if submit {
            loader_id(cdp, session).await
        } else {
            None
        };
        if let Some(target_sel) = target {
            let pt = locate_target_point(cdp, session, ctx_id, target_sel).await?;
            if let Some(ctx) = cursor {
                let lbl = short_action_label("Typing into", &pt.label);
                ctx.emit(pt.x, pt.y, pt.vw, pt.vh, "typing", false, "type", &lbl);
            }
            // Click and focus so rich editors (ProseMirror, Slate, LinkedIn, Monaco) get real caret focus.
            dispatch_mouse_click(cdp, session, pt.x, pt.y, "left", 1, 1).await?;
            let focus_js = format!(
                r#"(() => {{
  const el = {resolver};
  if (!el) return false;
  el.focus();
  if ({clear}) {{
    if (el.isContentEditable) {{
      document.execCommand('selectAll', false, null);
    }} else if (typeof el.select === 'function') {{
      el.select();
    }}
  }}
  return true;
}})()"#,
                resolver = resolve_target_js(target_sel),
            );
            let _ = eval_in(cdp, session, ctx_id, focus_js).await;
            if clear { let _ = tap_key(cdp, session, "Backspace").await; }
        } else {
            if let Some(ctx) = cursor {
                let (vw, vh) = ctx.default_viewport;
                ctx.emit(vw as f64 / 2.0, vh as f64 / 2.0, vw, vh, "typing", false, "type", "Typing");
            }
            if clear {
                let _ = eval_in(cdp, session, ctx_id, "document.execCommand('selectAll', false, null)".into()).await;
                let _ = tap_key(cdp, session, "Backspace").await;
            }
        }
        if !text.is_empty() {
            cdp.call(Some(session), "Input.insertText", json!({"text": text}))
                .await?;
        }
        if submit {
            tap_key(cdp, session, "Enter").await?;
            settle_after_interaction(cdp, session, before_loader.as_deref()).await;
        }
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "typed": text.len(),
            "submitted": submit,
        }));
    }

    if let Some(sel) = input.get("select_option").filter(|v| v.is_object()) {
        let target = sel["target"].as_str().ok_or("invalid_params")?;
        let want_value = sel["value"].as_str();
        let want_label = sel["label"].as_str();
        let want_index = sel["index"].as_u64();
        if want_value.is_none() && want_label.is_none() && want_index.is_none() {
            return Err("invalid_params");
        }
        if let Some(ctx) = cursor {
            if let Ok(pt) = locate_target_point(cdp, session, ctx_id, target).await {
                let lbl = short_action_label("Selecting", &pt.label);
                ctx.emit(pt.x, pt.y, pt.vw, pt.vh, "clicking", true, "select_option", &lbl);
            }
        }
        let val_json = serde_json::to_string(&want_value).unwrap_or_else(|_| "null".into());
        let lbl_json = serde_json::to_string(&want_label).unwrap_or_else(|_| "null".into());
        let idx_json = serde_json::to_string(&want_index).unwrap_or_else(|_| "null".into());
        let script = format!(
            r#"(() => {{
  const el = {resolver};
  if (!el) return {{ found: false }};
  if (el.tagName !== 'SELECT' || !el.options) return {{ found: true, invalid: true }};
  if (el.disabled) return {{ found: true, disabled: true }};
  el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
  const wantVal = {val_json};
  const wantLbl = {lbl_json};
  const wantIdx = {idx_json};
  const opts = Array.from(el.options);
  let chosen = null;
  if (wantIdx !== null) {{
    if (wantIdx >= 0 && wantIdx < opts.length && !opts[wantIdx].disabled) chosen = opts[wantIdx];
  }} else if (wantVal !== null) {{
    chosen = opts.find(o => !o.disabled && o.value === wantVal) || null;
  }} else if (wantLbl !== null) {{
    const norm = wantLbl.trim();
    chosen = opts.find(o => !o.disabled && (o.label || o.text || '').trim() === norm)
      || opts.find(o => !o.disabled && (o.label || o.text || '').trim().toLowerCase() === norm.toLowerCase())
      || null;
  }}
  if (!chosen) return {{ found: true, unavailable: true }};
  el.focus();
  el.selectedIndex = chosen.index;
  el.value = chosen.value;
  el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return {{ found: true, ok: true, index: chosen.index, value: chosen.value, label: (chosen.label || chosen.text || '').trim() }};
}})()"#,
            resolver = resolve_target_js(target),
        );
        let reply = eval_in(cdp, session, ctx_id, script).await?;
        let info = &reply["result"]["value"];
        if info["found"] != true {
            return Err("element_not_found");
        }
        if info["disabled"] == true {
            return Err("input_disabled");
        }
        if info["invalid"] == true {
            // Custom ARIA / React / Workday / Greenhouse dropdown fallback: open popup & click option.
            if bring_to_front {
                let _ = cdp.command(Some(session), "Page.bringToFront").await;
            }
            if let Ok(pt) = locate_target_point(cdp, session, ctx_id, target).await {
                let _ = dispatch_mouse_click(cdp, session, pt.x, pt.y, "left", 1, 1).await;
            }
            tokio::time::sleep(Duration::from_millis(140)).await;
            let custom_js = format!(
                r#"(() => {{
  const wantVal = {val_json};
  const wantLbl = {lbl_json};
  const wantIdx = {idx_json};
  const visible = el => {{
    if (!el || el.getAttribute('aria-disabled') === 'true') return false;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return false;
    const cs = getComputedStyle(el);
    return cs.visibility !== 'hidden' && cs.display !== 'none' && cs.opacity !== '0';
  }};
  const raw = Array.from(document.querySelectorAll('[role="option"], [role="menuitem"], [role="listbox"] li, [class*="option"]:not(select), [data-value]')).filter(visible);
  const seen = new Set();
  const opts = raw.filter(el => {{ if (seen.has(el)) return false; seen.add(el); return (el.innerText || el.textContent || '').trim().length > 0; }});
  const txt = el => (el.innerText || el.textContent || '').trim();
  const val = el => (el.getAttribute('data-value') || el.getAttribute('value') || '').trim();
  let chosen = null;
  if (wantIdx !== null && wantIdx >= 0 && wantIdx < opts.length) {{
    chosen = opts[wantIdx];
  }} else if (wantVal !== null) {{
    const nv = wantVal.trim().toLowerCase();
    chosen = opts.find(o => val(o).toLowerCase() === nv || txt(o).toLowerCase() === nv) || null;
  }} else if (wantLbl !== null) {{
    const nl = wantLbl.trim().toLowerCase();
    chosen = opts.find(o => txt(o).toLowerCase() === nl) || opts.find(o => txt(o).toLowerCase().includes(nl)) || null;
  }}
  if (!chosen) return {{ ok: false, available: opts.slice(0, 10).map(txt) }};
  chosen.scrollIntoView({{ block: 'nearest', behavior: 'instant' }});
  chosen.click();
  return {{ ok: true, label: txt(chosen), value: val(chosen) || txt(chosen), index: opts.indexOf(chosen) }};
}})()"#
            );
            let custom = eval_in(cdp, session, ctx_id, custom_js).await?;
            let cinfo = &custom["result"]["value"];
            if cinfo["ok"] == true {
                return Ok(json!({
                    "tab_handle": target_id,
                    "ok": true,
                    "target": target,
                    "custom_dropdown": true,
                    "index": cinfo["index"],
                    "value": cinfo["value"],
                    "label": cinfo["label"],
                }));
            }
            return Err("select_option_unavailable");
        }
        if info["unavailable"] == true || info["ok"] != true {
            return Err("select_option_unavailable");
        }
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "target": target,
            "index": info["index"],
            "value": info["value"],
            "label": info["label"],
        }));
    }

    if let Some(key) = input["press"].as_str() {
        if bring_to_front {
            let _ = cdp.command(Some(session), "Page.bringToFront").await;
        }
        let before_loader = loader_id(cdp, session).await;
        tap_key(cdp, session, key).await?;
        if matches!(key, "Enter" | "Return") {
            settle_after_interaction(cdp, session, before_loader.as_deref()).await;
        }
        return Ok(json!({"tab_handle": target_id, "ok": true, "pressed": key}));
    }

    if let Some(scroll) = input.get("scroll").filter(|v| v.is_object()) {
        if bring_to_front {
            let _ = cdp.command(Some(session), "Page.bringToFront").await;
        }
        let default_vp = cursor.map_or((1280, 800), |c| c.default_viewport);
        let (x, y, vw, vh) = if let Some(target_sel) = scroll["target"].as_str().filter(|s| !s.is_empty()) {
            let pt = locate_target_point(cdp, session, ctx_id, target_sel).await?;
            (pt.x, pt.y, pt.vw, pt.vh)
        } else {
            let x = scroll["x"].as_f64().unwrap_or((default_vp.0 as f64 / 2.0).max(200.0));
            let y = scroll["y"].as_f64().unwrap_or((default_vp.1 as f64 / 2.0).max(200.0));
            (x, y, default_vp.0, default_vp.1)
        };
        let dx = scroll["delta_x"].as_f64().unwrap_or(0.0).clamp(-5000.0, 5000.0);
        let dy = scroll["delta_y"].as_f64().unwrap_or(400.0).clamp(-5000.0, 5000.0);
        if let Some(ctx) = cursor {
            let lbl = if dy > 0.0 {
                "Scrolling down"
            } else if dy < 0.0 {
                "Scrolling up"
            } else {
                "Scrolling"
            };
            ctx.emit(x, y, vw, vh, "scrolling", false, "scroll", lbl);
        }
        let wheel_res = tokio::time::timeout(
            Duration::from_millis(650),
            cdp.call(
                Some(session),
                "Input.dispatchMouseEvent",
                json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy}),
            ),
        )
        .await;
        if !matches!(wheel_res, Ok(Ok(_))) {
            cdp.call(
                Some(session),
                "Input.synthesizeScrollGesture",
                panel::scroll_gesture(x, y, dx, dy),
            )
            .await?;
        }
        return Ok(json!({
            "tab_handle": target_id,
            "ok": true,
            "x": x,
            "y": y,
            "delta_x": dx,
            "delta_y": dy
        }));
    }

    Err("invalid_params")
}

/// Attaches one or more host-verified local files to an `<input type="file">` resolved by selector or ref.
pub(crate) async fn direct_upload(
    cdp: &mut Cdp,
    session: &str,
    ctx_id: Option<u64>,
    target_id: &str,
    target: &str,
    paths: &[String],
    cursor: Option<CursorContext<'_>>,
) -> Result<Value> {
    if paths.is_empty() || paths.len() > 20 {
        return Err("invalid_params");
    }
    let mut names = Vec::with_capacity(paths.len());
    for path in paths {
        let file_path = Path::new(path);
        if !file_path.is_absolute() {
            return Err("invalid_params");
        }
        let meta = std::fs::symlink_metadata(file_path).map_err(|_| "upload_file_unavailable")?;
        if !meta.is_file() {
            return Err("upload_file_unavailable");
        }
        let name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        names.push(name);
    }
    if let Some(ctx) = cursor {
        if let Ok(pt) = locate_target_point(cdp, session, ctx_id, target).await {
            ctx.emit(pt.x, pt.y, pt.vw, pt.vh, "clicking", true, "upload", "Uploading file");
        }
    }
    let _ = cdp.command(Some(session), "DOM.enable").await;
    let _ = cdp.call(Some(session), "DOM.getDocument", json!({"depth": 0})).await;
    let file_input_js = format!(
        r#"(() => {{
  const isFile = el => el && el.tagName === 'INPUT' && String(el.type || '').toLowerCase() === 'file';
  const el = {resolver};
  if (isFile(el)) return el;
  if (el) {{
    const inside = el.querySelector?.('input[type="file"]');
    if (isFile(inside)) return inside;
    if (el.htmlFor) {{
      const linked = document.getElementById(el.htmlFor);
      if (isFile(linked)) return linked;
    }}
    let cur = el.parentElement;
    for (let i = 0; i < 6 && cur; i++, cur = cur.parentElement) {{
      const nearby = cur.querySelector?.('input[type="file"]');
      if (isFile(nearby)) return nearby;
    }}
  }}
  const all = Array.from(document.querySelectorAll('input[type="file"]'));
  return all.length === 1 ? all[0] : null;
}})()"#,
        resolver = resolve_target_js(target)
    );
    let mut eval_params = json!({"expression": file_input_js, "returnByValue": false});
    if let Some(id) = ctx_id {
        eval_params["contextId"] = json!(id);
    }
    let eval = cdp
        .call(Some(session), "Runtime.evaluate", eval_params)
        .await?;
    let object_id = eval["result"]["objectId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("element_not_found")?;
    let node = cdp
        .call(Some(session), "DOM.requestNode", json!({"objectId": object_id}))
        .await?;
    let node_id = node["nodeId"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or("element_not_found")?;
    cdp.call(
        Some(session),
        "DOM.setFileInputFiles",
        json!({"nodeId": node_id, "files": paths}),
    )
    .await?;
    // Notify React/ATS frameworks that listen on input/change after CDP sets files.
    let _ = cdp
        .call(
            Some(session),
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": "function(){ this.dispatchEvent(new Event('input', {bubbles:true})); this.dispatchEvent(new Event('change', {bubbles:true})); }",
            }),
        )
        .await;
    let first_name = names.first().cloned().unwrap_or_default();
    Ok(json!({
        "tab_handle": target_id,
        "ok": true,
        "target": target,
        "attached": first_name,
        "attached_files": names,
    }))
}

/// Fills a password or verification code directly without ever echoing the secret back.
pub(crate) async fn direct_fill_secret(
    cdp: &mut Cdp,
    session: &str,
    target_id: &str,
    target: &str,
    secret: &str,
    allow_segmented_otp: bool,
    cursor: Option<CursorContext<'_>>,
) -> Result<Value> {
    if let Some(ctx) = cursor {
        if let Ok(pt) = locate_target_point(cdp, session, None, target).await {
            ctx.emit(
                pt.x,
                pt.y,
                pt.vw,
                pt.vh,
                "typing",
                false,
                "credential",
                "Entering credential",
            );
        }
    }
    let secret_json = serde_json::to_string(secret).map_err(|_| "invalid_params")?;
    let script = format!(
        r#"(() => {{
  const el = {resolver};
  if (!el) return {{ found: false }};
  el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
  const secret = {secret_json};
  const setVal = (input, val) => {{
    input.setAttribute('data-kageha-secret', '1');
    input.focus();
    const proto = input.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
    if (setter) setter.call(input, val); else input.value = val;
    input.dispatchEvent(new Event('input', {{ bubbles: true }}));
    input.dispatchEvent(new Event('change', {{ bubbles: true }}));
  }};
  if ({allow_segmented_otp} && el.tagName === 'INPUT' && Number(el.maxLength) === 1 && secret.length >= 4 && secret.length <= 12) {{
    const parent = el.form || el.parentElement?.parentElement || el.parentElement || document;
    const group = Array.from(parent.querySelectorAll('input')).filter(i => !i.disabled && Number(i.maxLength) === 1);
    const start = group.indexOf(el);
    if (start >= 0 && group.length - start >= secret.length) {{
      for (let i = 0; i < secret.length; i++) {{
        const cell = group[start + i];
        if (!cell || cell.disabled || cell.readOnly) {{
          return {{ found: true, filled: false, uncertain: i > 0, not_actionable: i === 0 }};
        }}
        setVal(cell, secret[i]);
        if (cell.disabled || cell.value !== secret[i]) {{
          return {{ found: true, filled: false, uncertain: true }};
        }}
      }}
      return {{ found: true, filled: true, segmented: secret.length }};
    }}
  }}
  if (el.disabled || el.readOnly) return {{ found: true, filled: false, not_actionable: true }};
  setVal(el, secret);
  return {{ found: true, filled: true, segmented: 0 }};
}})()"#,
        resolver = resolve_target_js(target),
    );
    let reply = cdp.evaluate(session, None, script, json!({"userGesture": true}))
        .await?;
    if !reply["exceptionDetails"].is_null() {
        return Err("fill_secret_failed");
    }
    let info = &reply["result"]["value"];
    if info["found"] != true {
        return Err("element_not_found");
    }
    if info["uncertain"] == true {
        return Err("action_outcome_uncertain");
    }
    if info["not_actionable"] == true {
        return Err("element_not_actionable");
    }
    Ok(json!({
        "tab_handle": target_id,
        "ok": true,
        "filled": true,
        "segmented": info["segmented"],
    }))
}

/// Lightweight in-memory control lease table per workspace (replaces SQLite action_journal).
#[derive(Default)]
pub(crate) struct ControlLeases {
    leases: HashMap<String, ControlLease>,
}

struct ControlLease {
    client_id: String,
    grant_id: String,
    generation: u64,
    expires_ms: u64,
}

impl ControlLeases {
    pub fn claim(&mut self, workspace: &str, client: &str, ttl_ms: u64, now_ms: u64) -> Value {
        let next_gen = self.leases.get(workspace).map_or(1, |l| l.generation + 1);
        let grant_id = uuid::Uuid::new_v4().simple().to_string();
        let ttl = ttl_ms.clamp(1_000, 3_600_000);
        let expires_ms = now_ms.saturating_add(ttl);
        self.leases.insert(
            workspace.to_owned(),
            ControlLease {
                client_id: client.to_owned(),
                grant_id: grant_id.clone(),
                generation: next_gen,
                expires_ms,
            },
        );
        json!({
            "authority": {"generation": next_gen, "grant_id": grant_id},
            "expires_ms": expires_ms,
            "owner": client,
        })
    }

    /// Extend an existing lease in-place without churning its generation or grant_id.
    /// Prevents in-flight WebSocket input and active handoff fences from breaking on periodic renew.
    pub fn renew(
        &mut self,
        workspace: &str,
        client: &str,
        authority: Option<&crate::protocol::Authority>,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<Value> {
        let Some(auth) = authority else {
            return Err("control_authority_required");
        };
        let Some(cur) = self.leases.get_mut(workspace) else {
            return Err("control_authority_invalid");
        };
        if cur.expires_ms <= now_ms
            || cur.client_id != client
            || cur.generation != auth.generation
            || cur.grant_id != auth.grant_id
        {
            return Err("control_authority_invalid");
        }
        let ttl = ttl_ms.clamp(1_000, 3_600_000);
        cur.expires_ms = now_ms.saturating_add(ttl);
        Ok(json!({
            "authority": {"generation": cur.generation, "grant_id": cur.grant_id},
            "expires_ms": cur.expires_ms,
            "owner": cur.client_id,
        }))
    }

    pub fn release(
        &mut self,
        workspace: &str,
        client: &str,
        authority: Option<&crate::protocol::Authority>,
    ) -> Result<Value> {
        let Some(auth) = authority else {
            return Err("control_authority_required");
        };
        let Some(cur) = self.leases.get(workspace) else {
            return Ok(json!({"released": false}));
        };
        if cur.client_id != client || cur.generation != auth.generation || cur.grant_id != auth.grant_id {
            return Err("control_authority_invalid");
        }
        self.leases.remove(workspace);
        Ok(json!({"released": true}))
    }

    pub fn verify(
        &self,
        workspace: &str,
        client: &str,
        authority: Option<&crate::protocol::Authority>,
        now_ms: u64,
    ) -> Result<()> {
        let Some(cur) = self.leases.get(workspace) else {
            return Ok(());
        };
        if cur.expires_ms <= now_ms {
            return Ok(());
        }
        if let Some(auth) = authority {
            if cur.client_id == client && cur.generation == auth.generation && cur.grant_id == auth.grant_id {
                return Ok(());
            }
            return Err("control_authority_invalid");
        }
        if cur.client_id != client {
            return Err("control_authority_required");
        }
        Ok(())
    }

    pub fn require(
        &self,
        workspace: &str,
        client: &str,
        authority: Option<&crate::protocol::Authority>,
        now_ms: u64,
    ) -> Result<()> {
        let Some(auth) = authority else {
            return Err("control_authority_required");
        };
        let Some(cur) = self.leases.get(workspace) else {
            return Err("control_authority_invalid");
        };
        if cur.expires_ms <= now_ms
            || cur.client_id != client
            || cur.generation != auth.generation
            || cur.grant_id != auth.grant_id
        {
            return Err("control_authority_invalid");
        }
        Ok(())
    }
}

pub(crate) async fn page_meta(cdp: &mut Cdp, session: &str) -> (String, String) {
    let val = tokio::time::timeout(
        Duration::from_millis(800),
        cdp.evaluate(session, None, "({url: location.href, title: document.title || ''})", json!({})),
    )
    .await
    .ok()
    .and_then(|r| r.ok())
    .map(|r| r["result"]["value"].clone())
    .unwrap_or(Value::Null);
    (
        val["url"].as_str().unwrap_or("").to_owned(),
        val["title"].as_str().unwrap_or("").to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_dom_traversal_is_wired_in_observe_and_resolve_js() {
        assert!(OBSERVE_LIVE_JS.contains("el.shadowRoot"));
        assert!(OBSERVE_LIVE_JS.contains("in_shadow"));
        let js = resolve_target_js("e5");
        assert!(js.contains("el.shadowRoot"));
        assert!(js.contains("collectRoots"));
        assert!(js.contains("data-kageha-ref"));
    }

    #[test]
    fn viewport_param_parses_presets_and_explicit_dimensions() {
        let desktop = parse_viewport_param(&json!({"mode": "desktop"})).unwrap().unwrap();
        assert_eq!((desktop.width, desktop.height, desktop.mobile), (1280, 800, false));

        let mobile = parse_viewport_param(&json!({"mode": "mobile"})).unwrap().unwrap();
        assert_eq!((mobile.width, mobile.height, mobile.mobile), (390, 844, true));

        assert_eq!(parse_viewport_param(&json!({"mode": "panel"})).unwrap(), None);

        let custom = parse_viewport_param(&json!({"width": 1440, "height": 900, "dpr": 2.0, "mobile": false}))
            .unwrap()
            .unwrap();
        assert_eq!((custom.width, custom.height, custom.dpr, custom.mobile), (1440, 900, 2.0, false));

        assert!(parse_viewport_param(&json!({"mode": "unknown"})).is_err());
        assert!(parse_viewport_param(&json!({"width": 0, "height": 500})).is_err());
    }

    #[test]
    fn upload_paths_accepts_single_and_multi_file() {
        let single = parse_upload_paths(&json!({"target": "e1", "path": "/tmp/a.pdf"})).unwrap();
        assert_eq!(single, vec!["/tmp/a.pdf"]);

        let multi = parse_upload_paths(&json!({"target": "e1", "paths": ["/tmp/a.pdf", "/tmp/b.png"]})).unwrap();
        assert_eq!(multi, vec!["/tmp/a.pdf", "/tmp/b.png"]);

        assert!(parse_upload_paths(&json!({"target": "e1", "paths": []})).is_err());
        assert!(parse_upload_paths(&json!({"target": "e1"})).is_err());
    }

    #[test]
    fn download_dir_validation_rejects_relative_and_traversal() {
        assert!(validate_download_dir("relative/path").is_err());
        assert!(validate_download_dir("/tmp/../etc").is_err());
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("downloads");
        let ok = validate_download_dir(target.to_str().unwrap()).unwrap();
        assert!(ok.is_dir());
    }

    #[test]
    fn diagnostic_redaction_strips_tokens_and_credentials() {
        let redacted_url = redact_diagnostic_url("https://user:secret@example.com/api?token=abc123&page=2&api_key=xyz");
        assert!(!redacted_url.contains("secret"));
        assert!(!redacted_url.contains("abc123"));
        assert!(!redacted_url.contains("xyz"));
        assert!(redacted_url.contains("page=2"));

        let redacted_text = redact_diagnostic_text("Failed Authorization: secret-hdr Bearer my.jwt.token cookie=sid123 ok=1");
        assert!(!redacted_text.contains("secret-hdr"));
        assert!(!redacted_text.contains("my.jwt.token"));
        assert!(!redacted_text.contains("sid123"));
        assert!(redacted_text.contains("ok=1"));
    }

    #[test]
    fn click_probe_retains_original_element_on_owner_window_and_cleans_up() {
        assert_eq!(extract_target_selector(&json!("#btn")), Some("#btn"));
        assert_eq!(extract_target_selector(&json!({"target": "#btn"})), Some("#btn"));
        assert_eq!(extract_target_selector(&json!({"x": 10, "y": 20})), None);
        assert_eq!(extract_target_selector(&json!("")), None);

        let arm = click_probe_arm_js("#btn");
        assert!(arm.contains("el.ownerDocument?.defaultView || window"));
        assert!(arm.contains("['pointerdown', 'mousedown', 'click']"));
        assert!(arm.contains("composedPath"));

        let finish_fallback = click_probe_finish_js(true);
        assert!(finish_fallback.contains("state.el.isConnected"));
        assert!(finish_fallback.contains("state.el.click()"));
        assert!(finish_fallback.contains("finally"));
        assert!(!finish_fallback.contains("querySelector"));

        let finish_cleanup = click_probe_finish_js(false);
        assert!(!finish_cleanup.contains(".click("));
        assert!(finish_cleanup.contains("cleanup"));
    }

    #[test]
    fn control_lease_renew_preserves_generation_and_extends_expiry() {
        let mut leases = ControlLeases::default();
        let claimed = leases.claim("ws-1", "native-user-ws-1", 60_000, 1_000);
        let auth: crate::protocol::Authority = serde_json::from_value(claimed["authority"].clone()).unwrap();
        assert_eq!(auth.generation, 1);
        assert_eq!(claimed["expires_ms"], 61_000);

        let renewed = leases.renew("ws-1", "native-user-ws-1", Some(&auth), 60_000, 20_000).unwrap();
        assert_eq!(renewed["authority"]["generation"], 1);
        assert_eq!(renewed["authority"]["grant_id"], auth.grant_id);
        assert_eq!(renewed["expires_ms"], 80_000);

        // Wrong client or expired lease is rejected.
        assert!(leases.renew("ws-1", "agent", Some(&auth), 60_000, 25_000).is_err());
        assert!(leases.renew("ws-1", "native-user-ws-1", Some(&auth), 60_000, 90_000).is_err());
    }
}
