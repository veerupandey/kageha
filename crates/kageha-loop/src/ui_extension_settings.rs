//! Settings rendered by Kageha from the installed extension's approved schema.
use crate::{
    native_io, server,
    ui_credentials::SecretJson,
    ui_mcp, ui_settings,
    ui_store::{self as store, db_error, ApiResult},
    webui::{self, Database},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{collections::BTreeSet, io, path::Path, sync::atomic::AtomicBool, time::Duration};
use crate::http::{Method, Request};

const PREFIX: &str = "/api/extensions/settings";
const ZOHO: &str = "zoho-mail";
const ZOHO_VERIFICATION: &str = "zoho-mailbox-verification";
const ZOHO_INSTALL_HELP: &str = "Ask your workspace administrator to install and register the read-only Zoho Mail connector.";
const ZOHO_MISSING_FILES: &str = "The registered Zoho Mail connector files are missing. Ask your workspace administrator to restore them.";
pub(crate) const ZOHO_ACCOUNT_LABEL: &str = "KAGEHA_ZOHO_MAILBOX_LABEL";
const REGIONS: [(&str, &str); 9] = [
    ("us", "https://accounts.zoho.com"),
    ("eu", "https://accounts.zoho.eu"),
    ("in", "https://accounts.zoho.in"),
    ("au", "https://accounts.zoho.com.au"),
    ("jp", "https://accounts.zoho.jp"),
    ("ca", "https://accounts.zohocloud.ca"),
    ("cn", "https://accounts.zoho.com.cn"),
    ("ae", "https://accounts.zoho.ae"),
    ("sa", "https://accounts.zoho.sa"),
];
const ZOHO_READ_TOOLS: [&str; 6] = [
    "zoho_status",
    "zoho_list_accounts",
    "zoho_list_folders",
    "zoho_list_messages",
    "zoho_search_messages",
    "zoho_get_message",
];

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Field {
    key: String,
    title: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    default: Value,
    env: String,
}

fn invalid() -> io::Error {
    io::Error::other("Invalid plugin userConfig or MCP environment binding")
}

fn env_key(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_uppercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && ![
            "KAGEHA_",
            "DYLD_",
            "LD_",
            "NODE_",
            "PYTHON",
            "RUBY",
            "PERL",
            "BASH_",
            "GIT_",
            "SSL_",
            "CURL_",
            "HTTP_",
            "HTTPS_",
            "ALL_PROXY",
            "NO_PROXY",
        ]
        .iter()
        .any(|p| name.starts_with(p))
        && !matches!(
            name,
            "PATH" | "HOME" | "PWD" | "SHELL" | "ENV" | "ZDOTDIR" | "TMPDIR" | "IFS"
        )
}

fn accepts(field: &Field, value: &Value) -> bool {
    if field.kind == "boolean" {
        return value.is_boolean();
    }
    value.as_str().is_some_and(|v| {
        v.len() <= 4096
            && !v.chars().any(char::is_control)
            && (!field.required || !v.trim().is_empty())
            && (field.options.is_empty() || field.options.iter().any(|option| option == v))
    })
}

pub(crate) fn declaration(schema: &Value, bindings: &Value) -> io::Result<Vec<Field>> {
    if bindings.is_null() {
        return Ok(Vec::new());
    }
    let schema = schema.as_object().ok_or_else(invalid)?;
    let bindings = bindings
        .as_object()
        .filter(|v| !v.is_empty() && v.len() <= 24)
        .ok_or_else(invalid)?;
    let mut used = BTreeSet::new();
    let mut fields = Vec::new();
    for (env, template) in bindings {
        let key = template
            .as_str()
            .and_then(|v| v.strip_prefix("${user_config."))
            .and_then(|v| v.strip_suffix('}'))
            .filter(|v| server::identifier(v))
            .ok_or_else(invalid)?;
        if !env_key(env) || !used.insert(key) {
            return Err(invalid());
        }
        let definition = schema
            .get(key)
            .and_then(Value::as_object)
            .ok_or_else(invalid)?;
        if definition.keys().any(|k| {
            !matches!(
                k.as_str(),
                "type" | "title" | "description" | "required" | "sensitive" | "options" | "default"
            )
        }) {
            return Err(invalid());
        }
        for flag in ["required", "sensitive"] {
            if definition.get(flag).is_some_and(|v| !v.is_boolean()) {
                return Err(invalid());
            }
        }
        let title = definition
            .get("title")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty() && v.len() <= 100 && !v.chars().any(char::is_control))
            .ok_or_else(invalid)?;
        let description = definition
            .get("description")
            .map(|v| {
                v.as_str()
                    .filter(|v| v.len() <= 400 && !v.chars().any(char::is_control))
                    .ok_or_else(invalid)
            })
            .transpose()?
            .unwrap_or("");
        let sensitive = definition
            .get("sensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let options: Vec<String> = definition
            .get("options")
            .map(|v| serde_json::from_value(v.clone()).map_err(|_| invalid()))
            .transpose()?
            .unwrap_or_default();
        if options.len() > 24
            || options
                .iter()
                .any(|v| v.is_empty() || v.len() > 80 || v.chars().any(char::is_control))
            || options.iter().collect::<BTreeSet<_>>().len() != options.len()
        {
            return Err(invalid());
        }
        let kind = match definition.get("type").and_then(Value::as_str) {
            Some("string") if sensitive && options.is_empty() => "password",
            Some("string") if !sensitive && !options.is_empty() => "select",
            Some("string") if !sensitive => "text",
            Some("boolean") if !sensitive && options.is_empty() => "boolean",
            _ => return Err(invalid()),
        };
        let field = Field {
            key: key.into(),
            title: title.into(),
            kind: kind.into(),
            description: description.into(),
            required: definition
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            options,
            default: definition.get("default").cloned().unwrap_or(Value::Null),
            env: env.into(),
        };
        if !field.default.is_null() && (sensitive || !accepts(&field, &field.default)) {
            return Err(invalid());
        }
        fields.push(field);
    }
    Ok(fields)
}

pub(crate) fn extra_zoho_account(id: &str) -> bool {
    id.strip_prefix("zoho-mail-").is_some_and(|key| {
        key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

pub(crate) fn zoho_server(server: &Value) -> bool {
    (server["name"] == ZOHO || server["name"].as_str().is_some_and(extra_zoho_account))
        && server["origin"] == "standalone"
        && server["transport"] == "stdio"
        && server["command"] == "/usr/bin/env"
        && server["args"].as_array().is_some_and(|args| {
            args.first()
                .is_some_and(|arg| arg == "KAGEHA_ZOHO_READ_ONLY=1")
                && args
                    .last()
                    .and_then(Value::as_str)
                    .is_some_and(|arg| arg.ends_with("/zoho-mail-mcp/src/server.js"))
        })
}

pub(crate) fn require_zoho_connector(config: &Value) -> ApiResult<()> {
    let script = config["args"].as_array().and_then(|args| args.last())
        .and_then(Value::as_str).map(Path::new);
    if script.is_some_and(|path| path.is_absolute() && !path.is_file()) {
        return Err((409, ZOHO_MISSING_FILES.into()));
    }
    Ok(())
}

pub(crate) fn installed_schema(
    db: &rusqlite::Connection,
    config: &Value,
) -> ApiResult<Option<(String, Vec<Field>)>> {
    if config["origin"] != "plugin" || !config["extension_fields"].is_array() {
        return Ok(None);
    }
    let owner = config["plugin"].as_str().unwrap_or("");
    let installed = store::get(db, "plugin-installed", owner)
        .map_err(db_error)?
        .unwrap_or_default();
    if installed["status"] != "installed"
        || !installed["mcp"].as_array().is_some_and(|servers| {
            servers.iter().any(|server| {
                server["name"] == config["name"]
                    && server["settings_fields"] == config["extension_fields"]
            })
        })
    {
        return Ok(None);
    }
    let fields = serde_json::from_value(config["extension_fields"].clone())
        .map_err(|_| (409, "Invalid installed settings schema".into()))?;
    Ok(Some((owner.into(), fields)))
}

fn record(db: &Database, id: &str) -> ApiResult<(Value, Vec<Field>, String)> {
    let connection = db.lock().map_err(db_error)?;
    let config = ui_mcp::stored(&connection, id)?;
    if zoho_server(&config) {
        return Ok((config, Vec::new(), "Zoho Mail".into()));
    }
    let (owner, fields) = installed_schema(&connection, &config)?
        .ok_or((404, "Extension settings are unavailable".into()))?;
    Ok((config, fields, owner))
}

fn public_fields(fields: &[Field]) -> Vec<Value> {
    fields
        .iter()
        .map(|field| {
            json!({"key":field.key,"title":field.title,"description":field.description,
        "type":field.kind,"required":field.required,"options":field.options})
        })
        .collect()
}

fn region_name(env: &Value) -> &str {
    let host = env["ZOHO_ACCOUNTS_BASE"].as_str().unwrap_or(REGIONS[0].1);
    REGIONS
        .iter()
        .find(|(_, candidate)| *candidate == host)
        .map_or("", |(key, _)| key)
}

fn saved_env(db: &rusqlite::Connection, config: &Value) -> ApiResult<SecretJson> {
    let name = config["name"].as_str().unwrap_or("");
    let saved = zeroize::Zeroizing::new(ui_settings::secret(
        db,
        &format!("mcp:{name}:env"),
    )?);
    if saved.is_empty() {
        if crate::ui_credentials::managed(db, &format!("mcp:{name}:env"))? {
            return Err((403, "Saved extension credentials are unavailable".into()));
        }
        return Ok(SecretJson::new(json!({})));
    }
    SecretJson::parse(saved.as_bytes())
}

fn zoho_verification_record(db: &rusqlite::Connection, config: &Value) -> ApiResult<Option<Value>> {
    let id = config["name"].as_str().unwrap_or_default();
    Ok(store::get(db, ZOHO_VERIFICATION, id).map_err(db_error)?
        .filter(|row| row["config_revision"] == config["revision"]))
}

pub(crate) fn zoho_verification(db: &rusqlite::Connection, config: &Value) -> ApiResult<Option<Value>> {
    Ok(zoho_verification_record(db, config)?.map(|mut row| row["verification"].take()))
}

pub(crate) fn save_zoho_verification(
    db: &rusqlite::Connection, config: &Value, started: f64, state: &str,
) -> ApiResult<()> {
    let id = config["name"].as_str().unwrap_or_default();
    let current = store::get(db, ui_mcp::KIND, id).map_err(db_error)?;
    if !current.is_some_and(|row| zoho_server(&row) && row["revision"] == config["revision"]) {
        return Err((409, "Zoho Mail settings changed during the check. Reload and test the saved mailbox again.".into()));
    }
    let previous = zoho_verification_record(db, config)?;
    if previous.as_ref().and_then(|row| row["started"].as_f64())
        .is_some_and(|prior| prior > started)
    {
        return Err((409, "A newer Zoho mailbox check completed. Reload the connection status.".into()));
    }
    let retained_failure = previous
        .filter(|row| state == "unavailable" && row["verification"]["state"] == "failed");
    let verification = retained_failure.map_or_else(
        || json!({"state":state,"checkedAt":kageha_credentials::crypto::now_ms()}),
        |mut row| row["verification"].take(),
    );
    store::put(db, ZOHO_VERIFICATION, id, json!({"config_revision":config["revision"],"started":started,
        "verification":verification})).map_err(db_error)?;
    Ok(())
}

pub(crate) fn forget_zoho_verification(db: &rusqlite::Connection, id: &str) -> ApiResult<()> {
    db.execute("DELETE FROM ui_documents WHERE kind=? AND id=?", (ZOHO_VERIFICATION, id)).map_err(db_error)?;
    Ok(())
}

fn get(db: &Database, id: &str) -> ApiResult<Value> {
    let (config, fields, title) = match record(db, id) {
        Err((404, _)) if id == ZOHO => {
            let connection = db.lock().map_err(db_error)?;
            return Ok(json!({"id":id,"title":"Zoho Mail","enabled":false,"revision":0,
                "fields":[],"accounts":zoho_accounts(&connection)?,"status":"not_installed","error":ZOHO_INSTALL_HELP}));
        }
        result => result?,
    };
    let connection = db.lock().map_err(db_error)?;
    let accounts = if id == ZOHO { zoho_accounts(&connection)? } else { Vec::new() };
    if zoho_server(&config) && require_zoho_connector(&config).is_err() {
        return Ok(json!({"id":id,"title":title,"enabled":config["enabled"],"revision":config["revision"],
            "fields":[],"accounts":accounts,"status":"connector_missing","error":ZOHO_MISSING_FILES}));
    }
    let env = match saved_env(&connection, &config) {
        Ok(env) => env,
        Err((503, message)) if message.contains("Saved credentials are locked") => {
            return Ok(
                json!({"id":id,"title":title,"enabled":config["enabled"],"revision":config["revision"],
                "fields":public_fields(&fields),"accounts":accounts,"status":"locked","error":message}),
            )
        }
        Err(error) => return Err(error),
    };
    let mut values = Map::new();
    let mut saved = Vec::new();
    for field in &fields {
        let value = &env[&field.env];
        if field.kind == "password" {
            if value.as_str().is_some_and(|v| !v.is_empty()) {
                saved.push(field.key.as_str());
            }
        } else if let Some(value) = value.as_str() {
            values.insert(
                field.key.clone(),
                if field.kind == "boolean" {
                    json!(value == "true")
                } else {
                    json!(value)
                },
            );
        } else if !field.default.is_null() {
            values.insert(field.key.clone(), field.default.clone());
        }
    }
    let ready = if zoho_server(&config) {
        for (key, variable) in [
            ("client_id", "ZOHO_CLIENT_ID"),
            ("client_secret", "ZOHO_CLIENT_SECRET"),
            ("refresh_token", "ZOHO_REFRESH_TOKEN"),
        ] {
            if env[variable].as_str().is_some_and(|v| !v.is_empty()) {
                saved.push(key);
            }
        }
        values.insert("region".into(), json!(region_name(&env)));
        values.insert("mailbox".into(), env["ZOHO_ACCOUNT_ID"].clone());
        saved.len() == 3
    } else {
        fields
            .iter()
            .all(|f| !f.required || env[&f.env].is_string() || !f.default.is_null())
    };
    let mut view = json!({"id":id,"title":title,"enabled":config["enabled"],"revision":config["revision"],
        "fields":public_fields(&fields),"values":values,"saved":saved,"status":if ready {"configured"}else{"needs_setup"},
        "account_label":env[ZOHO_ACCOUNT_LABEL],"label":config["label"],"accounts":accounts});
    if ready && zoho_server(&config) {
        if let Some(verification) = zoho_verification(&connection, &config)? {
            view["verification"] = verification;
        }
    }
    Ok(view)
}

fn zoho_accounts(db: &rusqlite::Connection) -> ApiResult<Vec<Value>> {
    let mut accounts = Vec::new();
    for config in store::list(db, ui_mcp::KIND).map_err(db_error)? {
        if config["name"] == ZOHO || !zoho_server(&config) { continue; }
        let env = saved_env(db, &config).ok();
        accounts.push(json!({"id":config["name"],"enabled":config["enabled"],
            "label":env.as_ref().and_then(|env| env[ZOHO_ACCOUNT_LABEL].as_str()),"custom_label":config["label"]}));
    }
    Ok(accounts)
}

pub(crate) fn zoho_labels(db: &Database, accounts: &[&String]) -> ApiResult<Value> {
    let connection = db.lock().map_err(db_error)?;
    let mut labels = Map::new();
    for id in accounts {
        let Some(config) = store::get(&connection, ui_mcp::KIND, id).map_err(db_error)? else { continue };
        if let Some(label) = config["label"].as_str().filter(|_| zoho_server(&config)) {
            labels.insert(id.to_string(), json!(label));
        }
    }
    Ok(Value::Object(labels))
}

fn set_zoho_label(db: &Database, id: &str, request: &Value) -> ApiResult<Value> {
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    let config = ui_mcp::stored(&tx, id)?;
    if !zoho_server(&config) {
        return Err((404, "Zoho account not found.".into()));
    }
    let accounts = store::list(&tx, ui_mcp::KIND).map_err(db_error)?.into_iter()
        .filter(zoho_server).filter_map(|row| row["name"].as_str().map(str::to_owned)).collect();
    let result = crate::ui_account_labels::save(&tx, ui_mcp::KIND, id, accounts, request,
        |label| label == ZOHO || extra_zoho_account(label))?;
    if let Some(mut verified) = zoho_verification_record(&tx, &config)? {
        verified["config_revision"] = ui_mcp::stored(&tx, id)?["revision"].clone();
        store::put(&tx, ZOHO_VERIFICATION, id, verified).map_err(db_error)?;
    }
    tx.commit().map_err(db_error)?;
    Ok(result)
}

fn index(db: &Database) -> ApiResult<Value> {
    let connection = db.lock().map_err(db_error)?;
    let mut extensions = Vec::new();
    for config in store::list(&connection, ui_mcp::KIND).map_err(db_error)? {
        if config["name"] == ZOHO && zoho_server(&config) {
            extensions.push(json!({"id":ZOHO,"title":"Zoho Mail","enabled":config["enabled"],"kind":"standalone"}));
        } else if let Some((owner, fields)) = installed_schema(&connection, &config)? {
            if !fields.is_empty() {
                extensions.push(json!({"id":config["name"],"title":owner,"plugin":owner,"enabled":config["enabled"],"kind":"plugin"}));
            }
        }
    }
    Ok(json!({"extensions":extensions}))
}

fn update_fields(fields: &[Field], saved: &Value, request: &Value) -> ApiResult<Value> {
    let posted = request
        .as_object()
        .ok_or((400, "Expected settings values".into()))?;
    if posted
        .keys()
        .any(|key| !fields.iter().any(|f| &f.key == key))
    {
        return Err((400, "Unknown extension field".into()));
    }
    let mut env = saved.as_object().cloned().unwrap_or_default();
    for field in fields {
        if let Some(value) = posted.get(&field.key).or_else(|| {
            (!env.contains_key(&field.env) && !field.default.is_null()).then_some(&field.default)
        }) {
            if !accepts(field, value) {
                return Err((400, "Invalid extension field value".into()));
            }
            let value = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            env.insert(field.env.clone(), json!(value));
        }
        if field.required
            && env
                .get(&field.env)
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            return Err((400, "Fill in all required extension fields".into()));
        }
    }
    Ok(Value::Object(env))
}

fn exchange_code(host: &str, client: &str, secret: &str, code: &str) -> ApiResult<String> {
    if !REGIONS.iter().any(|(_, candidate)| *candidate == host) {
        return Err((400, "Invalid Zoho data center".into()));
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("client_id", client)
        .append_pair("client_secret", secret)
        .append_pair("code", code)
        .finish();
    let result = native_io::http(
        &format!("{host}/oauth/v2/token"),
        "POST",
        &[(
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into(),
        )],
        body.into_bytes(),
        &AtomicBool::new(false),
        Duration::from_secs(12),
        32768,
    )
    .map_err(|_| (502, "Could not reach the selected Zoho data center".into()))?;
    let bytes = zeroize::Zeroizing::new(result.bytes);
    exchange_reply(result.status, &bytes)
}

fn exchange_reply(status: u16, bytes: &[u8]) -> ApiResult<String> {
    let token = SecretJson::parse(bytes).map_err(|_| {
        (
            502,
            "Zoho returned an invalid authorization response".into(),
        )
    })?;
    if (200..300).contains(&status) {
        if let Some(refresh) = token["refresh_token"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 4096 && !v.chars().any(char::is_control))
        {
            return Ok(refresh.into());
        }
    }
    match token["error"].as_str() {
        Some("invalid_code" | "invalid_grant") => Err((
            400,
            "Zoho rejected the authorization code. Generate a new code in this data center.".into(),
        )),
        Some("invalid_client" | "invalid_client_secret") => Err((
            400,
            "Zoho did not recognize the client credentials in this data center.".into(),
        )),
        _ => Err((
            502,
            "Zoho did not return a refresh token for this Self Client.".into(),
        )),
    }
}

fn zoho_env(
    saved: &Value,
    request: &Value,
    exchange: impl FnOnce(&str, &str, &str, &str) -> ApiResult<String>,
) -> ApiResult<SecretJson> {
    let fields = request
        .as_object()
        .ok_or((400, "Expected Zoho settings".into()))?;
    if fields.keys().any(|key| {
        !matches!(
            key.as_str(),
            "region" | "client_id" | "client_secret" | "refresh_token" | "code" | "mailbox"
        )
    }) {
        return Err((400, "Unknown Zoho setting".into()));
    }
    let mut env = Map::new();
    for (key, variable) in [
        ("client_id", "ZOHO_CLIENT_ID"),
        ("client_secret", "ZOHO_CLIENT_SECRET"),
        ("refresh_token", "ZOHO_REFRESH_TOKEN"),
        ("mailbox", "ZOHO_ACCOUNT_ID"),
    ] {
        if let Some(value) = fields.get(key) {
            let value = value
                .as_str()
                .filter(|v| v.len() <= 4096 && !v.chars().any(char::is_control))
                .ok_or((400, "Invalid Zoho setting".into()))?;
            if !value.trim().is_empty() {
                env.insert(variable.into(), json!(value.trim()));
            } else if key != "mailbox" {
                return Err((
                    400,
                    "Leave saved credentials unchanged or enter a replacement value".into(),
                ));
            }
        } else if let Some(value) = saved.get(variable) {
            env.insert(variable.into(), value.clone());
        }
    }
    let region = fields
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or_else(|| region_name(saved));
    let host = REGIONS
        .iter()
        .find(|(key, _)| *key == region)
        .ok_or((400, "Choose a Zoho data center".into()))?
        .1;
    env.insert("ZOHO_ACCOUNTS_BASE".into(), json!(host));
    let mut env = SecretJson::new(Value::Object(env));
    if let Some(value) = fields.get("code") {
        let code = value
            .as_str()
            .filter(|v| !v.trim().is_empty() && v.len() <= 4096 && !v.chars().any(char::is_control))
            .ok_or((400, "Enter the Zoho authorization code".into()))?;
        if fields.contains_key("refresh_token") {
            return Err((
                400,
                "Choose either an authorization code or a refresh token".into(),
            ));
        }
        let client = store::text(&env, "ZOHO_CLIENT_ID", 4096)?;
        let secret = store::text(&env, "ZOHO_CLIENT_SECRET", 4096)?;
        let token = exchange(host, client, secret, code.trim())?;
        let mut values = env.as_object().cloned().unwrap_or_default();
        values.insert("ZOHO_REFRESH_TOKEN".into(), json!(token));
        env = SecretJson::new(Value::Object(values));
    }
    // Existing operator-managed env files remain available to the connector.
    Ok(env)
}

fn put(db: &Database, id: &str, request: &Value) -> ApiResult<Value> {
    apply(db, id, request, exchange_code, |db, config| {
        ui_mcp::check_zoho(db, config, true)
    })
}

pub(crate) fn require_zoho_mailbox(mailbox: Value) -> ApiResult<Value> {
    if mailbox["connected"] != true {
        return Err((422, mailbox["error"].as_str().unwrap_or("Zoho mailbox credentials are incomplete").into()));
    }
    Ok(mailbox)
}

fn verified_zoho_env(
    db: &Database,
    config: &Value,
    saved: &Value,
    values: &Value,
    exchange: impl FnOnce(&str, &str, &str, &str) -> ApiResult<String>,
    verify: impl FnOnce(&Database, &Value) -> ApiResult<Value>,
) -> ApiResult<(SecretJson, Value)> {
    let credentials = zoho_env(saved, values, exchange)?;
    if config["name"].as_str().is_some_and(extra_zoho_account) {
        for key in ["ZOHO_CLIENT_ID", "ZOHO_CLIENT_SECRET", "ZOHO_REFRESH_TOKEN"] {
            if credentials[key].as_str().is_none_or(str::is_empty) {
                return Err((400, "Enter credentials for this Zoho Mail account.".into()));
            }
        }
    }
    let mut candidate = config.clone();
    candidate["env"] = (*credentials).clone();
    let mailbox = require_zoho_mailbox(verify(db, &SecretJson::new(candidate))?)?;
    let mut env = (*credentials).clone();
    if let Some(mailboxes) = mailbox["mailboxes"].as_array() {
        let selected = mailboxes.iter().find(|row| row["id"] == env["ZOHO_ACCOUNT_ID"])
            .or_else(|| (mailboxes.len() == 1).then(|| &mailboxes[0]));
        if let Some(label) = selected.and_then(|row| row["label"].as_str()) {
            env[ZOHO_ACCOUNT_LABEL] = json!(label);
        } else if mailboxes.len() > 1 {
            env[ZOHO_ACCOUNT_LABEL] = json!(format!("{} mailboxes", mailboxes.len()));
        }
    }
    Ok((SecretJson::new(env), mailbox))
}

fn add_zoho_account(db: &Database, request: &Value) -> ApiResult<Value> {
    let (template, _, _) = record(db, ZOHO)?;
    require_zoho_connector(&template)?;
    let id = format!("zoho-mail-{}", uuid::Uuid::new_v4().simple());
    let mut config = json!({"name":id,"transport":"stdio","origin":"standalone",
        "command":template["command"],"args":template["args"],"sandbox":template["sandbox"],
        "enabled":true,"read_only_tools":ZOHO_READ_TOOLS});
    let (env, mailbox) = verified_zoho_env(db, &config, &json!({}), &request["values"], exchange_code,
        |db, config| ui_mcp::check_zoho(db, config, true))?;
    config["env"] = (*env).clone();
    let revision = ui_mcp::save_extension(db, &SecretJson::new(config), true)?;
    let mut view = get(db, &id)?;
    if view["revision"] == revision { view["mailbox"] = mailbox; }
    Ok(view)
}

fn remove_zoho_account(db: &Database, id: &str, expected: Option<u64>) -> ApiResult<Value> {
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    let config = ui_mcp::stored(&tx, id)?;
    if !extra_zoho_account(id) || !zoho_server(&config) {
        return Err((404, "Zoho account not found".into()));
    }
    if expected.is_none() || expected != config["revision"].as_u64() {
        return Err((409, "This connection changed. Review the current account before disconnecting.".into()));
    }
    crate::ui_credentials::delete(&tx, &format!("mcp:{id}:env"))?;
    forget_zoho_verification(&tx, id)?;
    tx.execute("DELETE FROM ui_documents WHERE kind=? AND id=?", (ui_mcp::KIND, id)).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(json!({"ok":true}))
}

fn apply(
    db: &Database,
    id: &str,
    request: &Value,
    exchange: impl FnOnce(&str, &str, &str, &str) -> ApiResult<String>,
    verify: impl FnOnce(&Database, &Value) -> ApiResult<Value>,
) -> ApiResult<Value> {
    let (config, fields, _) = record(db, id)?;
    let revision = request["revision"]
        .as_u64()
        .ok_or((400, "Configuration revision required".into()))?;
    if config["revision"] != revision {
        return Err((
            409,
            "Extension settings changed. Reload and try again.".into(),
        ));
    }
    let enabled = request["enabled"]
        .as_bool()
        .ok_or((400, "Enabled must be a boolean".into()))?;
    let mut update = json!({"name":id,"expected_revision":revision,"enabled":enabled});
    let posted = request["values"]
        .as_object()
        .ok_or((400, "Expected settings values".into()))?;
    let mut mailbox = Value::Null;
    let zoho = zoho_server(&config);
    if !posted.is_empty() || enabled {
        if zoho {
            require_zoho_connector(&config)?;
        }
        let saved = saved_env(&*db.lock().map_err(db_error)?, &config)?;
        if !zoho {
            update["env"] = update_fields(&fields, &saved, &request["values"])?;
        } else if posted.is_empty() {
            let mut candidate = config;
            candidate["env"] = (*saved).clone();
            mailbox = require_zoho_mailbox(verify(db, &SecretJson::new(candidate))?)?;
        } else {
            let (credentials, verified) = verified_zoho_env(db, &config, &saved, &request["values"], exchange, verify)?;
            mailbox = verified;
            update["env"] = (*credentials).clone();
            update["read_only_tools"] = json!(ZOHO_READ_TOOLS);
        }
    }
    let update = SecretJson::new(update);
    let revision = ui_mcp::save_extension(db, &update, mailbox["connected"] == true)?;
    let mut view = get(db, id)?;
    if !mailbox.is_null() && view["revision"] == revision {
        view["mailbox"] = mailbox;
    }
    Ok(view)
}

fn test(db: &Database, id: &str) -> ApiResult<Value> {
    let (config, _, _) = record(db, id)?;
    if !zoho_server(&config) {
        return ui_mcp::test_connection(db, &json!({"saved_name":id}));
    }
    test_saved_zoho(db, id, true)
}

pub(crate) fn test_saved_zoho(db: &Database, id: &str, include_mailboxes: bool) -> ApiResult<Value> {
    let config = {
        let connection = db.lock().map_err(db_error)?;
        let mut config = ui_mcp::stored(&connection, id)?;
        if !zoho_server(&config) { return Err((404, "Zoho account not found.".into())); }
        require_zoho_connector(&config)?;
        config["env"] = (*saved_env(&connection, &config)?).clone();
        SecretJson::new(config)
    };
    let started = store::now();
    let result = ui_mcp::check_zoho(db, &config, include_mailboxes);
    let state = match &result {
        Ok(mailbox) if mailbox["connected"] == true => "verified",
        Ok(_) => "failed",
        Err((502 | 503, _)) => "unavailable",
        Err(_) => return result,
    };
    let connection = db.lock().map_err(db_error)?;
    save_zoho_verification(&connection, &config, started, state)?;
    result
}

pub(crate) fn handle(mut request: Request, db: &Database, path: &str) -> io::Result<()> {
    let tail = path.strip_prefix(PREFIX).unwrap_or("");
    let result = (|| {
        if tail.is_empty() && request.method() == &Method::Get {
            return index(db);
        }
        let tail = tail
            .strip_prefix('/')
            .ok_or((404, "Extension settings are unavailable".into()))?;
        let (id, action) = tail.split_once('/').unwrap_or((tail, ""));
        if !server::identifier(id) {
            return Err((404, "Extension settings are unavailable".into()));
        }
        match (request.method(), action) {
            (&Method::Get, "") => get(db, id),
            (&Method::Put, "" | "label") | (&Method::Post, "accounts") if action != "accounts" || id == ZOHO => {
                let acceptable_origin = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Origin"))
                    .is_none_or(|h| {
                        url::Url::parse(h.value.as_str()).is_ok_and(|u| {
                            u.scheme() == "https"
                                || (u.scheme() == "http"
                                    && matches!(
                                        u.host_str(),
                                        Some("localhost" | "127.0.0.1" | "[::1]")
                                    ))
                        })
                    });
                if !acceptable_origin {
                    return Err((
                        403,
                        "Open Kageha on localhost or HTTPS to save credentials.".into(),
                    ));
                }
                let body = SecretJson::new(
                    webui::body(&mut request)
                        .map_err(|_| (400, "Invalid extension settings request".into()))?,
                );
                match action {
                    "accounts" => add_zoho_account(db, &body),
                    "label" => set_zoho_label(db, id, &body),
                    _ => put(db, id, &body),
                }
            }
            (&Method::Post, "test") => test(db, id),
            (&Method::Delete, "") if extra_zoho_account(id) => {
                let body = webui::body(&mut request)
                    .map_err(|_| (400, "Invalid extension settings request".into()))?;
                remove_zoho_account(db, id, body["expected_revision"].as_u64())
            }
            _ => Err((405, "Method not allowed".into())),
        }
    })();
    match result {
        Ok(value) => server::response(request, 200, value),
        Err((status, message)) => server::response(request, status, json!({"error":message})),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn database() -> Database {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        crate::ui_credentials::initialize(&connection).unwrap();
        crate::agent_host::DatabaseState::open(connection).unwrap()
    }

    fn add_plugin(db: &Database, owner: &str) -> String {
        let fields = declaration(&json!({
            "client":{"type":"string","title":"Client","required":true},
            "secret":{"type":"string","title":"Password","sensitive":true,"required":true},
            "enabled":{"type":"boolean","title":"Fixture option","default":false},
            "region":{"type":"string","title":"Region","options":["ca","us"],"default":"ca"}
        }), &json!({"FIXTURE_CLIENT":"${user_config.client}","FIXTURE_SECRET":"${user_config.secret}",
            "FIXTURE_ENABLED":"${user_config.enabled}","FIXTURE_REGION":"${user_config.region}"})).unwrap();
        let name = format!("plugin-{owner}-docs");
        let connection = db.lock().unwrap();
        store::put(
            &connection,
            "plugin-installed",
            owner,
            json!({"name":owner,"status":"installed",
            "mcp":[{"name":name,"settings_fields":fields}]}),
        )
        .unwrap();
        store::put(&connection, ui_mcp::KIND, &name, json!({"id":name,"name":name,"transport":"stdio",
            "command":"fixture","args":[],"origin":"plugin","plugin":owner,"enabled":false,"tools":[],"extension_fields":fields})).unwrap();
        name
    }

    #[test]
    fn settings_schema_renders_fields_saves_secrets_and_isolates_plugins() {
        let db = database();
        let item = add_plugin(&db, "first");
        let other = add_plugin(&db, "second");
        let listed = index(&db).unwrap();
        let extensions = listed["extensions"].as_array().unwrap();
        assert_eq!(extensions.iter().filter(|row| row["kind"] == "plugin").count(), 2);
        let view = get(&db, &item).unwrap();
        assert_eq!(view["fields"].as_array().unwrap().len(), 4);
        assert_eq!(view["status"], "needs_setup");
        let update = json!({"revision":view["revision"],"enabled":false,
            "values":{"client":"fixture-label","secret":"canary-private-secret","enabled":true,"region":"us"}});
        let saved = put(&db, &item, &update).unwrap();
        assert_eq!(
            saved["values"],
            json!({"client":"fixture-label","enabled":true,"region":"us"})
        );
        assert_eq!(saved["saved"], json!(["secret"]));
        assert!(!saved.to_string().contains("canary-private-secret"));
        assert_eq!(get(&db, &other).unwrap()["saved"], json!([]));
        assert_eq!(put(&db, &item, &update).unwrap_err().0, 409);
        assert_eq!(
            ui_mcp::save(&db, &json!({"name":item,"command":"other"}), false)
                .unwrap_err()
                .0,
            409
        );
        let connection = db.lock().unwrap();
        assert!(ui_settings::secret(&connection, &format!("mcp:{item}:env"))
            .unwrap()
            .contains("canary-private-secret"));
        assert!(
            ui_settings::secret(&connection, &format!("mcp:{other}:env"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn manifest_bindings_reject_interpolation_reserved_env_and_secret_defaults() {
        let mut schema = json!({"api_token":{"type":"string","title":"Token","sensitive":true}});
        for bad in [
            json!({"PATH":"${user_config.api_token}"}),
            json!({"PLUGIN_TOKEN":"prefix-${user_config.api_token}"}),
            json!({"PLUGIN_TOKEN":"${user_config.other}"}),
        ] {
            assert!(declaration(&schema, &bad).is_err());
        }
        schema["api_token"]["default"] = json!("never-copy");
        assert!(declaration(&schema, &json!({"PLUGIN_TOKEN":"${user_config.api_token}"})).is_err());
    }

    #[test]
    fn zoho_exchange_response_distinguishes_expired_code_and_wrong_region() {
        let expired = exchange_reply(200, br#"{"error":"invalid_code"}"#).unwrap_err();
        assert_eq!(expired.0, 400);
        assert!(expired.1.contains("Generate a new code"));
        let region = exchange_reply(400, br#"{"error":"invalid_client"}"#).unwrap_err();
        assert_eq!(region.0, 400);
        assert!(region.1.contains("data center"));
        assert_eq!(
            exchange_reply(
                200,
                br#"{"refresh_token":"fixture-token","access_token":"probe"}"#
            )
            .unwrap(),
            "fixture-token"
        );
    }

    #[test]
    fn zoho_verification_rejects_outdated_checks_and_preserves_a_denial_during_outage() {
        let db = database();
        let connection = db.lock().unwrap();
        let config = json!({"name":ZOHO,"origin":"standalone","transport":"stdio","command":"/usr/bin/env",
            "args":["KAGEHA_ZOHO_READ_ONLY=1","/fixture/node","/fixture/zoho-mail-mcp/src/server.js"]});
        let saved = store::put(&connection, ui_mcp::KIND, ZOHO, config.clone()).unwrap();
        save_zoho_verification(&connection, &saved, 100.0, "failed").unwrap();
        let denied = zoho_verification(&connection, &saved).unwrap().unwrap();
        assert_eq!(denied["state"], "failed");
        save_zoho_verification(&connection, &saved, 102.0, "unavailable").unwrap();
        assert_eq!(zoho_verification(&connection, &saved).unwrap(), Some(denied));
        assert_eq!(save_zoho_verification(&connection, &saved, 101.0, "verified").unwrap_err().0, 409);
        save_zoho_verification(&connection, &saved, 103.0, "verified").unwrap();
        assert_eq!(zoho_verification(&connection, &saved).unwrap().unwrap()["state"], "verified");
        let replacement = store::put(&connection, ui_mcp::KIND, ZOHO, config).unwrap();
        assert_eq!(save_zoho_verification(&connection, &saved, 104.0, "failed").unwrap_err().0, 409);
        assert_eq!(zoho_verification(&connection, &replacement).unwrap(), None);
    }

    #[test]
    fn zoho_verified_replacement_preserves_last_good_grant_on_errors() {
        let db = database();
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("zoho-mail-mcp/src/server.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "// Fixture connector").unwrap();
        {
            let connection = db.lock().unwrap();
            store::put(&connection,ui_mcp::KIND,ZOHO,json!({"name":ZOHO,"id":ZOHO,"transport":"stdio",
                "command":"/usr/bin/env","origin":"standalone","enabled":false,
                "args":["KAGEHA_ZOHO_READ_ONLY=1","/fixture/node",script],"tools":[]})).unwrap();
            ui_settings::save_secret(&connection,"mcp:zoho-mail:env",
                &json!({"ZOHO_CLIENT_ID":"old","ZOHO_CLIENT_SECRET":"old-secret","ZOHO_REFRESH_TOKEN":"old-token"}).to_string()).unwrap();
        }
        let original = get(&db, ZOHO).unwrap();
        let update = json!({"revision":original["revision"],"enabled":false,
            "values":{"region":"ca","client_id":"client","client_secret":"secret","code":"short-lived"}});
        for message in [
            "Zoho rejected the authorization code",
            "Wrong Zoho data center",
        ] {
            let error = apply(
                &db,
                ZOHO,
                &update,
                |_, _, _, _| Err((400, message.into())),
                |_, _| panic!("cannot verify rejected exchange"),
            )
            .unwrap_err();
            assert_eq!(error.1, message);
        }
        let error = apply(
            &db,
            ZOHO,
            &update,
            |_, _, _, _| Ok("candidate-token".into()),
            |_, _| {
                Ok(json!({"connected":false,
            "error":"Selected mailbox is unavailable"}))
            },
        )
        .unwrap_err();
        assert_eq!(error.0, 422);
        let current = record(&db, ZOHO).unwrap().0;
        assert_eq!(current["revision"], original["revision"]);
        assert_eq!(
            saved_env(&db.lock().unwrap(), &current).unwrap()["ZOHO_REFRESH_TOKEN"],
            "old-token"
        );
        let result = apply(
            &db,
            ZOHO,
            &update,
            |host, client, secret, code| {
                assert_eq!(
                    (host, client, secret, code),
                    (
                        "https://accounts.zohocloud.ca",
                        "client",
                        "secret",
                        "short-lived"
                    )
                );
                Ok("candidate-token".into())
            },
            |_, config| {
                assert_eq!(config["env"]["ZOHO_REFRESH_TOKEN"], "candidate-token");
                assert!(config["env"]["code"].is_null());
                Ok(json!({"connected":true,"mailboxes":[{"id":"100","label":"Test mailbox"}]}))
            },
        )
        .unwrap();
        assert_eq!(result["mailbox"]["connected"], true);
        assert!(!result.to_string().contains("candidate-token"));
        let current = record(&db, ZOHO).unwrap().0;
        assert_eq!(
            saved_env(&db.lock().unwrap(), &current).unwrap()["ZOHO_REFRESH_TOKEN"],
            "candidate-token"
        );
        assert!(!current.to_string().contains("candidate-token"));
    }
}
