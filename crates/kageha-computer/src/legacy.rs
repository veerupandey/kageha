use serde_json::{json, Value};
#[cfg(all(target_os = "macos", feature = "native-macos"))]
use std::ffi::{CStr, CString};

const METHODS: &[&str] = &[
    "hello", "check_permissions", "input_activity", "list_apps", "list_windows", "get_window_state",
    "capture_window", "start_preview_stream", "poll_preview_frame", "stop_preview_stream",
    "click", "type_text", "press_key", "paste", "set_value", "scroll", "drag",
    "perform_secondary_action", "launch_app", "execute_batch", "select_text", "focus_window", "focus_element",
];

fn validate_batch(args: &Value, controller: bool) -> Result<(), &'static str> {
    let steps = args.get("steps").and_then(Value::as_array).ok_or("batch requires steps")?;
    if steps.is_empty() || steps.len() > 24 { return Err("batch requires 1..24 steps"); }
    let mut target = None;
    for step in steps {
        let method = step.get("method").and_then(Value::as_str).ok_or("batch method required")?;
        let a = step.get("args").filter(|v| v.is_object()).ok_or("batch args required")?;
        let pid = a.get("pid").and_then(Value::as_u64).filter(|v| *v > 0 && *v <= i32::MAX as u64).ok_or("positive pid required")?;
        let wid = a.get("window_id").and_then(Value::as_u64).filter(|v| *v > 0 && *v <= u32::MAX as u64).ok_or("positive window id required")?;
        if target.is_some_and(|v| v != (pid, wid)) { return Err("batch must use one exact window"); }
        target = Some((pid, wid));
        let text = |field: &str| a.get(field).is_some_and(Value::is_string);
        let numeric = |field: &str| a.get(field).and_then(Value::as_f64).is_some_and(|v| v.is_finite() && v >= 0.0);
        let valid = match method {
            "click" => text("element_token") || (numeric("x") && numeric("y")),
            "set_value" => text("element_token") && text("value"),
            "type_text" | "paste" => text("text"),
            "press_key" => text("key"),
            "perform_secondary_action" => text("element_token") && text("action"),
            "select_text" | "focus_element" => text("element_token"),
            "focus_window" => true,
            "scroll" => a.get("direction").and_then(Value::as_str).is_some_and(|s| ["up", "down", "left", "right"].contains(&s))
                || (controller && (a.get("dx").and_then(Value::as_f64).is_some_and(f64::is_finite)
                    || a.get("dy").and_then(Value::as_f64).is_some_and(f64::is_finite))),
            "drag" => (controller && a.get("path").is_some_and(Value::is_array))
                || ["from_x", "from_y", "to_x", "to_y"].iter().all(|f| numeric(f)),
            "move" if controller => text("element_token") || (numeric("x") && numeric("y")),
            "key_down" | "key_up" if controller => text("key"),
            "drag_handle" if controller => text("phase"),
            "wait_until" | "assert_ax" if controller => text("element_token") || text("role"),
            "sleep" if controller => numeric("ms") || numeric("duration_ms"),
            _ => false,
        };
        if !valid { return Err("unsupported or malformed batch step; no input dispatched"); }
    }
    Ok(())
}

#[cfg(all(target_os = "macos", feature = "native-macos"))]
extern "C" {
    fn kageha_platform_call(request: *const std::os::raw::c_char) -> *mut std::os::raw::c_char;
    fn kageha_platform_free(response: *mut std::os::raw::c_char);
}

fn platform(request: &Value) -> Result<Value, String> {
    #[cfg(all(target_os = "macos", feature = "native-macos"))]
    {
        let encoded = CString::new(request.to_string()).map_err(|_| "invalid request")?;
        let raw = unsafe { kageha_platform_call(encoded.as_ptr()) };
        if raw.is_null() {
            return Err("platform returned an empty response".into());
        }
        let response = unsafe { CStr::from_ptr(raw) }.to_bytes().to_vec();
        unsafe {
            kageha_platform_free(raw);
        }
        serde_json::from_slice(&response).map_err(|e| e.to_string())
    }
    #[cfg(not(all(target_os = "macos", feature = "native-macos")))]
    {
        let _ = request;
        Err("native adapter requires macOS and the native-macos build feature".into())
    }
}

pub fn instance_nonce() -> &'static str {
    static NONCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NONCE.get_or_init(|| {
        use std::io::Read;
        let mut bytes = [0u8; 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .expect("OS random source required");
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

pub fn dispatch(request: Value, generation: &mut u64) -> Value {
    dispatch_request(request, generation, false)
}

pub(crate) fn dispatch_controller(request: Value, generation: &mut u64) -> Value {
    dispatch_request(request, generation, true)
}

fn dispatch_request(request: Value, generation: &mut u64, controller: bool) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let error = |code: &str, message: &str| json!({"id": id, "error": {"code":code,"message":message}});
    if !request.is_object() || !id.is_u64() { return error("invalid_request", "request requires an unsigned numeric id"); }
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    let controller_method = controller && matches!(method,
        "display" | "live_typing" | "live_start" | "live_frame" | "live_audio" | "live_steer" | "live_stop" | "overlay_draw" | "overlay_clear" | "overlay_actions" | "overlay_capture"
        | "inspect_region" | "release_held_inputs"
        | "move" | "key_down" | "key_up" | "drag_handle" | "wait_until" | "assert_ax" | "sleep");
    if !METHODS.contains(&method) && !controller_method {
        return error("unsupported_method", "method is not supported by this native backend");
    }
    if method == "hello" {
        return json!({"id":id,"result":{"protocol":1,"backend":"kageha-rust","version":env!("CARGO_PKG_VERSION"),"capabilities":METHODS}});
    }
    let args = request.get("args").cloned().unwrap_or_else(|| json!({}));
    if !args.is_object() { return error("invalid_args", "args must be an object"); }
    if !controller && (args.get("screen_space").is_some() || args.get("cancel_generation").is_some()
        || args["steps"].as_array().is_some_and(|steps| steps.iter().any(|s| s["args"].get("screen_space").is_some()))) {
        return error("invalid_args", "live actions require the controller");
    }
    let mut forwarded = json!({"method":method,"args":args});
    if method == "execute_batch" && !(controller && forwarded["args"]["cancel_generation"].is_u64() && forwarded["args"]["pid"].is_null()) {
        if let Err(message) = validate_batch(&forwarded["args"], controller) { return error("invalid_batch", message); }
        let session = forwarded["args"].get("session").cloned().unwrap_or(json!("default"));
        if let Some(steps) = forwarded["args"]["steps"].as_array_mut() {
            for step in steps { step["args"]["session"] = session.clone(); }
        }
    }
    if method == "get_window_state" {
        *generation = generation.wrapping_add(1);
        forwarded["args"]["native_snapshot_id"] = json!(format!("s{}-{:016x}", instance_nonce(), generation));
    }
    match platform(&forwarded) {
        Ok(result) if result.get("error").is_some() => {
            let mut reply = error("platform_error", result["error"].as_str().unwrap_or("native operation failed"));
            if result["execution_phase"] == "not_dispatched" { reply["execution_phase"] = json!("not_dispatched"); }
            reply
        }
        Ok(result) => json!({"id":id,"result":result}),
        Err(message) => error("platform_error", &message),
    }
}

/// Explicit host/user gesture only; absent from agent RPC method catalogs.
pub fn request_permission(kind: &str) -> Result<Value, String> { request_permission_with_options(kind, false) }

/// Request an OS privacy permission and optionally deep-link directly into the
/// matching macOS System Settings Privacy & Security pane.
pub fn request_permission_with_options(kind: &str, open_settings: bool) -> Result<Value, String> {
    if !["screen_recording", "accessibility", "input_monitoring"].contains(&kind) { return Err("unsupported permission".into()); }
    platform(&json!({"method": "request_permission", "args": {"kind": kind, "open_settings": open_settings}}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retired_prepare_batch_fails_closed() {
        let request = json!({"id":2,"method":"prepare_batch","args":{}});
        assert_eq!(dispatch(request.clone(), &mut 0)["error"]["code"], "unsupported_method");
        assert_eq!(dispatch_controller(request, &mut 0)["error"]["code"], "unsupported_method");
        let hello = dispatch(json!({"id":1,"method":"hello"}), &mut 0);
        assert!(!hello["result"]["capabilities"].as_array().unwrap().contains(&json!("prepare_batch")));
    }
    #[test]
    fn batch_rejects_later_bad_target_before_dispatch() {
        let a = json!({"steps":[{"method":"press_key","args":{"pid":7,"window_id":9,"key":"a"}}, {"method":"press_key","args":{"pid":7,"window_id":10,"key":"b"}}]});
        assert!(validate_batch(&a, false).is_err());
    }
    #[test]
    fn batch_accepts_observed_field_values() {
        assert!(validate_batch(&json!({"steps":[{"method":"set_value","args":{"pid":7,"window_id":9,"element_token":"fresh:1","value":"example"}}]}), false).is_ok());
    }
    #[test]
    fn batch_rejects_arbitrary_methods() {
        assert!(validate_batch(
            &json!({"steps":[{"method":"launch_app","args":{"pid":7,"window_id":9}}]}), false
        )
        .is_err());
    }

    #[test]
    fn controller_methods_are_forwarded_without_expanding_legacy_rpc() {
        let mut generation = 0;
        for method in ["inspect_region", "release_held_inputs", "move",
            "key_down", "key_up", "drag_handle", "wait_until", "assert_ax"] {
            let request = json!({"id":1,"method":method,"args":null});
            assert_eq!(dispatch(request.clone(), &mut generation)["error"]["code"], "unsupported_method");
            assert_eq!(dispatch_controller(request, &mut generation)["error"]["code"], "invalid_args");
        }
        let batch = json!({"steps":[{"method":"move","args":{"pid":7,"window_id":9,"element_token":"fresh:1"}},
            {"method":"assert_ax","args":{"pid":7,"window_id":9,"role":"AXButton"}}]});
        assert!(validate_batch(&batch, true).is_ok());
        assert!(validate_batch(&batch, false).is_err());
    }
}
