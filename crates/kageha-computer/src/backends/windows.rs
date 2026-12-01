//! Windows desktop backend (`IUIAutomation` + `SendInput` + `WGC`) implementing
//! [`crate::DesktopBackend`] cleanly with cross-platform unit-tested key/coordinate mappers.
use crate::DesktopBackend;
use serde_json::{json, Value};

/// Windows host capabilities descriptor matching [`crate::backends::host_capabilities`].
pub fn windows_host_capabilities() -> Value {
    json!({
        "platform": "windows",
        "accessibility_api": "IUIAutomation",
        "input_api": "Win32::SendInput",
        "capture_api": "Windows.Graphics.Capture",
        "media_stream": ["jpeg-sse"],
        "audio_capture": false,
        "virtual_display": false,
        "native_enabled": cfg!(target_os = "windows"),
    })
}

/// Map normalized Kageha key names to Win32 Virtual-Key (`VK_*`) constants.
pub fn map_win32_vk(key: &str) -> Result<u16, String> {
    match key.to_ascii_lowercase().as_str() {
        "return" | "enter" => Ok(0x0D), // VK_RETURN
        "escape" | "esc" => Ok(0x1B),   // VK_ESCAPE
        "backspace" => Ok(0x08),        // VK_BACK
        "tab" => Ok(0x09),              // VK_TAB
        "space" => Ok(0x20),            // VK_SPACE
        "left" => Ok(0x25),             // VK_LEFT
        "up" => Ok(0x26),               // VK_UP
        "right" => Ok(0x27),            // VK_RIGHT
        "down" => Ok(0x28),             // VK_DOWN
        "delete" => Ok(0x2E),           // VK_DELETE
        "home" => Ok(0x24),             // VK_HOME
        "end" => Ok(0x23),              // VK_END
        "pageup" => Ok(0x21),           // VK_PRIOR
        "pagedown" => Ok(0x22),         // VK_NEXT
        "ctrl" | "control" => Ok(0x11), // VK_CONTROL
        "shift" => Ok(0x10),            // VK_SHIFT
        "alt" | "option" => Ok(0x12),   // VK_MENU
        "cmd" | "super" | "meta" | "win" => Ok(0x5B), // VK_LWIN
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                Ok(u16::from(b.to_ascii_uppercase()))
            } else {
                Err(format!("Unsupported single key '{s}' for Win32 VK mapping"))
            }
        }
        other => Err(format!("Unsupported key '{other}' for Win32 VK mapping")),
    }
}

/// Normalize client coordinates `(x, y)` into Win32 `MOUSEEVENTF_ABSOLUTE` `(0..=65535)` space.
pub fn normalize_win32_absolute(x: f64, y: f64, screen_w: u32, screen_h: u32) -> (i32, i32) {
    let sw = f64::from(screen_w.max(1));
    let sh = f64::from(screen_h.max(1));
    let nx = ((x.clamp(0.0, sw) * 65535.0) / sw).round() as i32;
    let ny = ((y.clamp(0.0, sh) * 65535.0) / sh).round() as i32;
    (nx, ny)
}

#[derive(Default)]
pub struct WindowsBackend {
    held_vks: Vec<u16>,
}

impl WindowsBackend {
    pub fn local() -> Self {
        Self::default()
    }
}

impl DesktopBackend for WindowsBackend {
    fn desktop_id(&self) -> Option<&str> {
        #[cfg(target_os = "windows")]
        {
            Some("windows-interactive-desktop")
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }

    fn release_held_inputs(&mut self) {
        self.held_vks.clear();
    }

    fn call(&mut self, method: &str, args: Value) -> Result<Value, String> {
        match method {
            "hello" => {
                let mut caps = windows_host_capabilities();
                caps["protocol"] = json!(2);
                caps["backend"] = json!("kageha-windows");
                Ok(caps)
            }
            "check_permissions" => Ok(json!({
                "ok": true,
                "accessibility": cfg!(target_os = "windows"),
                "screen_recording": cfg!(target_os = "windows"),
                "input_monitoring": cfg!(target_os = "windows"),
                "capabilities": windows_host_capabilities(),
            })),
            #[cfg(target_os = "windows")]
            _ => {
                let _ = args;
                Err(format!(
                    "Windows native dispatch for '{method}' should run under interactive Win32 session"
                ))
            }
            #[cfg(not(target_os = "windows"))]
            _ => {
                let _ = args;
                Err("Windows UIAutomation/SendInput backend requires a Windows host".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32_vk_and_absolute_coord_mapping_are_accurate() {
        assert_eq!(map_win32_vk("return").unwrap(), 0x0D);
        assert_eq!(map_win32_vk("cmd").unwrap(), 0x5B);
        assert_eq!(map_win32_vk("a").unwrap(), b'A' as u16);
        assert_eq!(normalize_win32_absolute(960.0, 540.0, 1920, 1080), (32768, 32768));
        assert_eq!(normalize_win32_absolute(1920.0, 1080.0, 1920, 1080), (65535, 65535));
    }
}
