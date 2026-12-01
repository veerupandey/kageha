//! Outbound capture worker. Its credential can only claim jobs assigned to this device.
use crate::ui_capture_devices::{valid_bundle, App};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    error::Error,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};
use url::Url;

#[derive(Deserialize, Serialize)]
struct Device {
    origin: String,
    id: String,
    secret: String,
    apps: Vec<App>,
}

fn origin(value: &str) -> Result<Url, Box<dyn Error>> {
    let url = Url::parse(value)?;
    if (url.scheme() != "https"
        && !(url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err("Use an HTTPS Kageha origin, or a numeric loopback HTTP origin".into());
    }
    Ok(url)
}

fn client() -> reqwest::Result<Client> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
}

fn post(
    client: &Client,
    origin: &Url,
    route: &str,
    token: &str,
    device: Option<&str>,
    body: &Value,
) -> Result<Value, (u16, String)> {
    let endpoint = origin.join(route).map_err(|e| (400, e.to_string()))?;
    let mut call = client.post(endpoint).bearer_auth(token).json(body);
    if let Some(device) = device {
        call = call.header("X-Kageha-Capture-Device", device);
    }
    let reply = call
        .send()
        .map_err(|_| (503, "Kageha backend unavailable".into()))?;
    let code = reply.status().as_u16();
    let mut bytes = Vec::new();
    reply
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| (502, "Invalid capture response".into()))?;
    if bytes.len() > 65536 {
        return Err((502, "Invalid capture response".into()));
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| (code, "Invalid capture response".into()))?;
    if (200..300).contains(&code) {
        Ok(value)
    } else {
        Err((
            code,
            value["error"]
                .as_str()
                .unwrap_or("Capture request failed")
                .into(),
        ))
    }
}

pub fn command(args: &[String]) -> Result<(), Box<dyn Error>> {
    match args {
        [op, url, owner_token_path, config, label, rest @ ..] if op == "enroll" && !rest.is_empty() => {
            let url=origin(url)?;
            let apps = rest.iter().map(|entry| {
                let (id,name)=entry.split_once('=').ok_or("Each app needs BUNDLE_ID=DISPLAY_NAME")?;
                if !valid_bundle(id) || name.trim().is_empty() {return Err("Invalid app bundle or display name");}
                Ok(App{id:id.into(),name:name.into()})
            }).collect::<Result<Vec<_>,_>>()?;
            let token=std::fs::read_to_string(owner_token_path)?;
            let mut output=OpenOptions::new().create_new(true).write(true).mode(0o600).open(config)?;
            let registered = match post(&client()?,&url,"/api/capture-devices",token.trim(),None,
                &json!({"op":"enroll","label":label,"apps":apps})) {
                Ok(value)=>value,
                Err((_,error))=>{
                    drop(output);
                    let _=std::fs::remove_file(config);
                    return Err(error.into());
                }
            };
            let id=registered["id"].as_str().ok_or("Missing device identity")?;
            let secret=registered["secret"].as_str().ok_or("Missing device credential")?;
            serde_json::to_writer(&mut output,&Device{origin:url.to_string(),id:id.into(),secret:secret.into(),apps})?;
            output.sync_all()?;
            println!("Enrolled {label} ({id}).");
            Ok(())
        }
        [op, config] if op=="run" => {
            let config=Path::new(config);
            let file=OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(config)?;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err("Capture device settings must be private (mode 0600)".into());
            }
            let settings: Device=serde_json::from_reader(file.take(65536))?;
            run(settings,config)
        }
        _ => Err("Usage: kageha-loop capture-device enroll ORIGIN OWNER_TOKEN_FILE DEVICE_FILE DEVICE_NAME BUNDLE_ID=APP_NAME [...] | kageha-loop capture-device run DEVICE_FILE".into())
    }
}

#[cfg(all(target_os = "macos", feature = "computer"))]
fn run(settings: Device, config: &Path) -> Result<(), Box<dyn Error>> {
    use kageha_computer::client::ComputerClient;
    let url = origin(&settings.origin)?;
    let client = client()?;
    let helper=std::env::var_os("KAGEHA_COMPUTER_BIN").map(std::path::PathBuf::from)
        .or_else(||std::env::var_os("HOME").map(std::path::PathBuf::from).map(|home|
            home.join(".local/share/kageha/computer/Kageha Computer.app/Contents/MacOS/kageha-computer")))
        .ok_or("Set KAGEHA_COMPUTER_BIN to the installed Mac computer helper")?;
    if !helper.is_absolute() || !helper.is_file() {
        return Err("Install the Mac computer helper or set KAGEHA_COMPUTER_BIN".into());
    }
    let config = config.canonicalize()?;
    let run_dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let temporary = run_dir.path().canonicalize()?;
    let journal = temporary.join("captures.sqlite");
    let mut local: Option<ComputerClient> = None;
    while config.exists() {
        let claim = match post(
            &client,
            &url,
            "/api/capture-device/claim",
            &settings.secret,
            Some(&settings.id),
            &json!({}),
        ) {
            Ok(reply) => reply["capture"].clone(),
            Err((401, error)) => return Err(error.into()),
            Err(_) => {
                std::thread::sleep(Duration::from_secs(10));
                continue;
            }
        };
        if claim.is_null() {
            std::thread::sleep(Duration::from_secs(3));
            continue;
        }
        let app = claim["app_id"]
            .as_str()
            .filter(|id| settings.apps.iter().any(|app| app.id == *id));
        let result = if let Some(app) = app {
            if local.as_ref().is_none_or(|helper| helper.is_closed()) {
                local =
                    ComputerClient::launch(&helper, &journal, &settings.id, "scheduled-capture")
                        .ok();
            }
            match &mut local {
                Some(helper) => capture(helper, app, claim["window_title"].as_str(), &temporary),
                None => Err("helper"),
            }
        } else {
            Err("app")
        };
        let mut reply = json!({"turn":claim["turn"],"lease":claim["lease"]});
        match result {
            Ok((jpeg, captured_at)) => {
                reply["jpeg"] = json!(data_encoding::BASE64.encode(&jpeg));
                reply["captured_at"] = json!(captured_at);
            }
            Err(reason) => reply["reason"] = json!(reason),
        }
        for retry in 0..3 {
            match post(
                &client,
                &url,
                "/api/capture-device/complete",
                &settings.secret,
                Some(&settings.id),
                &reply,
            ) {
                Ok(_) | Err((409, _)) => break,
                Err((401, error)) => return Err(error.into()),
                Err((code, _)) if code < 500 => break,
                Err(_) if retry < 2 => std::thread::sleep(Duration::from_secs(2)),
                Err(_) => break,
            }
        }
    }
    Ok(())
}

#[cfg(not(all(target_os = "macos", feature = "computer")))]
fn run(_settings: Device, _config: &Path) -> Result<(), Box<dyn Error>> {
    Err("The capture worker requires macOS and the Kageha computer helper".into())
}

#[cfg(all(target_os = "macos", feature = "computer"))]
fn capture(
    helper: &mut kageha_computer::client::ComputerClient,
    app: &str,
    title: Option<&str>,
    temporary: &Path,
) -> Result<(Vec<u8>, i64), &'static str> {
    fn call(
        helper: &mut kageha_computer::client::ComputerClient,
        operation: &str,
        args: Value,
    ) -> Result<Value, &'static str> {
        let reply = helper
            .call(operation, args, &uuid::Uuid::new_v4().simple().to_string())
            .map_err(|_| "helper")?;
        if reply["status"] != "ok" || !reply["result"].is_object() {
            return Err("helper");
        }
        Ok(reply["result"].clone())
    }
    if call(helper, "activity", json!({}))?["screen_locked"] != false {
        return Err("locked");
    }
    if call(helper, "permissions", json!({}))?["screen_recording"] != true {
        return Err("permission");
    }
    let apps = call(helper, "list_apps", json!({}))?;
    let mut eligible = apps["apps"]
        .as_array()
        .ok_or("app")?
        .iter()
        .filter(|item| item["running"] == true && item["bundle_id"] == app);
    let pid = eligible
        .next()
        .and_then(|item| item["pid"].as_u64())
        .ok_or("app")?;
    if eligible.next().is_some() {
        return Err("app");
    }
    let windows = call(helper, "list_windows", json!({"pid":pid}))?;
    let mut eligible = windows["windows"]
        .as_array()
        .ok_or("window")?
        .iter()
        .filter(|item| {
            item["is_on_screen"] == true && title.is_none_or(|title| item["title"] == title)
        });
    let window = eligible
        .next()
        .and_then(|item| item["window_id"].as_u64())
        .ok_or("window")?;
    if eligible.next().is_some() {
        return Err("window");
    }
    let captured=call(helper,"inspect",json!({"pid":pid,"window_id":window,"expected_bundle_id":app,
        "include_screenshot":true,"include_accessibility_tree":false,"include_marks":false,"max_image_dimension":1920})).map_err(|_|"window")?;
    let captured_at = crate::ui_schedules::timestamp();
    let path = Path::new(captured["screenshot_file_path"].as_str().ok_or("window")?);
    let safe_root = temporary.join("captures.sqlite.captures");
    if path.parent() != Some(safe_root.as_path()) {
        return Err("helper");
    }
    let verified = captured["pid"] == pid
        && captured["window_id"] == window
        && captured["bundle_id"] == app
        && title.is_none_or(|title| captured["window_title"] == title);
    let locked = call(helper, "activity", json!({}))
        .map(|state| state["screen_locked"] != false)
        .unwrap_or(true);
    let result = (|| {
        if !verified {
            return Err("window");
        }
        if locked {
            return Err("locked");
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|_| "window")?;
        let mut jpeg = Vec::new();
        let max = crate::ui_capture_devices::MAX_IMAGE_BYTES;
        file.take((max + 1) as u64)
            .read_to_end(&mut jpeg)
            .map_err(|_| "window")?;
        if jpeg.is_empty() || jpeg.len() > max {
            return Err("window");
        }
        Ok((jpeg, captured_at))
    })();
    let _ = std::fs::remove_file(path);
    result
}
