use super::{connections, model_record};
use crate::ui_store::{self as store, db_error, ApiResult};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

const KIND: &str = "model-connection-check";

pub(super) fn scope(db: &Connection, model: &Value) -> ApiResult<Option<String>> {
    if model["protocol"] == "codex_app_server" {
        let account = model["connection_id"].as_str().unwrap_or("default");
        let name = model["model"].as_str().unwrap_or("unknown");
        return Ok(Some(format!("codex:{account}:{name}")));
    }
    let credential = model["connection_id"]
        .as_str()
        .map(connections::credential_id)
        .unwrap_or_else(|| model["provider"].as_str().unwrap_or("environment").to_owned());
    let configuration = [
        "id",
        "revision",
        "model",
        "provider",
        "protocol",
        "base_url",
        "api_key_env",
        "session_header",
    ]
    .map(|field| &model[field]);
    crate::ui_credentials::model_check_revision(
        db,
        &credential,
        model["oauth_id"].as_str(),
        &configuration,
    )
    .map(Some)
}

pub(super) fn apply(db: &Connection, models: &mut [Value]) -> ApiResult<()> {
    let checks = store::list(db, KIND).map_err(db_error)?;
    for model in models {
        let Some(check) = checks.iter().find(|check| check["id"] == model["id"]) else {
            continue;
        };
        let Some(expected) = check["scope"].as_str() else {
            continue;
        };
        if scope(db, model)?.as_deref() != Some(expected) {
            continue;
        }
        if check["rejected"] == true && model["protocol"] != "codex_app_server" {
            model["ready"] = json!(false);
            model["connection_issue"] = json!("authentication");
        }
        if let Some(status) = check["status"].as_str() {
            model["health"] = json!({
                "status": status,
                "http_status": check["http_status"],
                "latency_ms": check["latency_ms"],
                "detail": check["detail"],
                "checked_at": check["checked_at"],
            });
        } else if check["rejected"] == true {
            model["health"] = json!({
                "status": "auth_error",
                "http_status": 401,
                "latency_ms": null,
                "detail": "Authentication rejected",
                "checked_at": check["checked_at"],
            });
        }
    }
    Ok(())
}

pub(super) fn rejected(db: &Connection, model: &Value) -> ApiResult<bool> {
    if model["protocol"] == "codex_app_server" {
        return Ok(false);
    }
    let Some(id) = model["id"].as_str() else {
        return Ok(false);
    };
    let Some(check) = store::get(db, KIND, id).map_err(db_error)? else {
        return Ok(false);
    };
    matches_rejection(db, model, &check)
}

fn matches_rejection(db: &Connection, model: &Value, check: &Value) -> ApiResult<bool> {
    let Some(expected) = check["scope"]
        .as_str()
        .filter(|_| check["rejected"] == true)
    else {
        return Ok(false);
    };
    Ok(scope(db, model)?.as_deref() == Some(expected))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn record_result(
    db: &Connection,
    id: &str,
    expected: &str,
    started: f64,
    status: &str,
    http_status: Option<u16>,
    latency_ms: u64,
    detail: Option<&str>,
    rejected: bool,
) -> ApiResult<()> {
    let model = match model_record(db, id) {
        Ok(Some(model)) => model,
        Ok(None) | Err((400 | 404, _)) => return Ok(()),
        Err(error) => return Err(error),
    };
    if scope(db, &model)?.as_deref() != Some(expected) {
        return Ok(());
    }
    let bounded_detail = detail.map(|text| text.chars().take(240).collect::<String>());
    let result = json!({
        "id": id,
        "scope": expected,
        "rejected": rejected,
        "status": status,
        "http_status": http_status,
        "latency_ms": latency_ms,
        "detail": bounded_detail,
        "checked_at": started,
    });
    db.execute(
        "INSERT INTO ui_documents(kind,id,body,revision,updated) VALUES (?1,?2,?3,1,?4)
         ON CONFLICT(kind,id) DO UPDATE SET body=excluded.body,updated=excluded.updated
         WHERE ui_documents.updated<=excluded.updated",
        params![KIND, id, result.to_string(), started],
    )
    .map_err(db_error)?;
    Ok(())
}
