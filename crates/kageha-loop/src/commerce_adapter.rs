//! Adapter for the installed, owner-configured Shopify and Meta integrations.
use crate::{server, ui_store::ApiResult};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use tiny_http::{Header, Method, Request, Response};

const LIMIT: u64 = 256 * 1024;
static GATE: Mutex<()> = Mutex::new(());

fn paths() -> Option<(PathBuf, PathBuf)> {
    let executable = PathBuf::from(std::env::var_os("KAGEHA_COMMERCE_PYTHON")?);
    let bridge = PathBuf::from(std::env::var_os("KAGEHA_COMMERCE_BRIDGE")?);
    (executable.is_absolute() && bridge.is_absolute() && executable.is_file() && bridge.is_file())
        .then_some((executable, bridge))
}

pub(crate) fn configured() -> bool {
    paths().is_some()
}

fn invoke(call: Value) -> ApiResult<Value> {
    let (python, script) = paths().ok_or((
        503,
        "Commerce integrations are unavailable on this host".into(),
    ))?;
    // Legacy adapters coordinate credential refresh and queues inside a process.
    // Serialize subprocess calls as well so two updates cannot overwrite a record.
    let _guard = GATE
        .lock()
        .map_err(|_| (503, "Commerce adapter is unavailable".into()))?;
    let mut child = Command::new(python)
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| (503, "Could not start the commerce adapter".into()))?;
    let input =
        serde_json::to_vec(&call).map_err(|_| (400, "Invalid integration request".into()))?;
    let result = (|| {
        child
            .stdin
            .take()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write_all(&input)?;
        let mut reply = Vec::new();
        child
            .stdout
            .take()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .take(LIMIT + 1)
            .read_to_end(&mut reply)?;
        if reply.len() as u64 > LIMIT {
            return Err(io::Error::other("oversized commerce response"));
        }
        serde_json::from_slice(&reply).map_err(io::Error::other)
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let completed = child.wait().is_ok_and(|status| status.success());
    if completed {
        result.map_err(|_| (502, "Invalid response from the commerce adapter".into()))
    } else {
        Err((502, "The commerce adapter did not complete".into()))
    }
}

fn route_path(url: &str) -> &str {
    url.split('?').next().unwrap_or("")
}

pub(crate) fn handles(url: &str) -> bool {
    configured()
        && route_path(url)
            .strip_prefix("/api/integrations/")
            .is_some_and(|rest| {
                matches!(
                    rest.split('/').next(),
                    Some("shopify" | "meta" | "instagram" | "social")
                )
            })
}

pub(crate) fn public(request: &Request) -> bool {
    let path = route_path(request.url());
    handles(path)
        && match request.method() {
            Method::Get => matches!(
                path,
                "/api/integrations/shopify/callback"
                    | "/api/integrations/meta/callback"
                    | "/api/integrations/instagram/callback"
                    | "/api/integrations/meta/webhook"
            ),
            Method::Post => matches!(
                path,
                "/api/integrations/shopify/webhook"
                    | "/api/integrations/meta/webhook"
                    | "/api/integrations/meta/deauthorize"
                    | "/api/integrations/meta/delete-data"
            ),
            _ => false,
        }
}

pub(crate) fn handle(mut request: Request) -> io::Result<()> {
    let headers: serde_json::Map<String, Value> = request
        .headers()
        .iter()
        .filter(|header| {
            header
                .field
                .as_str()
                .as_str()
                .to_ascii_lowercase()
                .starts_with("x-shopify-")
                || header.field.equiv("X-Hub-Signature-256")
        })
        .map(|header| {
            (
                header.field.as_str().as_str().to_ascii_lowercase(),
                json!(header.value.as_str()),
            )
        })
        .collect();
    let mut payload = String::new();
    request
        .as_reader()
        .take(LIMIT / 2 + 1)
        .read_to_string(&mut payload)?;
    if payload.len() as u64 > LIMIT / 2 {
        server::response(
            request,
            413,
            json!({"error":"Integration request is too large"}),
        );
        return Ok(());
    }
    match invoke(json!({"kind":"route","method":request.method().as_str(),
        "url":request.url(),"headers":headers,"body":payload}))
    {
        Ok(reply) if reply["body"].is_string() => {
            let mime = reply["type"].as_str().unwrap_or("application/json");
            let mut response = Response::from_string(reply["body"].as_str().unwrap_or(""))
                .with_status_code(reply["status"].as_u64().unwrap_or(502) as u16)
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
            if let Ok(header) = Header::from_bytes("Content-Type", mime) {
                response.add_header(header);
            }
            let _ = request.respond(response);
        }
        Ok(reply) => server::response(
            request,
            reply["status"].as_u64().unwrap_or(502) as u16,
            json!({"error":reply["error"]}),
        ),
        Err((status, error)) => server::response(request, status, json!({"error":error})),
    }
    Ok(())
}

pub(crate) fn tool(agent: &str, action: &str, arguments: &Value) -> io::Result<String> {
    let app = arguments["app"]
        .as_str()
        .filter(|app| matches!(*app, "meta" | "shopify"))
        .ok_or_else(|| io::Error::other("Choose meta or shopify"))?;
    let reply = invoke(
        json!({"kind":"tool","app":app,"agent":agent,"action":action,"arguments":arguments}),
    )
    .map_err(|(_, error)| io::Error::other(error))?;
    if reply["status"] != 200 {
        return Err(io::Error::other(
            reply["error"].as_str().unwrap_or("Integration failed"),
        ));
    }
    let effect = if action == "prepare" {
        match reply["value"]["status"].as_str() {
            Some("review") => "pending_owner_review",
            Some("done") => "provider_confirmed",
            _ => "check_existing_action",
        }
    } else {
        "read"
    };
    Ok(
        json!({"result":reply["value"],"external_content_untrusted":true,"effect":effect})
            .to_string(),
    )
}
