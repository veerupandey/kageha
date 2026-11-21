//! Connection settings and scoped calls for the native MCP adapter.
use crate::{
    ui_store::{self as store, db_error, ApiResult},
    webui::Database,
};
use kageha_core::contracts::execution::{Control, ToolContext};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex, OnceLock},
};
pub(crate) const KIND: &str = "config:mcp:servers";
static POOLS: OnceLock<Mutex<HashMap<PathBuf, Arc<kageha_execution::mcp::Pool>>>> = OnceLock::new();
fn pool_owned(db: &Connection) -> io::Result<Arc<kageha_execution::mcp::Pool>> {
    let path = if let Some(path) = db.path().filter(|p| !p.is_empty()) {
        Path::new(path)
            .parent()
            .unwrap_or(Path::new("."))
            .join("components/mcp.sqlite")
    } else {
        let identity: String = db
            .query_row(
                "SELECT source FROM ui_policy_identity WHERE id=1",
                [],
                |r| r.get(0),
            )
            .map_err(io::Error::other)?;
        std::env::temp_dir().join(format!(
            "kageha-mcp-{}-{identity}/mcp.sqlite",
            std::process::id()
        ))
    };
    let mut pools = POOLS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| io::Error::other("MCP cache unavailable"))?;
    if let Some(pool) = pools.get(&path) {
        return Ok(pool.clone());
    }
    let pool = Arc::new(kageha_execution::mcp::Pool::open(&path)?);
    pools.insert(path, pool.clone());
    Ok(pool)
}
fn pool(db: &Database) -> io::Result<Arc<kageha_execution::mcp::Pool>> {
    {
        let db = db
            .lock()
            .map_err(|_| io::Error::other("Database unavailable"))?;
        pool_owned(&db)
    }
}
pub(crate) fn release_session(db: &Connection, session: &str) -> io::Result<()> {
    pool_owned(db)?.release(session)
}
pub(crate) fn erase_session(db: &Connection, session: &str) -> io::Result<()> {
    pool_owned(db)?.erase(session)
}
pub(crate) fn receipts(db: &Database, session: &str) -> io::Result<Value> {
    Ok(json!(pool(db)?.receipts(session)?))
}
fn runtime_config(db:&Database, value:&Value) -> ApiResult<kageha_execution::mcp::Config> {
    let mut config=kageha_execution::mcp::Config::from_legacy(value).map_err(|_|(400,"Invalid MCP configuration".into()))?;
    config.env.remove(crate::ui_extension_settings::ZOHO_ACCOUNT_LABEL);
    if crate::ui_extension_settings::extra_zoho_account(&config.id) {
        config.inherit_env = false;
    }
    if matches!(value["oauth"]["client_auth_method"].as_str(),Some("tls_client_auth"|"self_signed_tls_client_auth")) {
        let name=value["name"].as_str().ok_or((400,"MCP server identity is unavailable".into()))?;
        let pem=crate::ui_mcp_mtls::identity(db,name,value)?;
        return config.with_mutual_tls_identity(pem.as_str()).map_err(|_|(400,"Invalid mutual TLS identity".into()));
    }
    Ok(config)
}
pub(crate) fn invoke(
    db: &Database,
    session: &str,
    turn: &str,
    id: &str,
    config: &Value,
    tool: &str,
    args: Value,
    cancel: &AtomicBool,
) -> io::Result<Value> {
    let config = runtime_config(db,config).map_err(|(_,message)|io::Error::other(message))?;
    pool(db)?.exchange(
        &config,
        &ToolContext {
            session: session.into(),
            turn: turn.into(),
        },
        "tools/call",
        json!({"name":tool,"arguments":args}),
        Some(id),
        &Control {
            cancelled: cancel,
            deadline: None,
        },
    )
}

/// Resolve only an operator-configured protected mailbox adapter. The server's
/// advertised read-only annotation alone is deliberately not sufficient.
pub(crate) fn verification_mail_config(db: &Database, server: &str) -> io::Result<(Value, String)> {
    let row = catalog(db).map_err(|(_, e)| io::Error::other(e))?.into_iter()
        .find(|v| v["name"] == server && v["enabled"] == true && v["connected"] != false)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Protected mailbox is unavailable"))?;
    let tool = row["verification_mail_tool"].as_str().filter(|tool| read_only(&row, tool))
        .filter(|tool| row["tools"].as_array().is_some_and(|tools| tools.iter().any(|v| v["name"] == *tool)))
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "Protected mailbox adapter is not configured"))?;
    resolve(db, &tool_id(server, tool)).map_err(|(_, e)| io::Error::other(e))
}

pub(crate) fn verification_mail_read(db: &Database, session: &str, turn: &str, config: &Value,
    args: Value, cancel: &AtomicBool) -> io::Result<Value> {
    let config = runtime_config(db,config).map_err(|(_,message)|io::Error::other(message))?;
    pool(db)?.verification_mail_read(&config, &ToolContext { session: session.into(), turn: turn.into() },
        args, &Control { cancelled: cancel, deadline: None })
}
fn discover(db: &Database, config: &Value) -> ApiResult<Value> {
    let oauth = !config["oauth"].is_null() || config["extension_fields"].is_array();
    let config = runtime_config(db,config)?;
    let context = ToolContext {
        session: format!("catalog:{}", config.id),
        turn: "discovery".into(),
    };
    let pool = pool(db).map_err(db_error)?;
    let result = pool.exchange(
        &config,
        &context,
        "tools/list",
        json!({}),
        None,
        &Control {
            cancelled: &AtomicBool::new(false),
            deadline: None,
        },
    );
    let _ = pool.release(&context.session);
    result.map_err(|e| (502, if oauth { "MCP connection could not be verified".into() } else { e.to_string() }))
}
pub(crate) fn catalog(db: &Database) -> ApiResult<Vec<Value>> {
    let connection = db.lock().map_err(db_error)?;
    let mut rows = store::list(&connection, KIND).map_err(db_error)?;
    for row in &mut rows {
        let name = row["name"].as_str().unwrap_or("").to_owned();
        let ready = ["env", "headers"].iter().all(|field| {
            crate::ui_credentials::usable_or_anonymous(&connection, &format!("mcp:{name}:{field}"))
        });
        if !ready {
            row["connected"] = json!(false);
            row["connection_error"] = json!("Credentials are unavailable");
        } else if row["enabled"] == true && crate::ui_extension_settings::zoho_server(row)
            && crate::ui_extension_settings::zoho_verification(&connection, row)?
                .is_some_and(|status| status["state"] == "failed")
        {
            row["connected"] = json!(false);
            row["connection_error"] = json!("Zoho Mail could not verify the saved mailbox");
        }
        if !row["oauth"].is_null() {
            let (valid, pending) = crate::ui_mcp_oauth::authorization_state(&connection, &name, row).unwrap_or_default();
            row["oauth_authorized"] = json!(valid);
            row["oauth_pending"] = json!(pending.is_some());
            if let Some(pending) = pending {
                row["oauth_flow_id"] = pending["flow_id"].clone();
                row["oauth_flow_can_resume"] = json!(pending["claimed"] != true);
                row["connected"] = json!(false);
                row["connection_error"] = json!("MCP authorization is pending");
            } else if !valid {
                row["connected"] = json!(false);
                row["connection_error"] = json!("MCP authorization needs connection or recovery");
            }
        }
    }
    Ok(rows)
}
pub(crate) fn stored(connection: &Connection, name: &str) -> ApiResult<Value> {
    store::get(connection, KIND, name).map_err(db_error)?.ok_or((404,"MCP server not found".into()))
}

pub(crate) fn remove(db: &Database, name: &str) -> ApiResult<Value> {
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    let config = stored(&tx, name)?;
    if config["origin"] == "plugin" || config["extension_fields"].is_array()
        || crate::ui_extension_settings::extra_zoho_account(name)
    {
        return Err((409, "Remove this connection through its integration or plugin.".into()));
    }
    crate::ui_mcp_oauth::remove_authorization(&tx, name)?;
    for field in ["env", "headers"] {
        let credential = format!("mcp:{name}:{field}");
        if crate::ui_credentials::managed(&tx, &credential)? {
            crate::ui_credentials::delete(&tx, &credential)?;
        }
    }
    if crate::ui_extension_settings::zoho_server(&config) {
        crate::ui_extension_settings::forget_zoho_verification(&tx, name)?;
    }
    tx.execute("DELETE FROM ui_documents WHERE kind=? AND id=?", (KIND, name)).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    drop(connection);
    Ok(json!({"ok":true,"servers":catalog(db)?}))
}

pub(crate) fn save(db: &Database, payload: &Value, test: bool) -> ApiResult<Value> {
    save_impl(db, payload, test, false, false).map(|(view, _)| view)
}

pub(crate) fn import_configuration(db: &Database, source: &str) -> ApiResult<Value> {
    let input = crate::ui_credentials::SecretJson::new(serde_json::from_str(source)
        .map_err(|_| (400, "Enter valid MCP configuration JSON.".into()))?);
    let servers = input.as_object().filter(|object| object.len() == 1)
        .and_then(|object| object.get("mcpServers")).and_then(Value::as_object)
        .filter(|servers| !servers.is_empty() && servers.len() <= 16)
        .ok_or((400, "Import an mcpServers object with 1 to 16 servers.".into()))?;
    let mut rows = Vec::with_capacity(servers.len());
    for (name, server) in servers {
        if !crate::server::identifier(name) || name == "zoho-mail"
            || crate::ui_extension_settings::extra_zoho_account(name)
        {
            return Err((400, "Use a valid, standalone MCP server name.".into()));
        }
        let entry = server.as_object().ok_or((400, format!("Invalid configuration for {name}.")))?;
        let transport = match (entry.get("type"), entry.get("transport")) {
            (Some(_), Some(_)) => return Err((400, format!("Choose one transport field for {name}."))),
            (Some(value), _) | (_, Some(value)) => value.as_str().unwrap_or_default(),
            _ if server["command"].is_string() => "stdio",
            _ => "http",
        };
        let allowed = match transport {
            "stdio" => ["command", "args", "env"],
            "http" | "streamable_http" => ["url", "headers", "oauth"],
            _ => return Err((400, format!("{name} requires local stdio or streamable HTTP."))),
        };
        if entry.keys().any(|key| !matches!(key.as_str(), "type" | "transport") && !allowed.contains(&key.as_str())) {
            return Err((400, format!("{name} has options unsupported by its transport.")));
        }
        let mut row = json!({"id":name,"name":name,"transport":transport,
            "origin":"standalone","editable":true,"runtime_available":true,"enabled":false,"connected":false,"tools":[]});
        for field in ["command", "args", "url"] {
            if let Some(value) = entry.get(field) {
                row[field] = value.clone();
            }
        }
        let mut validation = row.clone();
        validation["env"] = server["env"].clone();
        validation["headers"] = server["headers"].clone();
        let validation = crate::ui_credentials::SecretJson::new(validation);
        kageha_execution::mcp::Config::from_legacy(&validation).map_err(|error| (400, format!("{name}: {error}")))?;
        if let Some(oauth) = entry.get("oauth") {
            crate::ui_mcp_oauth::endpoint(row["url"].as_str().unwrap_or_default())
                .map_err(|(code, error)| (code, format!("{name}: {error}")))?;
            if has_authorization_header(server) {
                return Err((400, format!("{name} has both OAuth and an Authorization header.")));
            }
            row["oauth"] = crate::ui_mcp_oauth::public_declaration(oauth)?;
        }
        rows.push((name, row, server));
    }
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(db_error)?;
    for (name, _, _) in &rows {
        if store::get(&tx, KIND, name).map_err(db_error)?.is_some() {
            return Err((409, format!("A connection named {name} already exists.")));
        }
    }
    for (name, mut row, server) in rows {
        if let Some(secret) = server["oauth"]["client_secret"].as_str().filter(|secret| !secret.is_empty()) {
            crate::ui_settings::save_secret(&tx, &format!("mcp:{name}:oauth-client"), secret)?;
        }
        row["env"] = server["env"].clone();
        row["headers"] = server["headers"].clone();
        store_configuration(&tx, name, &mut row)?;
    }
    tx.commit().map_err(db_error)?;
    drop(connection);
    Ok(json!({"ok":true,"servers":catalog(db)?}))
}

pub(crate) fn save_extension(db: &Database, payload: &Value, zoho_verified: bool) -> ApiResult<u64> {
    let (_, revision) = save_impl(db, payload, false, true, zoho_verified)?;
    revision.ok_or((500, "Could not confirm the saved extension revision.".into()))
}

fn save_impl(db: &Database, payload: &Value, test: bool, extension: bool, mut zoho_verified: bool) -> ApiResult<(Value, Option<u64>)> {
    if !payload["identity_pem"].is_null() || !payload["mutual_tls_identity"].is_null()
        || !payload["oauth"]["identity_pem"].is_null() || !payload["oauth"]["mutual_tls_identity"].is_null() {
        return Err((400,"Provision mutual TLS identities through the dedicated credential endpoint".into()));
    }
    if payload.get("require_oauth").is_some_and(|value| !value.is_boolean()) {
        return Err((400, "OAuth setup expects a boolean.".into()));
    }
    let name = store::text(payload, "name", 64)?.to_owned();
    let zoho_account = crate::ui_extension_settings::extra_zoho_account(&name);
    let zoho = zoho_account || name == "zoho-mail";
    if zoho_account && !extension {
        return Err((409, "Manage this Zoho Mail account in Integrations.".into()));
    }
    if zoho && payload.get("label").is_some() {
        return Err((400, "Save Zoho account labels in Integrations.".into()));
    }
    let expected = match payload.get("expected_revision") {
        None => None,
        Some(value) => Some(value.as_u64().ok_or((400,"Expected revision must be a nonnegative integer".into()))?),
    };
    let mut config = {
        let connection = db.lock().map_err(db_error)?;
        store::get(&connection, KIND, &name)
            .map_err(db_error)?
            .unwrap_or(json!({}))
    };
    let saved_revision = config["revision"].as_u64();
    if payload.get("extension_fields").is_some() {
        return Err((400,"Extension settings fields come from the installed manifest".into()));
    }
    if config["extension_fields"].is_array() && !extension
        && (!test || payload.as_object().is_none_or(|fields| fields.keys().any(|k| k != "name"))) {
        return Err((409,"Configure this plugin in Extensions".into()));
    }
    let plugin_owner = (config["origin"] == "plugin").then(|| config["plugin"].as_str().map(str::to_owned)).flatten();
    if expected.is_some_and(|revision| config["revision"].as_u64()!=Some(revision)) {
        return Err((409,"MCP configuration changed; review it again".into()));
    }
    for (key, value) in payload
        .as_object()
        .ok_or((400, "Expected MCP config".into()))?
    {
        if matches!(key.as_str(), "expected_revision" | "require_oauth") {continue;}
        config[key] = value.clone();
    }
    if payload["require_oauth"] == true {
        if saved_revision.is_some() || extension || test || zoho {
            return Err((409, "Use a new standalone server name for OAuth setup.".into()));
        }
        if !matches!(config["transport"].as_str(), Some("http" | "streamable_http")) {
            return Err((400, "OAuth requires a streamable HTTP server over HTTPS.".into()));
        }
        crate::ui_mcp_oauth::endpoint(config["url"].as_str().unwrap_or_default())?;
        if has_authorization_header(&config) {
            return Err((400, "Remove the custom Authorization header before setting up OAuth.".into()));
        }
        config["oauth"] = crate::ui_mcp_oauth::public_declaration(&json!({"dynamic_registration":true}))?;
        config["enabled"] = json!(false);
    }
    for field in ["env", "headers"] {
        if config[field].is_null() {
            let connection = db.lock().map_err(db_error)?;
            let credential_name = format!("mcp:{name}:{field}");
            if saved_revision.is_none() {
                // A new server cannot inherit credentials left by a removed server.
                if crate::ui_credentials::managed(&connection, &credential_name)? {
                    config[field] = json!({});
                }
                continue;
            }
            let saved = crate::ui_settings::secret(&connection, &credential_name)?;
            if saved.is_empty() && crate::ui_credentials::managed(&connection, &credential_name)? {
                return Err((403, "MCP credential is revoked or unavailable".into()));
            }
            if !saved.is_empty() {
                config[field] = serde_json::from_str(&saved).map_err(db_error)?;
            }
        }
    }
    if !crate::server::identifier(&name) {
        return Err((400, "Invalid MCP server name".into()));
    }
    if config.get("enabled").is_none() {
        config["enabled"] = json!(true)
    }
    let mut tools = if config["enabled"] == true || test {
        let mut authenticated = config.clone();
        crate::ui_mcp_oauth::authorize(db, &name, &mut authenticated)?;
        if let Some(revision)=expected {
            let connection=db.lock().map_err(db_error)?;
            if store::get(&connection,KIND,&name).map_err(db_error)?.and_then(|row|row["revision"].as_u64())!=Some(revision) {
                return Err((409,"MCP configuration changed before connection".into()));
            }
        }
        discover(db, &authenticated)?["tools"]
            .as_array()
            .cloned()
            .ok_or((502, "MCP tool list missing".into()))?
    } else {
        kageha_execution::mcp::Config::from_legacy(&config).map_err(|error| (400, error.to_string()))?;
        Vec::new()
    };
    if zoho_account {
        tools.retain(|tool| tool["name"].as_str().is_some_and(|tool| read_only(&config, tool)));
    }
    if let Some(fields) = config["extension_fields"].as_array() {
        for field in fields.iter().filter(|f| f["type"] == "password") {
            let Some(value) = field["env"].as_str().and_then(|key| config["env"][key].as_str()).filter(|v| !v.is_empty()) else { continue };
            if tools.iter().any(|tool| exposes_credential(tool,value)) {
                return Err((502,"The extension included a saved credential in its tool definitions".into()));
            }
        }
    }
    if tools.len() > 128 {
        return Err((400, "MCP server exposes too many tools".into()));
    }
    let mut names = std::collections::BTreeSet::new();
    for tool in &tools {
        let name = tool["name"]
            .as_str()
            .filter(|n| !n.is_empty() && n.len() <= 256 && !n.chars().any(char::is_control))
            .ok_or((502, "Invalid MCP tool name".into()))?;
        if !names.insert(name) || !tool["inputSchema"].is_object() {
            return Err((502, "Duplicate MCP tool or invalid input schema".into()));
        }
    }
    config["id"] = json!(name);
    config["tools"] = json!(tools);
    // Preserve existing plugin ownership; submitted configuration cannot forge it.
    if let Some(owner) = plugin_owner {
        config["origin"] = json!("plugin"); config["plugin"] = json!(owner);
    } else {
        config["origin"] = json!("standalone"); config["plugin"] = Value::Null;
    }
    if !extension && !test && config["enabled"] == true && crate::ui_extension_settings::zoho_server(&config) {
        crate::ui_extension_settings::require_zoho_mailbox(check_zoho(db, &config, false)?)?;
        zoho_verified = true;
    }
    config["editable"] = json!(true);
    config["runtime_available"] = json!(true);
    config["connected"] = json!(config["enabled"] == true || test);
    if !test {
        let mut connection = db.lock().map_err(db_error)?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(db_error)?;
        let current = store::get(&tx, KIND, &name).map_err(db_error)?;
        if current.as_ref().and_then(|row| row["revision"].as_u64()) != saved_revision {
            return Err((409, "MCP configuration changed during connection".into()));
        }
        if !extension && current.as_ref().is_some_and(|v| v["extension_fields"].is_array()) {
            return Err((409,"Configure this plugin in Extensions".into()));
        }
        if zoho {
            config["label"] = current.map_or(Value::Null, |row| row["label"].clone());
        }
        store_configuration(&tx, &name, &mut config)?;
        if zoho_verified {
            crate::ui_extension_settings::save_zoho_verification(&tx, &config, store::now(), "verified")?;
        }
        tx.commit().map_err(db_error)?;
    }
    Ok((
        json!({"ok":true,"tools":config["tools"],"servers":catalog(db)?,"message":"Native MCP connection verified"}),
        (!test).then(|| config["revision"].as_u64()).flatten(),
    ))
}

fn store_configuration(connection: &Connection, name: &str, config: &mut Value) -> ApiResult<()> {
    for field in ["env", "headers"] {
        if config[field].is_object() {
            let value = crate::ui_credentials::SecretJson::new(config[field].take());
            let secret = zeroize::Zeroizing::new((*value).to_string());
            crate::ui_settings::save_secret(connection, &format!("mcp:{name}:{field}"), &secret)?;
        }
    }
    *config = store::put(connection, KIND, name, config.clone()).map_err(db_error)?;
    Ok(())
}

fn has_authorization_header(config: &Value) -> bool {
    config["headers"].as_object().is_some_and(|headers| headers.keys().any(|key| key.eq_ignore_ascii_case("authorization")))
}
fn exposes_credential(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(value) => value == secret || (secret.len() >= 8 && value.contains(secret)),
        Value::Array(values) => values.iter().any(|value| exposes_credential(value,secret)),
        Value::Object(values) => values.iter().any(|(key,value)| key == secret
            || (secret.len() >= 8 && key.contains(secret)) || exposes_credential(value,secret)),
        _ => false,
    }
}

/// Match the Extensions test contract for saved connections and unsaved forms.
pub(crate) fn test_connection(db: &Database, payload: &Value) -> ApiResult<Value> {
    let result = if payload.get("saved_name").is_some() {
        let name = store::text(payload, "saved_name", 64)?;
        if !crate::server::identifier(name) {
            return Err((400, "Invalid MCP server name".into()));
        }
        let exists = {
            let connection = db.lock().map_err(db_error)?;
            store::get(&connection, KIND, name).map_err(db_error)?.is_some()
        };
        if !exists {
            return Err((404, "Saved MCP server not found".into()));
        }
        save(db, &json!({"name": name}), true)
    } else {
        save(db, payload, true)
    };
    let result = result?;
    let mut row = json!({"ok":true,"tools":result["tools"].as_array().map_or(0, Vec::len)});
    if payload["saved_name"] == "zoho-mail" {
        row["mailbox"] = crate::ui_extension_settings::test_saved_zoho(db, "zoho-mail", false)?;
    }
    Ok(json!({"ok":true,"tools":result["tools"],"servers":[row]}))
}

pub(crate) fn check_zoho(db: &Database, config: &Value, include_mailboxes: bool) -> ApiResult<Value> {
    crate::ui_extension_settings::require_zoho_connector(config)?;
    let config = runtime_config(db, config)?;
    let control = Control { cancelled: &AtomicBool::new(false), deadline: None };
    let session = format!("settings:zoho-mail:{}", uuid::Uuid::new_v4());
    let result = pool(db).map_err(db_error)?.exchange(
        &config,
        &ToolContext { session: session.clone(), turn: "status".into() },
        "tools/call",
        json!({"name":"zoho_status","arguments":{"summaryOnly":true,"includeMailboxes":true}}),
        Some("check"),
        &control,
    ).map_err(|_| (502, "Could not check the Zoho mailbox".into()));
    let _ = pool(db).and_then(|pool| pool.erase(&session));
    let result = result?;
    let structured = result.get("structuredContent").cloned().or_else(|| {
        result["content"].as_array()?.first()?.get("text")?.as_str()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
    }).unwrap_or_default();
    if structured["ok"] != true {
        let error = match structured["error"]["verificationCode"].as_str() {
            Some("client") => "Zoho rejected the client credentials for this data center.",
            Some("token") => "Zoho rejected the refresh token. Supply a valid token or generate a new authorization code.",
            Some("scope") => "Zoho denied mailbox access. Check the requested read permissions.",
            _ => return Err((502, "Zoho could not verify the mailbox. Check the data center and try again.".into())),
        };
        return Ok(json!({"connected":false,"error":error}));
    }
    let info = &structured["data"];
    if info["connected"].as_bool().is_none() {
        return Err((502, "Zoho did not return a mailbox verification result.".into()));
    }
    let missing: Vec<_> = ["ZOHO_CLIENT_ID", "ZOHO_CLIENT_SECRET", "ZOHO_REFRESH_TOKEN"]
        .into_iter()
        .filter(|key| info["missingSettings"].as_array().is_some_and(|items| items.iter().any(|item| item == key)))
        .collect();
    let mut response = json!({"connected":info["connected"] == true && info["accountCount"].as_u64().unwrap_or(0) > 0,
        "configured":info["configured"] == true,"missing_settings":missing});
    if include_mailboxes {
        let mailboxes: Vec<_> = info["mailboxes"].as_array().into_iter().flatten().take(100).filter_map(|row| {
            let id = row["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_digit()))?;
            let label = row["label"].as_str().unwrap_or(id).chars().filter(|c| !c.is_control()).take(160).collect::<String>();
            Some(json!({"id":id,"label":label}))
        }).collect();
        response["mailboxes"] = json!(mailboxes);
    }
    if let Some(issue) = info["verificationError"].as_str() {
        response["error"] = json!(match issue {
            "no_mailbox" => "The Zoho account has no accessible mailbox.",
            "mailbox_unavailable" => "The selected default mailbox is unavailable in Zoho.",
            "folder_access" => "Zoho denied access to mailbox folders. Check ZohoMail.folders.READ.",
            "message_access" => "Zoho denied access to mailbox messages. Check ZohoMail.messages.READ.",
            "messages_unavailable" => return Err((502, "Zoho could not list mailbox messages. Try again.".into())),
            _ => return Err((502, "Zoho could not read the mailbox folders. Try again.".into())),
        });
    }
    Ok(response)
}

/// Activate only the precise configuration that was inspected before a handoff.
pub(crate) fn activate(db:&Database,name:&str,expected_revision:u64)->ApiResult<Value> {
    let current={let connection=db.lock().map_err(db_error)?;store::get(&connection,KIND,name).map_err(db_error)?.ok_or((404,"MCP server not found".into()))?};
    if !matches!(current["transport"].as_str(),Some("http"|"streamable_http")) || current["oauth"].is_null() {
        return Err((403,"Automatic activation requires an OAuth HTTP MCP server".into()));
    }
    save(db,&json!({"name":name,"enabled":true,"expected_revision":expected_revision}),false)
}
/// The model-facing definitions of every usable MCP tool, for discovery and for
/// resolving `mcp_call` targets. They are not added to the tool list: the model reaches
/// them through `mcp_call` (design section 4). Each carries Host-only fields that must
/// not be sent to the model: `discovery_alias` (`server::tool`), `mcp_server` and
/// `mcp_tool` (the `mcp_call` arguments), `mcp_connected` (a recorded successful
/// connection), and `mcp_read_only` (the operator's effect classification).
pub(crate) fn tool_specs(db: &Database) -> Vec<Value> {
    let mut specs = Vec::new();
    for server in catalog(db)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s["enabled"] == true && s["connected"] != false)
    {
        let name = server["name"].as_str().unwrap_or("");
        if let Ok(tools) = kageha_execution::mcp::specs(
            name,
            server["tools"].as_array().map(Vec::as_slice).unwrap_or(&[]),
        ) {
            for (mut spec, raw) in tools.into_iter().zip(server["tools"].as_array().into_iter().flatten()) {
                let tool = raw["name"].as_str().unwrap_or("");
                spec["discovery_alias"] = json!(format!("{name}::{tool}"));
                spec["mcp_server"] = json!(name);
                spec["mcp_tool"] = json!(tool);
                spec["mcp_connected"] = json!(server["connected"] == true);
                spec["mcp_read_only"] = json!(read_only(&server, tool));
                specs.push(spec);
            }
        }
    }
    specs
}
/// Whether the server's configuration tags `tool` read-only. Only the operator's
/// `read_only_tools` list counts; server-provided annotations are not trusted.
pub(crate) fn read_only(server: &Value, tool: &str) -> bool {
    server["read_only_tools"].as_array().is_some_and(|tools| tools.iter().any(|name| name == tool))
}
use kageha_execution::mcp::tool_id;
pub(crate) fn resolve(db: &Database, name: &str) -> ApiResult<(Value, String)> {
    for server in catalog(db)?.into_iter().filter(|v| v["enabled"] == true) {
        for tool in server["tools"].as_array().into_iter().flatten() {
            let original = tool["name"].as_str().unwrap_or("");
            if tool_id(server["name"].as_str().unwrap_or(""), original) == name {
                let mut config = server.clone();
                let connection = db.lock().map_err(db_error)?;
                for field in ["env", "headers"] {
                    let credential_name =
                        format!("mcp:{}:{field}", server["name"].as_str().unwrap_or(""));
                    let saved = crate::ui_settings::secret(&connection, &credential_name)?;
                    if saved.is_empty()
                        && crate::ui_credentials::managed(&connection, &credential_name)?
                    {
                        return Err((403, "MCP credential is revoked or unavailable".into()));
                    }
                    if !saved.is_empty() {
                        config[field] = serde_json::from_str(&saved).map_err(db_error)?;
                    }
                }
                drop(connection);
                crate::ui_mcp_oauth::authorize(db, server["name"].as_str().unwrap_or(""), &mut config)?;
                return Ok((config, original.into()));
            }
        }
    }
    Err((404, "MCP tool is no longer available".into()))
}
#[cfg(test)]
mod credential_tests {
    use super::*;

    #[test]
    fn removing_a_standalone_connection_cannot_transfer_its_credentials() {
        let connection = Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        crate::ui_credentials::initialize(&connection).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let setup = json!({"name":"fixture","transport":"http","url":"https://example.test/mcp","enabled":false});
        let mut authenticated = setup.clone();
        authenticated["headers"] = json!({"Authorization":"Bearer old-credential"});
        save(&db, &authenticated, false).unwrap();
        store::put(&*db.lock().unwrap(), KIND, "plugin-fixture", json!({"name":"plugin-fixture",
            "origin":"plugin","plugin":"example","enabled":false})).unwrap();
        assert_eq!(remove(&db, "plugin-fixture").unwrap_err().0, 409);
        assert!(remove(&db, "fixture").unwrap()["servers"].as_array().unwrap().iter()
            .all(|server| server["name"] != "fixture"));
        assert!(crate::ui_settings::secret(&*db.lock().unwrap(), "mcp:fixture:headers").unwrap().is_empty());

        save(&db, &setup, false).unwrap();
        assert_eq!(crate::ui_settings::secret(&*db.lock().unwrap(), "mcp:fixture:headers").unwrap(), "{}");
    }

    #[test]
    fn inline_mutual_tls_key_material_is_never_saved_as_config() {
        let connection=rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();crate::ui_credentials::initialize(&connection).unwrap();
        let db=crate::agent_host::DatabaseState::open(connection).unwrap();
        for payload in [json!({"name":"fixture","identity_pem":"PRIVATE-CANARY"}),
            json!({"name":"fixture","oauth":{"mutual_tls_identity":"PRIVATE-CANARY"}})] {
            assert!(save(&db,&payload,false).is_err());
        }
        let connection=db.lock().unwrap();
        assert!(store::get(&connection,KIND,"fixture").unwrap().is_none());
    }
    #[test]
    fn editing_plugin_mcp_preserves_real_owner_and_cannot_forge_one() {
        let connection=rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();crate::ui_credentials::initialize(&connection).unwrap();
        store::put(&connection,KIND,"plugin-example-server",json!({"name":"plugin-example-server","origin":"plugin",
            "plugin":"example","enabled":false,"transport":"http","url":"https://example.test/mcp","tools":[]})).unwrap();
        let db=crate::agent_host::DatabaseState::open(connection).unwrap();
        save(&db,&json!({"name":"plugin-example-server","enabled":false,"plugin":"attacker","origin":"standalone"}),false).unwrap();
        let item=catalog(&db).unwrap().into_iter().find(|item|item["name"]=="plugin-example-server").unwrap();
        assert_eq!(item["origin"],"plugin");assert_eq!(item["plugin"],"example");
        save(&db,&json!({"name":"unrelated","enabled":false,"plugin":"example","origin":"plugin","transport":"http","url":"https://example.test/mcp"}),false).unwrap();
        let item=catalog(&db).unwrap().into_iter().find(|item|item["name"]=="unrelated").unwrap();
        assert_eq!(item["origin"],"standalone");assert!(item["plugin"].is_null());
    }
    #[test]
    fn activation_rejects_stale_configuration_before_dispatch() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        crate::ui_credentials::initialize(&connection).unwrap();
        store::put(&connection, KIND, "plugin-example-server", json!({"name":"plugin-example-server", "origin":"plugin",
            "plugin":"example", "enabled":false, "transport":"http", "url":"https://api.githubcopilot.com/mcp",
            "oauth":{"client_id":"client", "callback_url":"http://127.0.0.1:12799/callback"}})).unwrap();
        let revision = store::get(&connection, KIND, "plugin-example-server").unwrap().unwrap()["revision"].as_u64().unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        assert_eq!(activate(&db,"plugin-example-server",revision + 1).unwrap_err().0, 409);
        assert_eq!(catalog(&db).unwrap()[0]["enabled"], false);
    }
    #[test]
    fn revocation_blocks_mcp_resolution_before_process_dispatch() {
        let db = Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        crate::ui_credentials::initialize(&db).unwrap();
        store::put(
            &db,
            KIND,
            "fixture",
            json!({"id":"fixture","name":"fixture","enabled":true,"tools":[{"name":"echo"}]}),
        )
        .unwrap();
        crate::ui_settings::save_secret(&db, "mcp:fixture:env", "{\"TOKEN\":\"CANARY\"}").unwrap();
        crate::ui_credentials::delete(&db, "mcp:fixture:env").unwrap();
        let db = crate::agent_host::DatabaseState::open(db).unwrap();
        assert_eq!(
            resolve(&db, &tool_id("fixture", "echo")).unwrap_err().0,
            403
        );
    }
}
