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
            "audio_capture": false,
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
