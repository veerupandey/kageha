//! Cross-OS desktop automation backends implementing [`crate::DesktopBackend`].
pub mod linux;
pub mod windows;
#[cfg(target_os = "linux")]
mod x11;

use crate::DesktopBackend;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformKind {
    MacOS,
    LinuxX11,
    LinuxWayland,
    Windows,
}

impl PlatformKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MacOS => "macos",
            Self::LinuxX11 => "linux-x11",
            Self::LinuxWayland => "linux-wayland",
            Self::Windows => "windows",
        }
    }
}

/// Detect the active desktop platform at runtime.
pub fn current_platform() -> PlatformKind {
    if cfg!(target_os = "macos") {
        PlatformKind::MacOS
    } else if cfg!(target_os = "windows") {
        PlatformKind::Windows
    } else if linux::is_wayland_session() {
        PlatformKind::LinuxWayland
    } else {
        PlatformKind::LinuxX11
    }
}

/// Report OS automation, media, audio, and virtual display capabilities uniformly.
pub fn host_capabilities() -> Value {
    match current_platform() {
        PlatformKind::MacOS => json!({
            "platform": "macos",
            "accessibility_api": "AXUIElement",
            "input_api": "CGEvent",
            "capture_api": "ScreenCaptureKit",
            "media_stream": ["h264-videotoolbox", "jpeg-sse"],
            "audio_capture": cfg!(all(target_os = "macos", feature = "native-macos")),
            "virtual_display": cfg!(feature = "virtual-display"),
            "native_enabled": cfg!(all(target_os = "macos", feature = "native-macos")),
        }),
        PlatformKind::LinuxX11 | PlatformKind::LinuxWayland => linux::linux_host_capabilities(),
        PlatformKind::Windows => windows::windows_host_capabilities(),
    }
}

/// Instantiate the default [`DesktopBackend`] for the host operating system.
pub fn default_backend() -> Box<dyn DesktopBackend> {
    #[cfg(all(target_os = "macos", feature = "native-macos"))]
    {
        Box::new(crate::NativeBackend::default())
    }
    #[cfg(all(target_os = "linux", not(all(target_os = "macos", feature = "native-macos"))))]
    {
        if std::env::var("KAGEHA_COMPUTER_NATIVE_X11").as_deref() == Ok("1") {
            Box::new(x11::X11Backend::local())
        } else {
            Box::new(linux::LinuxBackend::local())
        }
    }
    #[cfg(all(target_os = "windows", not(all(target_os = "macos", feature = "native-macos"))))]
    {
        Box::new(windows::WindowsBackend::local())
    }
    #[cfg(not(any(
        all(target_os = "macos", feature = "native-macos"),
        target_os = "linux",
        target_os = "windows"
    )))]
    {
        Box::new(linux::LinuxBackend::local())
    }
}

// Keep transport-specific errors at callers; the numeric and pointer contracts are shared.
pub(crate) fn coordinate(value: &Value, limit: f64) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite() && *n >= 0.0 && *n < limit)
}

pub(crate) fn pointer_button(args: &Value, scroll: bool) -> Option<u8> {
    if scroll {
        match args["direction"].as_str()? {
            "up" => Some(4), "down" => Some(5), "left" => Some(6), "right" => Some(7), _ => None,
        }
    } else {
        match args["button"].as_str().unwrap_or("left") {
            "left" => Some(1), "middle" => Some(2), "right" => Some(3), _ => None,
        }
    }
}

fn group_window_apps(
    windows: Vec<Value>, describe: impl Fn(&Value) -> Value, frontmost: impl Fn(&Value) -> bool,
) -> Vec<Value> {
    let mut apps = Vec::<Value>::new();
    for window in windows {
        let front = frontmost(&window);
        let index = apps.iter().position(|app| app["pid"] == window["pid"]).unwrap_or_else(|| {
            let mut app = describe(&window);
            app["windows"] = json!([]);
            apps.push(app);
            apps.len() - 1
        });
        let app = &mut apps[index];
        if front { app["frontmost"] = json!(true); }
        let windows = app["windows"].as_array_mut().expect("app has a window list");
        if front { windows.insert(0, window); } else { windows.push(window); }
    }
    apps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_pointer_parsing_preserves_bounds_and_x11_button_numbers() {
        for value in [json!(-1), json!(100), Value::Null, json!("1")] {
            assert_eq!(coordinate(&value, 100.0), None);
        }
        assert_eq!(coordinate(&json!(99.5), 100.0), Some(99.5));
        assert_eq!(pointer_button(&json!({}), false), Some(1));
        for (name, number) in [("left", 1), ("middle", 2), ("right", 3)] {
            assert_eq!(pointer_button(&json!({"button":name}), false), Some(number));
        }
        for (name, number) in [("up", 4), ("down", 5), ("left", 6), ("right", 7)] {
            assert_eq!(pointer_button(&json!({"direction":name}), true), Some(number));
        }
        assert_eq!(pointer_button(&json!({"button":"invalid"}), false), None);
        assert_eq!(pointer_button(&json!({}), true), None);
    }

    #[test]
    fn app_grouping_keeps_first_seen_apps_and_frontmost_window_order() {
        let rows = vec![json!({"pid":2,"window_id":1}), json!({"pid":1,"window_id":2}),
            json!({"pid":2,"window_id":3}), json!({"pid":2,"window_id":4})];
        let apps = group_window_apps(rows, |row| json!({"pid":row["pid"],"frontmost":false}),
            |row| row["window_id"] == 3);
        assert_eq!(apps[0]["pid"], 2);
        assert_eq!(apps[1]["pid"], 1);
        assert_eq!(apps[0]["frontmost"], true);
        assert_eq!(apps[0]["windows"], json!([{"pid":2,"window_id":3},{"pid":2,"window_id":1},{"pid":2,"window_id":4}]));
        assert_eq!(apps[1]["frontmost"], false);
    }
}
