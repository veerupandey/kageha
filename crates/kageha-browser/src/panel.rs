//! Input from the interactive preview. Every command belongs to a selected
//! document and viewport, and uses the same control fence as agent input.
use crate::cdp::{Cdp, Result};
use crate::keyboard::Key;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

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
}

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
    pub fn context(&self) -> u64 {
        self.context
    }

    async fn eval_in_context(cdp: &mut Cdp, session: &str, context: u64) -> Result<Self> {
        // The captured surface includes scrollbars, which cssVisualViewport
        // excludes. Read CSS window dimensions in a world the page cannot patch.
        let result = cdp
            .call(
                Some(session),
                "Runtime.evaluate",
                json!({
                    "contextId": context,
                    "returnByValue": true,
                    "expression": "({width: innerWidth, height: innerHeight, scale: visualViewport?.scale ?? 1, dpr: devicePixelRatio ?? 1})",
                }),
            )
            .await?;
        let v = &result["result"]["value"];
        let size = Size {
            width: v["width"].as_u64().ok_or("preview_geometry_unavailable")?,
            height: v["height"].as_u64().ok_or("preview_geometry_unavailable")?,
            dpr: (v["dpr"].as_f64().unwrap_or(1.0) * 10.0).round() / 10.0,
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
        if self.scale != 1.0
            || !(0.0..self.size.width as f64).contains(&x)
            || !(0.0..self.size.height as f64).contains(&y)
        {
            return Err("invalid_panel_coordinates");
        }
        Ok(())
    }
}

pub struct Layout {
    pub cdp: Cdp,
    pub session: String,
    pub size: Size,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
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
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Click {
        x: f64,
        y: f64,
        button: Button,
    },
    #[serde(rename = "mousedown")]
    MouseDown {
        x: f64,
        y: f64,
        button: Button,
    },
    #[serde(rename = "mouseup")]
    MouseUp {
        x: f64,
        y: f64,
        button: Button,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    Move {
        x: f64,
        y: f64,
        #[serde(default)]
        buttons: u64,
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
    Navigate {
        url: String,
    },
    Reload,
    Back,
    Forward,
    Focus,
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
        let (method, params) = match self {
            Self::Click { x, y, button } => {
                viewport.point(x, y)?;
                let modifiers = if matches!(button, Button::Left) {
                    let hit = cdp.call(Some(session), "Runtime.evaluate", json!({
                        "contextId":viewport.context, "returnByValue":true,
                        "expression":format!("({BACKGROUND_LINK_MODIFIER})(document.elementFromPoint({x},{y}))"),
                    })).await?;
                    hit["result"]["value"].as_u64().unwrap_or(0)
                } else {
                    0
                };
                let event = |kind| mouse_click(kind, x, y, button.name(), 1, modifiers);
                dispatched.store(true, Ordering::Relaxed);
                cdp.call(
                    Some(session),
                    "Input.dispatchMouseEvent",
                    event("mousePressed"),
                )
                .await?;
                check_document(cdp, session, document).await?;
                ("Input.dispatchMouseEvent", event("mouseReleased"))
            }
            Self::MouseDown { x, y, button } => {
                viewport.point(x, y)?;
                let modifiers = if matches!(button, Button::Left) {
                    let hit = cdp.call(Some(session), "Runtime.evaluate", json!({
                        "contextId":viewport.context, "returnByValue":true,
                        "expression":format!("({BACKGROUND_LINK_MODIFIER})(document.elementFromPoint({x},{y}))"),
                    })).await?;
                    hit["result"]["value"].as_u64().unwrap_or(0)
                } else {
                    0
                };
                let mut params = mouse_click("mousePressed", x, y, button.name(), 1, modifiers);
                params["buttons"] = json!(match button {
                    Button::Left => 1,
                    Button::Right => 2,
                    Button::Middle => 4,
                });
                ("Input.dispatchMouseEvent", params)
            }
            Self::MouseUp { x, y, button } => {
                viewport.point(x, y)?;
                let mut params = mouse_click("mouseReleased", x, y, button.name(), 1, 0);
                params["buttons"] = json!(0);
                ("Input.dispatchMouseEvent", params)
            }
            Self::Wheel {
                x,
                y,
                delta_x,
                delta_y,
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
                        cdp.call(Some(session), "Page.bringToFront", json!({})).await?;
                    }
                    check_document(cdp, session, document).await?;
                    let gesture = json!({
                        "x":x, "y":y, "xDistance":-delta_x, "yDistance":-delta_y,
                        "gestureSourceType":"mouse", "preventFling":true, "speed":100000,
                    });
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
                    (
                        "Input.dispatchMouseEvent",
                        json!({"type":"mouseWheel", "x":x, "y":y, "deltaX":delta_x, "deltaY":delta_y}),
                    )
                }
            }
            Self::Move { x, y, buttons } => {
                viewport.point(x, y)?;
                let mut params = json!({"type": "mouseMoved", "x": x, "y": y});
                if buttons != 0 {
                    params["buttons"] = json!(buttons);
                    params["button"] = json!(if buttons & 1 != 0 { "left" } else if buttons & 2 != 0 { "right" } else { "middle" });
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
                let history = cdp
                    .call(Some(session), "Page.getNavigationHistory", json!({}))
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

async fn check_document(cdp: &mut Cdp, session: &str, document: Option<&str>) -> Result<()> {
    if let Some(document) = document {
        let frame = cdp
            .call(Some(session), "Page.getFrameTree", json!({}))
            .await?;
        if frame["frameTree"]["frame"]["loaderId"] != document {
            return Err("document_changed");
        }
    }
    Ok(())
}
