//! Explicit absent-adapter implementation for browser-only native hosts.
#[path = "computer_host/pointer.rs"]
#[allow(dead_code, reason = "Docker uses the desktop preview methods without the native window adapter")]
pub(crate) mod pointer;

use crate::webui::Database;
use serde_json::{json, Value};
use std::{io, sync::atomic::AtomicBool};
pub(crate) fn configured() -> bool {
    false
}
pub(crate) fn native_x11() -> bool {
    false
}
pub(crate) fn local_provider() -> &'static str {
    "local_mac"
}
pub(crate) fn helper_down() -> bool {
    false
}
pub(crate) fn relaunch_helper() -> io::Result<()> {
    Ok(())
}
pub(crate) fn status(_chat: &str) -> Value {
    json!({"configured":false,"available":false,"reason":"Desktop adapter is not included in this host build"})
}
pub(crate) fn tool(
    _db: &Database,
    _chat: &str,
    _turn: &str,
    _call: &Value,
    _cancel: &AtomicBool,
) -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Desktop adapter is not included in this browser-only host",
    ))
}
pub(crate) fn handle(
    request: crate::http::Request,
    _db: &Database,
    _chat: &str,
    _operation: &str,
) -> io::Result<()> {
    crate::server::response(
        request,
        503,
        json!({"error":"Desktop adapter is not included in this browser-only host"}),
    );
    Ok(())
}
pub(crate) fn captures_dir() -> Option<std::path::PathBuf> { None }
pub(crate) fn window_bounds(_window_id: u64) -> Option<Value> { None }
pub(crate) fn display_dimensions() -> Option<(u32, u32)> { None }
pub(crate) fn project_surface_overlay(_payload: Value) -> io::Result<Value> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "Desktop overlay is not available in this host build"))
}
pub(crate) fn drain_overlay_actions() -> io::Result<Vec<Value>> { Ok(Vec::new()) }
pub(crate) fn clear_surface_overlay(_id: &str) -> io::Result<()> { Ok(()) }
pub(crate) fn overlay_capture_rpc(_payload: Value) -> io::Result<Value> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "Desktop overlay is not available in this host build"))
}
