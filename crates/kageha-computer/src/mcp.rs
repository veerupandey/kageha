//! Minimal MCP stdio transport over the same serialized computer authority.
//!
//! Observation screenshots keep the canonical reply and append validated native
//! image content. Stdio is an owned, trusted process boundary, not multi-tenant
//! authentication; native capture paths are resolved by the controller.
use crate::{control::Controller, DesktopBackend};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

const MAX_FRAME: usize = 8 * 1024 * 1024;
const VERSION: &str = "2024-11-05";
const OPERATIONS: &[&str] = &[
    "info",
    "permissions",
    "list_apps",
    "list_windows",
    "launch_app",
    "observe",
    "inspect",
    "inspect_region",
    "resolve_text_range",
    "activity",
    "preview",
    "start_preview_stream",
    "poll_preview_frame",
    "stop_preview_stream",
    "acquire",
    "renew",
    "release",
    "execute",
    "execute_batch",
    "execute_script",
    "lookup_workflow",
    "receipt",
];

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}
fn only_fields(value: &Value, fields: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| fields.contains(&key.as_str())))
}
fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn result(id: Value, value: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":value})
}
fn tool_result(reply: Value) -> Value {
    json!({"content":[{"type":"text","text":reply.to_string()}],"isError":reply["status"] != "ok"})
}
fn catalog() -> Value {
    let req_id_schema = json!({"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9._:-]+$"});
    let epoch_schema = json!({"type":"string","minLength":1,"maxLength":128});
    json!({"tools":[
        {"name":"computer_info","description":"Discover protocol, pinned service epoch and native computer capabilities. Observation screenshots include validated native JPEG/PNG image content.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
        {"name":"computer_call","description":"Call native computer protocol 2. Acquire, observe the exact window, then execute with lease and observation. Never replay uncertain input; use receipt lookup. Scope is fixed by the host process.","inputSchema":{
            "type":"object","properties":{
                "request_id": req_id_schema,
                "service_epoch": epoch_schema,
                "operation":{"type":"string","enum":OPERATIONS},
                "args":{"type":"object"}
            },"required":["request_id","service_epoch","operation","args"],"additionalProperties":false
        }},
        {"name":"computer_permissions","description":"Check macOS Accessibility, Screen Recording, and Input Monitoring permission states.","inputSchema":{"type":"object","properties":{"service_epoch":epoch_schema},"additionalProperties":false}},
        {"name":"computer_list_apps","description":"List running and installed macOS applications with bundle identifiers and window summaries.","inputSchema":{"type":"object","properties":{"service_epoch":epoch_schema},"additionalProperties":false}},
        {"name":"computer_list_windows","description":"List open windows for a target application PID.","inputSchema":{"type":"object","properties":{"service_epoch":epoch_schema,"pid":{"type":"integer","minimum":1}},"required":["service_epoch","pid"],"additionalProperties":false}},
        {"name":"computer_activity","description":"Read metadata-only physical input monitor and screen-lock status.","inputSchema":{"type":"object","properties":{"service_epoch":epoch_schema},"required":["service_epoch"],"additionalProperties":false}},
        {"name":"computer_inspect","description":"Read-only inspection of one window (condensed incremental AX diff + optional redacted screenshot & Set-of-Marks overlay) without taking an input lease.","inputSchema":{"type":"object","properties":{"service_epoch":epoch_schema,"pid":{"type":"integer","minimum":1},"window_id":{"type":"integer","minimum":1},"include_screenshot":{"type":"boolean"},"include_marks":{"type":"boolean"},"disable_diff":{"type":"boolean"},"include_menubar":{"type":"boolean"},"condense":{"type":"boolean"},"max_elements":{"type":"integer","minimum":1,"maximum":2000},"max_image_dimension":{"type":"integer","minimum":1,"maximum":4096},"blocked_urls":{"type":"array","items":{"type":"string"}}},"required":["service_epoch","pid","window_id"],"additionalProperties":false}},
        {"name":"computer_inspect_region","description":"Capture a high-resolution zoomed crop around explicit coordinates or an observed element_token without consuming observation_id.","inputSchema":{"type":"object","properties":{"service_epoch":epoch_schema,"observation_id":{"type":"string"},"pid":{"type":"integer","minimum":1},"window_id":{"type":"integer","minimum":1},"element_token":{"type":"string"},"x":{"type":"number","minimum":0},"y":{"type":"number","minimum":0},"width":{"type":"number","minimum":8},"height":{"type":"number","minimum":8},"zoom":{"type":"number","minimum":1,"maximum":4},"padding":{"type":"number","minimum":0},"image_format":{"type":"string","enum":["jpeg","png"]}},"required":["service_epoch"],"additionalProperties":false}},
        {"name":"computer_resolve_text_range","description":"Resolve screen and capture pixel bounds for a substring or range inside an observed Accessibility text element without consuming observation_id.","inputSchema":{"type":"object","properties":{"service_epoch":epoch_schema,"observation_id":{"type":"string"},"element_token":{"type":"string"},"substring":{"type":"string"},"occurrence":{"type":"integer","minimum":0},"location":{"type":"integer","minimum":0},"length":{"type":"integer","minimum":1}},"required":["service_epoch","observation_id","element_token"],"additionalProperties":false}},
        {"name":"computer_launch_app","description":"Launch an installed macOS application by bundle_id or name, enforcing credential-app deny lists and allowlists.","inputSchema":{"type":"object","properties":{"request_id":req_id_schema,"service_epoch":epoch_schema,"bundle_id":{"type":"string"},"name":{"type":"string"},"reveal_path":{"type":"string"},"activate":{"type":"boolean"},"allowed_bundle_ids":{"type":"array","items":{"type":"string"}}},"required":["request_id","service_epoch"],"additionalProperties":false}},
        {"name":"computer_acquire","description":"Acquire an exclusive lease for computer control (foreground, background, or virtual workspace), optionally confined to allowed_bundle_ids or blocked_urls.","inputSchema":{"type":"object","properties":{"request_id":req_id_schema,"service_epoch":epoch_schema,"ttl_ms":{"type":"integer","minimum":1,"maximum":60000},"background":{"type":"boolean"},"mode":{"type":"string","enum":["foreground","background","virtual"]},"allowed_bundle_ids":{"type":"array","items":{"type":"string"}},"blocked_urls":{"type":"array","items":{"type":"string"}}},"required":["request_id","service_epoch","ttl_ms"],"additionalProperties":false}},
        {"name":"computer_observe","description":"Capture an actionable Accessibility observation (condensed incremental AX diff by default) and optional redacted Set-of-Marks screenshot for one window.","inputSchema":{"type":"object","properties":{"request_id":req_id_schema,"service_epoch":epoch_schema,"lease_id":{"type":"string"},"pid":{"type":"integer","minimum":1},"window_id":{"type":"integer","minimum":1},"include_screenshot":{"type":"boolean"},"include_marks":{"type":"boolean"},"disable_diff":{"type":"boolean"},"include_menubar":{"type":"boolean"},"condense":{"type":"boolean"},"max_elements":{"type":"integer","minimum":1,"maximum":2000},"image_format":{"type":"string","enum":["jpeg","png"]},"max_image_dimension":{"type":"integer","minimum":1,"maximum":4096}},"required":["request_id","service_epoch","lease_id","pid","window_id"],"additionalProperties":false}},
        {"name":"computer_execute","description":"Execute one input action (click, move, type_text, press_key, key_down, key_up, paste, set_value, scroll, drag, drag_handle, perform_secondary_action, select_text, focus_window, focus_element, wait_until, assert_ax) with a pre-dispatch receipt.","inputSchema":{"type":"object","properties":{"request_id":req_id_schema,"service_epoch":epoch_schema,"lease_id":{"type":"string"},"observation_id":{"type":"string"},"action":{"type":"object","properties":{"method":{"type":"string"},"args":{"type":"object"}},"required":["method","args"],"additionalProperties":false}},"required":["request_id","service_epoch","lease_id","observation_id","action"],"additionalProperties":false}},
        {"name":"computer_execute_batch","description":"Execute up to 20 pre-validated actions/assertions (including wait_until, assert_ax, move, key_down/up, drag_handle) sequentially in one observation frame with pre-dispatch receipt protection.","inputSchema":{"type":"object","properties":{"request_id":req_id_schema,"service_epoch":epoch_schema,"lease_id":{"type":"string"},"observation_id":{"type":"string"},"steps":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"object","properties":{"method":{"type":"string"},"args":{"type":"object"}},"required":["method","args"],"additionalProperties":false}}},"required":["request_id","service_epoch","lease_id","observation_id","steps"],"additionalProperties":false}},
        {"name":"computer_execute_script","description":"Compile and run a deterministic OS-sandboxed desktop micro-script (with optional L1 workflow caching) in one observation frame with SHA-256 pre-dispatch receipts.","inputSchema":{"type":"object","properties":{"request_id":req_id_schema,"service_epoch":epoch_schema,"lease_id":{"type":"string"},"observation_id":{"type":"string"},"script":{"type":"string"},"vars":{"type":"object"},"cache_key":{"type":"string"},"anchor_label":{"type":"string"},"bundle_id":{"type":"string"}},"required":["request_id","service_epoch","lease_id","observation_id","script"],"additionalProperties":false}},
        {"name":"computer_lookup_workflow","description":"Look up and verify an L1 cached semantic desktop workflow in <15ms against live AX anchors.","inputSchema":{"type":"object","properties":{"service_epoch":epoch_schema,"observation_id":{"type":"string"},"cache_key":{"type":"string"}},"required":["service_epoch","observation_id","cache_key"],"additionalProperties":false}},
        {"name":"computer_receipt","description":"Look up an exact pre-dispatch action receipt by request_id across active and archived history.","inputSchema":{"type":"object","properties":{"request_id":req_id_schema},"required":["request_id"],"additionalProperties":false}},
        {"name":"computer_release","description":"Release an active computer control lease.","inputSchema":{"type":"object","properties":{"request_id":req_id_schema,"service_epoch":epoch_schema,"lease_id":{"type":"string"}},"required":["request_id","service_epoch","lease_id"],"additionalProperties":false}}
    ]})
}

/// Serve newline-delimited MCP JSON-RPC. One launch has one fixed trusted scope.
/// Input and output frames are bounded. Calls run once, serially; closing stdin
/// cannot cause an already entered OS operation to be replayed or rolled back.
pub fn serve<B: DesktopBackend, R: BufRead, W: Write>(
    controller: &mut Controller<B>,
    workspace: &str,
    client: &str,
    mut reader: R,
    mut writer: W,
) -> io::Result<()> {
    if !identifier(workspace) || !identifier(client) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid MCP scope",
        ));
    }
    let epoch = controller.epoch().to_owned();
    let mut initialized = false;
    let mut ready = false;
    loop {
        // read_line/read_until without a cap can allocate arbitrarily before a
        // newline arrives. Inspect bounded buffer slices before copying them.
        let mut frame = Vec::new();
        loop {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                if frame.is_empty() {
                    return Ok(());
                }
                break;
            }
            let count = available
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|index| index + 1)
                .unwrap_or(available.len());
            if frame.len().saturating_add(count) > MAX_FRAME {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "MCP frame exceeds 8 MiB",
                ));
            }
            let newline = available[count - 1] == b'\n';
            frame.extend_from_slice(&available[..count]);
            reader.consume(count);
            if newline {
                break;
            }
        }
        let response = match serde_json::from_slice::<Value>(&frame) {
            Err(_) => Some(rpc_error(Value::Null, -32700, "invalid JSON")),
            Ok(request) => handle(
                controller,
                workspace,
                client,
                &epoch,
                &mut initialized,
                &mut ready,
                request,
            ),
        };
        if let Some(response) = response {
            let mut bytes = serde_json::to_vec(&response).map_err(io::Error::other)?;
            if bytes.len() + 1 > MAX_FRAME {
                // The action may have run. Never report it as not-dispatched or
                // repeat it to construct a smaller reply.
                bytes = rpc_error(response["id"].clone(), -32000,
                    "Response exceeds 8 MiB. Execution may have occurred; inspect the original request receipt before further input.")
                    .to_string().into_bytes();
            }
            bytes.push(b'\n');
            writer.write_all(&bytes)?;
            writer.flush()?;
        }
    }
}

fn handle<B: DesktopBackend>(
    controller: &mut Controller<B>,
    workspace: &str,
    client: &str,
    epoch: &str,
    initialized: &mut bool,
    ready: &mut bool,
    request: Value,
) -> Option<Value> {
    let id = request.get("id").cloned();
    let valid_id = id
        .as_ref()
        .is_none_or(|id| id.is_string() || id.is_i64() || id.is_u64());
    if !only_fields(&request, &["jsonrpc", "id", "method", "params"])
        || request["jsonrpc"] != "2.0"
        || !request["method"].is_string()
        || !valid_id
    {
        return Some(rpc_error(Value::Null, -32600, "invalid JSON-RPC request"));
    }
    let method = request["method"].as_str().unwrap();
    if id.is_none() {
        if method == "notifications/initialized" && *initialized {
            *ready = true;
        }
        return None;
    }
    let id = id.unwrap();
    if method == "initialize" {
        if *initialized {
            return Some(rpc_error(id, -32600, "already initialized"));
        }
        if !request["params"].is_object()
            || !request["params"]["protocolVersion"].is_string()
            || !request["params"]["capabilities"].is_object()
            || !request["params"]["clientInfo"]["name"].is_string()
            || !request["params"]["clientInfo"]["version"].is_string()
        {
            return Some(rpc_error(id, -32602, "invalid initialize parameters"));
        }
        *initialized = true;
        return Some(result(
            id,
            json!({"protocolVersion":VERSION,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"kageha-computer","version":env!("CARGO_PKG_VERSION")},"instructions":"Fixed host scope; no automatic input replay. Screenshot paths are validated by the controller before emitting image content."}),
        ));
    }
    if !*ready {
        return Some(rpc_error(
            id,
            -32002,
            "initialize and send notifications/initialized first",
        ));
    }
    match method {
        "ping" => Some(result(id, json!({}))),
        "tools/list" => {
            if request
                .get("params")
                .is_some_and(|params| !only_fields(params, &[]))
            {
                return Some(rpc_error(id, -32602, "invalid tools/list parameters"));
            }
            Some(result(id, catalog()))
        }
        "tools/call" => {
            let params = &request["params"];
            if !only_fields(params, &["name", "arguments", "_meta"]) {
                return Some(rpc_error(id, -32602, "invalid tool call"));
            }
            let arguments = &params["arguments"];
            let owned_req: String;
            let op_args: Value;
            let (request_id, call_epoch, operation, args) = match params["name"].as_str() {
                Some("computer_info")
                    if params.get("arguments").is_none() || only_fields(arguments, &[]) =>
                {
                    ("mcp-info", epoch, "info", json!({}))
                }
                Some("computer_call")
                    if only_fields(
                        arguments,
                        &["request_id", "service_epoch", "operation", "args"],
                    ) =>
                {
                    let request_id = arguments["request_id"]
                        .as_str()
                        .filter(|value| identifier(value));
                    let call_epoch = arguments["service_epoch"]
                        .as_str()
                        .filter(|value| identifier(value));
                    let operation = arguments["operation"]
                        .as_str()
                        .filter(|value| OPERATIONS.contains(value));
                    match (
                        request_id,
                        call_epoch,
                        operation,
                        arguments["args"].is_object(),
                    ) {
                        (Some(request_id), Some(call_epoch), Some(operation), true) => {
                            (request_id, call_epoch, operation, arguments["args"].clone())
                        }
                        _ => return Some(rpc_error(id, -32602, "invalid computer_call arguments")),
                    }
                }
                Some("computer_permissions")
                    if only_fields(arguments, &["service_epoch"])
                        && arguments["service_epoch"].as_str().is_some_and(identifier) =>
                {
                    owned_req = format!("mcp-perm-{}", id);
                    (
                        owned_req.as_str(),
                        arguments["service_epoch"].as_str().unwrap(),
                        "permissions",
                        json!({}),
                    )
                }
                Some("computer_list_apps")
                    if only_fields(arguments, &["service_epoch"])
                        && arguments["service_epoch"].as_str().is_some_and(identifier) =>
                {
                    owned_req = format!("mcp-apps-{}", id);
                    (
                        owned_req.as_str(),
                        arguments["service_epoch"].as_str().unwrap(),
                        "list_apps",
                        json!({}),
                    )
                }
                Some("computer_list_windows")
                    if only_fields(arguments, &["service_epoch", "pid"])
                        && arguments["service_epoch"].as_str().is_some_and(identifier)
                        && arguments["pid"].is_u64() =>
                {
                    owned_req = format!("mcp-win-{}", id);
                    (
                        owned_req.as_str(),
                        arguments["service_epoch"].as_str().unwrap(),
                        "list_windows",
                        json!({"pid": arguments["pid"]}),
                    )
                }
                Some("computer_activity")
                    if only_fields(arguments, &["service_epoch"])
                        && arguments["service_epoch"].as_str().is_some_and(identifier) =>
                {
                    owned_req = format!("mcp-act-{}", id);
                    (
                        owned_req.as_str(),
                        arguments["service_epoch"].as_str().unwrap(),
                        "activity",
                        json!({}),
                    )
                }
                Some("computer_inspect")
                    if only_fields(
                        arguments,
                        &[
                            "service_epoch",
                            "pid",
                            "window_id",
                            "include_screenshot",
                            "include_marks",
                            "disable_diff",
                            "include_menubar",
                            "condense",
                            "max_elements",
                            "max_image_dimension",
                            "blocked_urls",
                        ],
                    ) && arguments["service_epoch"].as_str().is_some_and(identifier)
                        && arguments["pid"].is_u64()
                        && arguments["window_id"].is_u64() =>
                {
                    owned_req = format!("mcp-insp-{}", id);
                    let mut clean = arguments.as_object().cloned().unwrap_or_default();
                    clean.remove("service_epoch");
                    op_args = Value::Object(clean);
                    (
                        owned_req.as_str(),
                        arguments["service_epoch"].as_str().unwrap(),
                        "inspect",
                        op_args,
                    )
                }
                Some("computer_inspect_region")
                    if only_fields(
                        arguments,
                        &[
                            "service_epoch",
                            "observation_id",
                            "pid",
                            "window_id",
                            "element_token",
                            "x",
                            "y",
                            "width",
                            "height",
                            "zoom",
                            "padding",
                            "image_format",
                        ],
                    ) && arguments["service_epoch"].as_str().is_some_and(identifier) =>
                {
                    owned_req = format!("mcp-reg-{}", id);
                    let mut clean = arguments.as_object().cloned().unwrap_or_default();
                    clean.remove("service_epoch");
                    op_args = Value::Object(clean);
                    (
                        owned_req.as_str(),
                        arguments["service_epoch"].as_str().unwrap(),
                        "inspect_region",
                        op_args,
                    )
                }
                Some("computer_lookup_workflow")
                    if only_fields(arguments, &["service_epoch", "observation_id", "cache_key"])
                        && arguments["service_epoch"].as_str().is_some_and(identifier)
                        && arguments["observation_id"].as_str().is_some_and(identifier)
                        && arguments["cache_key"].as_str().is_some_and(identifier) =>
                {
                    owned_req = format!("mcp-wfl-{}", id);
                    let mut clean = arguments.as_object().cloned().unwrap_or_default();
                    clean.remove("service_epoch");
                    op_args = Value::Object(clean);
                    (
                        owned_req.as_str(),
                        arguments["service_epoch"].as_str().unwrap(),
                        "lookup_workflow",
                        op_args,
                    )
                }
                Some("computer_resolve_text_range")
                    if only_fields(
                        arguments,
                        &[
                            "service_epoch",
                            "observation_id",
                            "element_token",
                            "substring",
                            "occurrence",
                            "location",
                            "length",
                        ],
                    ) && arguments["service_epoch"].as_str().is_some_and(identifier)
                        && arguments["observation_id"].as_str().is_some_and(identifier)
                        && arguments["element_token"].as_str().is_some_and(identifier) =>
                {
                    owned_req = format!("mcp-rtr-{}", id);
                    let mut clean = arguments.as_object().cloned().unwrap_or_default();
                    clean.remove("service_epoch");
                    op_args = Value::Object(clean);
                    (
                        owned_req.as_str(),
                        arguments["service_epoch"].as_str().unwrap(),
                        "resolve_text_range",
                        op_args,
                    )
                }
                Some(name @ ("computer_launch_app" | "computer_acquire" | "computer_observe" | "computer_execute" | "computer_execute_batch" | "computer_execute_script" | "computer_release")) => {
                    let request_id = arguments["request_id"].as_str().filter(|v| identifier(v));
                    let call_epoch = arguments["service_epoch"].as_str().filter(|v| identifier(v));
                    let (Some(request_id), Some(call_epoch)) = (request_id, call_epoch) else {
                        return Some(rpc_error(id, -32602, "request_id and service_epoch required"));
                    };
                    let mut clean = arguments.as_object().cloned().unwrap_or_default();
                    clean.remove("request_id");
                    clean.remove("service_epoch");
                    op_args = Value::Object(clean);
                    let op = match name {
                        "computer_launch_app" => "launch_app",
                        "computer_acquire" => "acquire",
                        "computer_observe" => "observe",
                        "computer_execute" => "execute",
                        "computer_execute_batch" => "execute_batch",
                        "computer_execute_script" => "execute_script",
                        _ => "release",
                    };
                    (request_id, call_epoch, op, op_args)
                }
                Some("computer_receipt")
                    if only_fields(arguments, &["request_id"])
                        && arguments["request_id"].as_str().is_some_and(identifier) =>
                {
                    owned_req = format!("mcp-rcpt-{}", id);
                    (
                        owned_req.as_str(),
                        epoch,
                        "receipt",
                        json!({"request_id": arguments["request_id"]}),
                    )
                }
                _ => return Some(rpc_error(id, -32602, "unknown tool or invalid arguments")),
            };
            let reply = controller.handle(json!({"protocol":2,"workspace_id":workspace,"client_id":client,
                "request_id":request_id,"service_epoch":call_epoch,"operation":operation,"args":args}));
            let image = if matches!(operation, "observe" | "inspect" | "inspect_region") {
                controller.observation_image(&reply)
            } else {
                Ok(None)
            };
            let mut value = tool_result(reply);
            match image {
                Ok(Some((mime_type, data))) => value["content"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type":"image","mimeType":mime_type,"data":data})),
                Ok(None) => {}
                Err(message) => {
                    value["isError"] = json!(true);
                    value["content"].as_array_mut().unwrap().push(
                        json!({"type":"text","text":format!("Screenshot unavailable: {message}")}),
                    );
                }
            }
            Some(result(id, value))
        }
        _ => Some(rpc_error(id, -32601, "method not found")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Cursor, path::PathBuf};
    struct Fake;
    impl DesktopBackend for Fake {
        fn call(&mut self, method: &str, _args: Value) -> Result<Value, String> {
            assert_eq!(method, "check_permissions");
            Ok(json!({"accessibility":false,"screen_recording":false}))
        }
    }
    struct TestDirectory(PathBuf);
    impl std::ops::Deref for TestDirectory {
        type Target = std::path::Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl AsRef<std::path::Path> for TestDirectory {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn controller<B: DesktopBackend>(backend: B) -> (Controller<B>, TestDirectory) {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "computer-mcp-{}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        (
            Controller::open(backend, &path.join("journal.sqlite")).unwrap(),
            TestDirectory(path),
        )
    }
    fn run<B: DesktopBackend>(controller: &mut Controller<B>, requests: Vec<Value>) -> Vec<Value> {
        let input = requests
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let mut output = Vec::new();
        serve(
            controller,
            "workspace",
            "agent",
            Cursor::new(input),
            &mut output,
        )
        .unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn initialize() -> Value {
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-01-01","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})
    }
    fn ready() -> Value {
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    }
    #[test]
    fn lifecycle_scope_and_native_errors() {
        let (mut controller, path) = controller(Fake);
        let replies = run(
            &mut controller,
            vec![
                json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}),
                initialize(),
                ready(),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_info","arguments":{}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"computer_call","arguments":{"request_id":"permissions","service_epoch":"old","operation":"permissions","args":{}}}}),
                json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"computer_call","arguments":{"workspace_id":"spoof","request_id":"x","service_epoch":"old","operation":"info","args":{}}}}),
                json!({"jsonrpc":"2.0","id":6,"method":"host_takeover"}),
                json!({"jsonrpc":"2.0","id":true,"method":"tools/list"}),
            ],
        );
        assert_eq!(replies[0]["error"]["code"], -32002);
        assert_eq!(replies[1]["result"]["protocolVersion"], VERSION);
        let listed = replies[2]["result"]["tools"].as_array().unwrap();
        assert!(listed.iter().any(|t| t["name"] == "computer_info"));
        assert!(listed.iter().any(|t| t["name"] == "computer_call"));
        assert!(listed.iter().any(|t| t["name"] == "computer_activity"));
        assert!(listed.iter().any(|t| t["name"] == "computer_inspect"));
        assert!(listed.iter().any(|t| t["name"] == "computer_launch_app"));
        assert!(listed.len() >= 14);
        let info: Value =
            serde_json::from_str(replies[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(info["service_epoch"], controller.epoch());
        assert_eq!(info["automatic_input_retry"], false);
        assert_eq!(replies[4]["result"]["isError"], true);
        let stale: Value =
            serde_json::from_str(replies[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(stale["error"]["code"], "service_epoch_stale");
        assert_eq!(stale["execution_phase"], "not_dispatched");
        assert_eq!(replies[5]["error"]["code"], -32602);
        assert_eq!(replies[6]["error"]["code"], -32601);
        assert_eq!(replies[7]["error"]["code"], -32600);
        drop(controller);
        fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn fixed_scope_real_query_and_unknown_receipt_preservation() {
        let (mut controller, path) = controller(Fake);
        let epoch = controller.epoch().to_owned();
        let replies = run(
            &mut controller,
            vec![
                initialize(),
                ready(),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"computer_call","arguments":{"request_id":"query","service_epoch":epoch,"operation":"permissions","args":{}}}}),
            ],
        );
        assert_eq!(replies[1]["result"]["isError"], false);
        let unknown = json!({"status":"unknown","execution_phase":"dispatch_started","receipt":{"state":"unknown","request_id":"original"},"retryable":false});
        let wrapped = tool_result(unknown.clone());
        assert_eq!(wrapped["isError"], true);
        assert_eq!(
            serde_json::from_str::<Value>(wrapped["content"][0]["text"].as_str().unwrap()).unwrap(),
            unknown
        );
        drop(controller);
        fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn bounded_frames_and_invalid_scope() {
        let (mut controller, path) = controller(Fake);
        let mut output = Vec::new();
        let error = serve(
            &mut controller,
            "w",
            "c",
            Cursor::new(vec![b'x'; MAX_FRAME + 1]),
            &mut output,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(output.is_empty());
        assert_eq!(
            serve(
                &mut controller,
                "bad scope",
                "c",
                Cursor::new(Vec::<u8>::new()),
                Vec::<u8>::new()
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidInput
        );
        drop(controller);
        fs::remove_dir_all(path).unwrap();
    }
    struct ImageBackend {
        misbind: bool,
        missing: bool,
    }
    impl DesktopBackend for ImageBackend {
        fn call(&mut self, method: &str, args: Value) -> Result<Value, String> {
            use base64::Engine;
            use std::os::unix::fs::OpenOptionsExt;
            assert_eq!(method, "get_window_state");
            let destination = args["screenshot_out_file"].as_str().unwrap();
            // Actual tiny image fixtures, rather than reading any user's pixels.
            let data = if args["image_format"] == "png" {
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII="
            } else {
                "/9j/4AAQSkZJRgABAQEASABIAAD/2wBDAP//////////////////////////////////////////////////////////////////////////////////////2wBDAf//////////////////////////////////////////////////////////////////////////////////////wAARCAABAAEDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAX/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFQEBAQAAAAAAAAAAAAAAAAAAAgP/xAAUEQEAAAAAAAAAAAAAAAAAAAAA/9oADAMBAAIRAxEAPwCdABmX/9k="
            };
            if !self.missing {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(destination)
                    .map_err(|error| error.to_string())?;
                file.write_all(
                    &base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .unwrap(),
                )
                .map_err(|error| error.to_string())?;
            }
            Ok(
                json!({"ok":true,"pid":args["pid"],"window_id":args["window_id"],"elements":[],
                "screenshot_file_path":if self.misbind {"/untrusted/path.png"}else{destination}}),
            )
        }
    }
    #[test]
    fn observation_images_keep_native_reply_and_reject_path_misbinding() {
        use base64::Engine;
        for (format, misbind, missing) in [
            ("png", false, false),
            ("jpeg", false, false),
            ("png", true, false),
            ("png", false, true),
        ] {
            let (mut controller, path) = controller(ImageBackend { misbind, missing });
            let epoch = controller.epoch().to_owned();
            let lease=controller.handle(json!({"protocol":2,"workspace_id":"workspace","client_id":"agent","request_id":"acquire","service_epoch":epoch,"operation":"acquire","args":{"ttl_ms":60000}}));
            assert_eq!(lease["status"], "ok");
            let replies = run(
                &mut controller,
                vec![
                    initialize(),
                    ready(),
                    json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"computer_call","arguments":{"request_id":"observe","service_epoch":epoch,"operation":"observe","args":{"lease_id":lease["lease_id"],"pid":1,"window_id":2,"include_screenshot":true,"image_format":format}}}}),
                ],
            );
            let output = &replies[1]["result"];
            assert_eq!(output["content"][0]["type"], "text");
            let canonical: Value =
                serde_json::from_str(output["content"][0]["text"].as_str().unwrap()).unwrap();
            if misbind {
                assert_eq!(canonical["error"]["code"], "capture_binding_failed");
                assert_eq!(output["content"].as_array().unwrap().len(), 1);
                assert_eq!(output["isError"], true);
            } else if missing {
                assert_eq!(canonical["status"], "ok");
                assert_eq!(output["isError"], true);
                assert_eq!(output["content"][1]["type"], "text");
                assert!(output["content"][1]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Screenshot unavailable:"));
            } else {
                assert_eq!(canonical["status"], "ok");
                assert_eq!(canonical["result"]["pid"], 1);
                assert_eq!(output["isError"], false);
                assert_eq!(output["content"][1]["type"], "image");
                assert_eq!(output["content"][1]["mimeType"], format!("image/{format}"));
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(output["content"][1]["data"].as_str().unwrap())
                    .unwrap();
                assert!(if format == "png" {
                    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                } else {
                    bytes.starts_with(b"\xff\xd8\xff")
                });
            }
            drop(controller);
            fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn typed_mcp_tools_expose_individual_operations_and_dispatch() {
        let (mut controller, path) = controller(Fake);
        let epoch = controller.epoch().to_owned();
        let replies = run(
            &mut controller,
            vec![
                initialize(),
                ready(),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_permissions","arguments":{"service_epoch":epoch}}}),
                json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"computer_acquire","arguments":{"request_id":"mcp-acq","service_epoch":epoch,"ttl_ms":5000,"allowed_bundle_ids":["com.apple.Notes"]}}}),
            ],
        );
        let tools = replies[1]["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "computer_execute_batch"));
        assert!(tools.iter().any(|t| t["name"] == "computer_observe"));
        assert_eq!(replies[2]["result"]["isError"], false);
        let acq: Value = serde_json::from_str(replies[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(acq["status"], "ok");
        assert!(acq["lease_id"].is_string());
        drop(controller);
        fs::remove_dir_all(path).unwrap();
    }
}
