//! Standalone typed Rust SDK over `ComputerClient` and Protocol 2.
//!
//! Designed for any Rust host or agent runtime without depending on Kageha's
//! loop crates. Read/lease queries manage monotonic request IDs automatically,
//! while mutating actions (`execute`, `execute_batch`, `launch_app`) accept an
//! explicit caller-owned `request_id` so uncertain outcomes can be recovered via
//! `receipt` without ever replaying input.

use crate::client::{ClientError, ComputerClient};
use serde_json::{json, Value};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// Structured error payload returned by the controller or native adapter.
#[derive(Debug, Clone)]
pub struct ProtocolError {
    pub status: String,
    pub code: String,
    pub message: String,
    pub execution_phase: Option<String>,
    pub raw: Value,
}

/// Structured SDK error preserving transport uncertainty vs. protocol refusals.
#[derive(Debug)]
pub enum SdkError {
    /// Transport error or invalid local arguments (check `ClientError::OutcomeUnknown` before recovery).
    Client(ClientError),
    /// Controller or native adapter returned a structured `"status": "error"` or `"status": "unknown"` reply.
    Protocol(Box<ProtocolError>),
    /// Reply payload missed an expected typed field.
    MalformedReply(&'static str),
}

impl SdkError {
    /// Machine-readable protocol error code when returned by the controller/adapter.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Protocol(err) => Some(err.code.as_str()),
            _ => None,
        }
    }

    /// True if the action may have executed and MUST be checked via `receipt` instead of replayed.
    pub fn is_outcome_unknown(&self) -> bool {
        matches!(self, Self::Client(ClientError::OutcomeUnknown(_)))
            || matches!(self, Self::Protocol(err) if err.status == "unknown")
    }
}

impl fmt::Display for SdkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Client(err) => err.fmt(f),
            Self::Protocol(err) => {
                if let Some(phase) = &err.execution_phase {
                    write!(f, "{} ({phase}): {}", err.code, err.message)
                } else {
                    write!(f, "{}: {}", err.code, err.message)
                }
            }
            Self::MalformedReply(field) => write!(f, "malformed computer reply: missing {field}"),
        }
    }
}

impl std::error::Error for SdkError {}

impl From<ClientError> for SdkError {
    fn from(value: ClientError) -> Self {
        Self::Client(value)
    }
}

/// Delivery mechanism for pointer/keyboard actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMode {
    Background,
    Foreground,
}

impl DeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Foreground => "foreground",
        }
    }
}

/// Mouse button selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

/// Pasteboard payload flavor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteFormat {
    Text,
    Md,
    Html,
}

impl PasteFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Md => "md",
            Self::Html => "html",
        }
    }
}

/// Scroll direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

impl ScrollDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

/// Scroll distance unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollUnit {
    Line,
    Page,
}

impl ScrollUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Page => "page",
        }
    }
}

/// Text selection / cursor placement mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionMode {
    All,
    Text,
    CursorBefore,
    CursorAfter,
}

impl SelectionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Text => "text",
            Self::CursorBefore => "cursor_before",
            Self::CursorAfter => "cursor_after",
        }
    }
}

/// Image format for window captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Jpeg,
    Png,
}

impl ImageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
        }
    }
}

/// Stateful drag lifecycle phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragPhase {
    Start,
    MoveTo,
    End,
}

impl DragPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::MoveTo => "move_to",
            Self::End => "end",
        }
    }
}

/// Typed native desktop action compatible with `execute` and `execute_batch`.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Click {
        element_token: Option<String>,
        x: Option<f64>,
        y: Option<f64>,
        button: Option<MouseButton>,
        count: Option<u64>,
        duration_ms: Option<u64>,
        delivery_mode: Option<DeliveryMode>,
    },
    Move {
        element_token: Option<String>,
        x: Option<f64>,
        y: Option<f64>,
        delivery_mode: Option<DeliveryMode>,
    },
    TypeText {
        element_token: Option<String>,
        text: String,
    },
    PressKey {
        key: String,
        duration_ms: Option<u64>,
        delivery_mode: Option<DeliveryMode>,
        allow_system_hotkeys: bool,
    },
    KeyDown {
        key: String,
        delivery_mode: Option<DeliveryMode>,
        allow_system_hotkeys: bool,
    },
    KeyUp {
        key: String,
        delivery_mode: Option<DeliveryMode>,
        allow_system_hotkeys: bool,
    },
    Paste {
        text: String,
        format: PasteFormat,
        element_token: Option<String>,
        delivery_mode: Option<DeliveryMode>,
    },
    SetValue {
        element_token: String,
        value: String,
    },
    Scroll {
        direction: ScrollDirection,
        amount: Option<u64>,
        element_token: Option<String>,
        x: Option<f64>,
        y: Option<f64>,
        by: Option<ScrollUnit>,
        delivery_mode: Option<DeliveryMode>,
    },
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        delivery_mode: Option<DeliveryMode>,
    },
    DragPath {
        path: Vec<(f64, f64)>,
        delivery_mode: Option<DeliveryMode>,
    },
    DragHandle {
        phase: DragPhase,
        x: Option<f64>,
        y: Option<f64>,
        delivery_mode: Option<DeliveryMode>,
    },
    PerformSecondaryAction {
        element_token: String,
        action: String,
    },
    SelectText {
        element_token: String,
        mode: SelectionMode,
        text: Option<String>,
        prefix: Option<String>,
        suffix: Option<String>,
    },
    FocusWindow,
    FocusElement {
        element_token: String,
    },
    WaitUntil {
        element_token: Option<String>,
        role: Option<String>,
        label: Option<String>,
        value_contains: Option<String>,
        expected_value: Option<String>,
        enabled: Option<bool>,
        focused: Option<bool>,
        timeout_ms: Option<u64>,
    },
    AssertAx {
        element_token: Option<String>,
        role: Option<String>,
        label: Option<String>,
        value_contains: Option<String>,
        expected_value: Option<String>,
        enabled: Option<bool>,
        focused: Option<bool>,
    },
}

impl Action {
    /// Click an observed UI element token.
    pub fn click_element(element_token: impl Into<String>) -> Self {
        Self::Click {
            element_token: Some(element_token.into()),
            x: None,
            y: None,
            button: None,
            count: None,
            duration_ms: None,
            delivery_mode: None,
        }
    }

    /// Click screenshot-local coordinates `(x, y)` in foreground mode.
    pub fn click_point(x: f64, y: f64) -> Self {
        Self::Click {
            element_token: None,
            x: Some(x),
            y: Some(y),
            button: Some(MouseButton::Left),
            count: Some(1),
            duration_ms: None,
            delivery_mode: Some(DeliveryMode::Foreground),
        }
    }

    /// Hover over an observed element without pressing mouse buttons.
    pub fn move_to_element(element_token: impl Into<String>) -> Self {
        Self::Move {
            element_token: Some(element_token.into()),
            x: None,
            y: None,
            delivery_mode: None,
        }
    }

    /// Hover cursor to screenshot-local coordinates `(x, y)`.
    pub fn move_to_point(x: f64, y: f64) -> Self {
        Self::Move {
            element_token: None,
            x: Some(x),
            y: Some(y),
            delivery_mode: Some(DeliveryMode::Foreground),
        }
    }

    /// Set the full text value of an observed editable element.
    pub fn set_value(element_token: impl Into<String>, value: impl Into<String>) -> Self {
        Self::SetValue {
            element_token: element_token.into(),
            value: value.into(),
        }
    }

    /// Insert text into an observed element (or current focus if omitted).
    pub fn type_text(element_token: Option<String>, text: impl Into<String>) -> Self {
        Self::TypeText {
            element_token,
            text: text.into(),
        }
    }

    /// Press a key or modifier chord (e.g., `"cmd+s"` or `"Return"`).
    pub fn press_key(key: impl Into<String>) -> Self {
        Self::PressKey {
            key: key.into(),
            duration_ms: None,
            delivery_mode: None,
            allow_system_hotkeys: false,
        }
    }

    /// Hold a key down until paired `key_up` or lease cleanup.
    pub fn key_down(key: impl Into<String>) -> Self {
        Self::KeyDown {
            key: key.into(),
            delivery_mode: Some(DeliveryMode::Foreground),
            allow_system_hotkeys: false,
        }
    }

    /// Release a previously held key.
    pub fn key_up(key: impl Into<String>) -> Self {
        Self::KeyUp {
            key: key.into(),
            delivery_mode: Some(DeliveryMode::Foreground),
            allow_system_hotkeys: false,
        }
    }

    /// Clipboard-safe paste (`text`, `md`, or `html`) into the focused target.
    pub fn paste(text: impl Into<String>, format: PasteFormat) -> Self {
        Self::Paste {
            text: text.into(),
            format,
            element_token: None,
            delivery_mode: None,
        }
    }

    /// Scroll an observed element.
    pub fn scroll_element(
        element_token: impl Into<String>,
        direction: ScrollDirection,
        amount: u64,
    ) -> Self {
        Self::Scroll {
            direction,
            amount: Some(amount),
            element_token: Some(element_token.into()),
            x: None,
            y: None,
            by: None,
            delivery_mode: None,
        }
    }

    /// Scroll at screenshot-local window coordinates.
    pub fn scroll_at(x: f64, y: f64, direction: ScrollDirection, amount: u64) -> Self {
        Self::Scroll {
            direction,
            amount: Some(amount),
            element_token: None,
            x: Some(x),
            y: Some(y),
            by: None,
            delivery_mode: Some(DeliveryMode::Foreground),
        }
    }

    /// Drag between two screenshot-local window coordinates.
    pub fn drag(from_x: f64, from_y: f64, to_x: f64, to_y: f64) -> Self {
        Self::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            delivery_mode: Some(DeliveryMode::Foreground),
        }
    }

    /// Drag smoothly along multiple screenshot-local waypoints (`>= 2`).
    pub fn drag_path(path: Vec<(f64, f64)>) -> Self {
        Self::DragPath {
            path,
            delivery_mode: Some(DeliveryMode::Foreground),
        }
    }

    /// Stateful drag handle phase (`Start`, `MoveTo`, `End`).
    pub fn drag_handle(phase: DragPhase, x: Option<f64>, y: Option<f64>) -> Self {
        Self::DragHandle {
            phase,
            x,
            y,
            delivery_mode: Some(DeliveryMode::Foreground),
        }
    }

    /// Wait until a live Accessibility predicate holds within a timeout window.
    pub fn wait_until_element(element_token: impl Into<String>, timeout_ms: u64) -> Self {
        Self::WaitUntil {
            element_token: Some(element_token.into()),
            role: None,
            label: None,
            value_contains: None,
            expected_value: None,
            enabled: None,
            focused: None,
            timeout_ms: Some(timeout_ms),
        }
    }

    /// Assert a live Accessibility predicate holds immediately inside a batch.
    pub fn assert_ax_value(element_token: impl Into<String>, expected: impl Into<String>) -> Self {
        Self::AssertAx {
            element_token: Some(element_token.into()),
            role: None,
            label: None,
            value_contains: None,
            expected_value: Some(expected.into()),
            enabled: None,
            focused: None,
        }
    }

    /// Trigger a secondary accessibility action advertised on an element.
    pub fn secondary_action(element_token: impl Into<String>, action: impl Into<String>) -> Self {
        Self::PerformSecondaryAction {
            element_token: element_token.into(),
            action: action.into(),
        }
    }

    /// Select all text or move the cursor inside an observed editable control.
    pub fn select_text(
        element_token: impl Into<String>,
        mode: SelectionMode,
        text: Option<String>,
        prefix: Option<String>,
        suffix: Option<String>,
    ) -> Self {
        Self::SelectText {
            element_token: element_token.into(),
            mode,
            text,
            prefix,
            suffix,
        }
    }

    /// Explicitly bring the observed window to the front.
    pub fn focus_window() -> Self {
        Self::FocusWindow
    }

    /// Explicitly move first-responder focus to an observed control.
    pub fn focus_element(element_token: impl Into<String>) -> Self {
        Self::FocusElement {
            element_token: element_token.into(),
        }
    }

    /// Convert to the Protocol 2 `{"method": ..., "args": ...}` envelope.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Click {
                element_token,
                x,
                y,
                button,
                count,
                duration_ms,
                delivery_mode,
            } => {
                let mut args = serde_json::Map::new();
                if let Some(t) = element_token {
                    args.insert("element_token".into(), json!(t));
                }
                if let (Some(xv), Some(yv)) = (x, y) {
                    args.insert("x".into(), json!(xv));
                    args.insert("y".into(), json!(yv));
                }
                if let Some(b) = button {
                    args.insert("button".into(), json!(b.as_str()));
                }
                if let Some(c) = count {
                    args.insert("count".into(), json!(c));
                }
                if let Some(d) = duration_ms {
                    args.insert("duration_ms".into(), json!(d));
                }
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                json!({"method": "click", "args": Value::Object(args)})
            }
            Self::Move {
                element_token,
                x,
                y,
                delivery_mode,
            } => {
                let mut args = serde_json::Map::new();
                if let Some(t) = element_token {
                    args.insert("element_token".into(), json!(t));
                }
                if let (Some(xv), Some(yv)) = (x, y) {
                    args.insert("x".into(), json!(xv));
                    args.insert("y".into(), json!(yv));
                }
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                json!({"method": "move", "args": Value::Object(args)})
            }
            Self::TypeText {
                element_token,
                text,
            } => {
                let mut args = serde_json::Map::new();
                if let Some(t) = element_token {
                    args.insert("element_token".into(), json!(t));
                }
                args.insert("text".into(), json!(text));
                json!({"method": "type_text", "args": Value::Object(args)})
            }
            Self::PressKey {
                key,
                duration_ms,
                delivery_mode,
                allow_system_hotkeys,
            } => {
                let mut args = serde_json::Map::new();
                args.insert("key".into(), json!(key));
                if let Some(d) = duration_ms {
                    args.insert("duration_ms".into(), json!(d));
                }
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                if *allow_system_hotkeys {
                    args.insert("allow_system_hotkeys".into(), json!(true));
                }
                json!({"method": "press_key", "args": Value::Object(args)})
            }
            Self::KeyDown {
                key,
                delivery_mode,
                allow_system_hotkeys,
            }
            | Self::KeyUp {
                key,
                delivery_mode,
                allow_system_hotkeys,
            } => {
                let mut args = serde_json::Map::new();
                args.insert("key".into(), json!(key));
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                if *allow_system_hotkeys {
                    args.insert("allow_system_hotkeys".into(), json!(true));
                }
                let method = if matches!(self, Self::KeyDown { .. }) {
                    "key_down"
                } else {
                    "key_up"
                };
                json!({"method": method, "args": Value::Object(args)})
            }
            Self::Paste {
                text,
                format,
                element_token,
                delivery_mode,
            } => {
                let mut args = serde_json::Map::new();
                args.insert("text".into(), json!(text));
                args.insert("format".into(), json!(format.as_str()));
                if let Some(t) = element_token {
                    args.insert("element_token".into(), json!(t));
                }
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                json!({"method": "paste", "args": Value::Object(args)})
            }
            Self::SetValue {
                element_token,
                value,
            } => json!({"method": "set_value", "args": {"element_token": element_token, "value": value}}),
            Self::Scroll {
                direction,
                amount,
                element_token,
                x,
                y,
                by,
                delivery_mode,
            } => {
                let mut args = serde_json::Map::new();
                args.insert("direction".into(), json!(direction.as_str()));
                if let Some(a) = amount {
                    args.insert("amount".into(), json!(a));
                }
                if let Some(t) = element_token {
                    args.insert("element_token".into(), json!(t));
                }
                if let (Some(xv), Some(yv)) = (x, y) {
                    args.insert("x".into(), json!(xv));
                    args.insert("y".into(), json!(yv));
                }
                if let Some(u) = by {
                    args.insert("by".into(), json!(u.as_str()));
                }
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                json!({"method": "scroll", "args": Value::Object(args)})
            }
            Self::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                delivery_mode,
            } => {
                let mut args = serde_json::Map::new();
                args.insert("from_x".into(), json!(from_x));
                args.insert("from_y".into(), json!(from_y));
                args.insert("to_x".into(), json!(to_x));
                args.insert("to_y".into(), json!(to_y));
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                json!({"method": "drag", "args": Value::Object(args)})
            }
            Self::DragPath { path, delivery_mode } => {
                let mut args = serde_json::Map::new();
                let points: Vec<Value> = path.iter().map(|(x, y)| json!({"x": x, "y": y})).collect();
                args.insert("path".into(), json!(points));
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                json!({"method": "drag", "args": Value::Object(args)})
            }
            Self::DragHandle {
                phase,
                x,
                y,
                delivery_mode,
            } => {
                let mut args = serde_json::Map::new();
                args.insert("phase".into(), json!(phase.as_str()));
                if let (Some(xv), Some(yv)) = (x, y) {
                    args.insert("x".into(), json!(xv));
                    args.insert("y".into(), json!(yv));
                }
                if let Some(m) = delivery_mode {
                    args.insert("delivery_mode".into(), json!(m.as_str()));
                }
                json!({"method": "drag_handle", "args": Value::Object(args)})
            }
            Self::PerformSecondaryAction {
                element_token,
                action,
            } => json!({"method": "perform_secondary_action", "args": {"element_token": element_token, "action": action}}),
            Self::SelectText {
                element_token,
                mode,
                text,
                prefix,
                suffix,
            } => {
                let mut args = serde_json::Map::new();
                args.insert("element_token".into(), json!(element_token));
                args.insert("mode".into(), json!(mode.as_str()));
                if let Some(t) = text {
                    args.insert("text".into(), json!(t));
                }
                if let Some(p) = prefix {
                    args.insert("prefix".into(), json!(p));
                }
                if let Some(s) = suffix {
                    args.insert("suffix".into(), json!(s));
                }
                json!({"method": "select_text", "args": Value::Object(args)})
            }
            Self::FocusWindow => json!({"method": "focus_window", "args": {}}),
            Self::FocusElement { element_token } => {
                json!({"method": "focus_element", "args": {"element_token": element_token}})
            }
            Self::WaitUntil {
                element_token,
                role,
                label,
                value_contains,
                expected_value,
                enabled,
                focused,
                timeout_ms,
            } => {
                let mut args = serde_json::Map::new();
                if let Some(t) = element_token { args.insert("element_token".into(), json!(t)); }
                if let Some(r) = role { args.insert("role".into(), json!(r)); }
                if let Some(l) = label { args.insert("label".into(), json!(l)); }
                if let Some(vc) = value_contains { args.insert("value_contains".into(), json!(vc)); }
                if let Some(ev) = expected_value { args.insert("expected_value".into(), json!(ev)); }
                if let Some(en) = enabled { args.insert("enabled".into(), json!(en)); }
                if let Some(fc) = focused { args.insert("focused".into(), json!(fc)); }
                if let Some(ms) = timeout_ms { args.insert("timeout_ms".into(), json!(ms)); }
                json!({"method": "wait_until", "args": Value::Object(args)})
            }
            Self::AssertAx {
                element_token,
                role,
                label,
                value_contains,
                expected_value,
                enabled,
                focused,
            } => {
                let mut args = serde_json::Map::new();
                if let Some(t) = element_token { args.insert("element_token".into(), json!(t)); }
                if let Some(r) = role { args.insert("role".into(), json!(r)); }
                if let Some(l) = label { args.insert("label".into(), json!(l)); }
                if let Some(vc) = value_contains { args.insert("value_contains".into(), json!(vc)); }
                if let Some(ev) = expected_value { args.insert("expected_value".into(), json!(ev)); }
                if let Some(en) = enabled { args.insert("enabled".into(), json!(en)); }
                if let Some(fc) = focused { args.insert("focused".into(), json!(fc)); }
                json!({"method": "assert_ax", "args": Value::Object(args)})
            }
        }
    }
}

/// Options for acquiring an exclusive physical desktop lease.
#[derive(Debug, Clone, Default)]
pub struct AcquireOptions {
    pub ttl_ms: u64,
    pub background: bool,
    pub mode: Option<String>,
    pub allowed_bundle_ids: Vec<String>,
    pub blocked_urls: Vec<String>,
}

impl AcquireOptions {
    pub fn new(ttl_ms: u64) -> Self {
        Self {
            ttl_ms,
            ..Default::default()
        }
    }

    pub fn background(mut self, background: bool) -> Self {
        self.background = background;
        self
    }

    pub fn virtual_workspace(mut self) -> Self {
        self.mode = Some("virtual".into());
        self.background = true;
        self
    }

    pub fn allow_bundles(mut self, bundles: Vec<String>) -> Self {
        self.allowed_bundle_ids = bundles;
        self
    }

    pub fn block_urls(mut self, patterns: Vec<String>) -> Self {
        self.blocked_urls = patterns;
        self
    }

    fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("ttl_ms".into(), json!(self.ttl_ms));
        if let Some(m) = &self.mode {
            obj.insert("mode".into(), json!(m));
        } else if self.background {
            obj.insert("background".into(), json!(true));
        }
        if !self.allowed_bundle_ids.is_empty() {
            obj.insert("allowed_bundle_ids".into(), json!(self.allowed_bundle_ids));
        }
        if !self.blocked_urls.is_empty() {
            obj.insert("blocked_urls".into(), json!(self.blocked_urls));
        }
        Value::Object(obj)
    }
}

/// Options for actionable `observe` or read-only `inspect`.
#[derive(Debug, Clone, Default)]
pub struct ObserveOptions {
    pub include_screenshot: bool,
    pub include_marks: bool,
    pub disable_diff: bool,
    pub include_menubar: bool,
    pub condense: Option<bool>,
    pub max_elements: Option<u64>,
    pub image_format: Option<ImageFormat>,
    pub max_image_dimension: Option<u64>,
}

impl ObserveOptions {
    fn apply_to(&self, args: &mut serde_json::Map<String, Value>, include_format: bool) {
        args.insert("include_screenshot".into(), json!(self.include_screenshot));
        if self.include_marks {
            args.insert("include_marks".into(), json!(true));
        }
        if self.disable_diff {
            args.insert("disable_diff".into(), json!(true));
        }
        if self.include_menubar {
            args.insert("include_menubar".into(), json!(true));
        }
        if let Some(c) = self.condense {
            args.insert("condense".into(), json!(c));
        }
        if let Some(max) = self.max_elements {
            args.insert("max_elements".into(), json!(max));
        }
        if include_format {
            if let Some(fmt) = self.image_format {
                args.insert("image_format".into(), json!(fmt.as_str()));
            }
        }
        if let Some(dim) = self.max_image_dimension {
            args.insert("max_image_dimension".into(), json!(dim));
        }
    }
}

/// Options for launching or revealing an application through the confined host runtime.
#[derive(Debug, Clone, Default)]
pub struct LaunchAppOptions {
    pub bundle_id: Option<String>,
    pub name: Option<String>,
    pub reveal_path: Option<String>,
    pub activate: bool,
    pub allowed_bundle_ids: Vec<String>,
}

impl LaunchAppOptions {
    pub fn by_bundle_id(bundle_id: impl Into<String>) -> Self {
        Self {
            bundle_id: Some(bundle_id.into()),
            ..Default::default()
        }
    }

    pub fn by_name(name: impl Into<String>) -> Self {
        Self {
            name: Some(name.into()),
            ..Default::default()
        }
    }

    fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        if let Some(id) = &self.bundle_id {
            obj.insert("bundle_id".into(), json!(id));
        }
        if let Some(name) = &self.name {
            obj.insert("name".into(), json!(name));
        }
        if let Some(path) = &self.reveal_path {
            obj.insert("reveal_path".into(), json!(path));
        }
        if self.activate {
            obj.insert("activate".into(), json!(true));
        }
        if !self.allowed_bundle_ids.is_empty() {
            obj.insert("allowed_bundle_ids".into(), json!(self.allowed_bundle_ids));
        }
        Value::Object(obj)
    }
}

/// Non-prompting OS permission snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permissions {
    pub accessibility: bool,
    pub screen_recording: bool,
    pub input_monitoring: bool,
}

/// Active desktop lease returned by `acquire`.
#[derive(Debug, Clone)]
pub struct Lease {
    pub lease_id: String,
    pub expires_in_ms: u64,
}

/// Observed or inspected window state wrapper preserving full JSON payload alongside key identifiers.
#[derive(Debug, Clone)]
pub struct Observation {
    pub observation_id: Option<String>,
    pub inspection_id: Option<String>,
    pub preview_id: Option<String>,
    pub raw: Value,
}

impl Observation {
    pub fn elements(&self) -> &[Value] {
        self.raw["result"]["elements"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Find the first observed element whose `label` equals `label` and return its token.
    pub fn find_token_by_label(&self, label: &str) -> Option<&str> {
        self.elements()
            .iter()
            .find(|el| el["label"].as_str() == Some(label))
            .and_then(|el| el["element_token"].as_str())
    }
}

/// Outcome of a durable mutating call (`execute`, `execute_batch`, `launch_app`).
#[derive(Debug, Clone)]
pub struct ActionOutcome {
    pub request_id: String,
    pub status: String,
    pub execution_phase: String,
    pub receipt_state: String,
    pub verified: bool,
    pub raw: Value,
}

/// Ergonomic typed SDK wrapper around a `ComputerClient`.
pub struct ComputerSdk<'a> {
    client: &'a mut ComputerClient,
}

impl ComputerClient {
    /// Borrow a strongly typed SDK facade over this client connection.
    pub fn sdk(&mut self) -> ComputerSdk<'_> {
        ComputerSdk::new(self)
    }
}

fn next_sdk_id(tag: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("sdk-{tag}-{n}")
}

fn ensure_ok(reply: Value) -> Result<Value, SdkError> {
    if reply["status"] == "ok" {
        return Ok(reply);
    }
    let status = reply["status"].as_str().unwrap_or("error").to_owned();
    let code = reply["error"]["code"]
        .as_str()
        .unwrap_or(if status == "unknown" {
            "outcome_unknown"
        } else {
            "protocol_error"
        })
        .to_owned();
    let message = reply["error"]["message"]
        .as_str()
        .or_else(|| reply["summary"].as_str())
        .unwrap_or("computer operation did not succeed")
        .to_owned();
    let execution_phase = reply["execution_phase"].as_str().map(str::to_owned);
    Err(SdkError::Protocol(Box::new(ProtocolError {
        status,
        code,
        message,
        execution_phase,
        raw: reply,
    })))
}

fn outcome_from_reply(request_id: &str, reply: Value) -> Result<ActionOutcome, SdkError> {
    let checked = ensure_ok(reply)?;
    let receipt_state = checked["receipt"]["state"]
        .as_str()
        .unwrap_or("dispatched")
        .to_owned();
    let execution_phase = checked["execution_phase"]
        .as_str()
        .unwrap_or("dispatch_acknowledged")
        .to_owned();
    let status = checked["status"].as_str().unwrap_or("ok").to_owned();
    Ok(ActionOutcome {
        request_id: request_id.to_owned(),
        status,
        execution_phase,
        verified: receipt_state == "verified" || checked["result"]["verified"] == true,
        receipt_state,
        raw: checked,
    })
}

impl<'a> ComputerSdk<'a> {
    pub fn new(client: &'a mut ComputerClient) -> Self {
        Self { client }
    }

    pub fn client_mut(&mut self) -> &mut ComputerClient {
        self.client
    }

    pub fn info(&self) -> &Value {
        self.client.info()
    }

    pub fn permissions(&mut self) -> Result<Permissions, SdkError> {
        let rep = ensure_ok(
            self.client
                .call("permissions", json!({}), &next_sdk_id("perm"))?,
        )?;
        let res = &rep["result"];
        Ok(Permissions {
            accessibility: res["accessibility"].as_bool().unwrap_or(false),
            screen_recording: res["screen_recording"].as_bool().unwrap_or(false),
            input_monitoring: res["input_monitoring"].as_bool().unwrap_or(false),
        })
    }

    pub fn activity(&mut self) -> Result<Value, SdkError> {
        ensure_ok(self.client.call("activity", json!({}), &next_sdk_id("act"))?)
    }

    pub fn list_apps(&mut self) -> Result<Vec<Value>, SdkError> {
        let rep = ensure_ok(
            self.client
                .call("list_apps", json!({}), &next_sdk_id("apps"))?,
        )?;
        rep["result"]["apps"]
            .as_array()
            .cloned()
            .ok_or(SdkError::MalformedReply("apps"))
    }

    pub fn list_windows(&mut self, pid: u64) -> Result<Vec<Value>, SdkError> {
        let rep = ensure_ok(
            self.client
                .call("list_windows", json!({"pid": pid}), &next_sdk_id("win"))?,
        )?;
        rep["result"]["windows"]
            .as_array()
            .cloned()
            .ok_or(SdkError::MalformedReply("windows"))
    }

    /// Launch an installed app using a caller-owned `request_id` for durable deduplication.
    pub fn launch_app(
        &mut self,
        request_id: &str,
        options: LaunchAppOptions,
    ) -> Result<ActionOutcome, SdkError> {
        let rep = self
            .client
            .call("launch_app", options.to_json(), request_id)?;
        outcome_from_reply(request_id, rep)
    }

    pub fn acquire(&mut self, options: AcquireOptions) -> Result<Lease, SdkError> {
        let rep = ensure_ok(self.client.call(
            "acquire",
            options.to_json(),
            &next_sdk_id("acq"),
        )?)?;
        let lease_id = rep["lease_id"]
            .as_str()
            .ok_or(SdkError::MalformedReply("lease_id"))?
            .to_owned();
        let expires_in_ms = rep["expires_in_ms"].as_u64().unwrap_or(options.ttl_ms);
        Ok(Lease {
            lease_id,
            expires_in_ms,
        })
    }

    pub fn renew(&mut self, lease_id: &str, ttl_ms: u64) -> Result<(), SdkError> {
        ensure_ok(self.client.call(
            "renew",
            json!({"lease_id": lease_id, "ttl_ms": ttl_ms}),
            &next_sdk_id("ren"),
        )?)?;
        Ok(())
    }

    pub fn release(&mut self, lease_id: &str) -> Result<(), SdkError> {
        ensure_ok(self.client.call(
            "release",
            json!({"lease_id": lease_id}),
            &next_sdk_id("rel"),
        )?)?;
        Ok(())
    }

    pub fn observe(
        &mut self,
        lease_id: &str,
        pid: u64,
        window_id: u64,
        options: ObserveOptions,
    ) -> Result<Observation, SdkError> {
        let mut args = serde_json::Map::new();
        args.insert("lease_id".into(), json!(lease_id));
        args.insert("pid".into(), json!(pid));
        args.insert("window_id".into(), json!(window_id));
        options.apply_to(&mut args, true);
        let rep = ensure_ok(self.client.call(
            "observe",
            Value::Object(args),
            &next_sdk_id("obs"),
        )?)?;
        Ok(Observation {
            observation_id: Some(
                rep["observation_id"]
                    .as_str()
                    .ok_or(SdkError::MalformedReply("observation_id"))?
                    .to_owned(),
            ),
            inspection_id: None,
            preview_id: rep["preview_id"].as_str().map(str::to_owned),
            raw: rep,
        })
    }

    pub fn inspect(
        &mut self,
        pid: u64,
        window_id: u64,
        options: ObserveOptions,
    ) -> Result<Observation, SdkError> {
        let mut args = serde_json::Map::new();
        args.insert("pid".into(), json!(pid));
        args.insert("window_id".into(), json!(window_id));
        options.apply_to(&mut args, false);
        let rep = ensure_ok(self.client.call(
            "inspect",
            Value::Object(args),
            &next_sdk_id("insp"),
        )?)?;
        Ok(Observation {
            observation_id: None,
            inspection_id: Some(
                rep["inspection_id"]
                    .as_str()
                    .ok_or(SdkError::MalformedReply("inspection_id"))?
                    .to_owned(),
            ),
            preview_id: rep["preview_id"].as_str().map(str::to_owned),
            raw: rep,
        })
    }

    /// Execute one action using a caller-owned `request_id` for crash/timeout recovery.
    pub fn execute(
        &mut self,
        request_id: &str,
        lease_id: &str,
        observation_id: &str,
        action: &Action,
    ) -> Result<ActionOutcome, SdkError> {
        let rep = self.client.call(
            "execute",
            json!({"lease_id": lease_id, "observation_id": observation_id, "action": action.to_json()}),
            request_id,
        )?;
        outcome_from_reply(request_id, rep)
    }

    /// Execute up to 20 pre-validated actions sequentially with one observation & caller `request_id`.
    pub fn execute_batch(
        &mut self,
        request_id: &str,
        lease_id: &str,
        observation_id: &str,
        steps: &[Action],
    ) -> Result<ActionOutcome, SdkError> {
        let payload: Vec<Value> = steps.iter().map(Action::to_json).collect();
        let rep = self.client.call(
            "execute_batch",
            json!({"lease_id": lease_id, "observation_id": observation_id, "steps": payload}),
            request_id,
        )?;
        outcome_from_reply(request_id, rep)
    }

    pub fn preview(&mut self, preview_id: &str) -> Result<Value, SdkError> {
        ensure_ok(self.client.call(
            "preview",
            json!({"preview_id": preview_id}),
            &next_sdk_id("prv"),
        )?)
    }

    pub fn start_preview_stream(
        &mut self,
        preview_id: &str,
        max_image_dimension: Option<u64>,
        fps: Option<u64>,
    ) -> Result<Value, SdkError> {
        self.start_preview_stream_with_codec(preview_id, max_image_dimension, fps, None)
    }

    pub fn start_preview_stream_with_codec(
        &mut self,
        preview_id: &str,
        max_image_dimension: Option<u64>,
        fps: Option<u64>,
        codec: Option<&str>,
    ) -> Result<Value, SdkError> {
        let mut args = serde_json::Map::new();
        args.insert("preview_id".into(), json!(preview_id));
        if let Some(dim) = max_image_dimension {
            args.insert("max_image_dimension".into(), json!(dim));
        }
        if let Some(rate) = fps {
            args.insert("fps".into(), json!(rate));
        }
        if let Some(codec) = codec {
            args.insert("codec".into(), json!(codec));
        }
        ensure_ok(self.client.call(
            "start_preview_stream",
            Value::Object(args),
            &next_sdk_id("sps"),
        )?)
    }

    pub fn poll_preview_frame(&mut self, preview_id: &str, after_seq: u64) -> Result<Value, SdkError> {
        self.poll_preview_frame_drained(preview_id, after_seq, false)
    }

    pub fn poll_preview_frame_drained(
        &mut self,
        preview_id: &str,
        after_seq: u64,
        drain: bool,
    ) -> Result<Value, SdkError> {
        ensure_ok(self.client.call(
            "poll_preview_frame",
            json!({"preview_id": preview_id, "after_seq": after_seq, "drain": drain}),
            &next_sdk_id("ppf"),
        )?)
    }

    /// Capture a Retina sub-crop around explicit window coordinates or an observed element token
    /// without consuming `observation_id`.
    pub fn inspect_region(&mut self, args: Value) -> Result<Value, SdkError> {
        ensure_ok(self.client.call(
            "inspect_region",
            args,
            &next_sdk_id("reg"),
        )?)
    }

    /// Execute a bounded micro-script inside an active observation with pre-dispatch SHA-256 receipt
    /// and optional L1 workflow caching.
    pub fn execute_script(&mut self, request_id: &str, args: Value) -> Result<Value, SdkError> {
        Ok(self.client.call("execute_script", args, request_id)?)
    }

    /// Verify and retrieve a cached semantic UI workflow in `<15ms` against live observation anchors.
    pub fn lookup_workflow(&mut self, args: Value) -> Result<Value, SdkError> {
        ensure_ok(self.client.call(
            "lookup_workflow",
            args,
            &next_sdk_id("wfl"),
        )?)
    }

    pub fn stop_preview_stream(&mut self) -> Result<Value, SdkError> {
        ensure_ok(self.client.call(
            "stop_preview_stream",
            json!({}),
            &next_sdk_id("stps"),
        )?)
    }

    /// Recover a prior `request_id` receipt without re-dispatching.
    pub fn receipt(&mut self, original_request_id: &str) -> Result<Value, SdkError> {
        ensure_ok(self.client.call(
            "receipt",
            json!({"request_id": original_request_id}),
            &next_sdk_id("rcpt"),
        )?)
    }

    /// Resolve sub-element text bounds (e.g. a hyperlink or phrase) inside an observed element.
    pub fn resolve_text_range(
        &mut self,
        observation_id: &str,
        element_token: &str,
        substring: Option<&str>,
        occurrence: Option<u64>,
        location: Option<u64>,
        length: Option<u64>,
    ) -> Result<Value, SdkError> {
        let mut args = serde_json::Map::new();
        args.insert("observation_id".into(), json!(observation_id));
        args.insert("element_token".into(), json!(element_token));
        if let Some(sub) = substring {
            args.insert("substring".into(), json!(sub));
        }
        if let Some(occ) = occurrence {
            args.insert("occurrence".into(), json!(occ));
        }
        if let (Some(loc), Some(len)) = (location, length) {
            args.insert("location".into(), json!(loc));
            args.insert("length".into(), json!(len));
        }
        ensure_ok(self.client.call(
            "resolve_text_range",
            Value::Object(args),
            &next_sdk_id("rtr"),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::validate_action;

    #[test]
    fn typed_actions_serialize_and_validate() {
        let cases = [
            Action::click_element("tok:1"),
            Action::click_point(12.0, 24.0),
            Action::move_to_element("tok:1"),
            Action::move_to_point(15.0, 30.0),
            Action::set_value("tok:2", "hello"),
            Action::type_text(Some("tok:2".into()), "world"),
            Action::press_key("cmd+s"),
            Action::key_down("shift"),
            Action::key_up("shift"),
            Action::paste("**bold**", PasteFormat::Md),
            Action::scroll_element("tok:3", ScrollDirection::Down, 4),
            Action::scroll_at(50.0, 60.0, ScrollDirection::Up, 2),
            Action::drag(10.0, 20.0, 30.0, 40.0),
            Action::drag_path(vec![(10.0, 20.0), (25.0, 30.0), (40.0, 50.0)]),
            Action::drag_handle(DragPhase::Start, Some(10.0), Some(20.0)),
            Action::secondary_action("tok:4", "AXShowMenu"),
            Action::select_text("tok:5", SelectionMode::CursorAfter, Some("needle".into()), None, None),
            Action::focus_window(),
            Action::focus_element("tok:5"),
            Action::wait_until_element("tok:2", 500),
            Action::assert_ax_value("tok:2", "hello"),
        ];
        for action in cases {
            let v = action.to_json();
            let method = v["method"].as_str().unwrap();
            validate_action(method, &v["args"]).unwrap_or_else(|e| panic!("{method}: {e}"));
        }
    }

    #[test]
    fn acquire_and_launch_options_serialize_cleanly() {
        let acq = AcquireOptions::new(30_000)
            .background(true)
            .allow_bundles(vec!["com.apple.Notes".into()])
            .block_urls(vec!["169.254.169.254".into()])
            .to_json();
        assert_eq!(acq["ttl_ms"], 30_000);
        assert_eq!(acq["background"], true);
        assert_eq!(acq["allowed_bundle_ids"], json!(["com.apple.Notes"]));

        let mut launch = LaunchAppOptions::by_bundle_id("com.apple.finder");
        launch.reveal_path = Some("/tmp".into());
        launch.activate = true;
        let lv = launch.to_json();
        assert_eq!(lv["bundle_id"], "com.apple.finder");
        assert_eq!(lv["reveal_path"], "/tmp");
        assert_eq!(lv["activate"], true);
    }
}
