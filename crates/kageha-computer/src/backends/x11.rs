//! Native X11 window control. Input is delivered to a verified window subtree.
use crate::{control, DesktopBackend};
use image::{DynamicImage, ImageFormat, RgbImage};
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::{BufWriter, Write},
    os::unix::fs::OpenOptionsExt,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        composite::{ConnectionExt as _, Redirect},
        xinput::{ConnectionExt as _, EventMask as XiMask, XIEventMask},
        xproto::*,
        Event,
    },
    rust_connection::RustConnection,
    CURRENT_TIME, NONE,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const RECENT_INPUT: Duration = Duration::from_millis(250);
const TREE_LIMIT: usize = 32;

pub(crate) fn local_display() -> Option<String> {
    let display = std::env::var("DISPLAY").ok()?;
    // This backend shares one local desktop; XWayland and remote X displays
    // do not provide coverage of the user's whole session.
    if super::linux::is_wayland_session() || !display.starts_with(':') {
        return None;
    }
    Some(display)
}

pub(crate) struct X11Backend {
    desktop_id: String,
    session: std::result::Result<Session, String>,
}

impl X11Backend {
    pub(crate) fn local() -> Self {
        let display = local_display();
        let desktop_id = format!(
            "linux-x11-{}",
            display
                .as_deref()
                .unwrap_or("unavailable")
                .split('.')
                .next()
                .unwrap_or("")
        );
        let session = display
            .ok_or_else(|| "A local X11 session is required".to_owned())
            .and_then(|display| Session::connect(&display).map_err(|error| error.to_string()));
        Self {
            desktop_id,
            session,
        }
    }
}

struct Atoms {
    clients: Atom,
    pid: Atom,
    name: Atom,
    utf8: Atom,
}

#[derive(Clone, PartialEq, Eq)]
struct WindowIdentity {
    id: Window,
    pid: u32,
    app: String,
}

struct Target {
    window: WindowIdentity,
    revision: u64,
    last_pointer: Option<Instant>,
    invalidated: bool,
    observation: Option<(Geometry, u32, u32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

struct Session {
    conn: RustConnection,
    screen: usize,
    atoms: Atoms,
    revision: u64,
    recent: Option<Instant>,
    coverage: u64,
    target: Option<Target>,
}

impl Session {
    fn connect(display: &str) -> Result<Self> {
        let (conn, screen) = x11rb::connect(Some(display))?;
        let root = conn.setup().roots[screen].root;
        if conn.query_extension(b"XWAYLAND")?.reply()?.present {
            return Err("Native X11 control requires an Xorg session".into());
        }
        let xi = conn.xinput_xi_query_version(2, 2)?.reply()?;
        if (xi.major_version, xi.minor_version) < (2, 1) {
            return Err("XInput 2.1 or later is required to monitor the shared X11 seat".into());
        }
        conn.xinput_xi_select_events(
            root,
            &[XiMask {
                deviceid: 1, // XIAllMasterDevices
                mask: vec![
                    XIEventMask::RAW_KEY_PRESS
                        | XIEventMask::RAW_KEY_RELEASE
                        | XIEventMask::RAW_BUTTON_PRESS
                        | XIEventMask::RAW_BUTTON_RELEASE
                        | XIEventMask::RAW_MOTION,
                ],
            }],
        )?
        .check()?;
        let composite = conn.composite_query_version(0, 4)?.reply()?;
        if (composite.major_version, composite.minor_version) < (0, 2) {
            return Err("XComposite 0.2 or later is required for exact-window capture".into());
        }
        let atom =
            |name: &[u8]| -> Result<Atom> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        let atoms = Atoms {
            clients: atom(b"_NET_CLIENT_LIST")?,
            pid: atom(b"_NET_WM_PID")?,
            name: atom(b"_NET_WM_NAME")?,
            utf8: atom(b"UTF8_STRING")?,
        };
        Ok(Self {
            conn,
            screen,
            atoms,
            revision: 0,
            recent: None,
            coverage: 0,
            target: None,
        })
    }

    fn root(&self) -> Window {
        self.conn.setup().roots[self.screen].root
    }

    fn clients(&self) -> Result<Vec<Window>> {
        let reply = self
            .conn
            .get_property(
                false,
                self.root(),
                self.atoms.clients,
                AtomEnum::WINDOW,
                0,
                4096,
            )?
            .reply()?;
        if reply.bytes_after != 0 {
            return Err("X11 client list exceeds the supported size".into());
        }
        let clients = reply
            .value32()
            .ok_or("X11 window manager does not provide a client list")?
            .collect();
        Ok(clients)
    }

    fn identity(&self, id: Window) -> Result<WindowIdentity> {
        let pid = self
            .conn
            .get_property(false, id, self.atoms.pid, AtomEnum::CARDINAL, 0, 1)?
            .reply()?
            .value32()
            .and_then(|mut pids| pids.next())
            .filter(|pid| *pid > 0 && *pid <= i32::MAX as u32)
            .ok_or("X11 window does not publish a usable process ID")?;
        let property = self
            .conn
            .get_property(false, id, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)?
            .reply()?;
        let class = property
            .value
            .split(|&byte| byte == 0)
            .nth(1)
            .and_then(|value| std::str::from_utf8(value).ok())
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 120
                    && value.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
                    })
            })
            .ok_or("X11 window does not publish a usable application class")?;
        Ok(WindowIdentity {
            id,
            pid,
            app: format!("linux.x11.{}", class.to_ascii_lowercase()),
        })
    }

    fn title(&self, id: Window) -> Result<String> {
        let title = self
            .conn
            .get_property(false, id, self.atoms.name, self.atoms.utf8, 0, 256)?
            .reply()?;
        let title = if title.value.is_empty() {
            self.conn
                .get_property(false, id, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)?
                .reply()?
        } else {
            title
        };
        Ok(String::from_utf8_lossy(&title.value).into_owned())
    }

    fn exact_window(&self, pid: u64, id: u64) -> Result<WindowIdentity> {
        let id = Window::try_from(id)?;
        if !self.clients()?.contains(&id)
            || self.conn.get_window_attributes(id)?.reply()?.map_state != MapState::VIEWABLE
        {
            return Err("X11 target window is no longer visible to the window manager".into());
        }
        let window = self.identity(id)?;
        if u64::from(window.pid) != pid {
            return Err("X11 target window belongs to a different process".into());
        }
        Ok(window)
    }

    fn geometry(&self, window: Window) -> Result<Geometry> {
        let size = self.conn.get_geometry(window)?.reply()?;
        let origin = self
            .conn
            .translate_coordinates(window, self.root(), 0, 0)?
            .reply()?;
        if !origin.same_screen || size.root != self.root() {
            return Err("X11 target moved to another screen".into());
        }
        Ok(Geometry {
            x: origin.dst_x,
            y: origin.dst_y,
            width: size.width,
            height: size.height,
        })
    }

    fn focused_in(&self, target: Window, mut focus: Window) -> Result<bool> {
        for _ in 0..TREE_LIMIT {
            if focus == target {
                return Ok(true);
            }
            if focus <= 1 || focus == self.root() {
                return Ok(false);
            }
            let transient = self
                .conn
                .get_property(
                    false,
                    focus,
                    AtomEnum::WM_TRANSIENT_FOR,
                    AtomEnum::WINDOW,
                    0,
                    1,
                )?
                .reply()?
                .value32()
                .and_then(|mut windows| windows.next());
            if transient == Some(target) {
                return Ok(true);
            }
            focus = self.conn.query_tree(focus)?.reply()?.parent;
        }
        Err("X11 focus ancestry exceeds the supported depth".into())
    }

    fn pointer_in(&self, target: Window) -> Result<bool> {
        let mut window = self.root();
        for _ in 0..TREE_LIMIT {
            if window == target {
                return Ok(true);
            }
            let pointer = self.conn.query_pointer(window)?.reply()?;
            if !pointer.same_screen || pointer.child == NONE {
                return Ok(false);
            }
            window = pointer.child;
        }
        Err("X11 pointer ancestry exceeds the supported depth".into())
    }

    fn clear_target(&mut self) {
        if let Some(target) = self.target.take() {
            let _ = self
                .conn
                .change_window_attributes(
                    target.window.id,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                )
                .map(|cookie| cookie.check());
            self.coverage += 1;
        }
    }

    fn target_activity(&mut self, pid: u64, id: u64) -> Result<Value> {
        let window = self.exact_window(pid, id)?;
        if self
            .target
            .as_ref()
            .is_none_or(|target| target.window != window)
        {
            self.clear_target();
            self.conn
                .change_window_attributes(
                    window.id,
                    &ChangeWindowAttributesAux::new().event_mask(
                        EventMask::FOCUS_CHANGE
                            | EventMask::STRUCTURE_NOTIFY
                            | EventMask::PROPERTY_CHANGE,
                    ),
                )?
                .check()?;
            self.coverage += 1;
            self.target = Some(Target {
                window,
                revision: 0,
                last_pointer: None,
                invalidated: false,
                observation: None,
            });
        }
        self.activity(true)
    }

    fn activity(&mut self, scoped: bool) -> Result<Value> {
        // A reply bounds the event sample. Raw events exclude the core SendEvent
        // requests we use to drive background windows.
        let focus = self.conn.get_input_focus()?.reply()?.focus;
        let mut pointer_events = 0;
        let mut focus_events = 0;
        let mut raw = 0;
        for _ in 0..4096 {
            let Some(event) = self.conn.poll_for_event()? else {
                break;
            };
            if !event.server_generated() {
                continue;
            }
            match event {
                Event::XinputRawMotion(_)
                | Event::XinputRawButtonPress(_)
                | Event::XinputRawButtonRelease(_) => {
                    raw += 1;
                    pointer_events += 1;
                }
                Event::XinputRawKeyPress(_) | Event::XinputRawKeyRelease(_) => raw += 1,
                Event::FocusIn(event)
                    if self.target.as_ref().is_some_and(|target| {
                        event.event == target.window.id && event.detail != NotifyDetail::INFERIOR
                    }) =>
                {
                    focus_events += 1
                }
                Event::DestroyNotify(event)
                    if self
                        .target
                        .as_ref()
                        .is_some_and(|target| event.window == target.window.id) =>
                {
                    self.target.as_mut().unwrap().invalidated = true;
                }
                Event::UnmapNotify(event)
                    if self
                        .target
                        .as_ref()
                        .is_some_and(|target| event.window == target.window.id) =>
                {
                    self.target.as_mut().unwrap().invalidated = true;
                }
                _ => {}
            }
        }
        self.revision += raw;
        if raw > 0 {
            self.recent = Some(Instant::now());
        }
        if !scoped {
            let pointer = self.conn.query_pointer(self.root())?.reply()?;
            let buttons = u16::from(pointer.mask) & 0x1f00 != 0;
            let keys = self
                .conn
                .query_keymap()?
                .reply()?
                .keys
                .iter()
                .any(|&byte| byte != 0);
            return Ok(
                json!({"available":true,"active":buttons || keys || self.recent.is_some_and(|at| at.elapsed() < RECENT_INPUT),
                "revision":self.revision.to_string()}),
            );
        }
        let target = self
            .target
            .as_ref()
            .ok_or("X11 target monitor is unavailable")?;
        if target.invalidated {
            return Err("X11 target was closed or unmapped; observe it again".into());
        }
        let id = target.window.id;
        let focused = self.focused_in(id, focus)?;
        let pointer_in_target = self.pointer_in(id)?;
        let pointer = self.conn.query_pointer(self.root())?.reply()?;
        let buttons = pointer_in_target && u16::from(pointer.mask) & 0x1f00 != 0;
        let target = self.target.as_mut().unwrap();
        target.revision += focus_events;
        if pointer_in_target && pointer_events > 0 {
            target.revision += pointer_events;
            target.last_pointer = Some(Instant::now());
        }
        let active = focused
            || buttons
            || target
                .last_pointer
                .is_some_and(|at| at.elapsed() < RECENT_INPUT);
        Ok(
            json!({"available":true,"active":active,"target_in_use":active,"revision":target.revision.to_string(),
            "coverage_revision":self.coverage}),
        )
    }

    fn policy(window: &WindowIdentity, args: &Value) -> Result<()> {
        if args["blocked_urls"]
            .as_array()
            .is_some_and(|urls| !urls.is_empty())
        {
            return Err("X11 cannot verify the requested URL redaction policy".into());
        }
        let allowed = args["allowed_bundle_ids"]
            .as_array()
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        control::validate_bundle_policy(&window.app, &allowed)?;
        Ok(())
    }

    fn capture(&self, id: Window, max_dimension: u32) -> Result<DynamicImage> {
        self.conn
            .composite_redirect_window(id, Redirect::AUTOMATIC)?
            .check()?;
        let result = (|| -> Result<DynamicImage> {
            let pixmap = self.conn.generate_id()?;
            self.conn
                .composite_name_window_pixmap(id, pixmap)?
                .check()?;
            let result = self.read_pixmap(id, pixmap, max_dimension);
            let _ = self.conn.free_pixmap(pixmap)?.check();
            result
        })();
        let _ = self
            .conn
            .composite_unredirect_window(id, Redirect::AUTOMATIC)?
            .check();
        result
    }

    fn read_pixmap(&self, id: Window, pixmap: Pixmap, max_dimension: u32) -> Result<DynamicImage> {
        let geom = self.conn.get_geometry(pixmap)?.reply()?;
        let window = self.conn.get_geometry(id)?.reply()?;
        let border = if geom.width == window.width && geom.height == window.height {
            0
        } else if u32::from(geom.width)
            == u32::from(window.width) + 2 * u32::from(window.border_width)
            && u32::from(geom.height)
                == u32::from(window.height) + 2 * u32::from(window.border_width)
        {
            i16::try_from(window.border_width)?
        } else {
            return Err("X11 redirected pixels no longer match the window geometry".into());
        };
        let attr = self.conn.get_window_attributes(id)?.reply()?;
        let setup = self.conn.setup();
        let visual = setup.roots[self.screen]
            .allowed_depths
            .iter()
            .flat_map(|depth| depth.visuals.iter())
            .find(|visual| {
                visual.visual_id == attr.visual && visual.class == VisualClass::TRUE_COLOR
            })
            .ok_or("X11 target requires a TrueColor visual")?;
        let format = setup
            .pixmap_formats
            .iter()
            .find(|format| format.depth == geom.depth)
            .ok_or("Unsupported X11 pixel depth")?;
        let bytes_per_pixel = usize::from(format.bits_per_pixel / 8);
        if !matches!(bytes_per_pixel, 2..=4) || !matches!(format.scanline_pad, 8 | 16 | 32) {
            return Err("Unsupported X11 pixmap layout".into());
        }
        let width = usize::from(window.width);
        let height = usize::from(window.height);
        if width * height > 4096 * 4096 {
            return Err("X11 window exceeds the capture pixel limit".into());
        }
        let pad = usize::from(format.scanline_pad / 8);
        let stride = (width * bytes_per_pixel).div_ceil(pad) * pad;
        let reply = self
            .conn
            .get_image(
                ImageFormatX11::Z_PIXMAP,
                pixmap,
                border,
                border,
                window.width,
                window.height,
                u32::MAX,
            )?
            .reply()?;
        if reply.data.len() < stride * height {
            return Err("X11 pixmap data is incomplete".into());
        }
        let channels = [visual.red_mask, visual.green_mask, visual.blue_mask];
        if channels.contains(&0) {
            return Err("X11 visual has invalid channel masks".into());
        }
        let mut rgb = Vec::with_capacity(width * height * 3);
        for row in reply.data.chunks_exact(stride).take(height) {
            for pixel in row[..width * bytes_per_pixel].chunks_exact(bytes_per_pixel) {
                let mut bytes = [0; 4];
                let value = if setup.image_byte_order == ImageOrder::LSB_FIRST {
                    bytes[..bytes_per_pixel].copy_from_slice(pixel);
                    u32::from_le_bytes(bytes)
                } else {
                    bytes[4 - bytes_per_pixel..].copy_from_slice(pixel);
                    u32::from_be_bytes(bytes)
                };
                for mask in channels {
                    let shift = mask.trailing_zeros();
                    let component = u64::from((value & mask) >> shift);
                    rgb.push((component * 255 / u64::from(mask >> shift)) as u8);
                }
            }
        }
        let image = DynamicImage::ImageRgb8(
            RgbImage::from_raw(width as u32, height as u32, rgb).ok_or("Invalid X11 pixels")?,
        );
        Ok(if image.width().max(image.height()) > max_dimension {
            image.thumbnail(max_dimension, max_dimension)
        } else {
            image
        })
    }

    fn window_state(&mut self, method: &str, args: &Value) -> Result<Value> {
        let window = self.exact_window(
            args["pid"].as_u64().ok_or("pid required")?,
            args["window_id"].as_u64().ok_or("window_id required")?,
        )?;
        Self::policy(&window, args)?;
        let geometry = self.geometry(window.id)?;
        let mut output = json!({"ok":true,"pid":window.pid,"window_id":window.id,
            "window_title":self.title(window.id)?,"bundle_id":window.app,
            "bounds":{"x":geometry.x,"y":geometry.y,"width":geometry.width,"height":geometry.height},
            "elements":[],"valid_element_tokens":[],"total_elements":0});
        if method == "capture_window" || args["include_screenshot"] == true {
            let path = args["screenshot_out_file"]
                .as_str()
                .ok_or("Owned X11 capture path required")?;
            let dimension = args["max_image_dimension"]
                .as_u64()
                .unwrap_or(1920)
                .clamp(1, 4096) as u32;
            let image = self.capture(window.id, dimension)?;
            if self.geometry(window.id)? != geometry
                || self.exact_window(window.pid.into(), window.id.into())? != window
            {
                return Err("X11 target changed during capture".into());
            }
            let format = if args["image_format"] == "png" {
                ImageFormat::Png
            } else {
                ImageFormat::Jpeg
            };
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?;
            let mut writer = BufWriter::new(file);
            let saved = image
                .write_to(&mut writer, format)
                .map_err(std::io::Error::other)
                .and_then(|_| writer.flush());
            if let Err(error) = saved {
                let _ = std::fs::remove_file(path);
                return Err(error.into());
            }
            output["screenshot_file_path"] = json!(path);
            output["screenshot_width"] = json!(image.width());
            output["screenshot_height"] = json!(image.height());
            output["width"] = json!(image.width());
            output["height"] = json!(image.height());
        }
        if method == "get_window_state"
            && args["session"]
                .as_str()
                .is_some_and(|session| session.starts_with("control-"))
        {
            if let Some(target) = self
                .target
                .as_mut()
                .filter(|target| target.window == window)
            {
                target.observation = Some((
                    geometry,
                    output["screenshot_width"]
                        .as_u64()
                        .unwrap_or(u64::from(geometry.width)) as u32,
                    output["screenshot_height"]
                        .as_u64()
                        .unwrap_or(u64::from(geometry.height)) as u32,
                ));
            }
        }
        Ok(output)
    }

    fn windows(&self, pid: Option<u64>) -> Result<Value> {
        let mut rows = Vec::new();
        for id in self.clients()? {
            let Ok(window) = self.identity(id) else {
                continue;
            };
            if pid.is_some_and(|pid| pid != u64::from(window.pid)) {
                continue;
            }
            let Ok(attributes) = self.conn.get_window_attributes(id)?.reply() else {
                continue;
            };
            if attributes.map_state != MapState::VIEWABLE {
                continue;
            }
            let title = self.title(id).unwrap_or_default();
            rows.push(json!({"pid":window.pid,"window_id":window.id,"title":title,
                "name":title,"app_name":window.app,"bundle_id":window.app}));
        }
        if pid.is_some() {
            return Ok(json!({"ok":true,"windows":rows}));
        }
        let focus = self.conn.get_input_focus()?.reply()?.focus;
        let mut apps = Vec::<Value>::new();
        for row in rows {
            let frontmost = self
                .focused_in(row["window_id"].as_u64().unwrap_or(0) as Window, focus)
                .unwrap_or(false);
            if let Some(app) = apps.iter_mut().find(|app| app["pid"] == row["pid"]) {
                let windows = app["windows"]
                    .as_array_mut()
                    .expect("X11 app has a window list");
                if frontmost {
                    windows.insert(0, row);
                } else {
                    windows.push(row);
                }
                if frontmost {
                    app["frontmost"] = json!(true);
                }
            } else {
                let name = row["bundle_id"]
                    .as_str()
                    .unwrap_or("")
                    .trim_start_matches("linux.x11.");
                apps.push(
                    json!({"pid":row["pid"],"bundle_id":row["bundle_id"],"name":name,
                    "running":true,"frontmost":frontmost,"windows":[row]}),
                );
            }
        }
        Ok(json!({"ok":true,"apps":apps}))
    }
}

type ImageFormatX11 = x11rb::protocol::xproto::ImageFormat;

#[derive(Clone, Copy)]
enum PointerEvent {
    Move,
    Press(u8),
    Release(u8),
}

struct PointerStep {
    events: Vec<(PointerEvent, i16, i16, KeyButMask)>,
    points: Vec<Value>,
}

impl Session {
    fn pointer_step(&mut self, method: &str, args: &Value) -> Result<PointerStep> {
        if args["background_only"] != true || args["element_token"].is_string() {
            return Err(
                "Native X11 currently supports window-relative pointer input in background mode"
                    .into(),
            );
        }
        let pid = args["pid"].as_u64().ok_or("pid required")?;
        let id = args["window_id"].as_u64().ok_or("window_id required")?;
        let activity = self.target_activity(pid, id)?;
        if activity["active"] == true || activity["revision"] != args["activity_revision"] {
            return Err("The X11 target window is in use or changed; observe it again".into());
        }
        let target = self.target.as_ref().ok_or("X11 target is unavailable")?;
        Self::policy(&target.window, args)?;
        let (geometry, capture_width, capture_height) = target
            .observation
            .ok_or("Observe the X11 window before pointer input")?;
        if self.geometry(target.window.id)? != geometry {
            return Err("The X11 target geometry changed; observe it again".into());
        }
        let point = |value: &Value, x: &str, y: &str| -> Result<(i16, i16)> {
            let component = |key: &str, limit: u32, size: u16, origin: i16| -> Result<i16> {
                let value = value[key]
                    .as_f64()
                    .filter(|n| *n >= 0.0 && *n < f64::from(limit))
                    .ok_or("Pointer coordinate lies outside the observed X11 window")?;
                let local = (value * f64::from(size) / f64::from(limit)).floor();
                Ok(i16::try_from(i32::from(origin) + local as i32)?)
            };
            Ok((
                component(x, capture_width, geometry.width, geometry.x)?,
                component(y, capture_height, geometry.height, geometry.y)?,
            ))
        };
        let mut events = Vec::new();
        let mut points = Vec::new();
        let mut motion = |(x, y), state, events: &mut Vec<_>| {
            points.push(json!({"x":x,"y":y}));
            events.push((PointerEvent::Move, x, y, state));
        };
        let no_buttons = KeyButMask::default();
        match method {
            "move" => motion(point(args, "x", "y")?, no_buttons, &mut events),
            "click" | "scroll" => {
                let (button, count) = if method == "click" {
                    let button = match args["button"].as_str().unwrap_or("left") {
                        "left" => 1,
                        "middle" => 2,
                        "right" => 3,
                        _ => return Err("Unsupported X11 pointer button".into()),
                    };
                    (button, args["count"].as_u64().unwrap_or(1).clamp(1, 3))
                } else {
                    let button = match args["direction"].as_str() {
                        Some("up") => 4,
                        Some("down") => 5,
                        Some("left") => 6,
                        Some("right") => 7,
                        _ => return Err("Unsupported X11 scroll direction".into()),
                    };
                    (button, args["amount"].as_u64().unwrap_or(1).clamp(1, 12))
                };
                let (x, y) = point(args, "x", "y")?;
                motion((x, y), no_buttons, &mut events);
                let held = KeyButMask::from(if button <= 5 { 1u16 << (7 + button) } else { 0 });
                for _ in 0..count {
                    events.push((PointerEvent::Press(button), x, y, no_buttons));
                    events.push((PointerEvent::Release(button), x, y, held));
                }
            }
            "drag" => {
                let path = if let Some(path) = args["path"].as_array() {
                    path.iter()
                        .map(|entry| point(entry, "x", "y"))
                        .collect::<Result<Vec<_>>>()?
                } else {
                    vec![
                        point(args, "from_x", "from_y")?,
                        point(args, "to_x", "to_y")?,
                    ]
                };
                if !(2..=64).contains(&path.len()) {
                    return Err("X11 drag requires 2 to 64 points".into());
                }
                let (x, y) = path[0];
                motion((x, y), no_buttons, &mut events);
                events.push((PointerEvent::Press(1), x, y, no_buttons));
                for point in path.iter().copied().skip(1) {
                    motion(point, KeyButMask::BUTTON1, &mut events);
                }
                let (x, y) = path[path.len() - 1];
                events.push((PointerEvent::Release(1), x, y, KeyButMask::BUTTON1));
            }
            _ => return Err(format!("X11 background action {method} is unavailable").into()),
        }
        Ok(PointerStep { events, points })
    }

    fn receiver(
        &self,
        target: Window,
        x: i16,
        y: i16,
        mask: EventMask,
    ) -> Result<Option<(Window, i16, i16)>> {
        let mut id = target;
        let mut receiver = None;
        for _ in 0..TREE_LIMIT {
            let location = self
                .conn
                .translate_coordinates(self.root(), id, x, y)?
                .reply()?;
            let attributes = self.conn.get_window_attributes(id)?.reply()?;
            if u32::from(attributes.all_event_masks & mask) != 0 {
                receiver = Some((id, location.dst_x, location.dst_y));
            }
            if location.child == NONE {
                return Ok(receiver);
            }
            id = location.child;
        }
        Err("X11 event target exceeds the supported window depth".into())
    }

    fn send_pointer(&self, target: Window, step: PointerStep) -> Result<Value> {
        if let Some((_, x, y, _)) = step
            .events
            .iter()
            .find(|(kind, _, _, _)| matches!(kind, PointerEvent::Press(_)))
        {
            match self.receiver(target, *x, *y, EventMask::BUTTON_PRESS) {
                Ok(Some(_)) => {}
                Ok(None) => return Ok(refused("The X11 window has no listener for button input")),
                Err(error) => return Ok(refused(&error.to_string())),
            }
        }
        let mut sent = false;
        let mut release: Option<ButtonReleaseEvent> = None;
        let result = (|| -> Result<()> {
            for (kind, x, y, state) in step.events {
                let mask = match kind {
                    PointerEvent::Move if state == KeyButMask::BUTTON1 => {
                        EventMask::POINTER_MOTION
                            | EventMask::BUTTON_MOTION
                            | EventMask::BUTTON1_MOTION
                    }
                    PointerEvent::Move => EventMask::POINTER_MOTION,
                    PointerEvent::Press(_) => EventMask::BUTTON_PRESS,
                    PointerEvent::Release(_) => EventMask::BUTTON_RELEASE,
                };
                let receiver = if let Some(cleanup) = release.as_ref() {
                    let location = self
                        .conn
                        .translate_coordinates(self.root(), cleanup.event, x, y)?
                        .reply()?;
                    Some((cleanup.event, location.dst_x, location.dst_y))
                } else {
                    self.receiver(target, x, y, mask)?
                };
                let Some((window, event_x, event_y)) = receiver else {
                    continue;
                };
                match kind {
                    PointerEvent::Move => {
                        self.conn
                            .send_event(
                                false,
                                window,
                                mask,
                                MotionNotifyEvent {
                                    response_type: MOTION_NOTIFY_EVENT,
                                    detail: Motion::NORMAL,
                                    sequence: 0,
                                    time: CURRENT_TIME,
                                    root: self.root(),
                                    event: window,
                                    child: NONE,
                                    root_x: x,
                                    root_y: y,
                                    event_x,
                                    event_y,
                                    state,
                                    same_screen: true,
                                },
                            )?
                            .check()?;
                    }
                    PointerEvent::Press(button) | PointerEvent::Release(button) => {
                        let press = matches!(kind, PointerEvent::Press(_));
                        let event = ButtonPressEvent {
                            response_type: if press {
                                BUTTON_PRESS_EVENT
                            } else {
                                BUTTON_RELEASE_EVENT
                            },
                            detail: button,
                            sequence: 0,
                            time: CURRENT_TIME,
                            root: self.root(),
                            event: window,
                            child: NONE,
                            root_x: x,
                            root_y: y,
                            event_x,
                            event_y,
                            state,
                            same_screen: true,
                        };
                        self.conn.send_event(false, window, mask, event)?.check()?;
                        release = press.then_some(ButtonReleaseEvent {
                            response_type: BUTTON_RELEASE_EVENT,
                            state: KeyButMask::from(if button <= 5 {
                                1u16 << (7 + button)
                            } else {
                                0
                            }),
                            ..event
                        });
                    }
                }
                sent = true;
            }
            Ok(())
        })();
        if let Some(event) = release {
            let _ = self
                .conn
                .send_event(false, event.event, EventMask::BUTTON_RELEASE, event)
                .map(|cookie| cookie.check());
        }
        result?;
        Ok(if sent {
            json!({"ok":true,"pointer_points":step.points})
        } else {
            refused("The X11 window has no listener for the requested pointer action")
        })
    }

    fn execute(&mut self, method: &str, args: &Value) -> Result<Value> {
        let steps = if method == "execute_batch" {
            args["steps"]
                .as_array()
                .ok_or("X11 batch requires steps")?
                .iter()
                .map(|step| {
                    Ok((
                        step["method"]
                            .as_str()
                            .ok_or("X11 step requires a method")?,
                        &step["args"],
                    ))
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            vec![(method, args)]
        };
        let mut plans = Vec::with_capacity(steps.len());
        for (method, args) in steps {
            match self.pointer_step(method, args) {
                Ok(plan) => plans.push((method, args, plan)),
                Err(error) => return Ok(refused(&error.to_string())),
            }
        }
        let mut results = Vec::new();
        for (method, args, plan) in plans {
            // An earlier step can cause a window transition. Re-check target
            // identity and activity immediately before each subsequent step.
            if !results.is_empty() && self.pointer_step(method, args).is_err() {
                return Ok(json!({"ok":false,"steps":results}));
            }
            let result = self.send_pointer(
                args["window_id"].as_u64().ok_or("X11 window required")? as u32,
                plan,
            );
            if let Some(ms) = args["settle_ms"]
                .as_u64()
                .filter(|_| result.as_ref().is_ok_and(|reply| reply["ok"] == true))
            {
                std::thread::sleep(Duration::from_millis(ms.min(2000)));
            }
            let result = match result {
                Ok(result) => result,
                Err(_) if !results.is_empty() => return Ok(json!({"ok":false,"steps":results})),
                Err(error) => return Err(error),
            };
            if result["ok"] != true && results.is_empty() {
                return Ok(result);
            }
            let ok = result["ok"] == true;
            results.push(json!({"method":method,"ok":ok,"result":result}));
            if !ok {
                return Ok(json!({"ok":false,"steps":results}));
            }
        }
        if method == "execute_batch" {
            Ok(json!({"ok":true,"steps":results}))
        } else {
            Ok(results.pop().ok_or("X11 action was empty")?["result"].take())
        }
    }
}

fn refused(message: &str) -> Value {
    json!({"ok":false,"execution_phase":"not_dispatched","error":{"message":message}})
}

impl DesktopBackend for X11Backend {
    fn desktop_id(&self) -> Option<&str> {
        Some(&self.desktop_id)
    }

    fn supports_background_pointer(&self) -> bool {
        self.session.is_ok()
    }

    fn input_activity(&mut self) -> std::result::Result<Option<Value>, String> {
        match self.session.as_mut() {
            Ok(session) => session
                .activity(false)
                .map(Some)
                .map_err(|error| error.to_string()),
            Err(reason) => Ok(Some(
                json!({"available":false,"active":false,"unavailable_reason":"x11_unavailable","error":reason}),
            )),
        }
    }

    fn background_activity(&mut self, pid: u64, window: u64) -> std::result::Result<Value, String> {
        let session = self.session.as_mut().map_err(|error| error.to_owned())?;
        session
            .target_activity(pid, window)
            .map_err(|error| error.to_string())
    }

    fn clear_background_activity(&mut self) {
        if let Ok(session) = self.session.as_mut() {
            session.clear_target();
        }
    }

    fn call(&mut self, method: &str, args: Value) -> std::result::Result<Value, String> {
        if method == "check_permissions" {
            let available = self.session.is_ok();
            return Ok(
                json!({"ok":true,"accessibility":false,"screen_recording":available,"input_monitoring":available,
                "error":self.session.as_ref().err()}),
            );
        }
        let session = self.session.as_mut().map_err(|error| error.to_owned())?;
        let result = match method {
            "list_apps" => session.windows(None),
            "list_windows" => session.windows(args["pid"].as_u64()),
            "get_window_state" | "capture_window" => session.window_state(method, &args),
            "execute_batch" | "click" | "move" | "drag" | "scroll" => {
                session.execute(method, &args)
            }
            "start_preview_stream" | "poll_preview_frame" => {
                Err("X11 uses polled window previews".into())
            }
            "stop_preview_stream" => Ok(json!({"ok":true,"streaming":false})),
            _ => Ok(refused(&format!(
                "Native X11 operation {method} is unavailable"
            ))),
        };
        result.map_err(|error| error.to_string())
    }
}
