//! Input from the interactive preview. Every command belongs to a selected
//! document and viewport, and uses the same control fence as agent input.
use crate::cdp::{Cdp, Result};
use crate::keyboard::Key;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

// Shared CDP envelopes for the preview, visual agent and headless paths.
impl Cdp {
    pub(crate) async fn command(&mut self, session: Option<&str>, method: &str) -> Result<serde_json::Value> {
        self.call(session, method, json!({})).await
    }

    pub(crate) async fn evaluate(
        &mut self,
        session: &str,
        context: Option<u64>,
        expression: impl AsRef<str>,
        mut options: serde_json::Value,
    ) -> Result<serde_json::Value> {
        options["expression"] = json!(expression.as_ref());
        options["returnByValue"] = json!(true);
        if let Some(context) = context {
            options["contextId"] = json!(context);
        }
        self.call(Some(session), "Runtime.evaluate", options).await
    }
}

fn default_dpr() -> f64 {
    1.0
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Size {
    pub width: u64,
    pub height: u64,
    #[serde(default = "default_dpr")]
    pub dpr: f64,
    /// Emulate a touch phone (meta viewport, touch input) instead of a
    /// narrow desktop window. Absent means desktop.
    #[serde(default)]
    pub mobile: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    pub size: Size,
    pub scale: f64,
    context: u64,
}

// Use Chromium's native background-link gesture. Leave buttons, downloads and
// links that load the current tab on their normal click path.
pub(crate) const BACKGROUND_LINK_MODIFIER: &str = r#"function(node) {
    const link = node?.closest('a[href]');
    if (!link || link.hasAttribute('download') || link.isContentEditable
        || link.target.toLowerCase() !== '_blank'
        || !/^(https?:|about:blank$)/i.test(link.href)) return 0;
    return /Mac/i.test(navigator.platform) ? 4 : 2;
}"#;

impl Viewport {
    pub(crate) fn from_size_for_stream(size: Size) -> Self {
        Self {
            size,
            scale: 1.0,
            context: 0,
        }
    }

    pub fn context(&self) -> u64 {
        self.context
    }

    async fn eval_in_context(cdp: &mut Cdp, session: &str, context: u64) -> Result<Self> {
        // The captured surface includes scrollbars, which cssVisualViewport
        // excludes. Read CSS window dimensions in a world the page cannot patch.
        let result = cdp.evaluate(session, Some(context), "({width: innerWidth, height: innerHeight, scale: visualViewport?.scale ?? 1, dpr: devicePixelRatio ?? 1})", json!({}))
            .await?;
        let v = &result["result"]["value"];
        let size = Size {
            width: v["width"].as_u64().ok_or("preview_geometry_unavailable")?,
            height: v["height"].as_u64().ok_or("preview_geometry_unavailable")?,
            dpr: (v["dpr"].as_f64().unwrap_or(1.0) * 10.0).round() / 10.0,
            mobile: false,
        };
        if !(1..=4096).contains(&size.width) || !(1..=4096).contains(&size.height) {
            return Err("preview_geometry_unavailable");
        }
        Ok(Self {
            size,
            scale: v["scale"].as_f64().ok_or("preview_geometry_unavailable")?,
            context,
        })
    }

    pub async fn read_with_context(
        cdp: &mut Cdp,
        session: &str,
        frame: &str,
        cached_context: Option<u64>,
    ) -> Result<Self> {
        if let Some(context) = cached_context {
            if let Ok(vp) = Self::eval_in_context(cdp, session, context).await {
                return Ok(vp);
            }
        }
        Self::read(cdp, session, frame).await
    }

    pub async fn read(cdp: &mut Cdp, session: &str, frame: &str) -> Result<Self> {
        let world = cdp
            .call(
                Some(session),
                "Page.createIsolatedWorld",
                json!({
                    "frameId": frame, "worldName": "kageha-panel-geometry",
                }),
            )
            .await?;
        let context = world["executionContextId"]
            .as_u64()
            .ok_or("preview_geometry_unavailable")?;
        Self::eval_in_context(cdp, session, context).await
    }

    pub(crate) fn point(&self, x: f64, y: f64) -> Result<()> {
        if !x.is_finite()
            || !y.is_finite()
            || !(0.0..self.size.width as f64).contains(&x)
            || !(0.0..self.size.height as f64).contains(&y)
        {
            return Err("invalid_panel_coordinates");
        }
        Ok(())
    }
}

pub fn sanitize_css_cursor(raw: &str) -> &'static str {
    for part in raw.rsplit(',') {
        let token = part.trim().to_ascii_lowercase();
        let matched = [
            "default", "none", "context-menu", "help", "pointer", "progress",
            "wait", "cell", "crosshair", "text", "vertical-text", "alias",
            "copy", "move", "no-drop", "not-allowed", "grab", "grabbing",
            "all-scroll", "col-resize", "row-resize", "n-resize", "e-resize", "s-resize",
            "w-resize", "ne-resize", "nw-resize", "se-resize", "sw-resize", "ew-resize",
            "ns-resize", "nesw-resize", "nwse-resize", "zoom-in", "zoom-out",
        ].into_iter().find(|keyword| *keyword == token);
        if let Some(keyword) = matched {
            return keyword;
        }
    }
    "default"
}

pub async fn read_css_cursor(
    cdp: &mut Cdp,
    session: &str,
    context: u64,
    x: f64,
    y: f64,
) -> String {
    if !x.is_finite() || !y.is_finite() {
        return "default".to_owned();
    }
    let expr = format!(
        r#"(() => {{
  const el = document.elementFromPoint({x}, {y}) || document.body;
  if (!el) return 'default';
  const cur = getComputedStyle(el).cursor || 'default';
  if (cur === 'auto') {{
    const tag = el.tagName;
    if (el.closest && el.closest('a[href],button,[role="button"],[role="link"],select,summary')) return 'pointer';
    if (tag === 'INPUT' || tag === 'TEXTAREA' || el.isContentEditable) return 'text';
    return 'default';
  }}
  return cur;
}})()"#
    );
    let reply = cdp.evaluate(session, Some(context), expr, json!({}))
        .await;
    match reply {
        Ok(val) => sanitize_css_cursor(val["result"]["value"].as_str().unwrap_or("default")).to_owned(),
        Err(_) => "default".to_owned(),
    }
}

pub struct Layout {
    pub cdp: Cdp,
    pub session: String,
    /// The tab this session emulates. Chrome clears a tab's emulation when
    /// the session that set it detaches, even if another session set it too,
    /// so the session is kept for as long as the same tab stays selected.
    pub target: String,
    pub size: Size,
    /// A mobile size whose page zoomed out (no mobile viewport meta) runs
    /// with desktop metrics at the same size; touch emulation stays on.
    pub desktop_fallback: bool,
}

fn default_click_count() -> u64 {
    1
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    #[default]
    Left,
    Middle,
    Right,
}

impl Button {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Middle => "middle",
            Self::Right => "right",
        }
    }

    pub(crate) fn mask(&self) -> u64 {
        match self {
            Self::Left => 1,
            Self::Right => 2,
            Self::Middle => 4,
        }
    }
}

const FOCUS_CODE_FIELD: &str = r#"(() => {
  const named = /^(enter )?(verification|security|one[- ]time|confirmation)? ?code$/i;
  const label = el => [el.getAttribute('aria-label'), el.labels && el.labels[0] && el.labels[0].textContent,
    el.getAttribute('placeholder'), el.name, el.id].filter(Boolean).map(t => t.trim().replace(/[*:]+$/, '').trim());
  const visible = el => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && !el.disabled && !el.readOnly; };
  const fields = [...document.querySelectorAll('input')].filter(el => visible(el) && !['hidden','password','checkbox','radio','submit','button','file'].includes(el.type));
  const field = fields.find(el => el.autocomplete === 'one-time-code') || fields.find(el => label(el).some(t => named.test(t)));
  if (!field) return false;
  field.scrollIntoView({block: 'center'});
  field.focus();
  field.select && field.select();
  return document.activeElement === field;
})()"#;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Button,
        #[serde(default = "default_click_count")]
        click_count: u64,
        #[serde(default)]
        modifiers: u64,
    },
    #[serde(rename = "mousedown")]
    MouseDown {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Button,
        #[serde(default = "default_click_count")]
        click_count: u64,
        #[serde(default)]
        modifiers: u64,
    },
    #[serde(rename = "mouseup")]
    MouseUp {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Button,
        #[serde(default = "default_click_count")]
        click_count: u64,
        #[serde(default)]
        modifiers: u64,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        #[serde(default)]
        modifiers: u64,
    },
    Move {
        x: f64,
        y: f64,
        #[serde(default)]
        buttons: u64,
        #[serde(default)]
        modifiers: u64,
    },
    Drag {
        x: f64,
        y: f64,
        to_x: f64,
        to_y: f64,
    },
    Type {
        text: String,
    },
    Press {
        key: String,
    },
    #[serde(rename = "keyup")]
    KeyUp {
        key: String,
    },
    Navigate {
        url: String,
    },
    Reload,
    Back,
    Forward,
    Focus,
    /// Focus the page's single one-time-code field, so a code the person gave
    /// can be typed into it with `Type`.
    FocusCode,
    AttachFiles {
        chooser_id: String,
        batch: String,
        names: Vec<String>,
    },
    TabNew,
    TabClose,
    Layout {
        size: Option<Size>,
    },
}

impl Input {
    pub async fn dispatch(
        self,
        cdp: &mut Cdp,
        session: &str,
        viewport: &Viewport,
        dispatched: &AtomicBool,
        document: Option<&str>,
        private_target: Option<&str>,
        bring_to_front: bool,
    ) -> Result<()> {
        let click = matches!(&self, Self::Click { .. });
        let (method, params) = match self {
            Self::AttachFiles { .. } => return Err("file_chooser_unavailable"),
            Self::Click { x, y, button, click_count, modifiers }
            | Self::MouseDown { x, y, button, click_count, modifiers } => {
                viewport.point(x, y)?;
                let count = click_count.clamp(1, 3);
                let user_modifiers = modifiers & 0x0f;
                // Only probe BACKGROUND_LINK_MODIFIER on single-shot synthetic Clicks
                // with no user modifiers; interactive MouseDown dispatches directly in 1 RTT
                // without stalling on a synchronous Runtime.evaluate before mousePressed.
                let effective_modifiers = if click && user_modifiers == 0 && matches!(button, Button::Left) {
                    cdp.evaluate(
                        session,
                        Some(viewport.context),
                        format!("({BACKGROUND_LINK_MODIFIER})(document.elementFromPoint({x},{y}))"),
                        json!({}),
                    )
                    .await
                    .ok()
                    .and_then(|hit| hit["result"]["value"].as_u64())
                    .unwrap_or(0)
                } else {
                    user_modifiers
                };
                let down = |count| mouse_button_event("mousePressed", x, y, button.name(), count, button.mask(), effective_modifiers);
                let up = |count| mouse_button_event("mouseReleased", x, y, button.name(), count, 0, effective_modifiers);
                if click {
                    dispatched.store(true, Ordering::Relaxed);
                    for c in 1..count {
                        cdp.call(Some(session), "Input.dispatchMouseEvent", down(c)).await?;
                        cdp.call(Some(session), "Input.dispatchMouseEvent", up(c)).await?;
                    }
                    cdp.call(Some(session), "Input.dispatchMouseEvent", down(count)).await?;
                    check_document(cdp, session, document).await?;
                    ("Input.dispatchMouseEvent", up(count))
                } else {
                    ("Input.dispatchMouseEvent", down(count))
                }
            }
            Self::MouseUp {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                viewport.point(x, y)?;
                let count = click_count.clamp(1, 3);
                let params = mouse_button_event(
                    "mouseReleased",
                    x,
                    y,
                    button.name(),
                    count,
                    0,
                    modifiers & 0x0f,
                );
                ("Input.dispatchMouseEvent", params)
            }
            Self::Wheel {
                x,
                y,
                delta_x,
                delta_y,
                modifiers,
            } => {
                viewport.point(x, y)?;
                let delta_x = delta_x.clamp(-2000.0, 2000.0);
                let delta_y = delta_y.clamp(-2000.0, 2000.0);
                if delta_x == 0.0 && delta_y == 0.0 {
                    return Ok(());
                }
                if let Some(target) = private_target {
                    // Headless Chromium can stall waiting for a raw wheel event's ACK.
                    // Gesture distances use the opposite sign to DOM wheel deltas.
                    // Kageha opens tabs in the background, where a gesture can ACK
                    // without scrolling. Activate only the selected private tab.
                    if bring_to_front {
                        cdp.command(Some(session), "Page.bringToFront").await?;
                    }
                    check_document(cdp, session, document).await?;
                    let gesture = scroll_gesture(x, y, delta_x, delta_y);
                    dispatched.store(true, Ordering::Relaxed);
                    match cdp.call(Some(session), "Input.synthesizeScrollGesture", gesture.clone()).await {
                        Ok(_) => return Ok(()),
                        // Chromium can reject a point in the emulated viewport
                        // when it falls outside the headless native window.
                        // This specific rejection happens before any gesture.
                        Err("cdp_input_position_out_of_bounds") => {
                            dispatched.store(false, Ordering::Relaxed);
                            let window = cdp.call(None, "Browser.getWindowForTarget", json!({"targetId":target})).await?;
                            let window_id = window["windowId"].as_u64().ok_or("cdp_invalid_reply")?;
                            cdp.call(None, "Browser.setContentsSize", json!({
                                "windowId":window_id, "width":viewport.size.width, "height":viewport.size.height,
                            })).await?;
                            check_document(cdp, session, document).await?;
                            ("Input.synthesizeScrollGesture", gesture)
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    let mut params = json!({
                        "type": "mouseWheel",
                        "button": "none",
                        "x": x,
                        "y": y,
                        "deltaX": delta_x,
                        "deltaY": delta_y
                    });
                    let mods = modifiers & 0x0f;
                    if mods != 0 {
                        params["modifiers"] = json!(mods);
                    }
                    ("Input.dispatchMouseEvent", params)
                }
            }
            Self::Move { x, y, buttons, modifiers } => {
                viewport.point(x, y)?;
                let button = if buttons & 1 != 0 {
                    "left"
                } else if buttons & 2 != 0 {
                    "right"
                } else if buttons & 4 != 0 {
                    "middle"
                } else {
                    "none"
                };
                let mut params = json!({"type": "mouseMoved", "x": x, "y": y, "button": button});
                if buttons != 0 {
                    params["buttons"] = json!(buttons);
                }
                let mods = modifiers & 0x0f;
                if mods != 0 {
                    params["modifiers"] = json!(mods);
                }
                ("Input.dispatchMouseEvent", params)
            }
            Self::Drag { x, y, to_x, to_y } => {
                viewport.point(x, y)?;
                viewport.point(to_x, to_y)?;
                dispatched.store(true, Ordering::Relaxed);
                cdp.call(Some(session), "Input.dispatchMouseEvent", json!({
                    "type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1,
                })).await?;
                for step in 1..=8 {
                    check_document(cdp, session, document).await?;
                    let progress = step as f64 / 8.0;
                    cdp.call(
                        Some(session),
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseMoved", "x": x + (to_x - x) * progress,
                            "y": y + (to_y - y) * progress, "button": "left", "buttons": 1,
                        }),
                    )
                    .await?;
                }
                check_document(cdp, session, document).await?;
                (
                    "Input.dispatchMouseEvent",
                    json!({"type": "mouseReleased", "x": to_x, "y": to_y,
                    "button": "left", "buttons": 0, "clickCount": 1}),
                )
            }
            Self::Type { text } if !text.is_empty() && text.len() <= 4096 => {
                ("Input.insertText", json!({"text": text}))
            }
            Self::Press { key } => {
                let key = Key::parse(&key)?;
                dispatched.store(true, Ordering::Relaxed);
                key.send(cdp, session, true).await?;
                return key.send(cdp, session, false).await;
            }
            Self::KeyUp { key } => {
                let key = Key::parse(&key)?;
                dispatched.store(true, Ordering::Relaxed);
                return key.send(cdp, session, false).await;
            }
            Self::Navigate { url } => {
                let trimmed = url.trim();
                let normalized = if !trimmed.is_empty()
                    && !trimmed.contains("://")
                    && !trimmed.starts_with("about:")
                    && !trimmed.starts_with("data:")
                    && !trimmed.starts_with("javascript:")
                {
                    if trimmed.starts_with("localhost")
                        || trimmed.starts_with("127.0.0.1")
                        || trimmed.starts_with("[::1]")
                    {
                        format!("http://{trimmed}")
                    } else {
                        format!("https://{trimmed}")
                    }
                } else {
                    trimmed.to_string()
                };
                cdp.check_url(&normalized)?;
                ("Page.navigate", json!({"url": normalized}))
            }
            Self::Reload => ("Page.reload", json!({})),
            Self::Back | Self::Forward => {
                let history = cdp.command(Some(session), "Page.getNavigationHistory")
                    .await?;
                let index = history["currentIndex"]
                    .as_i64()
                    .ok_or("cdp_invalid_reply")?;
                let offset = if matches!(self, Self::Back) { -1 } else { 1 };
                let entry = history["entries"]
                    .get((index + offset) as usize)
                    .and_then(|e| e["id"].as_i64());
                let Some(entry) = entry else {
                    return Ok(());
                };
                ("Page.navigateToHistoryEntry", json!({"entryId": entry}))
            }
            Self::Focus => ("Page.bringToFront", json!({})),
            Self::FocusCode => {
                dispatched.store(true, Ordering::Relaxed);
                let reply = cdp.evaluate(session, Some(viewport.context), FOCUS_CODE_FIELD, json!({})).await?;
                return if reply["result"]["value"] == true { Ok(()) } else { Err("verification_field_missing") };
            }
            _ => return Err("invalid_params"),
        };
        dispatched.store(true, Ordering::Relaxed);
        let reply = cdp.call(Some(session), method, params).await?;
        if reply.get("errorText").is_some() {
            return Err("panel_navigation_failed");
        }
        Ok(())
    }
}

pub(crate) fn mouse_click(kind: &str, x: f64, y: f64, button: &str, count: u64, modifiers: u64) -> serde_json::Value {
    let mut params = json!({"type":kind,"x":x,"y":y,"button":button,"clickCount":count});
    if modifiers != 0 {
        params["modifiers"] = json!(modifiers);
        params["buttons"] = json!(if kind == "mousePressed" { 1 } else { 0 });
    }
    params
}

pub(crate) fn mouse_button_event(kind: &str, x: f64, y: f64, button: &str, count: u64, buttons: u64, modifiers: u64) -> serde_json::Value {
    let mut params = mouse_click(kind, x, y, button, count, modifiers);
    params["buttons"] = json!(buttons);
    params
}

pub(crate) fn scroll_gesture(x: f64, y: f64, dx: f64, dy: f64) -> serde_json::Value {
    json!({"x":x, "y":y, "xDistance":-dx, "yDistance":-dy,
        "gestureSourceType":"mouse", "preventFling":true, "speed":100000})
}

async fn check_document(cdp: &mut Cdp, session: &str, document: Option<&str>) -> Result<()> {
    if let Some(document) = document {
        let frame = cdp.command(Some(session), "Page.getFrameTree")
            .await?;
        if frame["frameTree"]["frame"]["loaderId"] != document {
            return Err("document_changed");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Size;
    use serde_json::json;

    #[test]
    fn size_defaults_to_desktop_without_mobile() {
        let size: Size = serde_json::from_value(json!({"width": 390, "height": 736})).unwrap();
        assert!(!size.mobile);
        assert_eq!(size.dpr, 1.0);
    }

    #[test]
    fn size_accepts_mobile_flag() {
        let size: Size =
            serde_json::from_value(json!({"width": 390, "height": 736, "dpr": 3.0, "mobile": true}))
                .unwrap();
        assert!(size.mobile);
        assert_eq!((size.width, size.height), (390, 736));
    }

    #[test]
    fn size_still_rejects_unknown_fields() {
        let error = serde_json::from_value::<Size>(json!({"width": 390, "height": 736, "touch": true}));
        assert!(error.is_err());
    }

    #[test]
    fn input_supports_click_count_buttons_modifiers_and_keyup() {
        use super::Input;
        let click: Input = serde_json::from_value(json!({"action": "click", "x": 10, "y": 20, "click_count": 2, "modifiers": 4})).unwrap();
        assert!(matches!(click, Input::Click { click_count: 2, modifiers: 4, .. }));
        let down: Input = serde_json::from_value(json!({"action": "mousedown", "x": 10, "y": 20, "button": "right", "click_count": 3, "modifiers": 8})).unwrap();
        assert!(matches!(down, Input::MouseDown { click_count: 3, modifiers: 8, .. }));
        let up: Input = serde_json::from_value(json!({"action": "mouseup", "x": 10, "y": 20, "modifiers": 8})).unwrap();
        assert!(matches!(up, Input::MouseUp { click_count: 1, modifiers: 8, .. }));
        let mv: Input = serde_json::from_value(json!({"action": "move", "x": 10, "y": 20, "buttons": 0, "modifiers": 2})).unwrap();
        assert!(matches!(mv, Input::Move { buttons: 0, modifiers: 2, .. }));
        let wheel: Input = serde_json::from_value(json!({"action": "wheel", "x": 10, "y": 20, "delta_x": 0, "delta_y": 120, "modifiers": 1})).unwrap();
        assert!(matches!(wheel, Input::Wheel { modifiers: 1, .. }));
        let keyup: Input = serde_json::from_value(json!({"action": "keyup", "key": "Shift"})).unwrap();
        assert!(matches!(keyup, Input::KeyUp { .. }));
    }

    #[test]
    fn css_cursor_sanitizer_accepts_standard_keywords_and_fallbacks() {
        use super::sanitize_css_cursor;
        assert_eq!(sanitize_css_cursor("pointer"), "pointer");
        assert_eq!(sanitize_css_cursor("TEXT"), "text");
        assert_eq!(sanitize_css_cursor("url(foo.png), grab"), "grab");
        assert_eq!(sanitize_css_cursor("ew-resize"), "ew-resize");
        assert_eq!(sanitize_css_cursor("not-allowed"), "not-allowed");
        assert_eq!(sanitize_css_cursor("bogus; color: red"), "default");
        assert_eq!(sanitize_css_cursor(""), "default");
    }

    #[test]
    fn viewport_point_allows_zoomed_pages_and_checks_bounds() {
        use super::{Size, Viewport};
        let vp = Viewport {
            size: Size { width: 1280, height: 800, dpr: 2.0, mobile: false },
            scale: 1.25,
            context: 1,
        };
        assert!(vp.point(640.0, 400.0).is_ok());
        assert!(vp.point(-1.0, 400.0).is_err());
        assert!(vp.point(1280.0, 400.0).is_err());
        assert!(vp.point(f64::NAN, 100.0).is_err());
    }
}
