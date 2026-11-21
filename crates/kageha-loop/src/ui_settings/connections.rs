use super::{save_secret, secret};
use crate::ui_store::{self as store, db_error, ApiResult};
use kageha_models::codex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use crate::http::Method;

const KIND: &str = "model-connection";
const COMMAND_CODE: &str = "commandcode";
const CODEX: &str = "openai-codex-app";
const MAX_CONNECTIONS: usize = 32;

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn split_model_id(model_id: &str) -> Option<(&str, &str)> {
    let (id, model) = model_id.strip_prefix("connection/")?.split_once('/')?;
    (valid_id(id) && !model.is_empty()).then_some((id, model))
}

pub(super) fn connection_id(model_id: &str) -> Option<&str> {
    split_model_id(model_id).map(|(id, _)| id)
}

pub(super) fn base_model_id(model_id: &str) -> Option<&str> {
    split_model_id(model_id).map(|(_, base)| base)
}

pub(super) fn credential_id(id: &str) -> String {
    format!("model-connection:{id}")
}

fn label(record: &Value) -> &str {
    record["custom_label"]
        .as_str()
        .filter(|label| !label.is_empty())
        .or_else(|| record["default_label"].as_str())
        .unwrap_or("Provider connection")
}

fn record(db: &Connection, id: &str) -> ApiResult<Value> {
    store::get(db, KIND, id).map_err(db_error)?.ok_or((
        404,
        "This provider connection was removed or is unavailable".into(),
    ))
}

fn command_model(model: &Value) -> bool {
    matches!(
        (
            model["provider"].as_str(),
            model["protocol"].as_str(),
            model["base_url"].as_str()
        ),
        (
            Some(COMMAND_CODE),
            Some("openai_compat"),
            Some("https://api.commandcode.ai/provider/v1")
        ) | (
            Some("commandcode-messages"),
            Some("anthropic_compat"),
            Some("https://api.commandcode.ai/provider")
        )
    ) && model["oauth_id"].is_null()
}

fn api_key_model_for_provider(provider: &str, model: &Value) -> bool {
    if provider == COMMAND_CODE {
        return command_model(model);
    }
    model["provider"].as_str() == Some(provider)
        && model["oauth_id"].is_null()
        && model["protocol"].as_str().is_some_and(|p| p != "codex_app_server")
}

fn provider_display_prefix(provider: &str) -> String {
    match provider {
        CODEX => "Codex".into(),
        COMMAND_CODE => "Command Code".into(),
        "openai" => "OpenAI".into(),
        "anthropic" => "Anthropic".into(),
        "gemini" => "Gemini".into(),
        "zai" => "Z.ai".into(),
        "antigravity" => "Antigravity".into(),
        other => other.to_owned(),
    }
}

fn valid_provider_id(provider: &str) -> bool {
    !provider.is_empty()
        && provider.len() <= 64
        && provider
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn variant(connection: &Value, base_id: &str, mut model: Value) -> Value {
    let id = connection["id"].as_str().unwrap_or_default();
    if let Some(fields) = model.as_object_mut() {
        fields.remove("connection_issue");
    }
    model["id"] = json!(format!("connection/{id}/{base_id}"));
    model["connection_id"] = json!(id);
    model["connection_label"] = json!(label(connection));
    model
}

pub(super) fn model(db: &Connection, id: &str) -> ApiResult<Option<Value>> {
    let Some((connection_id, base_id)) = split_model_id(id) else {
        return Ok(None);
    };
    let connection = record(db, connection_id)?;
    let base = match connection["provider"].as_str() {
        Some(CODEX) => base_id
            .strip_prefix("openai-codex-app/")
            .filter(|model| {
                !model.trim().is_empty()
                    && model.len() <= 256
                    && !model.chars().any(char::is_control)
            })
            .map(|model| {
                let home = codex_home(db, connection_id)?;
                let discovered = codex::inventory_nonblocking(Some(&home), None).models
                    .into_iter().find(|entry| entry.id == model);
                Ok::<_, (u16, String)>(discovered.as_ref().map(super::codex_model_entry)
                    .unwrap_or_else(|| json!({"provider":CODEX,"protocol":"codex_app_server","model":model})))
            }).transpose()?,
        Some(provider) => store::get(db, "model", base_id)
            .map_err(db_error)?
            .filter(|row| api_key_model_for_provider(provider, row)),
        None => None,
    };
    base.map(|model| variant(&connection, base_id, model))
        .map(Some)
        .ok_or((
            400,
            "The selected model is unavailable on this provider connection".into(),
        ))
}

pub(super) fn codex_home(db: &Connection, id: &str) -> ApiResult<PathBuf> {
    db.path()
        .filter(|path| !path.is_empty())
        .and_then(|path| Path::new(path).parent())
        .filter(|path| path.is_absolute())
        .map(|path| path.join("codex-connections").join(id))
        .ok_or((
            503,
            "Named Codex connections require a persisted Kageha installation".into(),
        ))
}

fn create_home(home: &Path) -> ApiResult<()> {
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    let parent = home
        .parent()
        .expect("Codex connection directory has a parent");
    match builder.create(parent) {
        Ok(()) => {}
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists
                && std::fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.is_dir()) => {}
        Err(_) => {
            return Err((
                503,
                "Could not create private Codex connection storage".into(),
            ))
        }
    }
    builder.create(home).map_err(|_| {
        (
            503,
            "Could not create private Codex connection storage".into(),
        )
    })
}

fn custom_label(payload: &Value) -> ApiResult<Option<&str>> {
    payload
        .get("label")
        .map(|value| {
            value
                .as_str()
                .map(str::trim)
                .filter(|label| label.chars().count() <= 80 && !label.chars().any(char::is_control))
                .ok_or((
                    400,
                    "A connection label can contain up to 80 characters".into(),
                ))
        })
        .transpose()
}

pub(super) fn change(
    db: &Connection,
    id: Option<&str>,
    method: &Method,
    payload: Value,
) -> ApiResult<Value> {
    let payload = crate::ui_credentials::SecretJson::new(payload);
    match (id, method) {
        (None, Method::Post) => {
            let provider = payload["provider"]
                .as_str()
                .map(str::trim)
                .filter(|provider| valid_provider_id(provider))
                .ok_or((400, "Choose a valid provider ID".into()))?;
            let custom_label = custom_label(&payload)?.unwrap_or_default();
            let connections = store::list(db, KIND).map_err(db_error)?;
            if connections.len() >= MAX_CONNECTIONS {
                return Err((
                    409,
                    format!(
                        "At most {MAX_CONNECTIONS} named provider connections can be configured"
                    ),
                ));
            }
            let id = uuid::Uuid::new_v4().simple().to_string();
            let prefix = provider_display_prefix(provider);
            let default_label = (1..=MAX_CONNECTIONS)
                .map(|n| format!("{prefix} {n}"))
                .find(|label| connections.iter().all(|row| row["default_label"] != *label))
                .expect("connection count is bounded");
            let home = if provider == CODEX {
                let home = codex_home(db, &id)?;
                create_home(&home)?;
                Some(home)
            } else {
                let key = store::text(&payload, "api_key", 16384)?.trim();
                save_secret(db, &credential_id(&id), key)?;
                None
            };
            if let Err(error) = store::put(
                db,
                KIND,
                &id,
                json!({
                    "id":id,"provider":provider,"default_label":default_label,"custom_label":custom_label,
                }),
            ) {
                if let Some(home) = home {
                    let _ = std::fs::remove_dir(home);
                } else {
                    let _ = crate::ui_credentials::delete(db, &credential_id(&id));
                }
                return Err(db_error(error));
            }
            Ok(json!({"ok":true,"id":id}))
        }
        (Some(id), Method::Patch) if valid_id(id) => {
            let mut connection = record(db, id)?;
            let renamed = custom_label(&payload)?;
            if payload.get("api_key").is_some() {
                if connection["provider"] == CODEX {
                    return Err((400, "Sign in to Codex to update this connection".into()));
                }
                let key = store::text(&payload, "api_key", 16384)?.trim();
                save_secret(db, &credential_id(id), key)?;
            }
            if let Some(label) = renamed {
                connection["custom_label"] = json!(label);
                store::put(db, KIND, id, connection).map_err(db_error)?;
            }
            Ok(json!({"ok":true,"id":id}))
        }
        (Some(id), Method::Delete) if valid_id(id) => {
            let connection = record(db, id)?;
            if connection["provider"] != CODEX {
                crate::ui_credentials::delete(db, &credential_id(id))?;
            } else {
                let home = codex_home(db, id)?;
                codex::remove_profile(&home).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::WouldBlock {
                        (409, error.to_string())
                    } else {
                        (
                            503,
                            "Could not remove local Codex connection storage".into(),
                        )
                    }
                })?;
            }
            db.execute("DELETE FROM ui_documents WHERE kind=? AND id=?", [KIND, id])
                .map_err(db_error)?;
            Ok(json!({"ok":true,"id":id}))
        }
        _ => Err((405, "Method not allowed".into())),
    }
}

pub(super) fn login_home(db: &Connection, id: &str) -> ApiResult<PathBuf> {
    if !valid_id(id) || record(db, id)?["provider"] != CODEX {
        return Err((404, "Codex connection not found".into()));
    }
    codex_home(db, id)
}

pub(super) fn codex_homes(db: &crate::webui::Database) -> Vec<PathBuf> {
    let Ok(conn) = db.lock() else { return Vec::new() };
    codex_homes_conn(&conn)
}

pub(crate) fn codex_homes_conn(conn: &Connection) -> Vec<PathBuf> {
    let Ok(list) = store::list(conn, KIND) else { return Vec::new() };
    list.into_iter()
        .filter(|c| c["provider"] == CODEX)
        .filter_map(|c| c["id"].as_str().and_then(|id| codex_home(conn, id).ok()))
        .collect()
}

pub(crate) fn provider_connection_key(
    conn: &Connection,
    provider: &str,
    preferred_id: Option<&str>,
) -> ApiResult<Option<String>> {
    if let Some(id) = preferred_id.filter(|id| valid_id(id)) {
        if let Some(record) = store::get(conn, KIND, id).map_err(db_error)? {
            if record["provider"] == provider {
                let key = secret(conn, &credential_id(id))?;
                if !key.is_empty() {
                    return Ok(Some(key));
                }
            }
        }
    }
    let list = store::list(conn, KIND).map_err(db_error)?;
    for c in list {
        if c["provider"] != provider {
            continue;
        }
        let Some(id) = c["id"].as_str() else { continue };
        let key = secret(conn, &credential_id(id))?;
        if !key.is_empty() {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

pub(super) fn inventory_mode(
    db: &crate::webui::Database,
    rows: &[Value],
    refresh: Option<&str>,
    nonblocking: bool,
    on_ready: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
) -> ApiResult<(Vec<Value>, Vec<Value>)> {
    let connections = {
        let db = db.lock().map_err(db_error)?;
        store::list(&db, KIND)
            .map_err(db_error)?
            .into_iter()
            .map(|connection| {
                let id = connection["id"].as_str().unwrap_or_default();
                let ready = connection["provider"] != CODEX
                    && secret(&db, &credential_id(id)).is_ok_and(|key| !key.is_empty());
                let home = (connection["provider"] == CODEX)
                    .then(|| codex_home(&db, id))
                    .transpose()?;
                Ok((connection, ready, home))
            })
            .collect::<ApiResult<Vec<_>>>()?
    };
    let mut status = Vec::new();
    let mut models = Vec::new();
    for (connection, ready, home) in connections {
        let id = connection["id"].as_str().unwrap_or_default();
        let mut public = json!({"id":id,"provider":connection["provider"],"label":label(&connection),
            "custom_label":connection["custom_label"],"ready":ready});
        if let Some(home) = home.as_deref() {
            let codex = if nonblocking && refresh != Some(id) {
                codex::inventory_nonblocking(Some(home), on_ready.clone())
            } else {
                codex::inventory_for(Some(home), refresh == Some(id))
            };
            let mut ids = Vec::new();
            for model in codex.models {
                let base_id = format!("openai-codex-app/{}", model.id);
                let mut row = variant(&connection, &base_id, super::codex_model_entry(&model));
                row["label"] = json!(model.label);
                row["family"] = json!("Codex");
                row["ready"] = json!(true);
                row["supported"] = json!(true);
                row["latest"] = json!(model.is_default);
                ids.push(row["id"].clone());
                models.push(row);
            }
            public["ready"] = json!(!ids.is_empty());
            public["model_count"] = json!(ids.len());
            public["codex"] = json!({"state":codex.state,"model_ids":ids,"login_state":codex::login_state_for(Some(home))});
        } else {
            let prov = connection["provider"].as_str().unwrap_or("");
            let mut count = 0usize;
            for model in rows.iter().filter(|row| api_key_model_for_provider(prov, row)) {
                let Some(base_id) = model["id"].as_str() else {
                    continue;
                };
                let mut row = variant(&connection, base_id, model.clone());
                row["ready"] = json!(ready);
                models.push(row);
                count += 1;
            }
            public["model_count"] = json!(count);
        }
        status.push(public);
    }
    Ok((models, status))
}
