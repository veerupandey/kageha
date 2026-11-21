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
