//! Native X11 window control. Input is delivered to a verified window subtree.
use crate::{control, DesktopBackend};
use base64::Engine as _;
use image::{DynamicImage, ImageFormat, RgbImage};
use serde_json::{json, Value};
use std::{
    collections::hash_map::DefaultHasher,
    fs::OpenOptions,
    hash::{Hash, Hasher},
    io::{BufWriter, Cursor, Write},
    os::unix::fs::OpenOptionsExt,
    process::{Command, Stdio},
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
    display_name: String,
    atoms: Atoms,
    revision: u64,
    cancel_generation: u64,
    recent: Option<Instant>,
    suppress_input_until: Option<Instant>,
    coverage: u64,
    target: Option<Target>,
    live_seq: u64,
    last_live_hash: u64,
    live_target: Option<(u64, u64)>,
    preview_seq: u64,
    preview_target: Option<(u64, u64)>,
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
            display_name: display.to_owned(),
            atoms,
            revision: 0,
            cancel_generation: 1,
            recent: None,
            suppress_input_until: None,
            coverage: 0,
            target: None,
            live_seq: 0,
            last_live_hash: 0,
            live_target: None,
            preview_seq: 0,
            preview_target: None,
        })
    }

    fn root(&self) -> Window {
        self.conn.setup().roots[self.screen].root
    }

    fn property(&self, window: Window, property: impl Into<Atom>, kind: impl Into<Atom>, length: u32) -> Result<GetPropertyReply> {
        Ok(self.conn.get_property(false, window, property, kind, 0, length)?.reply()?)
    }

    fn clients(&self) -> Result<Vec<Window>> {
        let reply = self.property(self.root(), self.atoms.clients, AtomEnum::WINDOW, 4096)?;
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
        let pid = self.property(id, self.atoms.pid, AtomEnum::CARDINAL, 1)?
            .value32()
            .and_then(|mut pids| pids.next())
            .filter(|pid| *pid > 0 && *pid <= i32::MAX as u32)
            .ok_or("X11 window does not publish a usable process ID")?;
        let property = self.property(id, AtomEnum::WM_CLASS, AtomEnum::STRING, 64)?;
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
        let title = self.property(id, self.atoms.name, self.atoms.utf8, 256)?;
        let title = if title.value.is_empty() {
            self.property(id, AtomEnum::WM_NAME, AtomEnum::STRING, 256)?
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
            let transient = self.property(focus, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW, 1)?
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
        let suppressed = self.suppress_input_until.is_some_and(|until| Instant::now() < until);
        if raw > 0 && !suppressed {
            if self.recent.is_none_or(|at| at.elapsed() >= RECENT_INPUT) {
                self.cancel_generation = crate::input_generation(true);
            }
            self.revision += raw;
            self.recent = Some(Instant::now());
        } else {
            self.cancel_generation = crate::input_generation(false);
        }
        if !scoped {
            let pointer = self.conn.query_pointer(self.root())?.reply()?;
            let buttons = !suppressed && (u16::from(pointer.mask) & 0x1f00 != 0);
            let keys = !suppressed
                && self
                    .conn
                    .query_keymap()?
                    .reply()?
                    .keys
                    .iter()
                    .any(|&byte| byte != 0);
            return Ok(
                json!({"available":true,"active":buttons || keys || self.recent.is_some_and(|at| at.elapsed() < RECENT_INPUT),
                "revision":self.revision.to_string(),"cancel_generation":self.cancel_generation}),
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
        self.decode_drawable(pixmap, attr.visual, geom.depth, border, border, window.width, window.height, max_dimension)
    }

    fn decode_drawable(
        &self, drawable: u32, visual_id: u32, depth: u8, x: i16, y: i16, w16: u16, h16: u16, max_dim: u32,
    ) -> Result<DynamicImage> {
        let setup = self.conn.setup();
        let visual = setup.roots[self.screen].allowed_depths.iter().flat_map(|d| d.visuals.iter())
            .find(|v| v.visual_id == visual_id && v.class == VisualClass::TRUE_COLOR)
            .ok_or("X11 target requires a TrueColor visual")?;
        let fmt = setup.pixmap_formats.iter().find(|f| f.depth == depth).ok_or("Unsupported X11 pixel depth")?;
        let bpp = usize::from(fmt.bits_per_pixel / 8);
        let (width, height) = (usize::from(w16), usize::from(h16));
        if !matches!(bpp, 2..=4) || !matches!(fmt.scanline_pad, 8 | 16 | 32) || width == 0 || height == 0 || width * height > 4096 * 4096 {
            return Err("Unsupported X11 pixmap layout or size".into());
        }
        let pad = usize::from(fmt.scanline_pad / 8);
        let stride = (width * bpp).div_ceil(pad) * pad;
        let reply = self.conn.get_image(ImageFormatX11::Z_PIXMAP, drawable, x, y, w16, h16, u32::MAX)?.reply()?;
        if reply.data.len() < stride * height { return Err("X11 pixmap data is incomplete".into()); }
        let ch = [visual.red_mask, visual.green_mask, visual.blue_mask];
        if ch.contains(&0) { return Err("X11 visual has invalid channel masks".into()); }
        let mut rgb = Vec::with_capacity(width * height * 3);
        // Zero-division fast path for standard 32bpp LSB TrueColor Xorg/Xvfb displays.
        if bpp == 4 && setup.image_byte_order == ImageOrder::LSB_FIRST && ch == [0xff0000, 0x00ff00, 0x0000ff] {
            for row in reply.data.chunks_exact(stride).take(height) {
                for px in row[..width * 4].chunks_exact(4) { rgb.extend_from_slice(&[px[2], px[1], px[0]]); }
            }
        } else {
            for row in reply.data.chunks_exact(stride).take(height) {
                for px in row[..width * bpp].chunks_exact(bpp) {
                    let mut b = [0; 4];
                    let v = if setup.image_byte_order == ImageOrder::LSB_FIRST { b[..bpp].copy_from_slice(px); u32::from_le_bytes(b) }
                    else { b[4 - bpp..].copy_from_slice(px); u32::from_be_bytes(b) };
                    for m in ch { let sh = m.trailing_zeros(); rgb.push((u64::from((v & m) >> sh) * 255 / u64::from(m >> sh)) as u8); }
                }
            }
        }
        let img = DynamicImage::ImageRgb8(RgbImage::from_raw(width as u32, height as u32, rgb).ok_or("Invalid X11 pixels")?);
        Ok(if img.width().max(img.height()) > max_dim { img.thumbnail(max_dim, max_dim) } else { img })
    }

    fn root_size(&self) -> (u16, u16) {
        let s = &self.conn.setup().roots[self.screen];
        (s.width_in_pixels, s.height_in_pixels)
    }

    fn root_layout(&self) -> Value {
        let (w, h) = self.root_size();
        json!([{"display_id": 1, "main": true, "frame": {"x": 0, "y": 0, "width": w, "height": h}, "scale": 1.0}])
    }

    fn capture_target(&self, target: Option<(u64, u64)>, max_dim: u32) -> Result<(DynamicImage, Value)> {
        if let Some((pid, wid)) = target {
            if let Ok(win) = self.exact_window(pid, wid) {
                let g = self.geometry(win.id)?;
                return Ok((self.capture(win.id, max_dim)?, json!({"x": g.x, "y": g.y, "width": g.width, "height": g.height})));
            }
        }
        let s = &self.conn.setup().roots[self.screen];
        let img = self.decode_drawable(s.root, s.root_visual, s.root_depth, 0, 0, s.width_in_pixels, s.height_in_pixels, max_dim)?;
        Ok((img, json!({"x": 0, "y": 0, "width": s.width_in_pixels, "height": s.height_in_pixels})))
    }

    fn encode_jpeg(image: &DynamicImage) -> Result<Vec<u8>> {
        let mut buf = Cursor::new(Vec::new());
        image.write_to(&mut buf, ImageFormat::Jpeg).map_err(std::io::Error::other)?;
        Ok(buf.into_inner())
    }

    fn display(&self, args: &Value) -> Result<Value> {
        let (rw, rh) = self.root_size();
        let (image, _) = self.capture_target(None, 1920)?;
        let mut out = json!({"ok":true,"display_id":1,"width":rw,"height":rh,"screenshot_width":image.width(),"screenshot_height":image.height(),"layout":self.root_layout()});
        if let Some(path) = args["screenshot_out_file"].as_str().filter(|p| !p.is_empty()) {
            let fmt = if path.ends_with(".png") { ImageFormat::Png } else { ImageFormat::Jpeg };
            let mut w = BufWriter::new(OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?);
            image.write_to(&mut w, fmt).map_err(std::io::Error::other).and_then(|_| w.flush())?;
            out["screenshot_file_path"] = json!(path);
        }
        Ok(out)
    }

    fn live_start(&mut self, args: &Value) -> Result<Value> {
        self.live_seq = 0; self.last_live_hash = 0;
        self.live_target = args["pid"].as_u64().zip(args["window_id"].as_u64());
        Ok(json!({"ok": true, "layout": self.root_layout()}))
    }

    fn live_frame(&mut self, args: &Value) -> Result<Value> {
        let (image, bounds) = self.capture_target(self.live_target, 1280)?;
        let bytes = Self::encode_jpeg(&image)?;
        let mut h = DefaultHasher::new(); bytes.hash(&mut h); let hash = h.finish();
        let changed = args["fresh"] == true || self.live_seq == 0 || hash != self.last_live_hash;
        if !changed && self.live_seq <= args["after_seq"].as_u64().unwrap_or(0) {
            return Ok(json!({"ok": true, "streaming": true, "seq": self.live_seq, "changed": false}));
        }
        self.live_seq += 1; self.last_live_hash = hash;
        Ok(json!({"ok":true,"streaming":true,"seq":self.live_seq,"changed":true,"width":image.width(),"height":image.height(),"bounds":bounds,"mime":"image/jpeg","data_base64":base64::engine::general_purpose::STANDARD.encode(&bytes)}))
    }

    fn poll_preview_frame(&mut self, args: &Value) -> Result<Value> {
        let (image, _) = self.capture_target(self.preview_target, 1440)?;
        let bytes = Self::encode_jpeg(&image)?;
        self.preview_seq += 1;
        let has = self.preview_seq > args["after_seq"].as_u64().unwrap_or(0);
        let (pid, wid) = self.preview_target.unwrap_or((1, 1));
        Ok(json!({"ok":true,"streaming":self.preview_target.is_some(),"pid":pid,"window_id":wid,"codec":"jpeg","seq":self.preview_seq,"has_frame":has,"width":image.width(),"height":image.height(),"mime":"image/jpeg","data_base64":if has { base64::engine::general_purpose::STANDARD.encode(&bytes) } else { String::new() }}))
    }

    fn run_xdotool(&mut self, args: &[&str]) -> Result<()> {
        self.suppress_input_until = Some(Instant::now() + Duration::from_millis(300));
        let out = Command::new("xdotool").env("DISPLAY", &self.display_name).args(args).output()?;
        for _ in 0..512 { if self.conn.poll_for_event()?.is_none() { break; } }
        if !out.status.success() { return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned().into()); }
        Ok(())
    }

    fn execute_foreground_step(&mut self, method: &str, args: &Value) -> Result<Value> {
        let (rw, rh) = self.root_size();
        match method {
            "sleep" => {
                let ms = args["ms"].as_u64().or_else(|| args["duration_ms"].as_u64()).unwrap_or(200).min(5000);
                std::thread::sleep(Duration::from_millis(ms));
                return Ok(json!({"ok": true, "method": "sleep", "ms": ms}));
            }
            "focus_window" => {
                let wid = args["window_id"].as_u64().ok_or("window_id required")?;
                self.run_xdotool(&["windowactivate", "--sync", &wid.to_string()])?;
                return Ok(json!({"ok": true, "method": "focus_window", "window_id": wid}));
            }
            "launch_app" => {
                let raw = args["bundle_id"].as_str().or_else(|| args["name"].as_str()).or_else(|| args["app"].as_str()).unwrap_or("").trim();
                let app = raw.strip_prefix("linux.x11.").unwrap_or(raw);
                if app.is_empty() || app.len() > 80 || !app.as_bytes()[0].is_ascii_alphabetic() || !app.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
                    return Ok(refused("Invalid Linux application command name"));
                }
                Command::new(app).env("DISPLAY", &self.display_name).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
                std::thread::sleep(Duration::from_millis(250));
                return Ok(json!({"ok": true, "launched": true, "app": app}));
            }
            _ => {}
        }
        let mut res = args.clone();
        if let Some((wid, g)) = args["window_id"].as_u64().and_then(|w| self.geometry(w as Window).ok().map(|g| (w, g))) {
            let shift = |v: &mut Value, kx: &str, ky: &str| {
                if let (Some(x), Some(y)) = (v[kx].as_f64(), v[ky].as_f64()) {
                    v[kx] = json!((f64::from(g.x) + x).clamp(0.0, f64::from(rw.saturating_sub(1))));
                    v[ky] = json!((f64::from(g.y) + y).clamp(0.0, f64::from(rh.saturating_sub(1))));
                }
            };
            for (kx, ky) in [("x", "y"), ("from_x", "from_y"), ("to_x", "to_y")] { shift(&mut res, kx, ky); }
            for pt in res.get_mut("path").and_then(Value::as_array_mut).into_iter().flatten() { shift(pt, "x", "y"); }
            if matches!(method, "type_text" | "press_key" | "paste" | "key_down" | "key_up") {
                let _ = self.run_xdotool(&["windowactivate", &wid.to_string()]);
            }
        }
        if method == "paste" {
            let text = res["text"].as_str().ok_or("paste requires text")?;
            let mut ch = Command::new("xclip").env("DISPLAY", &self.display_name).args(["-selection", "clipboard"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
            if let Some(mut s) = ch.stdin.take() { s.write_all(text.as_bytes())?; }
            let _ = ch.wait();
            self.run_xdotool(&["key", "--clearmodifiers", "ctrl+v"])?;
            return Ok(json!({"ok": true, "method": "paste"}));
        }
        if method == "press_key" {
            if let Some(joined) = res["keys"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("+")).filter(|s| !s.is_empty()) {
                res["key"] = json!(joined);
            }
        }
        let words = super::linux::xdotool_args_for_action(method, &res, u32::from(rw), u32::from(rh))?;
        self.run_xdotool(&words.iter().map(String::as_str).collect::<Vec<_>>())?;
        Ok(json!({"ok": true, "method": method}))
    }

    fn execute_foreground(&mut self, method: &str, args: &Value) -> Result<Value> {
        if method != "execute_batch" { return self.execute_foreground_step(method, args); }
        let mut results = Vec::new();
        for step in args["steps"].as_array().ok_or("X11 batch requires steps")? {
            let m = step["method"].as_str().ok_or("X11 step requires a method")?;
            let mut a = step["args"].clone();
            if a.get("window_id").is_none() && args.get("window_id").is_some() { a["window_id"] = args["window_id"].clone(); }
            let r = self.execute_foreground_step(m, &a)?;
            let ok = r["ok"] == true;
            results.push(json!({"method": m, "ok": ok, "result": r}));
            if !ok { return Ok(json!({"ok": false, "steps": results})); }
            if let Some(ms) = a["settle_ms"].as_u64() { std::thread::sleep(Duration::from_millis(ms.min(2000))); }
        }
        Ok(json!({"ok": true, "steps": results}))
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
            let bounds = self.geometry(id).ok().map(|g| json!({"x": g.x, "y": g.y, "width": g.width, "height": g.height}));
            rows.push(json!({"pid":window.pid,"window_id":window.id,"title":title,
                "name":title,"app_name":window.app,"bundle_id":window.app,
                "is_on_screen":true,"bounds":bounds}));
        }
        if pid.is_some() {
            return Ok(json!({"ok":true,"windows":rows}));
        }
        let focus = self.conn.get_input_focus()?.reply()?.focus;
        let apps = super::group_window_apps(rows, |row| {
            let name = row["bundle_id"].as_str().unwrap_or("").trim_start_matches("linux.x11.");
            json!({"pid":row["pid"],"bundle_id":row["bundle_id"],"name":name,"running":true,"frontmost":false})
        }, |row| self.focused_in(row["window_id"].as_u64().unwrap_or(0) as Window, focus).unwrap_or(false));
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
                let value = super::coordinate(&value[key], f64::from(limit))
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
                    let button = super::pointer_button(args, false).ok_or("Unsupported X11 pointer button")?;
                    (button, args["count"].as_u64().unwrap_or(1).clamp(1, 3))
                } else {
                    let button = super::pointer_button(args, true).ok_or("Unsupported X11 scroll direction")?;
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
                json!({"ok":true,"accessibility":available,"screen_recording":available,"input_monitoring":available,
                "error":self.session.as_ref().err()}),
            );
        }
        let session = self.session.as_mut().map_err(|error| error.to_owned())?;
        let is_background = if method == "execute_batch" {
            args["steps"].as_array().is_some_and(|s| s.iter().all(|step| step["args"]["background_only"] == true))
        } else {
            args["background_only"] == true
        };
        let result = match method {
            "list_apps" => session.windows(None),
            "list_windows" => session.windows(args["pid"].as_u64()),
            "display" => session.display(&args),
            "get_window_state" | "capture_window" => session.window_state(method, &args),
            "execute_batch" | "click" | "move" | "drag" | "scroll" if is_background => {
                session.execute(method, &args)
            }
            "execute_batch" | "click" | "move" | "drag" | "scroll" | "type_text" | "press_key"
            | "paste" | "key_down" | "key_up" | "sleep" | "focus_window" | "launch_app" => {
                session.execute_foreground(method, &args)
            }
            "live_start" => session.live_start(&args),
            "live_frame" => session.live_frame(&args),
            "live_audio" => Ok(json!({"ok": true, "pcm_base64": ""})),
            "live_steer" => {
                let g = args["cancel_generation"].as_u64().unwrap_or_else(|| crate::input_generation(false));
                session.cancel_generation = g;
                Ok(json!({"ok": true, "cancel_generation": g}))
            }
            "live_typing" => Ok(json!({"ok": true})),
            "live_stop" => { session.live_target = None; Ok(json!({"ok": true})) }
            "start_preview_stream" => {
                let p = args["pid"].as_u64().unwrap_or(1);
                let w = args["window_id"].as_u64().unwrap_or(1);
                session.preview_target = Some((p, w));
                Ok(json!({"ok": true, "streaming": true, "pid": p, "window_id": w, "codec": "jpeg", "seq": session.preview_seq}))
            }
            "poll_preview_frame" => session.poll_preview_frame(&args),
            "stop_preview_stream" => {
                session.preview_target = None;
                Ok(json!({"ok": true, "streaming": false}))
            }
            _ => Ok(refused(&format!(
                "Native X11 operation {method} is unavailable"
            ))),
        };
        result.map_err(|error| error.to_string())
    }
}
