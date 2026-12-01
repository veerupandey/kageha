//! Owner-defined display labels for connected accounts.
use crate::ui_store::{self as store, db_error, ApiResult};
use rusqlite::Connection;
use serde_json::{json, Value};

pub(crate) fn matches(saved: &Value, label: &str) -> bool {
    saved
        .as_str()
        .is_some_and(|saved| saved.to_lowercase() == label.to_lowercase())
}

pub(crate) fn save(
    db: &Connection,
    kind: &str,
    id: &str,
    accounts: Vec<String>,
    request: &Value,
    reserved: impl Fn(&str) -> bool,
) -> ApiResult<Value> {
    let label = request["label"]
        .as_str()
        .filter(|s| !s.chars().any(char::is_control))
        .map(str::trim)
        .filter(|s| s.chars().count() <= 64)
        .ok_or((400, "Enter an account label of up to 64 characters.".into()))?;
    let mut current = store::get(db, kind, id)
        .map_err(db_error)?
        .ok_or((404, "Account not found.".into()))?;
    if !label.is_empty() {
        if reserved(&label.to_lowercase()) {
            return Err((
                400,
                "Choose a label that differs from the integration and account IDs.".into(),
            ));
        }
        for other in accounts.into_iter().filter(|other| other != id) {
            if store::get(db, kind, &other)
                .map_err(db_error)?
                .is_some_and(|row| matches(&row["label"], label))
            {
                return Err((
                    409,
                    "Another account in this service already uses that label.".into(),
                ));
            }
        }
    }
    let label = if label.is_empty() {
        Value::Null
    } else {
        json!(label)
    };
    if current["label"] != label {
        current["label"] = label;
        current = store::put(db, kind, id, current).map_err(db_error)?;
    }
    Ok(json!({"label": current["label"], "revision": current["revision"]}))
}
