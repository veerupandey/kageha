//! Native macOS AppleScript/JXA adapter for Safari and non-CDP Chromium browsers.
//!
//! Tier 2 signed-in browser transport: runs `/usr/bin/osascript -l JavaScript` from the
//! trusted host (outside the chat's Seatbelt sandbox) so Kageha can list/open/navigate/
//! select/close tabs, take snapshots and window screenshots, and run JS/DOM input in
//! Safari, Chrome, Comet, Brave, Arc, Edge, Vivaldi, or Opera without needing a debug port.
use kageha_execution::browser_client::profiles::AppleScriptDialect;
use serde_json::Value;
#[cfg(any(target_os = "macos", test))]
use serde_json::json;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;
#[cfg(target_os = "macos")]
use std::sync::atomic::Ordering;

#[cfg(target_os = "macos")]
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(target_os = "macos")]
const JXA_TIMEOUT: Duration = Duration::from_secs(20);

/// Compact in-page DOM/interactive snapshot matching `kageha-browser/src/lean.rs`.
#[cfg(target_os = "macos")]
const OBSERVE_LIVE_JS: &str = r#"(() => {
  const MAX_CONTROLS = 120;
  const MAX_TEXT = 8000;
  const isVisible = el => {
    if (!el || el.nodeType !== 1) return false;
    const style = getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const labelFor = el => {
    const aria = el.getAttribute('aria-label');
    if (aria && aria.trim()) return aria.trim();
    if (el.id) {
      const lbl = document.querySelector('label[for="' + CSS.escape(el.id) + '"]');
      if (lbl && lbl.innerText.trim()) return lbl.innerText.trim();
    }
    const parentLabel = el.closest('label');
    if (parentLabel && parentLabel.innerText.trim()) return parentLabel.innerText.trim();
    return (el.getAttribute('placeholder') || el.getAttribute('title') || el.innerText || el.value || '').trim().replace(/\s+/g, ' ').slice(0, 120);
  };
  const selectorFor = el => {
    if (el.id) return '#' + CSS.escape(el.id);
    const name = el.getAttribute('name');
    const tag = el.tagName.toLowerCase();
    if (name && document.querySelectorAll(tag + '[name="' + CSS.escape(name) + '"]').length === 1) {
      return tag + '[name="' + CSS.escape(name) + '"]';
    }
    return '[data-kageha-ref="' + el.getAttribute('data-kageha-ref') + '"]';
  };
  document.querySelectorAll('[data-kageha-ref]').forEach(el => el.removeAttribute('data-kageha-ref'));
  const selector = 'a[href],button,input,textarea,select,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="radio"],[role="switch"],[role="combobox"],[role="tab"],[role="menuitem"],[contenteditable="true"]';
  const controls = [];
  let idx = 0;
  for (const el of document.querySelectorAll(selector)) {
    if (controls.length >= MAX_CONTROLS) break;
    if (el.tagName === 'INPUT' && el.type === 'hidden') continue;
    if (!isVisible(el)) continue;
    idx += 1;
    const ref = 'e' + idx;
    el.setAttribute('data-kageha-ref', ref);
    const tag = el.tagName.toLowerCase();
    const role = el.getAttribute('role') || (tag === 'a' ? 'link' : tag === 'button' ? 'button' : tag === 'select' ? 'combobox' : tag === 'textarea' ? 'textbox' : tag === 'input' ? (el.type || 'textbox') : tag);
    const item = { ref, role, tag, name: labelFor(el), selector: selectorFor(el) };
    if (tag === 'a' && el.href) item.href = el.href.slice(0, 300);
    if (tag === 'input' && (el.type === 'checkbox' || el.type === 'radio')) {
      item.checked = !!el.checked;
    } else if (tag === 'input' || tag === 'textarea' || tag === 'select') {
      if (el.type !== 'password') item.value = String(el.value || '').slice(0, 200);
    }
    if (el.disabled || el.getAttribute('aria-disabled') === 'true') item.disabled = true;
    controls.push(item);
  }
  const rawText = (document.body?.innerText || '').replace(/\n{3,}/g, '\n\n').trim();
  return {
    url: location.href,
    title: document.title || '',
    text: rawText.slice(0, MAX_TEXT),
    text_truncated: rawText.length > MAX_TEXT,
    controls,
  };
})()"#;

#[cfg(target_os = "macos")]
const JXA_DRIVER: &str = r#"
ObjC.import('stdlib');
const req = JSON.parse(ObjC.unwrap($.NSProcessInfo.processInfo.environment.objectForKey('KAGEHA_JXA_PAYLOAD')));
const app = Application(req.app_name);
const isSafari = req.dialect === 'safari';

function safeUrl(tab) {
  try { return String(tab.url() || ''); } catch (e) { return ''; }
}
function safeTitle(tab) {
  try { return String(isSafari ? (tab.name() || '') : (tab.title() || '')); } catch (e) { return ''; }
}
function safeWinId(win, idx) {
  try { return String(win.id()); } catch (e) { return String(idx + 1); }
}
function makeHandle(winId, tabIdx) {
  return 'jxa:' + req.browser_id + ':' + winId + ':' + tabIdx;
}
function parseHandle(handle) {
  if (!handle || typeof handle !== 'string') return null;
  const parts = handle.split(':');
  if (parts.length !== 4 || parts[0] !== 'jxa') return null;
  if (parts[1] !== req.browser_id) return null;
  const tabIdx = parseInt(parts[3], 10);
  if (!Number.isFinite(tabIdx) || tabIdx < 0) return null;
  return { winId: parts[2], tabIdx };
}
function listTabs() {
  const out = [];
  if (!app.running()) return out;
  const wins = app.windows();
  for (let w = 0; w < wins.length; w++) {
    const win = wins[w];
    const winId = safeWinId(win, w);
    let activeIdx = -1;
    try {
      if (isSafari) {
        const cur = win.currentTab();
        const curIdx = cur ? cur.index() : -1;
        activeIdx = curIdx - 1;
      } else {
        activeIdx = win.activeTabIndex() - 1;
      }
    } catch (e) {}
    let tabs = [];
    try { tabs = win.tabs(); } catch (e) { continue; }
    for (let t = 0; t < tabs.length; t++) {
      out.push({
        tab_handle: makeHandle(winId, t),
        window_id: winId,
        url: safeUrl(tabs[t]),
        title: safeTitle(tabs[t]),
        active: w === 0 && t === activeIdx,
      });
    }
  }
  return out;
}
function findTab(handle) {
  const wins = app.windows();
  if (!wins || wins.length === 0) return null;
  if (handle) {
    const parsed = parseHandle(handle);
    if (!parsed) return null;
    for (let w = 0; w < wins.length; w++) {
      const winId = safeWinId(wins[w], w);
      if (winId === parsed.winId) {
        const tabs = wins[w].tabs();
        if (parsed.tabIdx >= 0 && parsed.tabIdx < tabs.length) {
          return { win: wins[w], winId, tab: tabs[parsed.tabIdx], tabIdx: parsed.tabIdx };
        }
      }
    }
    return null;
  }
  const win = wins[0];
  const winId = safeWinId(win, 0);
  if (isSafari) {
    const tab = win.currentTab();
    const tabIdx = tab ? Math.max(0, tab.index() - 1) : 0;
    return tab ? { win, winId, tab, tabIdx } : null;
  } else {
    const idx = Math.max(0, win.activeTabIndex() - 1);
    const tabs = win.tabs();
    return tabs[idx] ? { win, winId, tab: tabs[idx], tabIdx: idx } : null;
  }
}
function ensureWindow() {
  if (!app.running()) {
    app.launch();
    delay(0.5);
  }
  if (app.windows().length === 0) {
    if (isSafari) {
      app.Document().make();
    } else {
      app.Window().make();
    }
    delay(0.3);
  }
  return app.windows()[0];
}
function openNewTab(url) {
  const win = ensureWindow();
  const winId = safeWinId(win, 0);
  const tab = app.Tab({ url: url });
  win.tabs.push(tab);
  if (isSafari) win.currentTab = tab;
  else win.activeTabIndex = win.tabs.length;
  delay(0.6);
  const tabIdx = Math.max(0, win.tabs.length - 1);
  return { win, winId, tab: win.tabs[tabIdx], tabIdx };
}
function tabIdentity(target) {
  return { tab_handle: makeHandle(target.winId, target.tabIdx), window_id: target.winId };
}
function tabResponse(target, fallbackUrl) {
  return Object.assign(tabIdentity(target), { url: safeUrl(target.tab) || fallbackUrl || '', title: safeTitle(target.tab) });
}
function requireTab(handle, error) {
  const found = findTab(handle);
  if (!found) throw new Error(error);
  return found;
}
function runJsInTab(tab, expression) {
  const trimmed = String(expression || '').trim();
  const isStmt = trimmed.includes('\n') || trimmed.includes(';') || /^(return|const|let|var|if|for|while|try)\b/.test(trimmed);
  const body = isStmt && !/^\(\s*(async\s*)?(\(|function)/.test(trimmed)
    ? '(() => {\n' + trimmed + '\n})()'
    : '(' + trimmed + ')';
  const wrapped = '(() => { try { const __v = ' + body + '; return JSON.stringify({ ok: true, value: __v === undefined ? null : __v }); } catch (__e) { return JSON.stringify({ ok: false, error: String(__e && __e.message ? __e.message : __e) }); } })()';
  const raw = isSafari
    ? app.doJavaScript(wrapped, { in: tab })
    : tab.execute({ javascript: wrapped });
  if (raw === undefined || raw === null || raw === '') {
    return { ok: true, value: null };
  }
  return JSON.parse(String(raw));
}

let response;
if (req.action === 'status' || (req.action === 'tab' && req.tab_op === 'list')) {
  const tabs = listTabs();
  const active = tabs.find(t => t.active) || tabs[0] || null;
  response = {
    running: app.running(),
    selected: active ? active.tab_handle : null,
    window_id: active ? active.window_id : null,
    tabs,
  };
} else if (req.action === 'tab') {
  if (req.tab_op === 'open') {
    const opened = openNewTab(req.url);
    response = Object.assign(tabResponse(opened, req.url), { tabs: listTabs() });
  } else if (req.tab_op === 'navigate') {
    const found = requireTab(req.tab, 'no_open_tab');
    found.tab.url = req.url;
    delay(0.5);
    response = tabResponse(found, req.url);
  } else if (req.tab_op === 'select') {
    let found = findTab(req.tab);
    if (req.expected_url && (!found || safeUrl(found.tab) !== req.expected_url)) {
      const wins = app.windows();
      let matched = null;
      for (let w = 0; w < wins.length && !matched; w++) {
        const win = wins[w], winId = safeWinId(win, w), tabs = win.tabs();
        for (let t = 0; t < tabs.length; t++) {
          if (safeUrl(tabs[t]) === req.expected_url) { matched = { win, winId, tab: tabs[t], tabIdx: t }; break; }
        }
      }
      if (matched) found = matched;
    }
    if (!found) throw new Error('target_not_owned');
    if (isSafari) {
      found.win.currentTab = found.tab;
    } else {
      found.win.activeTabIndex = found.tabIdx + 1;
    }
    if (req.activate) {
      try { found.win.index = 1; } catch (e) {}
      try { app.activate(); } catch (e) {}
    }
    response = Object.assign(tabResponse(found), { activated: !!req.activate });
  } else if (req.tab_op === 'close') {
    const found = requireTab(req.tab, 'target_not_owned');
    const handle = makeHandle(found.winId, found.tabIdx);
    found.tab.close();
    response = {
      closed: handle,
      tabs: listTabs(),
    };
  } else {
    throw new Error('invalid_params');
  }
} else if (req.action === 'observe' || req.action === 'run') {
  let target;
  if (req.url) {
    if (req.tab) {
      target = requireTab(req.tab, 'target_not_owned');
      target.tab.url = req.url;
      delay(0.5);
    } else {
      target = openNewTab(req.url);
    }
  } else {
    target = requireTab(req.tab, 'no_open_tab');
  }
  const res = runJsInTab(target.tab, req.expression);
  if (req.action === 'observe') {
    const val = (res && res.ok && res.value && typeof res.value === 'object') ? res.value : {};
    if (!res.ok) throw new Error(res.error || 'observe_failed');
    response = Object.assign(tabIdentity(target), val);
  } else {
    response = Object.assign(tabIdentity(target), res);
  }
} else {
  throw new Error('invalid_params');
}
JSON.stringify(Object.assign({ mode: req.browser_id, transport: 'applescript' }, response));
"#;

#[cfg(any(target_os = "macos", test))]
fn input_field<'a>(value: &'a Value, operation: &str, key: &str) -> io::Result<&'a str> {
    value[key].as_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput,
        format!("{operation} requires {key}")))
}

#[cfg(any(target_os = "macos", test))]
fn build_input_expression(input: &Value) -> io::Result<String> {
    let resolver = |target: &str| -> String {
        let encoded = serde_json::to_string(target).unwrap_or_else(|_| "\"\"".into());
        format!(
            r#"(() => {{
  const t = {encoded};
  if (/^e\d+$/.test(t)) {{ const b = document.querySelector('[data-kageha-ref="' + t + '"]'); if (b) return b; }}
  if (t.startsWith('role=')) {{
    const rest = t.slice(5), sep = rest.indexOf(':');
    const role = (sep >= 0 ? rest.slice(0, sep) : rest).trim().toLowerCase();
    const want = (sep >= 0 ? rest.slice(sep + 1) : '').trim().toLowerCase();
    for (const el of document.querySelectorAll('a,button,input,textarea,select,[role]')) {{
      const r = (el.getAttribute('role') || (el.tagName==='A'?'link':el.tagName==='BUTTON'?'button':el.tagName==='SELECT'?'combobox':el.tagName==='TEXTAREA'?'textbox':el.tagName==='INPUT'?(el.type||'textbox'):'')).toLowerCase();
      if (r !== role) continue;
      const lbl = (el.getAttribute('aria-label') || el.innerText || el.value || el.getAttribute('placeholder') || '').trim().toLowerCase();
      if (!want || lbl === want || lbl.includes(want)) return el;
    }}
    return null;
  }}
  try {{ return document.querySelector(t); }} catch {{ return null; }}
}})()"#
        )
    };

    if let Some(target) = input["click"].as_str() {
        return Ok(format!(
            r#"(() => {{
  const el = {r};
  if (!el) throw new Error('element_not_found');
  el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
  el.click();
  return {{ clicked: {t}, url: location.href, title: document.title || '' }};
}})()"#,
            r = resolver(target),
            t = serde_json::to_string(target).unwrap_or_else(|_| "\"\"".into())
        ));
    }
    if let Some(fill) = input.get("fill").filter(|v| v.is_object()) {
        let target = input_field(fill, "fill", "target")?;
        let text = input_field(fill, "fill", "text")?;
        let text_json = serde_json::to_string(text).map_err(io::Error::other)?;
        return Ok(format!(
            r#"(() => {{
  const el = {r};
  if (!el) throw new Error('element_not_found');
  el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
  el.focus();
  const val = {text_json};
  if (el.isContentEditable) {{
    el.innerText = val;
  }} else {{
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
    if (setter) setter.call(el, val); else el.value = val;
  }}
  el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return {{ value: el.type === 'password' ? '***' : String(el.isContentEditable ? el.innerText : (el.value || '')) }};
}})()"#,
            r = resolver(target)
        ));
    }
    if let Some(sel) = input.get("select_option").filter(|v| v.is_object()) {
        let target = input_field(sel, "select_option", "target")?;
        let option = input_field(sel, "select_option", "option")?;
        let opt_json = serde_json::to_string(option).map_err(io::Error::other)?;
        return Ok(format!(
            r#"(() => {{
  const el = {r};
  if (!el || el.tagName !== 'SELECT') throw new Error('select_option_unavailable');
  const want = {opt_json};
  const opt = Array.from(el.options).find(o => !o.disabled && (o.value === want || o.text.trim() === want));
  if (!opt) throw new Error('select_option_unavailable');
  el.value = opt.value;
  el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return {{ value: el.value, label: opt.text.trim() }};
}})()"#,
            r = resolver(target)
        ));
    }
    if let Some(chk) = input.get("check").filter(|v| v.is_object()) {
        let target = input_field(chk, "check", "target")?;
        let want = chk["checked"].as_bool().unwrap_or(true);
        return Ok(format!(
            r#"(() => {{
  const el = {r};
  if (!el) throw new Error('element_not_found');
  const cur = el.tagName === 'INPUT' ? !!el.checked : el.getAttribute('aria-checked') === 'true';
  if (cur !== {want}) el.click();
  return {{ checked: el.tagName === 'INPUT' ? !!el.checked : el.getAttribute('aria-checked') === 'true' }};
}})()"#,
            r = resolver(target)
        ));
    }
    if let Some(scroll) = input.get("scroll").filter(|v| v.is_object()) {
        let dx = scroll["delta_x"].as_f64().unwrap_or(0.0);
        let dy = scroll["delta_y"].as_f64().unwrap_or(400.0);
        return Ok(format!(
            "(() => {{ window.scrollBy({dx}, {dy}); return {{ scrollX: window.scrollX, scrollY: window.scrollY }}; }})()"
        ));
    }
    if let Some(key) = input["press"].as_str() {
        let key_json = serde_json::to_string(key).map_err(io::Error::other)?;
        return Ok(format!(
            r#"(() => {{
  const el = document.activeElement || document.body;
  const k = {key_json};
  el.dispatchEvent(new KeyboardEvent('keydown', {{ key: k, bubbles: true }}));
  el.dispatchEvent(new KeyboardEvent('keyup', {{ key: k, bubbles: true }}));
  if (k === 'Enter' && el.form) el.form.requestSubmit ? el.form.requestSubmit() : el.form.submit();
  return {{ pressed: k }};
}})()"#
        ));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "Unsupported input operation for AppleScript browser; use js, click, fill, select_option, check, scroll, or press",
    ))
}

#[cfg(target_os = "macos")]
fn map_jxa_error(app_name: &str, dialect: AppleScriptDialect, stderr: &str) -> io::Error {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("allow javascript from apple events") || lower.contains("-1728") && lower.contains("javascript") {
        let toggle = match dialect {
            AppleScriptDialect::Safari => {
                "Safari → Settings → Developer → Allow JavaScript from Apple Events"
            }
            AppleScriptDialect::Chromium => {
                "View → Developer → Allow JavaScript from Apple Events (or enable chrome://inspect/#remote-debugging for full CDP)"
            }
        };
        return io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{app_name} blocked JavaScript via Apple Events. Enable {toggle} once, or use `computer_observe`/`computer_execute` (via `discover_capabilities`) for visual control. Tab listing, navigation, and screenshots still work."
            ),
        );
    }
    if lower.contains("-1743") || lower.contains("not authorized to send apple events") {
        return io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "macOS denied Automation access to {app_name}. Grant Kageha permission under System Settings → Privacy & Security → Automation → {app_name}."
            ),
        );
    }
    io::Error::other(format!("{app_name} AppleScript error: {}", stderr.trim()))
}

#[cfg(target_os = "macos")]
pub(crate) fn execute(
    browser_id: &str,
    app_name: &str,
    dialect: AppleScriptDialect,
    args: &Value,
    cancel: &AtomicBool,
) -> io::Result<Value> {
    let action = args["action"].as_str().unwrap_or("status");
    if action == "run" && args.get("cdp").is_some_and(|v| !v.is_null()) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{app_name} is connected via macOS AppleScript (not CDP). Use `js` or `input` instead, or enable chrome://inspect/#remote-debugging on Chromium browsers for CDP."
            ),
        ));
    }
    let expression = match action {
        "observe" => Some(OBSERVE_LIVE_JS.to_owned()),
        "run" => {
            if let Some(js) = args["js"].as_str() {
                Some(js.to_owned())
            } else if let Some(input) = args.get("input").filter(|v| v.is_object()) {
                Some(build_input_expression(input)?)
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "run requires `js` or `input`",
                ));
            }
        }
        _ => None,
    };

    if let Some(url) = args["url"].as_str().filter(|u| !u.is_empty()) {
        if !(url.starts_with("http://") || url.starts_with("https://"))
            || url.len() > 2048
            || url.chars().any(char::is_control)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Browser URL must use http:// or https://",
            ));
        }
    }

    let payload = json!({
        "browser_id": browser_id,
        "app_name": app_name,
        "dialect": dialect.as_str(),
        "action": action,
        "tab_op": args["tab_op"].as_str().unwrap_or("list"),
        "url": args["url"].as_str(),
        "tab": args["tab"].as_str(),
        "expected_url": args["expected_url"].as_str(),
        "activate": args["activate"] == true,
        "expression": expression,
    });

    let mut child = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-"])
        .env("KAGEHA_JXA_PAYLOAD", payload.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(JXA_DRIVER.as_bytes())?;
    }

    let started = Instant::now();
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Browser call cancelled"));
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= JXA_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{app_name} did not respond within {}s", JXA_TIMEOUT.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    };

    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }

    if !status.success() {
        let mut err = map_jxa_error(app_name, dialect, &stderr);
        if err.kind() == io::ErrorKind::PermissionDenied {
            let others: Vec<String> = kageha_execution::browser_client::profiles::discover_all()
                .into_iter()
                .filter(|b| b.id != browser_id && b.ready())
                .map(|b| format!("{} ({})", b.id, b.transport.kind()))
                .collect();
            if !others.is_empty() {
                err = io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{} Other ready signed-in browsers: [{}].", err, others.join(", ")),
                );
            }
        }
        return Err(err);
    }
    let trimmed = stdout.trim();
    serde_json::from_str::<Value>(trimmed).map_err(|_| {
        io::Error::other(format!(
            "Invalid response from {app_name}: {}",
            trimmed.chars().take(200).collect::<String>()
        ))
    })
}

/// Captures the front window of `app_name` (or specific CGWindowID) into `dest` as PNG/JPEG.
#[cfg(target_os = "macos")]
pub(crate) fn capture_window(window_id: Option<&str>, dest: &Path) -> io::Result<()> {
    let mut cmd = Command::new("/usr/sbin/screencapture");
    cmd.arg("-x"); // silent
    if let Some(id) = window_id.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())) {
        cmd.args(["-l", id]);
    } else {
        cmd.arg("-m");
    }
    let ext = dest
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("jpg")
        .to_ascii_lowercase();
    cmd.args(["-t", if ext == "png" { "png" } else { "jpg" }]);
    cmd.arg(dest);
    let output = cmd.output()?;
    if !output.status.success() || !dest.is_file() {
        return Err(io::Error::other(format!(
            "Window screenshot failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Activates a macOS application by bundle/app name.
#[cfg(target_os = "macos")]
pub(crate) fn activate_app(app_name: &str) -> bool {
    Command::new("/usr/bin/open")
        .args(["-a", app_name])
        .status()
        .is_ok_and(|s| s.success())
}

/// Shows/activates or hides an exact macOS process by PID without colliding with other app instances.
#[cfg(target_os = "macos")]
pub(crate) fn set_pid_visible(pid: u32, visible: bool) -> bool {
    let script = if visible {
        format!(
            "ObjC.import('AppKit'); const a = $.NSRunningApplication.runningApplicationWithProcessIdentifier({pid}); if (!a.isNil()) {{ a.unhide; a.activateWithOptions(3); 'ok'; }} else {{ ''; }}"
        )
    } else {
        format!(
            "ObjC.import('AppKit'); const a = $.NSRunningApplication.runningApplicationWithProcessIdentifier({pid}); if (!a.isNil()) {{ a.hide; 'ok'; }} else {{ ''; }}"
        )
    };
    Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", &script])
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "ok")
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn activate_app(_app_name: &str) -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn set_pid_visible(_pid: u32, _visible: bool) -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn execute(
    _browser_id: &str,
    app_name: &str,
    _dialect: AppleScriptDialect,
    _args: &Value,
    _cancel: &AtomicBool,
) -> io::Result<Value> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{app_name} AppleScript control is only available on macOS."),
    ))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn capture_window(_window_id: Option<&str>, _dest: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "macOS window screenshot is only available on macOS.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_input_expressions_for_click_fill_select_check_scroll_and_press() {
        let click = build_input_expression(&json!({"click": "e12"})).unwrap();
        assert!(click.contains("data-kageha-ref"));
        assert!(click.contains(".click()"));

        let fill = build_input_expression(&json!({"fill": {"target": "#email", "text": "a@b.com"}})).unwrap();
        assert!(fill.contains("HTMLInputElement.prototype"));
        assert!(fill.contains("a@b.com"));

        let sel = build_input_expression(&json!({"select_option": {"target": "#country", "option": "Canada"}})).unwrap();
        assert!(sel.contains("Canada"));

        let chk = build_input_expression(&json!({"check": {"target": "#ok", "checked": true}})).unwrap();
        assert!(chk.contains("true"));

        let scroll = build_input_expression(&json!({"scroll": {"delta_y": 300}})).unwrap();
        assert!(scroll.contains("scrollBy"));

        let press = build_input_expression(&json!({"press": "Enter"})).unwrap();
        assert!(press.contains("KeyboardEvent"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn maps_apple_events_js_disabled_error_with_actionable_toggle() {
        let err = map_jxa_error(
            "Safari",
            AppleScriptDialect::Safari,
            "Error: You must enable the 'Allow JavaScript from Apple Events' option in Safari's Develop menu",
        );
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("Allow JavaScript from Apple Events"));
        assert!(err.to_string().contains("computer_observe"));
    }
}
