//! Native settings and provider catalog. Credentials never appear in API replies.
mod connections;
mod model_checks;
use crate::{
    native_chat, server,
    ui_store::{self as store, db_error, ApiResult},
    webui::{self, Database},
};
#[derive(Clone)]
pub(crate) struct Provider {
    pub url: String,
    pub key: String,
    pub model: String,
    pub protocol: String,
    pub source: Option<crate::ui_credentials::ModelSource>,
    /// The model entry's `context_window` in tokens, when it has one.
    pub context_window: Option<u64>,
    /// User-selected reasoning effort for this turn, resolved/clamped to this model.
    pub reasoning_effort: Option<String>,
    /// Reasoning efforts advertised by this model (used to clamp effort on fallback).
    pub supported_reasoning_efforts: Vec<String>,
    /// Optional provider-configured HTTP header name for stable per-conversation session IDs.
    pub session_header: Option<String>,
}
impl Provider {
    pub(crate) fn same_route(&self, other: &Self) -> bool {
        self.protocol == other.protocol
            && self.url == other.url
            && self.model == other.model
            && self.key == other.key
            && self.session_header == other.session_header
            && self.source.as_ref().map(|s| s.id.as_str())
                == other.source.as_ref().map(|s| s.id.as_str())
    }
    fn validate(&self) -> std::io::Result<()> {
        kageha_models::Provider {
            url: self.url.clone(),
            key: self.key.clone(),
            model: self.model.clone(),
            protocol: self.protocol.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            session_header: self.session_header.clone(),
        }
        .validate()
    }
}
use serde_json::{json, Value};
use kageha_core::contracts::execution::{model_failure, Control, ModelFailureKind, ModelPort, ModelRequest};
use std::{collections::HashMap, sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc, Mutex, OnceLock}, time::{Duration, Instant}};
use crate::http::{Header, Method, Request, Response};
static MODEL_ENV: OnceLock<kageha_models::catalog::Environment> = OnceLock::new();
static MODELS_CACHE: OnceLock<Mutex<Option<(Instant, String, Value)>>> = OnceLock::new();
static MODELS_CACHE_GEN: AtomicU64 = AtomicU64::new(1);
static FALLBACK_CACHE: OnceLock<Mutex<HashMap<(String, u64, u64, String, String), (Instant, Vec<Provider>)>>> = OnceLock::new();
static MODELS_REFRESHING: AtomicBool = AtomicBool::new(false);
const MODELS_CACHE_TTL: Duration = Duration::from_secs(300);
const FALLBACK_CACHE_TTL: Duration = Duration::from_secs(60);

pub(crate) fn invalidate_models_cache() {
    MODELS_CACHE_GEN.fetch_add(1, Ordering::AcqRel);
    if let Some(cache) = MODELS_CACHE.get() {
        if let Ok(mut guard) = cache.lock() {
            *guard = None;
        }
    }
    if let Some(cache) = FALLBACK_CACHE.get() {
        if let Ok(mut guard) = cache.lock() {
            guard.clear();
        }
    }
}

/// Pre-warms the models cache, vault secret cache, and local model inventories on a
/// background thread so initial requests and turns complete without cold stalls.
pub(crate) fn warm_startup(db: Database) {
    std::thread::spawn(move || {
        use kageha_workspace::secrets::SecretSource as _;
        let _ = crate::ui_secret_scan::VaultSecrets::new(&db).values();
        let _ = list_models_fast(&db);
        let _ = kageha_models::codex::inventory(false);
        for home in connections::codex_homes(&db) {
            let _ = kageha_models::codex::inventory_for(Some(&home), false);
        }
        invalidate_models_cache();
        let _ = list_models_fast(&db);
        crate::ui_global_events::publish("config_changed", None, json!({"path": "/api/models"}));
    });
}
pub(crate) fn model_env(name: &str) -> Option<String> {
    MODEL_ENV
        .get()
        .and_then(|env| env.get(name))
        .or_else(|| std::env::var(name).ok())
}
fn setting(db: &rusqlite::Connection, id: &str, default: Value) -> ApiResult<Value> {
    Ok(store::get(db, "setting", id)
        .map_err(db_error)?
        .unwrap_or(default))
}
pub(crate) fn secret(db: &rusqlite::Connection, id: &str) -> ApiResult<String> {
    crate::ui_credentials::secret(db,id)
}
pub(crate) fn save_secret(db: &rusqlite::Connection, id: &str, key: &str) -> ApiResult<()> {
    if key.len() > 17 * 1024 * 1024 || key.chars().any(char::is_control) {
        return Err((400, "Invalid credential".into()));
    }
    let res = crate::ui_credentials::save(db,id,key);
    invalidate_models_cache();
    res
}
fn valid_url(value: &str, key: &str) -> ApiResult<String> {
    let value = value.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(value).map_err(|_| (400, "Enter a valid HTTP(S) provider endpoint".into()))?;
    if value.len() > 2048
        || value.chars().any(char::is_control)
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err((
            400,
            "An HTTP(S) endpoint without embedded credentials is required".into(),
        ));
    }
    if !key.is_empty() && url.scheme() != "https" && !kageha_models::literal_loopback(&url) {
        return Err((400, "Use HTTPS or a literal loopback address (127.0.0.1 or ::1) with provider credentials".into()));
    }
    Ok(value.into())
}
fn sync_environment_model(
    db: &rusqlite::Connection,
    model: &str,
    url: &str,
) -> rusqlite::Result<()> {
    let existing = store::get(db, "model", model)?;
    if existing
        .as_ref()
        .is_none_or(|value| value["provider"] == "environment")
    {
        store::put(
            db,
            "model",
            model,
            json!({"id":model,"provider":"environment","model":model,"base_url":url,"protocol":"openai_compat"}),
        )?;
    }
    Ok(())
}
const RETIRED_MODEL_ROLE: &str = "acknowledgment";

pub(crate) fn initialize(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    if let Some(Value::Object(mut roles)) = store::get(db, "setting", "roles")? {
        if roles.remove(RETIRED_MODEL_ROLE).is_some() {
            store::put(db, "setting", "roles", Value::Object(roles))?;
        }
    }
    if let (Ok(model), Ok(url)) = (
        std::env::var("KAGEHA_MODEL"),
        std::env::var("KAGEHA_PROVIDER_URL"),
    ) {
        sync_environment_model(db, &model, &url)?;
    }
    Ok(())
}
pub(crate) fn initialize_workspace(
    db: &rusqlite::Connection,
    workspace: &std::path::Path,
) -> rusqlite::Result<()> {
    let env = kageha_models::catalog::Environment::load(
        &kageha_models::catalog::default_env_paths(workspace),
    )
    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let _ = MODEL_ENV.set(env);
    let catalog = kageha_models::catalog::Catalog::load(
        &kageha_models::catalog::default_paths(workspace),
        model_env,
    )
    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    sync_catalog(db, &catalog)?;
    Ok(())
}
const RETIRED_PROVIDERS: &[&str] = &["kiro", "cheapllm", "cloudflare", "reflection"];

fn is_retired_model(row: &Value) -> bool {
    let provider = row["provider"].as_str().unwrap_or("");
    let id = row["id"].as_str().unwrap_or("");
    let model = row["model"].as_str().unwrap_or("");
    RETIRED_PROVIDERS.contains(&provider)
        || id == "commandcode/reflection-beam-free"
        || model.starts_with("reflection/")
}

// Remember imported baselines so restarts refresh catalog entries without replacing UI edits.
fn sync_catalog(
    db: &rusqlite::Connection,
    catalog: &kageha_models::catalog::Catalog,
) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    let db = &tx;
    let content = |value: &Value| {
        let mut value = value.clone();
        if let Some(fields) = value.as_object_mut() {
            fields.remove("revision");
        }
        value
    };
    let mut active_ids = std::collections::HashSet::with_capacity(catalog.models.len());
    let mut active_providers = std::collections::HashSet::new();
    for row in &catalog.models {
        let id = row["id"].as_str().unwrap();
        active_ids.insert(id);
        if let Some(provider) = row["provider"].as_str() {
            active_providers.insert(provider);
        }
        let existing = store::get(db, "model", id)?;
        let previous = store::get(db, "catalog-model", id)?;
        // An explicitly imported account-scoped endpoint remains usable when
        // the old dotenv source is no longer loaded after vault migration.
        // Never downgrade it to a literal unresolved environment placeholder.
        let mut imported=row.clone();
        if imported["base_url"].as_str().is_some_and(|url|url.contains('$')) {
            if let Some(base)=previous.as_ref().or(existing.as_ref()).filter(|old|old["protocol"]==imported["protocol"]).and_then(|old|old["base_url"].as_str()).filter(|base|!base.is_empty()&&!base.contains('$')) {
                imported["base_url"]=json!(base);
            }
        }
        let row=&imported;
        if existing.is_none()
            || previous.as_ref().is_some_and(|old| {
                existing
                    .as_ref()
                    .is_some_and(|v| content(v) == content(old))
            })
        {
            if existing.as_ref().is_none_or(|v| content(v) != *row) {
                store::put(db, "model", id, row.clone())?;
            }
        }
        if previous.as_ref().is_none_or(|v| content(v) != *row) {
            store::put(db, "catalog-model", id, row.clone())?;
        }
    }
    let mut removed_ids = std::collections::HashSet::new();
    let mut removed_conn_ids = std::collections::HashSet::new();
    for old in store::list(db, "catalog-model")? {
        let Some(id) = old["id"].as_str() else {
            continue;
        };
        if active_ids.contains(id) {
            continue;
        }
        db.execute("DELETE FROM ui_documents WHERE kind='catalog-model' AND id=?", [id])?;
        if let Some(existing) = store::get(db, "model", id)? {
            if content(&existing) == content(&old) || is_retired_model(&existing) {
                db.execute("DELETE FROM ui_documents WHERE kind='model' AND id=?", [id])?;
                removed_ids.insert(id.to_owned());
            }
        }
    }
    for row in store::list(db, "model")? {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        if active_ids.contains(id) {
            continue;
        }
        let provider = row["provider"].as_str().unwrap_or("");
        if is_retired_model(&row)
            && (!RETIRED_PROVIDERS.contains(&provider) || !active_providers.contains(provider))
        {
            db.execute("DELETE FROM ui_documents WHERE kind='model' AND id=?", [id])?;
            removed_ids.insert(id.to_owned());
        }
    }
    for conn in store::list(db, "model-connection")? {
        let Some(id) = conn["id"].as_str() else {
            continue;
        };
        let provider = conn["provider"].as_str().unwrap_or("");
        if RETIRED_PROVIDERS.contains(&provider) && !active_providers.contains(provider) {
            db.execute("DELETE FROM ui_documents WHERE kind='model-connection' AND id=?", [id])?;
            removed_conn_ids.insert(id.to_owned());
        }
    }
    if (!removed_ids.is_empty() || !removed_conn_ids.is_empty())
        && store::get(db, "setting", "roles")?.is_some()
    {
        let mut roles = store::get(db, "setting", "roles")?.unwrap_or(Value::Null);
        let mut changed = false;
        for slot in ["default", "planner", "worker"] {
            let Some(chosen) = roles[slot].as_str() else {
                continue;
            };
            let matches_conn = chosen
                .strip_prefix("connection/")
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(conn_id, _)| removed_conn_ids.contains(conn_id));
            if removed_ids.contains(chosen) || matches_conn {
                roles[slot] = json!("");
                changed = true;
            }
        }
        if changed {
            store::put(db, "setting", "roles", roles)?;
        }
    }
    if store::get(db, "setting", "catalog-roles")?
        .as_ref()
        .is_none_or(|v| content(v) != catalog.roles)
    {
        store::put(db, "setting", "catalog-roles", catalog.roles.clone())?;
    }
    tx.commit()?;
    Ok(())
}
pub(crate) fn model_key(db: &rusqlite::Connection, model: &Value) -> ApiResult<String> {
    if let Some(id) = model["connection_id"].as_str() {
        return secret(db, &connections::credential_id(id));
    }
    let provider = model["provider"].as_str().unwrap_or("environment");
    check_verified_key_origin(db, provider, model["base_url"].as_str().unwrap_or(""))?;
    let saved = secret(db, provider)?;
    if !saved.is_empty() {
        return Ok(saved);
    }
    if crate::ui_credentials::managed(db,provider)? { return Ok(String::new()); }
    let name = if provider == "environment" {
        "KAGEHA_API_KEY"
    } else {
        model["api_key_env"].as_str().unwrap_or("")
    };
    Ok(kageha_models::catalog::credential(name, model_env))
}

fn check_verified_key_origin(db: &rusqlite::Connection, provider: &str, base: &str) -> ApiResult<()> {
    if matches!(provider, "openai" | "anthropic") {
        let origin = setting(db, &format!("verified-key-origin:{provider}"), Value::Null)?;
        if let Some(expected) = origin["origin"].as_str() {
            if !reqwest::Url::parse(base).is_ok_and(|url| url.origin().ascii_serialization() == expected) {
                return Err((409, "This provider name is connected to its official API. Enter a separate name for a compatible endpoint.".into()));
            }
        }
    }
    Ok(())
}
pub(crate) fn connection_id(model: &str) -> Option<&str> {
    connections::connection_id(model)
}

pub(crate) use connections::{codex_homes_conn, provider_connection_key};

pub(crate) fn uses_named_connection(provider: &Provider) -> bool {
    provider.source.as_ref().is_some_and(|source| connection_id(&source.id).is_some())
        || (provider.protocol == "codex_app_server" && provider.url != "codex://local")
}

fn merge_catalog_defaults(db: &rusqlite::Connection, id: &str, record: &mut Value, catalogs: Option<&[Value]>) -> ApiResult<()> {
    let needs_caps = record.get("request_capabilities").is_none()
        || record["request_capabilities"]["reasoning_efforts"].as_array().is_none_or(|a| a.is_empty());
    let needs_hdr = record["session_header"].is_null();
    if !needs_caps && !needs_hdr { return Ok(()); }
    let catalog_id = connections::base_model_id(id).unwrap_or(id);
    let by_id = match catalogs {
        Some(list) => list.iter().find(|c| c["id"] == catalog_id).cloned(),
        None => store::get(db, "catalog-model", catalog_id).map_err(db_error)?,
    };
    let mut loaded: Option<Vec<Value>> = None;
    let mut find = |pred: &dyn Fn(&Value) -> bool| -> ApiResult<Option<Value>> {
        if let Some(list) = catalogs { return Ok(list.iter().find(|c| pred(c)).cloned()); }
        if loaded.is_none() { loaded = Some(store::list(db, "catalog-model").map_err(db_error)?); }
        Ok(loaded.as_deref().unwrap().iter().find(|c| pred(c)).cloned())
    };
    if needs_caps {
        let cap_src = match by_id.as_ref() {
            Some(c) if c["model"] == record["model"] && c["request_capabilities"].is_object() => Some(c.clone()),
            _ if record["protocol"] == "codex_app_server" => find(&|c| {
                c["protocol"] == "codex_app_server" && c["model"] == record["model"] && c["request_capabilities"].is_object()
            })?,
            _ => None,
        };
        if let Some(mut c) = cap_src {
            if !record["request_capabilities"].is_object() {
                record["request_capabilities"] = c["request_capabilities"].take();
            } else if let (Some(dst), Some(src)) = (record["request_capabilities"].as_object_mut(), c["request_capabilities"].as_object()) {
                for (k, v) in src { dst.entry(k.clone()).or_insert_with(|| v.clone()); }
            }
        }
    }
    if needs_hdr {
        let same = |c: &Value| c["session_header"].as_str().is_some_and(|s| !s.is_empty())
            && c["provider"] == record["provider"] && c["protocol"] == record["protocol"]
            && c["base_url"].as_str().map(|s| s.trim_end_matches('/')) == record["base_url"].as_str().map(|s| s.trim_end_matches('/'));
        let src = match by_id.filter(&same) { Some(c) => Some(c), None => find(&same)? };
        if let Some(c) = src { record["session_header"] = c["session_header"].clone(); }
    }
    Ok(())
}

pub(crate) fn extract_reasoning_efforts(record: &Value) -> Vec<String> {
    record["request_capabilities"]["reasoning_efforts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

pub(crate) fn supported_reasoning_efforts(db: &rusqlite::Connection, model_id: &str) -> ApiResult<Vec<String>> {
    let id = if model_id.is_empty() {
        selected_id(db, "", "default")?
    } else {
        model_id.to_owned()
    };
    let Some(record) = model_record(db, &id)? else {
        return Ok(Vec::new());
    };
    Ok(extract_reasoning_efforts(&record))
}

const REASONING_EFFORT_LADDER: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

fn off_reactor<T: Send>(f: impl FnOnce() -> T + Send) -> ApiResult<T> {
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| s.spawn(f).join()).map_err(|_| (500, "Model probe worker failed".into()))
    } else { Ok(f()) }
}

fn parse_reasoning_efforts(value: &Value) -> ApiResult<Vec<String>> {
    let mut ranks = std::collections::BTreeSet::new();
    for item in value.as_array().ok_or((400, "Expected an array of reasoning effort tiers".into()))? {
        let lower = item.as_str().map(|s| s.trim().to_ascii_lowercase())
            .ok_or((400, "Reasoning effort tiers must be strings".into()))?;
        ranks.insert(REASONING_EFFORT_LADDER.iter().position(|&t| t == lower)
            .ok_or((400, "Invalid reasoning effort tier".into()))?);
    }
    Ok(ranks.into_iter().map(|r| REASONING_EFFORT_LADDER[r].to_owned()).collect())
}

/// Resolves a requested reasoning effort against a model's advertised effort list.
/// Returns exact match if present; otherwise clamps to the closest supported tier
/// along the canonical ladder, or `None` when the model advertises no efforts.
pub(crate) fn resolve_effort_for_model(supported: &[String], requested: Option<&str>) -> Option<String> {
    let requested = requested.map(str::trim).filter(|s| !s.is_empty())?;
    if supported.is_empty() {
        return None;
    }
    if let Some(exact) = supported.iter().find(|s| s.as_str() == requested) {
        return Some(exact.clone());
    }
    let req_rank = REASONING_EFFORT_LADDER.iter().position(|&tier| tier == requested)? as isize;
    supported
        .iter()
        .filter_map(|s| {
            let rank = REASONING_EFFORT_LADDER.iter().position(|&tier| tier == s.as_str())? as isize;
            Some(((rank - req_rank).abs(), rank, s))
        })
        .min_by_key(|(dist, rank, _)| (*dist, *rank))
        .map(|(_, _, s)| s.clone())
}

pub(crate) fn model_record(db: &rusqlite::Connection, id: &str) -> ApiResult<Option<Value>> {
    let mut record = if id.starts_with("connection/") {
        connections::model(db, id)?
    } else {
        store::get(db, "model", id).map_err(db_error)?
    };
    if let Some(ref mut rec) = record {
        merge_catalog_defaults(db, id, rec, None)?;
    }
    Ok(record)
}

fn codex_home(db: &rusqlite::Connection, model: &Value) -> ApiResult<Option<std::path::PathBuf>> {
    model["connection_id"].as_str().map(|id| connections::codex_home(db, id)).transpose()
}
fn available(db: &rusqlite::Connection, model: &Value) -> ApiResult<bool> {
    if model["protocol"] == "codex_app_server" {
        let home = codex_home(db, model)?;
        return Ok(model["provider"] == "openai-codex-app" && model["model"].as_str()
            .is_some_and(|model| kageha_models::codex::available_for(home.as_deref(), model)));
    }
    if !kageha_models::catalog::supported(model["protocol"].as_str().unwrap_or("openai_compat"))
    {
        return Ok(false);
    }
    endpoint_ready(db, model)
}

pub(crate) fn endpoint_ready(db: &rusqlite::Connection, model: &Value) -> ApiResult<bool> {
    endpoint_ready_with_key(db, model, None)
}

fn endpoint_ready_with_key(
    db: &rusqlite::Connection,
    model: &Value,
    preloaded_key: Option<&str>,
) -> ApiResult<bool> {
    let base = model["base_url"].as_str().unwrap_or("");
    if base.contains('$') {
        return Ok(false);
    }
    if let Some(id) = model["oauth_id"].as_str() {
        return Ok(crate::ui_credentials::oauth_ready(db, id).unwrap_or(false));
    }
    let protocol = model["protocol"].as_str().unwrap_or("openai_compat");
    let Ok(url) = kageha_models::catalog::completion_url(base, protocol) else {
        return Ok(false);
    };
    let owned;
    let key = match preloaded_key {
        Some(key) => key,
        None => {
            owned = match model_key(db, model) {
                Ok(key) => key,
                Err(_) => return Ok(false),
            };
            &owned
        }
    };
    if key.is_empty() && model["connection_id"].is_string() {
        return Ok(false);
    }
    if key.is_empty()
        && crate::ui_credentials::managed(db, model["provider"].as_str().unwrap_or("environment"))?
    {
        return Ok(false);
    }
    if (Provider {
        url,
        key: key.to_owned(),
        model: model["model"].as_str().unwrap_or("unknown").into(),
        protocol: protocol.into(),
        source: None,
        context_window: None,
        reasoning_effort: None,
        supported_reasoning_efforts: Vec::new(),
        session_header: model["session_header"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
    })
    .validate()
    .is_err()
    {
        return Ok(false);
    }
    // Anonymous proxies omit api_key_env. An explicitly configured credential
    // remains required even on loopback, matching dispatch/revocation checks.
    Ok(model["api_key_env"].as_str().is_none_or(str::is_empty) || !key.is_empty())
}
pub(crate) fn selected_id(db: &rusqlite::Connection, requested: &str, role: &str) -> ApiResult<String> {
    if !requested.is_empty() {
        return Ok(requested.into());
    }
    let roles = setting(db, "roles", json!({}))?;
    if let Some(id) = roles[role]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| roles["default"].as_str().filter(|s| !s.is_empty()))
    {
        return Ok(id.into());
    }
    if let Ok(id) = std::env::var("KAGEHA_MODEL") {
        if !id.is_empty() {
            return Ok(id);
        }
    }
    let ladders = setting(db, "catalog-roles", json!({}))?;
    for id in ladders
        .get(role)
        .or_else(|| ladders.get("default"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if let Some(model) = store::get(db, "model", id).map_err(db_error)? {
            let ready = if model["protocol"] == "codex_app_server" {
                let home = codex_home(db, &model)?;
                model["provider"] == "openai-codex-app"
                    && model["model"].as_str().is_some_and(|m| {
                        kageha_models::codex::available_cached(home.as_deref(), m).unwrap_or(false)
                    })
            } else {
                available(db, &model)?
            };
            if ready {
                return Ok(id.into());
            }
        }
    }
    let codex = kageha_models::codex::inventory_nonblocking(None, None);
    let (rows, codex_ids) = codex_catalog(db, &codex.models)?;
    if let Some(id) = codex_ids.into_iter().next() {
        return Ok(id);
    }
    // A single connected HTTP model is unambiguous even if it was added after
    // the bundled role ladders were authored. Multiple models need a choice.
    let mut inferred = None;
    for row in &rows {
        let Some(id) = row["id"].as_str() else { continue; };
        if row["protocol"] != "codex_app_server" && available(db, row)? {
            if inferred.is_some() {
                inferred = None;
                break;
            }
            inferred = Some(id.to_owned());
        }
    }
    if let Some(id) = inferred {
        return Ok(id);
    }
    Err((
        400,
        "Configure a ready model or select a default model".into(),
    ))
}
pub(crate) fn models(db: &Database) -> ApiResult<Vec<Value>> {
    Ok(model_inventory(db, false, None)?.0)
}
pub(crate) fn models_nonblocking(db: &Database) -> ApiResult<Vec<Value>> {
    Ok(model_inventory_mode(db, false, None, true)?.0)
}

fn model_inventory(db: &Database, refresh_codex: bool, refresh_connection: Option<&str>) -> ApiResult<(Vec<Value>, Value, Vec<Value>)> {
    model_inventory_mode(db, refresh_codex, refresh_connection, false)
}

fn model_inventory_mode(
    db: &Database,
    refresh_codex: bool,
    refresh_connection: Option<&str>,
    nonblocking: bool,
) -> ApiResult<(Vec<Value>, Value, Vec<Value>)> {
    let on_ready: Option<Arc<dyn Fn() + Send + Sync>> = nonblocking.then(|| {
        Arc::new(|| {
            invalidate_models_cache();
            crate::ui_global_events::publish("config_changed", None, json!({"path": "/api/models"}));
        }) as Arc<dyn Fn() + Send + Sync>
    });
    let (mut rows, codex) = base_model_inventory_mode(db, refresh_codex, nonblocking, on_ready.clone())?;
    let (mut named_models, named_connections) =
        connections::inventory_mode(db, &rows, refresh_connection, nonblocking, on_ready)?;
    model_checks::apply(&*db.lock().map_err(db_error)?, &mut named_models)?;
    rows.extend(named_models);
    Ok((rows, codex, named_connections))
}

fn base_model_inventory_mode(
    db: &Database,
    refresh_codex: bool,
    nonblocking: bool,
    on_ready: Option<Arc<dyn Fn() + Send + Sync>>,
) -> ApiResult<(Vec<Value>, Value)> {
    let codex = if nonblocking && !refresh_codex {
        kageha_models::codex::inventory_nonblocking(None, on_ready)
    } else {
        kageha_models::codex::inventory(refresh_codex)
    };
    let (mut rows, codex_ids) = codex_catalog(&*db.lock().map_err(db_error)?, &codex.models)?;
    {
        let connection = db.lock().map_err(db_error)?;
        let catalogs = store::list(&connection, "catalog-model").map_err(db_error)?;
        for row in &mut rows {
            if let Some(id) = row["id"].as_str().map(str::to_owned) {
                merge_catalog_defaults(&connection, &id, row, Some(&catalogs))?;
            }
        }
    }
    let mut readiness = std::collections::HashMap::new();
    for row in &mut rows {
        // Availability varies by connection and endpoint. Model names only
        // affect readiness when they fail validation.
        let model = row["model"].as_str().unwrap_or("unknown");
        let protocol = row["protocol"].as_str().unwrap_or("openai_compat");
        let native_search = kageha_models::catalog::completion_url(row["base_url"].as_str().unwrap_or(""), protocol)
            .ok().and_then(|url| kageha_models::native_search::advertised(&url, protocol, model));
        let valid_name = !model.trim().is_empty() && model.len() <= 256
            && !model.chars().any(char::is_control);
        let key = (["provider", "protocol", "base_url", "api_key_env", "oauth_id"]
            .map(|field| row[field].as_str().map(str::to_owned)), valid_name);
        let ready = if row["protocol"] == "codex_app_server" {
            row["provider"] == "openai-codex-app" && codex.models.iter().any(|entry| entry.id == model)
        } else {
            match readiness.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    *entry.insert(available(&*db.lock().map_err(db_error)?, row)?)
                }
            }
        };
        row["ready"] = json!(ready);
        row["native_search"] = json!(native_search.map(|backend| backend.id()));
        row["supported"] = json!(kageha_models::catalog::supported(
            row["protocol"].as_str().unwrap_or("openai_compat")
        ));
    }
    model_checks::apply(&*db.lock().map_err(db_error)?, &mut rows)?;
    Ok((rows, json!({"state":codex.state,"model_ids":codex_ids,"login_state":kageha_models::codex::login_state()})))
}

fn codex_model_entry(model: &kageha_models::codex::ModelInfo) -> Value {
    let mut entry = json!({
        "provider":"openai-codex-app","protocol":"codex_app_server","model":model.id,
        "display_name":model.label,"vision":model.vision,"capabilities":["tool_calling"]
    });
    if let Some(window) = model.context_window {
        entry["context_window"] = json!(window);
    }
    if !model.reasoning_efforts.is_empty() {
        entry["request_capabilities"] = json!({"reasoning_efforts": model.reasoning_efforts});
    }
    entry
}

fn codex_catalog(db: &rusqlite::Connection, discovered: &[kageha_models::codex::ModelInfo]) -> ApiResult<(Vec<Value>, Vec<String>)> {
    let mut rows = store::list(db, "model").map_err(db_error)?;
    let mut ids = Vec::new();
    for model in discovered {
        if let Some(row) = rows.iter_mut().find(|row| {
            row["provider"] == "openai-codex-app" && row["protocol"] == "codex_app_server" && row["model"] == model.id
        }) {
            let mut dirty = false;
            if kageha_models::catalog::vision(row) != model.vision {
                row["vision"] = json!(model.vision);
                dirty = true;
            }
            if !model.reasoning_efforts.is_empty()
                && row["request_capabilities"]["reasoning_efforts"] != json!(model.reasoning_efforts)
            {
                row["request_capabilities"] = json!({"reasoning_efforts": model.reasoning_efforts});
                dirty = true;
            }
            if dirty {
                if let Some(id) = row["id"].as_str().map(str::to_owned) {
                    if let Ok(saved) = store::put(db, "model", &id, row.clone()) {
                        *row = saved;
                    }
                }
            }
            if let Some(id) = row["id"].as_str() { ids.push(id.to_owned()); }
            continue;
        }
        let id = format!("openai-codex-app/{}", model.id);
        if rows.iter().any(|row| row["id"] == id) { continue; }
        let mut entry = codex_model_entry(model);
        entry["id"] = json!(id);
        let row = store::put(db, "model", &id, entry).map_err(db_error)?;
        ids.push(id);
        rows.push(row);
    }
    Ok((rows, ids))
}
/// The stored model record a role resolves to. Records saved before catalog
/// fields were copied lack `request_capabilities`; those come from the catalog
/// entry of the same id while it still names the same model.
pub(crate) fn configured_record(db: &Database, role: &str) -> ApiResult<Value> {
    configured_record_for(db, "", role)
}

pub(crate) fn configured_record_for(db: &Database, requested: &str, role: &str) -> ApiResult<Value> {
    let connection = db.lock().map_err(db_error)?;
    let id = selected_id(&connection, requested, role)?;
    let mut record = model_record(&connection, &id)?.ok_or((400, "The selected model is not configured".into()))?;
    if record.get("request_capabilities").is_none() {
        if let Some(catalog) = store::get(&connection, "catalog-model", &id).map_err(db_error)? {
            if catalog["model"] == record["model"] && catalog["request_capabilities"].is_object() {
                record["request_capabilities"] = catalog["request_capabilities"].clone();
            }
        }
    }
    Ok(record)
}

pub(crate) fn configured(db: &Database, requested: &str, role: &str) -> ApiResult<Provider> {
    configure_model_with_id(db, requested, role, false).map(|(_, provider)| provider)
}

pub(crate) fn routable(db: &Database, requested: &str, role: &str) -> ApiResult<Provider> {
    configure_model_with_id(db, requested, role, true).map(|(_, provider)| provider)
}

fn configure_model_with_id(
    db: &Database,
    requested: &str,
    role: &str,
    reject_failed_check: bool,
) -> ApiResult<(String, Provider)> {
    let connection = db.lock().map_err(db_error)?;
    let (connection, id) = match selected_id(&connection, requested, role) {
        Ok(id) => (connection, id),
        Err(_) if requested.is_empty() && kageha_models::codex::cached_inventory(None).is_none() => {
            drop(connection);
            let codex = kageha_models::codex::inventory(false);
            let connection = db.lock().map_err(db_error)?;
            let _ = codex_catalog(&connection, &codex.models)?;
            let id = selected_id(&connection, requested, role)?;
            (connection, id)
        }
        Err(error) => return Err(error),
    };
    let model = model_record(&connection, &id)?
        .ok_or((400, "The selected model is not configured".into()))?;
    if reject_failed_check && model_checks::rejected(&connection, &model)? {
        return Err((400, "The provider rejected this model’s credentials. Update or retest the connection in Models.".into()));
    }
    if model["protocol"] == "codex_app_server" {
        if std::env::var("KAGEHA_DISABLE_LOCAL_CODEX").as_deref() == Ok("1") {
            return Err((400, "Local Codex is disabled on this instance".into()));
        }
        let home = codex_home(&connection, &model)?;
        let name = model["model"].as_str().unwrap_or_default().to_owned();
        let valid_provider = model["provider"] == "openai-codex-app" && !name.is_empty();
        let label = model["connection_label"].as_str().unwrap_or("local Codex account").to_owned();
        let cached = valid_provider
            .then(|| kageha_models::codex::available_cached(home.as_deref(), &name))
            .flatten();
        let (model, home) = match cached {
            Some(true) => (model, home),
            Some(false) => return Err((400, format!("This model is unavailable through {label}"))),
            None => {
                drop(connection);
                if !valid_provider || !kageha_models::codex::available_for(home.as_deref(), &name) {
                    return Err((400, format!("This model is unavailable through {label}")));
                }
                let connection = db.lock().map_err(db_error)?;
                let refreshed = model_record(&connection, &id)?
                    .ok_or((400, "The selected model is not configured".into()))?;
                let refreshed_home = codex_home(&connection, &refreshed)?;
                if refreshed["protocol"] != "codex_app_server"
                    || refreshed["provider"] != "openai-codex-app"
                    || refreshed["model"].as_str() != Some(name.as_str())
                    || refreshed_home != home
                {
                    return Err((400, format!("This model is unavailable through {label}")));
                }
                (refreshed, refreshed_home)
            }
        };
        let url = match home {
            Some(home) => reqwest::Url::from_file_path(home).map_err(|_| (500, "Invalid Codex connection storage".into()))?.into(),
            None => "codex://local".into(),
        };
        return Ok((id, Provider {
            url, key: String::new(),
            model: name,
            protocol: "codex_app_server".into(), source: None,
            context_window: model_context_window(&model),
            reasoning_effort: None,
            supported_reasoning_efforts: extract_reasoning_efforts(&model),
            session_header: None,
        }));
    }
    let protocol = model["protocol"].as_str().unwrap_or("openai_compat");
    let supported = kageha_models::catalog::supported(protocol);
    // Preserve the concrete vault error instead of masking it as a missing adapter.
    let preloaded_key = if model["oauth_id"].as_str().is_none() && supported {
        Some(model_key(&connection, &model)?)
    } else {
        None
    };
    if !supported || !endpoint_ready_with_key(&connection, &model, preloaded_key.as_deref())? {
        if let Some(label) = model["connection_label"].as_str() {
            return Err((400, format!("Check the API key and model availability for {label}")));
        }
        return Err((
            400,
            "Selected model needs credentials, endpoint configuration or a supported adapter"
                .into(),
        ));
    }
    let key = match preloaded_key {
        Some(key) => key,
        None => model_key(&connection, &model)?,
    };
    let base = valid_url(model["base_url"].as_str().unwrap_or(""), &key)?;
    let url = kageha_models::catalog::completion_url(&base, protocol)
        .map_err(|e| (400, e.to_string()))?;
    let model_name: String = model["model"].as_str().unwrap_or(&id).into();
    Ok((id.clone(), Provider {
        source: Some(crate::ui_credentials::ModelSource {
            db: db.clone(),
            id,
            provider: model["provider"].as_str().unwrap_or("environment").into(),
            model: model_name.clone(),
            protocol: protocol.into(),
            url: url.clone(),
            destination: crate::ui_credentials::model_origin(&url)?,
        }),
        url,
        key: String::new(),
        model: model_name,
        protocol: protocol.into(),
        context_window: model_context_window(&model),
        reasoning_effort: None,
        supported_reasoning_efforts: extract_reasoning_efforts(&model),
        session_header: model["session_header"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
    }))
}
/// The `context_window` of a configured model, from its `models.yaml` entry. `None` when the
/// entry has none; the runtime then assumes a conservative default.
fn model_context_window(model: &Value) -> Option<u64> {
    model["context_window"].as_u64().filter(|tokens| *tokens > 0)
}
pub(crate) fn list_models(db: &Database) -> ApiResult<Value> {
    list_models_fast(db)
}

fn compute_models_fast(db: &Database, db_path: &str) -> ApiResult<Value> {
    let rows = model_inventory_mode(db, false, None, true)?.0;
    let (default, credentials_locked) = {
        let connection = db.lock().map_err(db_error)?;
        (selected_id(&connection, "", "default").unwrap_or_default(),
         crate::ui_credentials::keychain_status(&connection)["locked"] == true)
    };
    let result = json!({"models":rows.iter().map(|v|v["id"].clone()).collect::<Vec<_>>(),"all":rows.into_iter().map(public_model).collect::<Vec<_>>(),"default":default,"default_model":default,"credentials_locked":credentials_locked});
    if !db_path.is_empty() {
        if let Ok(mut guard) = MODELS_CACHE.get_or_init(|| Mutex::new(None)).lock() {
            *guard = Some((Instant::now(), db_path.to_owned(), result.clone()));
        }
    }
    Ok(result)
}

pub(crate) fn list_models_fast(db: &Database) -> ApiResult<Value> {
    let db_path = {
        let connection = db.lock().map_err(db_error)?;
        connection.path().unwrap_or("").to_owned()
    };
    if !db_path.is_empty() {
        let cached = MODELS_CACHE
            .get_or_init(|| Mutex::new(None))
            .lock()
            .ok()
            .and_then(|g| g.as_ref().filter(|(_, p, _)| *p == db_path).map(|(t, _, v)| (t.elapsed(), v.clone())));
        if let Some((age, value)) = cached {
            if age > MODELS_CACHE_TTL && !MODELS_REFRESHING.swap(true, std::sync::atomic::Ordering::AcqRel) {
                let db = db.clone();
                let path = db_path.clone();
                if std::thread::Builder::new().name("models-refresh".into()).spawn(move || {
                    let _ = compute_models_fast(&db, &path);
                    MODELS_REFRESHING.store(false, std::sync::atomic::Ordering::Release);
                }).is_err() {
                    MODELS_REFRESHING.store(false, std::sync::atomic::Ordering::Release);
                }
            }
            return Ok(value);
        }
    }
    compute_models_fast(db, &db_path)
}
fn public_model(mut row: Value) -> Value {
    let default_harness = kageha_models::catalog::default_harness(&row);
    if let Some(fields) = row.as_object_mut() {
        for key in ["base_url", "api_key_env", "oauth_id", "session_header"] {
            fields.remove(key);
        }
        fields.insert("default_harness".into(), json!(default_harness));
    }
    row
}
fn search_status(db: &rusqlite::Connection, workspace: &std::path::Path) -> ApiResult<Value> {
    use crate::ui_web_search::{api_key, Backend, Config};
    let mut saved = setting(db, "search", json!({}))?;
    let config = Config::for_workspace(workspace, saved["backend"].as_str());
    let backend = config.backend.to_ascii_lowercase();
    let backend = if backend == "duckduckgo" { "ddg" } else { &backend };
    let label = Backend::ALL.into_iter().find(|engine| engine.id() == backend)
        .map(Backend::label).unwrap_or(if backend == "auto" { "Auto" } else { &config.backend });
    saved["configured"] = json!(backend);
    saved["label"] = json!(label);
    let options = std::iter::once(json!({"id":"auto","label":"Auto (native search when supported)","ready":true}))
        .chain(Backend::ALL.into_iter().map(|engine| json!({
            "id":engine.id(),"label":engine.label(),
            "ready":engine == Backend::Ddg || api_key(db, engine, model_env).is_some()
        })))
        .collect::<Vec<_>>();
    saved["options"] = json!(options);
    if model_env("KAGEHA_WEB_SEARCH").is_some_and(|value| !value.trim().is_empty()) {
        saved["source"] = json!("env");
    }
    Ok(saved)
}

fn discovery_error(error: std::io::Error) -> (u16, String) {
    let status = model_failure(&error).and_then(|failure| failure.http_status);
    let message = match status {
        Some(401 | 403) => "The provider rejected model discovery. Check the API key and its model-list permissions, or enter a model ID manually.",
        Some(404 | 405 | 501) => "This endpoint does not offer model discovery. Check the base URL or enter the exact model ID manually.",
        Some(429) => "The provider rate-limited model discovery. Try again shortly or enter a model ID manually.",
        _ => "Could not load models. Check the connection and endpoint, or enter a model ID manually.",
    };
    (status.filter(|status| matches!(status, 401 | 403 | 429)).unwrap_or(502), message.into())
}

fn classify_test_failure(error: &std::io::Error, codex: bool) -> (&'static str, Option<u16>, String, String) {
    let failure = model_failure(error);
    let http_status = failure.and_then(|f| f.http_status);
    let kind = failure.map(|f| f.kind);
    let raw = failure
        .map(|f| f.message.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| error.to_string());
    let raw_detail: String = raw.chars().take(240).collect();
    let (category, message) = match (http_status, kind) {
        (Some(401 | 403), _) | (_, Some(ModelFailureKind::Authentication)) if codex => (
            "auth_error",
            "Codex could not authenticate. Check your ChatGPT sign-in on the Kageha host and try again.",
        ),
        (Some(401 | 403), _) | (_, Some(ModelFailureKind::Authentication)) => (
            "auth_error",
            "The provider rejected this model's credentials. Check the API key and its permissions.",
        ),
        (Some(402), _) => (
            "billing_error",
            "The provider reported an exhausted balance or billing requirement (HTTP 402).",
        ),
        (Some(429), _) | (_, Some(ModelFailureKind::RateLimited)) => (
            "rate_limited",
            "The provider reported a quota or rate limit (HTTP 429). Check usage or retry shortly.",
        ),
        (Some(404), _) => (
            "config_error",
            "The provider could not find this model (HTTP 404). Check its model ID and endpoint.",
        ),
        (Some(400 | 422), _) => (
            "config_error",
            "The provider rejected the test request (HTTP 400/422). Check the model ID and protocol.",
        ),
        _ if error.kind() == std::io::ErrorKind::TimedOut => (
            "timeout",
            "The test timed out. Check that the provider is reachable and try again.",
        ),
        _ if error.kind() == std::io::ErrorKind::PermissionDenied && codex => (
            "auth_error",
            "Sign in to Codex with ChatGPT and try again.",
        ),
        _ if codex => (
            "unavailable",
            "Codex could not complete the test. Check the local Codex connection or try a different model.",
        ),
        _ => (
            "unavailable",
            "The provider could not complete the model test. Check the endpoint or try a different model.",
        ),
    };
    (category, http_status, message.to_owned(), raw_detail)
}

fn probe_model_detailed(db: &Database, requested_id: &str, timeout_secs: u64) -> ApiResult<Value> {
    let started = store::now();
    let timer = Instant::now();
    let (id, scope, mut meta) = {
        let connection = db.lock().map_err(db_error)?;
        let id = selected_id(&connection, requested_id, "default")?;
        let row = model_record(&connection, &id)?
            .ok_or((400, "The selected model is not configured".into()))?;
        let scope = model_checks::scope(&connection, &row)?;
        let meta = json!({
            "provider": row["provider"],
            "protocol": row["protocol"],
            "connection_id": row["connection_id"],
            "connection_label": row["connection_label"],
            "display_name": row["display_name"].as_str().or(row["model"].as_str()).unwrap_or(&id),
        });
        (id, scope, meta)
    };
    let mut codex = false;
    let probe = configured(db, &id, "default")
        .map_err(|(status, msg)| ("config_error", Some(status), msg.clone(), msg))
        .and_then(|cfg| {
            codex = cfg.protocol == "codex_app_server";
            let request = ModelRequest {
                messages: vec![json!({"role":"user","content":"Reply with OK."})],
                tools: Vec::new(),
                role: Default::default(),
            };
            crate::ui_credentials::model(vec![cfg])
                .and_then(|model| model.complete(request, &Control {
                    cancelled: &AtomicBool::new(false),
                    deadline: Some(Instant::now() + Duration::from_secs(timeout_secs)),
                }))
                .map_err(|error| classify_test_failure(&error, codex))
        });
    let latency_ms = timer.elapsed().as_millis() as u64;
    let (category, http_status, message, detail) = match probe {
        Ok(reply) if reply.tool_calls.is_empty() && reply.content.as_str().is_some_and(|s| !s.trim().is_empty()) =>
            ("ok", Some(200), "OK".to_owned(), String::new()),
        Ok(_) => {
            let msg = "This model did not return a text response. Try another chat model.";
            ("unavailable", Some(502), msg.to_owned(), msg.to_owned())
        }
        Err(failure) => failure,
    };
    let ok = category == "ok";
    if let Some(scope) = scope.as_deref() {
        let _ = model_checks::record_result(
            &*db.lock().map_err(db_error)?, &id, scope, started, category, http_status, latency_ms,
            (!ok).then_some(detail.as_str()), category == "auth_error" && !codex,
        );
        invalidate_models_cache();
    }
    meta["model_id"] = json!(id);
    meta["ok"] = json!(ok);
    meta["status"] = json!(category);
    meta["http_status"] = json!(http_status);
    meta["latency_ms"] = json!(latency_ms);
    if ok {
        meta["message"] = json!(message);
    } else {
        meta["error"] = json!(message);
        meta["raw_detail"] = json!(detail);
    }
    Ok(meta)
}

fn key_models(db: &Database, provider: &str, key: &str) -> ApiResult<Vec<String>> {
    let (base, protocol, canonical_origin, preferred): (&str, &str, &str, &[&str]) = match provider {
        "openai" => ("https://api.openai.com/v1", "openai_compat", "https://api.openai.com", &["gpt-6.1-sol", "gpt-6-astra", "gpt-6-sol", "gpt-6-luna", "gpt-5.4-mini", "gpt-6.2-sol", "gpt-5.4", "gpt-5.2"]),
        "anthropic" => ("https://api.anthropic.com", "anthropic_compat", "https://api.anthropic.com", &["claude-haiku-5-5", "claude-sonnet-5-5", "claude-sonnet-5"]),
        _ => return Err((400, "Choose OpenAI or Anthropic for a built-in API key check".into())),
    };
    let offered = kageha_models::discover_models(base, key, protocol, &Control {
        cancelled: &AtomicBool::new(false),
        deadline: None,
    }).map_err(discovery_error)?;
    let offered_ids = offered.iter().filter_map(|row| row["id"].as_str()).collect::<std::collections::HashSet<_>>();
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    let rows = store::list(&tx, "model").map_err(db_error)?;
    let belongs = |row: &Value| row["provider"] == provider && row["oauth_id"].is_null();
    if rows.iter().filter(|row| belongs(row)).any(|row| {
        reqwest::Url::parse(row["base_url"].as_str().unwrap_or_default())
            .is_ok_and(|url| url.origin().ascii_serialization() != canonical_origin)
    }) {
        return Err((409, "This built-in provider has a custom endpoint. Use Compatible endpoint with a separate provider name or restore the official endpoint.".into()));
    }
    let mut candidates = rows.iter().filter(|row| {
        belongs(row) && matches!(row["protocol"].as_str(), Some("openai_compat" | "openai_responses" | "anthropic_compat"))
    })
        .filter_map(|row| {
            let model = row["model"].as_str().filter(|model| offered_ids.contains(model))?;
            let id = row["id"].as_str()?;
            Some((preferred.iter().position(|name| *name == model).unwrap_or(preferred.len()), id.to_owned()))
        }).collect::<Vec<_>>();
    candidates.sort();
    let (_, first_model) = candidates.first().ok_or((422,
        "The key worked, but this account did not list a Kageha chat model. Enter a supported model ID using Compatible endpoint.".into()))?;
    match selected_id(&tx, "", "default") {
        Ok(_) => {}
        Err((400, _)) => {
            let mut roles = setting(&tx, "roles", json!({}))?;
            roles["default"] = json!(first_model);
            store::put(&tx, "setting", "roles", roles).map_err(db_error)?;
        }
        Err(error) => return Err(error),
    }
    store::put(&tx, "setting", &format!("verified-key-origin:{provider}"), json!({"origin":canonical_origin})).map_err(db_error)?;
    save_secret(&tx, provider, key)?;
    tx.commit().map_err(db_error)?;
    Ok(candidates.into_iter().map(|(_, id)| id).collect())
}

fn setup(db: &Database, workspace: &std::path::Path, refresh_codex: bool, refresh_connection: Option<&str>) -> ApiResult<Value> {
    let (rows, codex, named_connections) = model_inventory(db, refresh_codex, refresh_connection)?;
    let connection = db.lock().map_err(db_error)?;
    let mut providers = std::collections::BTreeSet::<String>::new();
    for row in &rows {
        providers.insert(row["provider"].as_str().unwrap_or("").into());
    }
    let mut connections: Vec<_> = providers
        .iter()
        .map(|id| json!({"id":id,"label":id,"kind":"custom","ready":rows.iter().any(|v|v["provider"]==id.as_str()&&v["connection_id"].is_null()&&v["ready"]==true),"detected":true}))
        .collect();
    let oauth = crate::native_auth::model_inventory();
    connections.retain(|row| {
        row["id"]
            .as_str()
            .is_none_or(|id| !oauth.iter().any(|value| value == id))
    });
    for id in oauth {
        connections.push(json!({"id":id,"label":id,"kind":"oauth","auth_flow":"pkce","ready":rows.iter().any(|v|v["provider"]==id&&v["ready"]==true)}));
    }
    let default = selected_id(&connection, "", "default").unwrap_or_default();
    let mut roles = setting(
        &connection,
        "roles",
        json!({"default":default,"planner":default,"worker":default}),
    )?;
    if roles["default"].as_str().is_none_or(str::is_empty) {
        roles["default"] = json!(default);
    }
    Ok(
        json!({"ok":true,"credentials":crate::ui_credentials::keychain_status(&connection),"connections":connections,"named_connections":named_connections,"models":rows.into_iter().map(public_model).collect::<Vec<_>>(),"default_model":roles["default"],"roles":roles,"tools":{},"search":search_status(&connection, workspace)?,"codex":codex,"gemini_images":crate::native_media::gemini_image_status(&connection)?,"image_generation":crate::native_media::image_generation_status(&connection)?}),
    )
}
pub(crate) fn handles(path: &str) -> bool {
    [
        "/api/settings/persistence",
        "/api/provider-setup",
        "/api/models",
        "/api/capabilities",
        "/api/model",
        "/api/audio8-settings",
        "/api/mcp",
    ]
    .iter()
    .any(|p| path == *p || path.starts_with(&format!("{p}/")))
}
fn operation(db: &Database, workspace: &std::path::Path, path: &str, method: &Method, payload: Value) -> ApiResult<Value> {
    if path == "/api/provider-setup/connections" {
        return connections::change(&*db.lock().map_err(db_error)?, None, method, payload);
    }
    if let Some(path) = path.strip_prefix("/api/provider-setup/connections/") {
        let Some((id, operation)) = path.split_once('/') else {
            return connections::change(&*db.lock().map_err(db_error)?, Some(path), method, payload);
        };
        let home = connections::login_home(&*db.lock().map_err(db_error)?, id)?;
        return match (operation, method) {
            ("codex/refresh", Method::Post) => setup(db, workspace, false, Some(id)),
            ("codex/login", Method::Get) => Ok(json!({"login_state":kageha_models::codex::login_state_for(Some(&home))})),
            ("codex/login", Method::Post) => {
                let authorization_url = kageha_models::codex::start_login_for(Some(&home)).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::WouldBlock {
                        (409, "Finish or cancel the other Codex sign-in first".into())
                    } else {
                        (502, "Could not start sign-in for this Codex connection".into())
                    }
                })?;
                Ok(json!({"ok":true,"authorization_url":authorization_url}))
            }
            ("codex/login", Method::Delete) => {
                kageha_models::codex::cancel_login_for(Some(&home));
                Ok(json!({"ok":true}))
            }
            _ => Err((405, "Method not allowed".into())),
        };
    }
    if path == "/api/provider-setup/browser-credentials" {
        if method != &Method::Get { return Err((405, "Method not allowed".into())); }
        let mut client = crate::browser_client::Client::connect("settings", "user")
            .map_err(|_| (503, "Browser credential service is unavailable".into()))?;
        return client.call("credential_vault_status", json!({}), None)
            .map_err(|_| (503, "Browser credential status is unavailable".into()));
    }
    if path == "/api/provider-setup/browser-credentials/authorize" {
        if method != &Method::Post { return Err((405, "Method not allowed".into())); }
        let mut client = crate::browser_client::Client::connect("settings", "user")
            .map_err(|_| (503, "Browser credential service is unavailable".into()))?;
        return client.call_user_interactive("credential_vault_authorize", json!({}), None)
            .map_err(|_| (503, "Could not authorize browser credentials. Check the macOS Keychain prompt and try again.".into()));
    }
    if path == "/api/provider-setup/unlock" && method == &Method::Post {
        crate::ui_credentials::authorize_keychain(db)?;
        return Ok(json!({"ok":true,"resumed_turns":[]}));
    }
    if matches!(path, "/api/models" | "/api/model") && method == &Method::Get {
        return list_models(db);
    }
    if path == "/api/capabilities" && method == &Method::Get {
        let rows = models(db)?;
        let mut providers = std::collections::BTreeSet::new();
        for model in &rows {
            if let Some(provider) = model["provider"].as_str() {
                providers.insert(provider.to_owned());
            }
        }
        return Ok(
            json!({"harness":{"recovery_version":kageha_runtime::recovery::RECOVERY_VERSION,
                "features":["bounded_semantic_reads","terminal_submission_recovery","observed_reference_membership","click_delivery_is_not_progress","submission_review_checks","exact_submission_continuation","outcome_specific_evidence_recovery","research_and_form_evidence_guidance"]},
                "providers":providers.into_iter().map(|id| { let ready = rows.iter().any(|v|v["provider"]==id && v["ready"]==true); json!({"id":id,"ready":ready,"capabilities":if ready {vec!["tool_calling"]} else {vec![]}}) }).collect::<Vec<_>>()}),
        );
    }
    if path == "/api/provider-setup/search" && method == &Method::Get {
        let connection = db.lock().map_err(db_error)?;
        return Ok(json!({"search":search_status(&connection, workspace)?}));
    }
    if path == "/api/provider-setup" && method == &Method::Get {
        return setup(db, workspace, false, None);
    }
    if path == "/api/provider-setup/codex/refresh" && method == &Method::Post {
        return setup(db, workspace, true, None);
    }
    if path == "/api/provider-setup/codex/login" {
        return match method {
            Method::Get => Ok(json!({"login_state":kageha_models::codex::login_state()})),
            Method::Post => {
                let authorization_url = kageha_models::codex::start_login().map_err(|_| (502,
                    "Could not start Codex sign-in. Run `codex login` on the Kageha host, then check again.".into()))?;
                Ok(json!({"ok":true,"authorization_url":authorization_url}))
            }
            Method::Delete => {
                kageha_models::codex::cancel_login();
                Ok(json!({"ok":true}))
            }
            _ => Err((405, "Method not allowed".into())),
        };
    }
    if path == "/api/provider-setup/gemini-images" && method == &Method::Post {
        let payload = crate::ui_credentials::SecretJson::new(payload);
        let key = store::text(&payload, "api_key", 8192)?.trim();
        let status = crate::native_media::connect_gemini_images(db, key)?;
        return Ok(json!({"ok":true,"gemini_images":status}));
    }
    if path == "/api/provider-setup/image-generation" {
        return match method {
            Method::Get => {
                let connection = db.lock().map_err(db_error)?;
                Ok(json!({"ok":true,"image_generation":crate::native_media::image_generation_status(&connection)?}))
            }
            Method::Post => {
                let connection = db.lock().map_err(db_error)?;
                let status = crate::native_media::save_image_generation_setting(&connection, &payload)?;
                Ok(json!({"ok":true,"image_generation":status,"message":"Image model saved. Applies to new runs."}))
            }
            _ => Err((405, "Method not allowed".into())),
        };
    }
    if path == "/api/mcp/oauth/mtls-credential" && method == &Method::Post {
        let payload=crate::ui_credentials::SecretJson::new(payload);
        return crate::ui_mcp_mtls::provision(db, &payload);
    }
    if path == "/api/mcp/oauth/assertion-credential" && method == &Method::Post {
        let payload=crate::ui_credentials::SecretJson::new(payload);
        return crate::ui_mcp_oauth::provision_assertion(db, &payload);
    }
    if path == "/api/mcp/oauth/start" && method == &Method::Post {
        let name = store::text(&payload, "name", 64)?;
        let revision = payload.get("expected_revision")
            .map(|value| value.as_u64().ok_or((400, "Expected revision must be a nonnegative integer".into())))
            .transpose()?;
        return crate::ui_mcp_oauth::start(db, name, revision);
    }
    if path == "/api/mcp/oauth/status" && method == &Method::Post {
        let name = store::text(&payload, "name", 64)?;
        let flow_id = payload.get("flow_id").map(|_| store::text(&payload, "flow_id", 64)).transpose()?;
        return crate::ui_mcp_oauth::flow_status(db, name, flow_id);
    }
    if path == "/api/mcp/oauth/cancel" && method == &Method::Post {
        let name = store::text(&payload, "name", 64)?;
        let flow_id = store::text(&payload, "flow_id", 64)?;
        return crate::ui_mcp_oauth::cancel(db, name, flow_id);
    }
    if path == "/api/mcp/oauth/disconnect" && method == &Method::Post {
        let name = store::text(&payload, "name", 64)?;
        return crate::ui_mcp_oauth::disconnect(db, name);
    }
    if path == "/api/mcp" && matches!(method, Method::Post | Method::Put) {
        if payload.get("json").is_some() {
            if method != &Method::Post || !payload.as_object().is_some_and(|object| object.len() == 1) {
                return Err((400, "Send MCP import JSON separately from connection settings.".into()));
            }
            let payload = crate::ui_credentials::SecretJson::new(payload);
            return crate::ui_mcp::import_configuration(db, store::text(&payload, "json", 120 * 1024)?);
        }
        return crate::ui_mcp::save(db, &payload, false);
    }
    if path == "/api/mcp/test" && method == &Method::Post {
        return crate::ui_mcp::test_connection(db, &payload);
    }
    if path == "/api/mcp" && method == &Method::Get {
        return Ok(json!({"servers":crate::ui_mcp::catalog(db)?}));
    }
    if let Some(name) = path.strip_prefix("/api/mcp/").filter(|name| server::identifier(name)) {
        if method == &Method::Delete {
            return crate::ui_mcp::remove(db, name);
        }
        if method == &Method::Get {
            return crate::ui_mcp::catalog(db)?.into_iter().find(|server| server["name"] == name)
                .ok_or((404, "MCP server not found".into()));
        }
    }
    if path == "/api/provider-setup/test-providers" {
        if method != &Method::Post {
            return Err((405, "Method not allowed".into()));
        }
        let target_ids: Vec<String> = if let Some(ids) = payload["model_ids"].as_array() {
            ids.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .take(24)
                .collect()
        } else {
            let (rows, _, _) = model_inventory(db, false, None)?;
            let mut seen = std::collections::HashSet::<(String, String)>::new();
            let mut picked = Vec::new();
            for row in rows {
                if row["ready"] != true || row["supported"] == false {
                    continue;
                }
                let prov = row["provider"].as_str().unwrap_or("").to_owned();
                let conn = row["connection_id"].as_str().unwrap_or("").to_owned();
                if seen.insert((prov, conn)) {
                    if let Some(id) = row["id"].as_str() {
                        picked.push(id.to_owned());
                    }
                }
                if picked.len() >= 24 {
                    break;
                }
            }
            picked
        };
        let mut results = Vec::with_capacity(target_ids.len());
        for chunk in target_ids.chunks(4) {
            let chunk_results: Vec<Value> = std::thread::scope(|s| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|id| {
                        let db_ref = db.clone();
                        let id_owned = id.clone();
                        s.spawn(move || {
                            probe_model_detailed(&db_ref, &id_owned, 20).unwrap_or_else(|(code, msg)| {
                                json!({
                                    "ok": false,
                                    "model_id": id_owned,
                                    "status": "config_error",
                                    "http_status": code,
                                    "error": msg,
                                    "raw_detail": msg,
                                })
                            })
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .filter_map(|h| h.join().ok())
                    .collect()
            });
            results.extend(chunk_results);
        }
        return Ok(json!({"ok": true, "results": results}));
    }
    if path == "/api/provider-setup/test" {
        if method != &Method::Post { return Err((405, "Method not allowed".into())); }
        let requested = payload["model_id"].as_str().unwrap_or("");
        let result = off_reactor(|| probe_model_detailed(db, requested, 45))??;
        if result["ok"] == true {
            if payload["make_default"] == true {
                let connection = db.lock().map_err(db_error)?;
                let mut roles = setting(&connection, "roles", json!({}))?;
                roles["default"] = result["model_id"].clone();
                store::put(&connection, "setting", "roles", roles).map_err(db_error)?;
                invalidate_models_cache();
            }
            return Ok(result);
        }
        if payload["detailed"] == true {
            return Ok(result);
        }
        let msg = result["error"]
            .as_str()
            .unwrap_or("The provider could not complete the model test.");
        return Err((502, msg.to_owned()));
    }
    if path == "/api/provider-setup/discover" {
        if method != &Method::Post { return Err((405, "Method not allowed".into())); }
        let payload = crate::ui_credentials::SecretJson::new(payload);
        let key = payload["api_key"].as_str().unwrap_or("").trim();
        let base = valid_url(payload["base_url"].as_str().unwrap_or(""), key)?;
        let protocol = payload["protocol"].as_str().unwrap_or("openai_compat");
        let rows = off_reactor(|| kageha_models::discover_models(
            &base, key, protocol,
            &kageha_core::contracts::execution::Control { cancelled: &AtomicBool::new(false), deadline: None },
        ))?.map_err(discovery_error)?;
        // Only model identifiers are needed here. The provider's response may
        // contain arbitrary metadata, including a reflection of the API key.
        let rows = rows.iter().filter_map(|row| row["id"].as_str())
            .filter(|id| !id.trim().is_empty() && id.len() < 256 && !id.chars().any(char::is_control)
                && (key.is_empty() || !id.contains(key)))
            .map(|id| json!({"id":id})).collect::<Vec<_>>();
        return Ok(json!({"ok":true,"models":rows}));
    }
    if path == "/api/provider-setup/connect" || path == "/api/provider-setup/model" {
        if method != &Method::Post { return Err((405, "Method not allowed".into())); }
        let payload = crate::ui_credentials::SecretJson::new(payload);
        let provider = payload["provider_name"]
            .as_str()
            .or_else(|| payload["provider"].as_str())
            .unwrap_or("custom");
        let provider_id = provider.trim().to_ascii_lowercase().replace(' ', "-");
        let provider = provider_id.as_str();
        if !server::identifier(provider) {
            return Err((400, "Invalid provider id".into()));
        }
        let protocol = payload["protocol"].as_str().unwrap_or("openai_compat");
        if !matches!(protocol, "openai_compat" | "openai_responses" | "anthropic_compat") {
            return Err((
                400,
                "Choose a supported chat protocol".into(),
            ));
        }
        let key = payload["api_key"].as_str().unwrap_or("").trim();
        let base = valid_url(payload["base_url"].as_str().unwrap_or(""), key)?;
        kageha_models::catalog::completion_url(&base, protocol).map_err(|_| (400, "Invalid provider endpoint".into()))?;
        let selected = payload["models"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![payload["model"].clone()]);
        if selected.is_empty() || selected.len() > 256 {
            return Err((400, "Choose one to 256 models".into()));
        }
        let mut definitions = Vec::new();
        for item in selected {
            let model = item
                .as_str()
                .or_else(|| item["id"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() < 256 && !s.chars().any(char::is_control))
                .ok_or((400, "Invalid model id".into()))?;
            let id = payload["model_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{provider}/{model}"));
            let mut definition=json!({"id":id,"provider":provider,"model":model,"base_url":base,"protocol":protocol,"api_key_env":payload["api_key_env"]});
            if let Some(value)=item.get("vision").or_else(||payload.get("vision")) {
                definition["vision"]=json!(value.as_bool().ok_or((400,"Expected a boolean vision capability".into()))?);
            }
            if let Some(v) = item.get("display_name").or_else(|| payload.get("display_name")) {
                definition["display_name"] = if v.is_null() { Value::Null } else {
                    let s = v.as_str().map(str::trim)
                        .filter(|s| s.chars().count() <= 128 && !s.chars().any(char::is_control))
                        .ok_or((400, "Display name must be at most 128 characters".into()))?;
                    if s.is_empty() { Value::Null } else { json!(s) }
                };
            }
            if let Some(v) = item.get("context_window").or_else(|| payload.get("context_window")) {
                definition["context_window"] = if v.is_null() { Value::Null } else {
                    json!(v.as_u64().filter(|&n| (1024..=10_000_000).contains(&n))
                        .ok_or((400, "Context window must be between 1,024 and 10,000,000 tokens".into()))?)
                };
            }
            if let Some(v) = item.get("reasoning_efforts")
                .or_else(|| item.pointer("/request_capabilities/reasoning_efforts"))
                .or_else(|| payload.get("reasoning_efforts"))
                .or_else(|| payload.pointer("/request_capabilities/reasoning_efforts"))
            {
                definition["request_capabilities"] = if v.is_null() { Value::Null } else {
                    let efforts = parse_reasoning_efforts(v)?;
                    if efforts.is_empty() { Value::Null } else { json!({"reasoning_efforts": efforts}) }
                };
            }
            if let Some(v) = item.get("session_header").or_else(|| payload.get("session_header")) {
                definition["session_header"] = if v.is_null() { json!("") } else {
                    let s = v.as_str().map(str::trim)
                        .filter(|s| s.is_empty() || kageha_models::valid_session_header(s))
                        .ok_or((400, "Invalid session_header name".into()))?;
                    json!(s)
                };
            }
            definitions.push(definition);
        }
        {
            let mut connection = db.lock().map_err(db_error)?;
            let tx = connection.transaction().map_err(db_error)?;
            check_verified_key_origin(&tx, provider, &base)?;
            for definition in &definitions {
                let id=definition["id"].as_str().unwrap();
                let mut saved=store::get(&tx,"model",id).map_err(db_error)?.unwrap_or(json!({}));
                if let Some(expected)=payload["expected_revision"].as_u64() {
                    if definitions.len()!=1 || saved["revision"].as_u64().unwrap_or(0)!=expected {
                        return Err((409,"Model configuration changed; refresh before applying migration".into()));
                    }
                }
                for (field,value) in definition.as_object().unwrap() {
                    if field=="api_key_env" && value.is_null() {continue;}
                    if matches!(field.as_str(), "display_name" | "context_window" | "request_capabilities") && value.is_null() {
                        if let Some(obj) = saved.as_object_mut() { obj.remove(field); }
                    } else {
                        saved[field]=value.clone();
                    }
                }
                store::put(
                    &tx,
                    "model",
                    id,
                    saved,
                )
                .map_err(db_error)?;
            }
            if !key.is_empty() {
                save_secret(&tx, provider, key)?;
            }
            tx.commit().map_err(db_error)?;
        }
        return Ok(
            json!({"ok":true,"provider":provider,"id":definitions[0]["id"],"models":definitions.iter().map(|v|v["id"].clone()).collect::<Vec<_>>()}),
        );
    }
    if path == "/api/provider-setup/key" {
        if method != &Method::Post { return Err((405, "Method not allowed".into())); }
        let payload = crate::ui_credentials::SecretJson::new(payload);
        let provider = store::text(&payload, "provider", 64)?;
        let key = store::text(&payload, "api_key", 16384)?.trim();
        if !server::identifier(provider) {
            return Err((400, "Invalid provider".into()));
        }
        if payload["verify"] == true {
            let model_ids = key_models(db, provider, key)?;
            return Ok(json!({"ok":true,"provider":provider,"ready":true,"model_ids":model_ids}));
        }
        save_secret(&*db.lock().map_err(db_error)?, provider, key)?;
        return Ok(json!({"ok":true,"provider":provider,"ready":true}));
    }
    if path == "/api/provider-setup/oauth" {
        return crate::native_auth::model_start(db, payload["provider"].as_str().unwrap_or(""));
    }
    if path == "/api/provider-setup/roles" || path == "/api/provider-setup/search" {
        let key = if path.ends_with("roles") {
            "roles"
        } else {
            "search"
        };
        let mut connection = db.lock().map_err(db_error)?;
        let tx = connection.transaction().map_err(db_error)?;
        let mut value = setting(&tx, key, json!({}))?;
        for (k, v) in payload
            .as_object()
            .ok_or((400, "An object is required".into()))?
        {
            if key == "roles" && k == RETIRED_MODEL_ROLE {
                continue;
            }
            if key == "roles"
                && !v.as_str().is_some_and(|id| {
                    id.is_empty() || model_record(&tx, id).ok().flatten().is_some()
                })
            {
                return Err((400, "Unknown role model".into()));
            }
            value[k] = v.clone();
        }
        let mut saved = store::put(&tx, "setting", key, value).map_err(db_error)?;
        if key == "search" {
            saved = search_status(&tx, workspace)?;
        }
        tx.commit().map_err(db_error)?;
        return Ok(json!({"ok":true,key:saved,"message":"Settings saved. Applies to new runs."}));
    }
    if path == "/api/settings/persistence" {
        let connection=db.lock().map_err(db_error)?;
        let policy=if method==&Method::Post {
            let policy=crate::ui_persistence::Policy::parse(&payload).map_err(|error|(400,error.to_string()))?;
            store::put(&connection,"setting","persistence",json!(policy)).map_err(db_error)?;
            policy
        } else {crate::ui_persistence::settings(&connection).map_err(db_error)?};
        return Ok(json!({"policy":policy,"message":"Applies to new requests. Model calls are shared across all workers; the limit counts active execution and excludes waiting for input and time offline."}));
    }
    if path == "/api/models/decisions/test" {
        if method != &Method::Post {
            return Err((405, "Method not allowed".into()));
        }
        let id = store::text(&payload, "model_id", 256)?;
        let metric = match payload["score_metric"].as_str() {
            Some(metric @ ("selected_probability" | "provider_confidence")) => metric,
            _ => return Err((400, "Invalid decision score type".into())),
        };
        let _ = (db, id, metric);
        return Ok(json!({"supported": false, "reason": "Browser decision routing has been retired in favor of direct browser control."}));
    }
    if matches!(path, "/api/models/fallback" | "/api/models/decisions") {
        let decisions = path.ends_with("decisions");
        let key = if decisions { "decisions" } else { "fallback" };
        let default = if decisions {
            json!({"mode":"off","model":"","fallback_models":[],"judge_fallback":false,"threshold":0.9,"timeout_s":3.0,"overrides":{}})
        } else {
            json!({"enabled":true,"providers":{},"models":{}})
        };
        let connection = db.lock().map_err(db_error)?;
        let policy = if method == &Method::Post {
            if decisions {
                if !matches!(payload["mode"].as_str(), Some("off" | "shadow" | "active"))
                    || !payload["threshold"]
                        .as_f64()
                        .is_some_and(|v| (0.5..=1.0).contains(&v))
                    || !payload["timeout_s"]
                        .as_f64()
                        .is_some_and(|v| (0.1..=15.0).contains(&v))
                {
                    return Err((400, "Invalid decision policy limits".into()));
                }
            } else if !payload["enabled"].is_boolean()
                || !payload["providers"].is_object()
                || !payload["models"].is_object()
            {
                return Err((400, "Invalid fallback policy".into()));
            }
            validate_policy(&payload, decisions)?;
            store::put(&connection, "setting", key, payload).map_err(db_error)?
        } else {
            setting(&connection, key, default)?
        };
        let rows = store::list(&connection, "model").map_err(db_error)?;
        return Ok(
            json!({"policy":policy,"browser_action_inheritance":false,"purposes":["model_routing"],"providers":rows.iter().map(|v|v["provider"].clone()).collect::<Vec<_>>(),"models":[],"codex":{"supported":false,"reason":"Use a configured HTTP endpoint"},"message":"Settings saved. Applies to new runs."}),
        );
    }
    if path == "/api/audio8-settings" && matches!(method, Method::Get | Method::Post) {
        let connection = db.lock().map_err(db_error)?;
        let value = if method == &Method::Post {
            if payload["enabled"] == true {
                return Err((409, "No native Audio8 adapter is installed".into()));
            }
            store::put(&connection, "setting", "audio8", payload).map_err(db_error)?
        } else {
            setting(
                &connection,
                "audio8",
                json!({"enabled":false,"device":"cpu"}),
            )?
        };
        return Ok(
            json!({"enabled":value["enabled"],"device":value["device"],"installed":false,"model":"Audio8"}),
        );
    }
    Err((404, "Unknown settings endpoint".into()))
}

pub(crate) fn handle(mut request: Request, db: &Database, workspace: &std::path::Path) -> std::io::Result<()> {
    let path = request.url().split('?').next().unwrap_or("").to_owned();
    let method = request.method().clone();
    if path == "/api/mcp/oauth/sign-in" && method == Method::Get {
        let name = webui::query(request.url(), "name");
        let flow_id = webui::query(request.url(), "flow_id");
        match crate::ui_mcp_oauth::sign_in(db, &name, &flow_id) {
            Ok(url) => {
                let _ = request.respond(Response::empty(303)
                    .with_header(Header::from_bytes("Location", url.as_str()).unwrap())
                    .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
                    .with_header(Header::from_bytes("Referrer-Policy", "no-referrer").unwrap()));
            }
            Err((code, error)) => server::response(request, code, json!({"error":error})),
        }
        return Ok(());
    }
    let input = if matches!(method, Method::Post | Method::Put | Method::Patch) {
        webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))
    } else {
        Ok(json!({}))
    };
    match input.and_then(|p| operation(db, workspace, &path, &method, p)) {
        Ok(v) => {
            if !matches!(method, Method::Get) {
                invalidate_models_cache();
                crate::ui_global_events::publish("config_changed", None, json!({"path": path}));
            }
            server::response(request, 200, v);
        }
        Err((code, error)) => server::response(request, code, json!({"error":error})),
    }
    Ok(())
}

fn fallback_health_rank(
    db: &rusqlite::Connection,
    checks: &[Value],
    row: &Value,
) -> ApiResult<Option<u8>> {
    let Some(check) = checks.iter().find(|check| check["id"] == row["id"]) else {
        return Ok(Some(1));
    };
    let Some(expected) = check["scope"].as_str() else {
        return Ok(Some(1));
    };
    if model_checks::scope(db, row)?.as_deref() != Some(expected) {
        return Ok(Some(1));
    }
    if check["status"] == "unavailable"
        || (check["rejected"] == true && row["protocol"] != "codex_app_server")
    {
        return Ok(None);
    }
    let rank = match check["status"].as_str() {
        Some("ok") => 0,
        Some("rate_limited") => 2,
        Some(_) => 3,
        None => 1,
    };
    Ok(Some(rank))
}

fn diversify_fallback_ids(
    eligible: Vec<(u8, (String, String), u8, String)>,
    primary_bucket: &(String, String),
) -> Vec<String> {
    use std::collections::{BTreeMap, VecDeque};
    let mut grouped: BTreeMap<(u8, (String, String)), Vec<(u8, String)>> = BTreeMap::new();
    for (tier, bucket, rank, id) in eligible {
        grouped.entry((tier, bucket)).or_default().push((rank, id));
    }
    let mut buckets: Vec<VecDeque<String>> = {
        let mut keyed: Vec<((u8, bool, u8, (String, String)), VecDeque<String>)> = grouped
            .into_iter()
            .map(|((tier, bucket), mut items)| {
                items.sort_unstable();
                let best_rank = items.first().map_or(1, |(rank, _)| *rank);
                let is_primary = bucket == *primary_bucket;
                let queue = items.into_iter().map(|(_, id)| id).collect();
                ((tier, is_primary, best_rank, bucket), queue)
            })
            .collect();
        keyed.sort_by(|(a, _), (b, _)| a.cmp(b));
        keyed.into_iter().map(|(_, q)| q).collect()
    };
    let mut ordered = Vec::new();
    loop {
        let mut progressed = false;
        for bucket in &mut buckets {
            if let Some(id) = bucket.pop_front() {
                ordered.push(id);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    ordered
}

pub(crate) fn candidates(db: &Database, requested: &str, role: &str) -> ApiResult<Vec<Provider>> {
    let (identity, first) = configure_model_with_id(db, requested, role, false)?;
    let mut all = vec![first];
    all.extend(fallback_candidates(db, &identity, &all[0], role)?);
    Ok(all)
}

pub(crate) fn fallback_candidates(
    db: &Database,
    identity: &str,
    first: &Provider,
    role: &str,
) -> ApiResult<Vec<Provider>> {
    let cache_key = db.events_key.as_ref().and_then(|db_key| {
        let conn = db.lock().ok()?;
        let vgen = crate::ui_credentials::vault_generation(&conn).ok()?;
        let mgen = MODELS_CACHE_GEN.load(Ordering::Acquire);
        Some((db_key.clone(), mgen, vgen, identity.to_owned(), role.to_owned()))
    });
    if let Some(ref key) = cache_key {
        if let Ok(guard) = FALLBACK_CACHE.get_or_init(Default::default).lock() {
            if let Some((at, cached)) = guard.get(key) {
                if at.elapsed() < FALLBACK_CACHE_TTL {
                    return Ok(cached.clone());
                }
            }
        }
    }
    let (eligible, primary_bucket, stale_codex_homes) = {
        let connection = db.lock().map_err(db_error)?;
        let policy = setting(
            &connection,
            "fallback",
            json!({"enabled":true,"providers":{},"models":{}}),
        )?;
        if policy["enabled"] == false {
            return Ok(Vec::new());
        }
        let primary_provider = model_record(&connection, identity)?
            .and_then(|v| v["provider"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "environment".into());
        let primary_bucket = (
            primary_provider.clone(),
            connection_id(identity).unwrap_or("").to_owned(),
        );
        let outgoing = policy["models"][identity]["allow_fallback"]
            .as_bool()
            .or_else(|| policy["providers"][&primary_provider]["allow_fallback"].as_bool())
            .unwrap_or(true);
        if !outgoing {
            return Ok(Vec::new());
        }
        let base_models = store::list(&connection, "model").map_err(db_error)?;
        let named_conns = store::list(&connection, "model-connection").map_err(db_error)?;
        let checks = store::list(&connection, "model-connection-check").map_err(db_error)?;
        let tier = |id: &str, provider: &str, codex: bool| -> Option<u8> {
            if id.is_empty() || id == identity {
                return None;
            }
            match policy["models"][id]["mode"]
                .as_str()
                .or_else(|| policy["providers"][provider]["mode"].as_str())
            {
                Some("never") => None,
                _ if codex => Some(0),
                Some("last") => Some(2),
                _ => Some(1),
            }
        };
        let mut eligible: Vec<(u8, (String, String), u8, String)> = Vec::new();
        let mut stale_codex_homes = Vec::new();
        let mut readiness = std::collections::HashMap::new();
        for row in &base_models {
            if row["protocol"] == "codex_app_server" {
                continue;
            }
            let Some(id) = row["id"].as_str() else { continue };
            let provider = row["provider"].as_str().unwrap_or("");
            let Some(t) = tier(id, provider, false) else { continue };
            let model_name = row["model"].as_str().unwrap_or("unknown");
            let valid_name = !model_name.trim().is_empty()
                && model_name.len() <= 256
                && !model_name.chars().any(char::is_control);
            let key = (
                ["provider", "protocol", "base_url", "api_key_env", "oauth_id"]
                    .map(|field| row[field].as_str().map(str::to_owned)),
                valid_name,
            );
            let ready = match readiness.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    *entry.insert(available(&connection, row)?)
                }
            };
            if !ready {
                continue;
            }
            let Some(rank) = fallback_health_rank(&connection, &checks, row)? else {
                continue;
            };
            eligible.push((t, (provider.to_owned(), String::new()), rank, id.to_owned()));
        }
        for conn in &named_conns {
            let Some(conn_id) = conn["id"].as_str() else { continue };
            let prov = conn["provider"].as_str().unwrap_or("");
            if prov == "openai-codex-app" {
                if first.protocol != "codex_app_server" {
                    continue;
                }
                let id = format!("connection/{conn_id}/openai-codex-app/{}", first.model);
                let Some(t) = tier(&id, prov, true) else { continue };
                let row = json!({
                    "id": id,
                    "protocol": "codex_app_server",
                    "connection_id": conn_id,
                    "model": first.model,
                });
                let Some(rank) = fallback_health_rank(&connection, &checks, &row)? else {
                    continue;
                };
                let home = connections::codex_home(&connection, conn_id)?;
                match kageha_models::codex::cached_inventory(Some(&home)) {
                    Some(inv) if inv.models.iter().any(|m| m.id == first.model) => {
                        eligible.push((t, (prov.to_owned(), conn_id.to_owned()), rank, id));
                    }
                    Some(_) => {}
                    None => stale_codex_homes.push(home),
                }
            } else {
                let mut secret_ready = None;
                for base in base_models
                    .iter()
                    .filter(|row| connections::api_key_model_for_provider(prov, row))
                {
                    let Some(base_id) = base["id"].as_str() else { continue };
                    let id = format!("connection/{conn_id}/{base_id}");
                    let Some(t) = tier(&id, prov, false) else { continue };
                    let ready = *secret_ready.get_or_insert_with(|| {
                        secret(&connection, &connections::credential_id(conn_id))
                            .is_ok_and(|key| !key.is_empty())
                    });
                    if !ready {
                        break;
                    }
                    let rank = if checks.iter().any(|check| check["id"] == id) {
                        let row = connections::variant(conn, base_id, base.clone());
                        match fallback_health_rank(&connection, &checks, &row)? {
                            Some(rank) => rank,
                            None => continue,
                        }
                    } else {
                        1
                    };
                    eligible.push((t, (prov.to_owned(), conn_id.to_owned()), rank, id));
                }
            }
        }
        (eligible, primary_bucket, stale_codex_homes)
    };
    let had_stale = !stale_codex_homes.is_empty();
    for home in stale_codex_homes {
        let _ = kageha_models::codex::inventory_nonblocking(Some(&home), None);
    }
    let mut fallbacks: Vec<Provider> = Vec::new();
    for id in diversify_fallback_ids(eligible, &primary_bucket) {
        if fallbacks.len() >= 7 {
            break;
        }
        let Ok(config) = configured(db, &id, role) else { continue };
        if !first.same_route(&config) && !fallbacks.iter().any(|known| known.same_route(&config)) {
            fallbacks.push(config);
        }
    }
    if !had_stale {
        if let Some(key) = cache_key {
            if let Ok(mut guard) = FALLBACK_CACHE.get_or_init(Default::default).lock() {
                if guard.len() > 64 {
                    guard.retain(|_, (at, _)| at.elapsed() < FALLBACK_CACHE_TTL);
                }
                guard.insert(key, (Instant::now(), fallbacks.clone()));
            }
        }
    }
    Ok(fallbacks)
}

pub(crate) fn advise(
    db: &Database,
    chat: &str,
    turn: &str,
    messages: &[Value],
    explicit: bool,
    cancel: &AtomicBool,
) -> Option<String> {
    let policy = {
        let connection = db.lock().ok()?;
        setting(&connection, "decisions", json!({"mode":"off"})).ok()?
    };
    let purpose = "model_routing";
    let override_ = &policy["overrides"][purpose];
    let mode = override_["mode"]
        .as_str()
        .or_else(|| policy["mode"].as_str())
        .unwrap_or("off");
    if mode == "off" || explicit {
        return None;
    }
    let model = override_["model"]
        .as_str()
        .or_else(|| policy["model"].as_str())
        .unwrap_or("");
    let config = configured(db, model, "default").ok()?;
    let ids: Vec<String> = {
        let connection = db.lock().ok()?;
        let mut ids: Vec<String> = store::list(&connection, "model")
            .ok()?
            .into_iter()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        if let Some(codex) = kageha_models::codex::cached_inventory(None) {
            for m in codex.models {
                let id = format!("openai-codex-app/{}", m.id);
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        ids
    };
    let objective = messages
        .iter()
        .rev()
        .find(|v| v["role"] == "user")
        .map(|v| v["content"].clone())
        .unwrap_or(Value::Null);
    let prompt = vec![
        json!({"role":"system","content":"Choose an execution model from the eligible ids. Return only JSON with model_id and confidence (0 to 1). This advice cannot approve tools or verify task completion."}),
        json!({"role":"user","content":json!({"objective":objective,"eligible_models":ids}).to_string()}),
    ];
    let timeout = override_["timeout_s"]
        .as_f64()
        .or_else(|| policy["timeout_s"].as_f64())
        .unwrap_or(3.0);
    let reply = native_chat::complete_timed(&config, prompt, cancel, timeout).ok()?;
    let value: Value = serde_json::from_str(reply["message"]["content"].as_str()?).ok()?;
    let candidate = value["model_id"].as_str()?.to_owned();
    let confidence = value["confidence"].as_f64()?;
    let threshold = override_["threshold"]
        .as_f64()
        .or_else(|| policy["threshold"].as_f64())
        .unwrap_or(0.9);
    let applied = mode == "active"
        && confidence.is_finite()
        && confidence >= threshold
        && confidence <= 1.0
        && ids.iter().any(|id| id == &candidate);
    let _ = webui::emit(
        db,
        chat,
        turn,
        "event",
        json!({"kind":"decision","payload":{"purpose":purpose,"mode":mode,"model_id":model,"candidate":candidate,"confidence":confidence,"applied":applied}}),
    );
    applied.then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialization_retires_the_saved_model_role_once() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        store::put(&db, "setting", "roles", json!({
            "default":"executor", "planner":"planner", "route":"router", "acknowledgment":"retired"
        })).unwrap();

        initialize(&db).unwrap();
        let roles = store::get(&db, "setting", "roles").unwrap().unwrap();
        assert_eq!(roles, json!({"default":"executor","planner":"planner","route":"router","revision":2}));
        initialize(&db).unwrap();
        assert_eq!(store::get(&db, "setting", "roles").unwrap(), Some(roles));
    }

    #[test]
    fn capabilities_identify_the_compiled_harness_guards() {
        let db=crate::agent_host::DatabaseState::open(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let value=operation(&db,std::path::Path::new("."),"/api/capabilities",&Method::Get,json!({})).unwrap();
        assert_eq!(value["harness"]["recovery_version"],kageha_runtime::recovery::RECOVERY_VERSION);
        assert!(value["harness"]["features"].as_array().unwrap().contains(&json!("click_delivery_is_not_progress")));
    }
    #[test]
    fn browser_vault_authorization_requires_an_explicit_post() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let error = operation(&db, std::path::Path::new("."), "/api/provider-setup/browser-credentials/authorize", &Method::Get, json!({})).unwrap_err();
        assert_eq!(error.0, 405);
        let error = operation(&db, std::path::Path::new("."), "/api/provider-setup/browser-credentials", &Method::Post, json!({})).unwrap_err();
        assert_eq!(error.0, 405);
    }
    #[test]
    fn a_missing_explicit_local_credential_is_not_advertised_ready() {
        let db=rusqlite::Connection::open_in_memory().unwrap();store::initialize(&db).unwrap();
        let mut model=json!({"provider":"fixture","model":"local","protocol":"openai_compat","base_url":"http://127.0.0.1:9999/v1","api_key_env":"KAGEHA_TEST_UNCONFIGURED_CATALOG_CREDENTIAL"});
        assert!(!available(&db,&model).unwrap());model.as_object_mut().unwrap().remove("api_key_env");assert!(available(&db,&model).unwrap());
    }
    #[test]
    fn catalog_refresh_preserves_ui_overrides_and_model_metadata() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        let mut catalog = kageha_models::catalog::Catalog {
            models: vec![
                json!({"id":"fixture","provider":"local","model":"fixture","base_url":"http://127.0.0.1:1111/v1","protocol":"openai_compat","context_window":12345,"capabilities":["vision"]}),
            ],
            roles: json!({"default":["fixture"]}),
        };
        sync_catalog(&db, &catalog).unwrap();
        assert_eq!(selected_id(&db, "", "default").unwrap(), "fixture");
        catalog.models[0]["base_url"] = json!("http://127.0.0.1:2222/v1");
        sync_catalog(&db, &catalog).unwrap();
        assert_eq!(
            store::get(&db, "model", "fixture").unwrap().unwrap()["base_url"],
            catalog.models[0]["base_url"]
        );
        let mut edited = catalog.models[0].clone();
        edited["model"] = json!("user-override");
        store::put(&db, "model", "fixture", edited.clone()).unwrap();
        catalog.models[0]["model"] = json!("new-catalog-model");
        sync_catalog(&db, &catalog).unwrap();
        sync_catalog(&db, &catalog).unwrap();
        let mut saved = store::get(&db, "model", "fixture").unwrap().unwrap();
        saved.as_object_mut().unwrap().remove("revision");
        assert_eq!(saved, edited);
        store::put(&db, "setting", "roles", json!({"default":"user-chosen"})).unwrap();
        assert_eq!(selected_id(&db, "", "default").unwrap(), "user-chosen");
        assert!(!available(&db, &json!({"protocol":"gemini"})).unwrap());
        assert!(!available(
            &db,
            &json!({"protocol":"openai_compat","base_url":"https://api.test/${ACCOUNT}"})
        )
        .unwrap());
    }
    #[test]
    fn environment_endpoint_refreshes_after_restart_without_overwriting_user_provider() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        sync_environment_model(&db, "test-model", "http://127.0.0.1:1111/v1").unwrap();
        sync_environment_model(&db, "test-model", "http://127.0.0.1:2222/v1").unwrap();
        assert_eq!(
            store::get(&db, "model", "test-model").unwrap().unwrap()["base_url"],
            "http://127.0.0.1:2222/v1"
        );
        store::put(
            &db,
            "model",
            "test-model",
            json!({"id":"test-model","provider":"user","base_url":"https://user.example/v1"}),
        )
        .unwrap();
        sync_environment_model(&db, "test-model", "http://127.0.0.1:3333/v1").unwrap();
        assert_eq!(
            store::get(&db, "model", "test-model").unwrap().unwrap()["base_url"],
            "https://user.example/v1"
        );
    }
    #[test]
    fn provider_credentials_never_use_cleartext_or_embedded_auth_urls() {
        assert!(valid_url("http://example.test/v1", "secret").is_err());
        assert!(valid_url("https://user:secret@example.test/v1", "").is_err());
        assert!(valid_url("https://example.test/\nheader=x", "").is_err());
        assert_eq!(
            valid_url("http://127.0.0.1:1234/v1/", "").unwrap(),
            "http://127.0.0.1:1234/v1"
        );
    }

    #[test]
    fn codex_discovery_reuses_known_models_and_registers_new_account_models() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        store::put(&db, "model", "legacy-codex", json!({
            "id":"legacy-codex","provider":"openai-codex-app","protocol":"codex_app_server","model":"known",
        })).unwrap();
        let inventory = [
            kageha_models::codex::ModelInfo { id: "new-model".into(), label: "New Codex model".into(), is_default: true, vision: true, context_window: Some(500_000), reasoning_efforts: vec!["low".into(), "medium".into(), "high".into()] },
            kageha_models::codex::ModelInfo { id: "known".into(), label: "Known model".into(), is_default: false, vision: false, context_window: None, reasoning_efforts: vec![] },
        ];
        let (rows, ids) = codex_catalog(&db, &inventory).unwrap();
        assert_eq!(ids, ["openai-codex-app/new-model", "legacy-codex"]);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row["id"] == ids[0] && row["vision"] == true));
        assert_eq!(codex_catalog(&db, &inventory).unwrap(), (rows, ids));
        // Updating vision capability reconciles the stored Codex row idempotently.
        let updated = [
            kageha_models::codex::ModelInfo { id: "known".into(), label: "Known model".into(), is_default: false, vision: true, context_window: None, reasoning_efforts: vec![] },
        ];
        let (rows2, _) = codex_catalog(&db, &updated).unwrap();
        assert!(rows2.iter().any(|row| row["id"] == "legacy-codex" && row["vision"] == true));
        assert_eq!(codex_catalog(&db, &updated).unwrap().0, rows2);
    }

    #[test]
    fn a_verified_builtin_key_cannot_follow_a_custom_provider_origin() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        store::put(&db, "setting", "verified-key-origin:openai", json!({"origin":"https://api.openai.com"})).unwrap();
        assert!(check_verified_key_origin(&db, "openai", "https://api.openai.com/v1").is_ok());
        assert!(check_verified_key_origin(&db, "custom", "https://some-gateway.test/v1").is_ok());
        assert_eq!(check_verified_key_origin(&db, "openai", "https://some-gateway.test/v1").unwrap_err().0, 409);
    }

    #[test]
    fn sync_catalog_prunes_retired_models_connections_and_role_defaults() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        let retired_catalog_row = json!({
            "id": "kiro/auto",
            "provider": "kiro",
            "model": "auto",
            "protocol": "openai_compat",
            "base_url": "http://127.0.0.1:8787/v1"
        });
        store::put(&db, "catalog-model", "kiro/auto", retired_catalog_row.clone()).unwrap();
        store::put(&db, "model", "kiro/auto", retired_catalog_row).unwrap();
        store::put(&db, "model", "cheapllm/deepseek-v4.1-flash-1017", json!({
            "id": "cheapllm/deepseek-v4.1-flash-1017",
            "provider": "cheapllm",
            "model": "deepseek-v4.1-flash-1017",
            "display_name": "Edited locally"
        })).unwrap();
        store::put(&db, "model", "cf-glm-5.3", json!({
            "id": "cf-glm-5.3",
            "provider": "cloudflare",
            "model": "@cf/zai-org/glm-5.3"
        })).unwrap();
        store::put(&db, "model", "commandcode/reflection-beam-free", json!({
            "id": "commandcode/reflection-beam-free",
            "provider": "commandcode",
            "model": "reflection/beam:free"
        })).unwrap();
        store::put(&db, "model", "custom/local-model", json!({
            "id": "custom/local-model",
            "provider": "custom",
            "model": "local-model"
        })).unwrap();
        store::put(&db, "model-connection", "deadbeef00000000deadbeef00000000", json!({
            "id": "deadbeef00000000deadbeef00000000",
            "provider": "kiro",
            "default_label": "Kiro Work"
        })).unwrap();
        store::put(&db, "setting", "roles", json!({
            "default": "kiro/auto",
            "planner": "connection/deadbeef00000000deadbeef00000000/claude",
            "worker": "gpt-5.4"
        })).unwrap();

        let bundled = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/models.yaml");
        let catalog = kageha_models::catalog::Catalog::load(&[bundled], |_| None).unwrap();
        sync_catalog(&db, &catalog).unwrap();

        for gone in [
            "kiro/auto",
            "cheapllm/deepseek-v4.1-flash-1017",
            "cf-glm-5.3",
            "commandcode/reflection-beam-free",
        ] {
            assert!(store::get(&db, "model", gone).unwrap().is_none(), "{gone} should be pruned");
        }
        assert!(store::get(&db, "catalog-model", "kiro/auto").unwrap().is_none());
        assert!(store::get(&db, "model-connection", "deadbeef00000000deadbeef00000000").unwrap().is_none());
        assert!(store::get(&db, "model", "custom/local-model").unwrap().is_some());

        let roles = store::get(&db, "setting", "roles").unwrap().unwrap();
        assert_eq!(roles["default"], "");
        assert_eq!(roles["planner"], "");
        assert_eq!(roles["worker"], "gpt-5.4");
    }

    #[test]
    fn bundled_models_yaml_excludes_retired_providers_and_forwards_display_names() {
        let bundled = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/models.yaml");
        let raw: Value = serde_yaml::from_str(&std::fs::read_to_string(&bundled).unwrap()).unwrap();
        for provider in ["kiro", "cheapllm", "cloudflare", "reflection"] {
            assert!(raw["providers"].get(provider).is_none(), "provider {provider} must be removed");
            assert!(raw["media_providers"].get(provider).is_none(), "media provider {provider} must be removed");
        }
        let catalog = kageha_models::catalog::Catalog::load(&[bundled], |_| None).unwrap();
        assert!(!catalog.models.is_empty());
        for row in &catalog.models {
            assert!(!is_retired_model(row), "retired catalog model remained: {}", row["id"]);
            assert!(
                row["display_name"].as_str().is_some_and(|s| !s.trim().is_empty()),
                "missing display_name on {}",
                row["id"]
            );
        }
        for (role, list) in catalog.roles.as_object().unwrap() {
            for id in list.as_array().unwrap() {
                let s = id.as_str().unwrap_or("");
                assert!(!s.starts_with("cf-") && !s.starts_with("kiro/"), "retired role model {s} in {role}");
            }
        }
    }

    #[test]
    fn bundled_models_yaml_exposes_reasoning_efforts_for_at_least_two_models_per_provider() {
        let bundled = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/models.yaml");
        let catalog = kageha_models::catalog::Catalog::load(&[bundled], |_| None).unwrap();
        let db = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        sync_catalog(&db, &catalog).unwrap();

        // Check >= 2 models with reasoning_efforts per provider across all 6 providers.
        let required_samples: &[(&str, &[(&str, &[&str])])] = &[
            ("openai", &[
                ("gpt-6.2-sol", &["none", "low", "medium", "high", "xhigh"]),
                ("gpt-6.1-terra", &["none", "low", "medium", "high", "xhigh"]),
                ("gpt-5.4", &["none", "low", "medium", "high", "xhigh"]),
            ]),
            ("openai-codex-app", &[
                ("gpt-codex-6.1-terra", &["low", "medium", "high", "xhigh", "max", "ultra"]),
                ("gpt-codex-6.2-sol", &["low", "medium", "high", "xhigh", "max", "ultra"]),
                ("gpt-codex-5.4", &["low", "medium", "high", "xhigh"]),
            ]),
            ("anthropic", &[
                ("claude-opus", &["low", "medium", "high", "max"]),
                ("claude-sonnet", &["low", "medium", "high", "max"]),
                ("claude-haiku-5-5", &["low", "medium", "high"]),
            ]),
            ("gemini", &[
                ("gemini-neon", &["low", "medium", "high", "xhigh"]),
                ("gemini-flash", &["minimal", "low", "medium", "high"]),
                ("gemini-pro", &["low", "medium", "high"]),
            ]),
            ("commandcode", &[
                ("cmd-deepseek-v4-flash", &["low", "medium", "high"]),
                ("cmd-gpt-5.5", &["low", "medium", "high", "xhigh"]),
                ("cmd-glm-5.3-flash", &["low", "medium", "high"]),
            ]),
            ("zai", &[
                ("zai-glm-5.3-flash", &["low", "high", "max"]),
                ("zai-glm-5.3", &["low", "high", "max"]),
                ("zai-glm-5.2", &["low", "high", "max"]),
            ]),
        ];

        for (provider, models) in required_samples {
            assert!(models.len() >= 2, "expected >= 2 sample models for {provider}");
            for (id, expected) in *models {
                let efforts = supported_reasoning_efforts(&db, id).unwrap();
                let expected_vec: Vec<String> = expected.iter().map(|s| (*s).to_owned()).collect();
                assert_eq!(efforts, expected_vec, "mismatch for {provider} model {id}");
            }
        }

        // Non-reasoning model has no advertised efforts.
        assert!(supported_reasoning_efforts(&db, "commandcode/xiaomi-mimo-v2-6-flash").unwrap().is_empty());

        // Upgraded DB backfill: strip request_capabilities from a customized saved `model` row
        // and verify model_record + supported_reasoning_efforts backfill it from `catalog-model`.
        let mut stale = store::get(&db, "model", "claude-opus").unwrap().unwrap();
        stale.as_object_mut().unwrap().remove("request_capabilities");
        stale["display_name"] = json!("Custom Opus");
        store::put(&db, "model", "claude-opus", stale).unwrap();
        assert_eq!(
            supported_reasoning_efforts(&db, "claude-opus").unwrap(),
            vec!["low", "medium", "high", "max"]
        );

        // Named API-key connection also inherits backfilled reasoning_efforts.
        let conn_id = "0123456789abcdef0123456789abcdef";
        store::put(
            &db,
            "model-connection",
            conn_id,
            json!({"id": conn_id, "provider": "anthropic", "default_label": "Work Anthropic"}),
        )
        .unwrap();
        let conn_model_id = format!("connection/{conn_id}/claude-opus");
        assert_eq!(
            supported_reasoning_efforts(&db, &conn_model_id).unwrap(),
            vec!["low", "medium", "high", "max"]
        );
    }

    #[test]
    fn resolve_effort_for_model_handles_exact_clamping_and_dropping() {
        let to_vec = |slice: &[&str]| slice.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let openai = to_vec(&["none", "low", "medium", "high", "xhigh"]);
        let anthropic = to_vec(&["low", "medium", "high", "max"]);
        let gemini_pro = to_vec(&["low", "medium", "high"]);
        let zai = to_vec(&["low", "high", "max"]);

        assert_eq!(resolve_effort_for_model(&openai, Some("xhigh")).as_deref(), Some("xhigh"));
        assert_eq!(resolve_effort_for_model(&openai, Some("max")).as_deref(), Some("xhigh"));
        assert_eq!(resolve_effort_for_model(&gemini_pro, Some("none")).as_deref(), Some("low"));
        assert_eq!(resolve_effort_for_model(&gemini_pro, Some("xhigh")).as_deref(), Some("high"));
        assert_eq!(resolve_effort_for_model(&zai, Some("xhigh")).as_deref(), Some("high"));
        assert_eq!(resolve_effort_for_model(&zai, Some("medium")).as_deref(), Some("low"));
        assert_eq!(resolve_effort_for_model(&anthropic, Some("minimal")).as_deref(), Some("low"));
        assert_eq!(resolve_effort_for_model(&[], Some("high")), None);
        assert_eq!(resolve_effort_for_model(&openai, None), None);
        assert_eq!(resolve_effort_for_model(&openai, Some("")), None);
    }

    #[test]
    fn named_connection_candidates_include_policy_fallbacks_and_respect_disabled_policy() {
        let db = crate::agent_host::DatabaseState::open(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        {
            let conn = db.lock().unwrap();
            let catalog = kageha_models::catalog::Catalog {
                models: vec![
                    json!({"id":"primary-m","provider":"local-a","model":"m-primary","base_url":"http://127.0.0.1:1111/v1","protocol":"openai_compat"}),
                    json!({"id":"normal-fb","provider":"local-b","model":"m-normal","base_url":"http://127.0.0.1:2222/v1","protocol":"openai_compat"}),
                    json!({"id":"last-fb","provider":"local-c","model":"m-last","base_url":"http://127.0.0.1:3333/v1","protocol":"openai_compat"}),
                    json!({"id":"never-fb","provider":"local-d","model":"m-never","base_url":"http://127.0.0.1:4444/v1","protocol":"openai_compat"}),
                ],
                roles: json!({"default":["primary-m"]}),
            };
            sync_catalog(&conn, &catalog).unwrap();
            let conn_id = "abcdef0123456789abcdef0123456789";
            store::put(
                &conn,
                "model-connection",
                conn_id,
                json!({"id": conn_id, "provider": "local-a", "default_label": "Named Primary"}),
            )
            .unwrap();
            crate::ui_credentials::save(&conn, &connections::credential_id(conn_id), "test-key")
                .unwrap();
            store::put(
                &conn,
                "setting",
                "fallback",
                json!({
                    "enabled": true,
                    "providers": {},
                    "models": {
                        "last-fb": {"mode": "last"},
                        "never-fb": {"mode": "never"}
                    }
                }),
            )
            .unwrap();
        }
        let requested = "connection/abcdef0123456789abcdef0123456789/primary-m";
        let list = candidates(&db, requested, "default").unwrap();
        let models: Vec<&str> = list.iter().map(|p| p.model.as_str()).collect();
        assert_eq!(models[0], "m-primary");
        assert!(models.contains(&"m-normal"), "expected normal fallback in {models:?}");
        assert!(models.contains(&"m-last"), "expected last fallback in {models:?}");
        assert!(!models.contains(&"m-never"), "never-mode model should be excluded from {models:?}");
        let normal_pos = models.iter().position(|m| *m == "m-normal").unwrap();
        let last_pos = models.iter().position(|m| *m == "m-last").unwrap();
        assert!(normal_pos < last_pos, "normal fallback must precede last-tier fallback: {models:?}");

        // Disabling fallback policy restricts candidates to the primary only.
        {
            let conn = db.lock().unwrap();
            store::put(&conn, "setting", "fallback", json!({"enabled": false, "providers": {}, "models": {}})).unwrap();
        }
        let disabled = candidates(&db, requested, "default").unwrap();
        assert_eq!(disabled.len(), 1);
        assert_eq!(disabled[0].model, "m-primary");
    }

    #[test]
    fn fallback_candidates_diversify_across_providers_and_connections() {
        let db = crate::agent_host::DatabaseState::open(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let alt_conn_id = "11111111222222223333333344444444";
        {
            let conn = db.lock().unwrap();
            let mut models: Vec<Value> = (0..10)
                .map(|i| {
                    json!({
                        "id": format!("cmd-model-{i:02}"),
                        "provider": "commandcode",
                        "model": format!("cc/model-{i:02}"),
                        "base_url": "https://api.commandcode.ai/provider/v1",
                        "protocol": "openai_compat",
                    })
                })
                .collect();
            models.push(json!({
                "id": "cql/digby-dart-1",
                "provider": "cql",
                "model": "Digby-Dart-1",
                "base_url": "http://127.0.0.1:2222/v1",
                "protocol": "openai_compat",
            }));
            models.push(json!({
                "id": "zai-glm-5.2",
                "provider": "zai",
                "model": "GLM-5.2",
                "base_url": "http://127.0.0.1:3333/v1",
                "protocol": "openai_compat",
            }));
            models.push(json!({
                "id": "lmstudio/qwen",
                "provider": "lmstudio",
                "model": "qwen",
                "base_url": "http://127.0.0.1:4444/v1",
                "protocol": "openai_compat",
            }));
            let catalog = kageha_models::catalog::Catalog {
                models,
                roles: json!({"default":["cmd-model-00"]}),
            };
            sync_catalog(&conn, &catalog).unwrap();
            crate::ui_credentials::save(&conn, "commandcode", "default-account-key").unwrap();
            store::put(
                &conn,
                "model-connection",
                alt_conn_id,
                json!({"id": alt_conn_id, "provider": "commandcode", "default_label": "Alt Account"}),
            )
            .unwrap();
            crate::ui_credentials::save(&conn, &connections::credential_id(alt_conn_id), "alt-account-key")
                .unwrap();
            store::put(
                &conn,
                "setting",
                "fallback",
                json!({
                    "enabled": true,
                    "providers": {
                        "commandcode": {},
                        "zai": {"mode": "last"},
                        "lmstudio": {"mode": "last"}
                    },
                    "models": {}
                }),
            )
            .unwrap();
        }
        let list = candidates(&db, "cmd-model-00", "default").unwrap();
        // Primary + 7 diversified fallbacks.
        assert_eq!(list.len(), 8);
        assert_eq!(list[0].model, "cc/model-00");
        // Must include the alternate commandcode account (same model/url, different credential),
        // the other tier-1 provider (cql), and both last-tier providers (zai, lmstudio) —
        // NOT 7 more models from the same default commandcode bucket.
        let alt_prefix = format!("connection/{alt_conn_id}/");
        let alt_pos = list
            .iter()
            .position(|p| p.source.as_ref().is_some_and(|s| s.id.starts_with(&alt_prefix)))
            .expect("expected alternate commandcode connection in fallback chain");
        let cql_pos = list
            .iter()
            .position(|p| p.model == "Digby-Dart-1")
            .expect("expected cql provider in fallback chain");
        let zai_pos = list
            .iter()
            .position(|p| p.model == "GLM-5.2")
            .expect("expected last-tier zai provider in fallback chain");
        let lms_pos = list
            .iter()
            .position(|p| p.model == "qwen")
            .expect("expected last-tier lmstudio provider in fallback chain");
        // Other tier-1 buckets come before repeating the primary bucket and before last-tier buckets.
        assert!(alt_pos < zai_pos && cql_pos < zai_pos && cql_pos < lms_pos);
        // Repeating the primary bucket happens after trying other tier-1 buckets.
        let same_bucket_repeat = list[1..]
            .iter()
            .position(|p| p.url.starts_with("https://api.commandcode.ai/") && p.source.as_ref().is_none_or(|s| !s.id.starts_with(&alt_prefix)))
            .map(|idx| idx + 1)
            .expect("expected one same-bucket fallback for single-model errors");
        assert!(alt_pos < same_bucket_repeat && cql_pos < same_bucket_repeat);
    }

    #[test]
    fn connect_persists_generic_endpoint_capabilities_and_validates_inputs() {
        let db = crate::agent_host::DatabaseState::open(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let connect = |body| operation(&db, std::path::Path::new("."), "/api/provider-setup/connect", &Method::Post, body);
        let base = json!({"provider":"custom-lab","base_url":"https://api.example.test/v1","model":"flagship-1"});
        assert_eq!(connect(json!({
            "provider":"custom-lab","base_url":"https://api.example.test/v1","model":"flagship-1",
            "display_name":"Flagship 1","context_window":1048576,"vision":true,"reasoning_efforts":["xhigh","low","none","low"],
        })).unwrap()["id"], "custom-lab/flagship-1");
        {
            let conn = db.lock().unwrap();
            let rec = model_record(&conn, "custom-lab/flagship-1").unwrap().unwrap();
            assert_eq!((rec["display_name"].as_str(), kageha_models::catalog::context_window(&rec), kageha_models::catalog::vision(&rec)),
                (Some("Flagship 1"), 1_048_576, true));
            assert_eq!(supported_reasoning_efforts(&conn, "custom-lab/flagship-1").unwrap(), vec!["none", "low", "xhigh"]);
        }
        connect(json!({"provider":"custom-lab","base_url":"https://api.example.test/v1","model":"flagship-1","display_name":"","context_window":null,"reasoning_efforts":[]})).unwrap();
        {
            let conn = db.lock().unwrap();
            let rec = model_record(&conn, "custom-lab/flagship-1").unwrap().unwrap();
            assert!(rec.get("display_name").is_none() && rec.get("context_window").is_none() && supported_reasoning_efforts(&conn, "custom-lab/flagship-1").unwrap().is_empty());
        }
        for bad in [json!({"reasoning_efforts":["turbo"]}), json!({"context_window":100})] {
            let mut body = base.clone();
            body.as_object_mut().unwrap().extend(bad.as_object().unwrap().clone());
            assert_eq!(connect(body).unwrap_err().0, 400);
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert!(!rt.block_on(async { off_reactor(|| tokio::runtime::Handle::try_current().is_ok()).unwrap() }));
    }

    #[test]
    fn session_header_inherits_from_catalog_and_respects_explicit_opt_out() {
        let db = crate::agent_host::DatabaseState::open(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let catalog = kageha_models::catalog::Catalog {
            models: vec![json!({"id":"gw/a","provider":"gw","model":"a","protocol":"openai_compat","base_url":"https://gw.example.test/v1","session_header":"X-Gw-Session"})],
            roles: json!({}),
        };
        let connect = |body| operation(&db, std::path::Path::new("."), "/api/provider-setup/connect", &Method::Post, body);
        connect(json!({"provider":"gw","base_url":"https://gw.example.test/v1/","model":"discovered"})).unwrap();
        connect(json!({"provider":"gw","base_url":"https://other.example.test/v1","model":"other"})).unwrap();
        connect(json!({"provider":"gw","base_url":"https://gw.example.test/v1","model":"optout","session_header":null})).unwrap();
        assert_eq!(connect(json!({"provider":"gw","base_url":"https://gw.example.test/v1","model":"bad","session_header":"Authorization"})).unwrap_err().0, 400);
        sync_catalog(&db.lock().unwrap(), &catalog).unwrap();
        assert_eq!(routable(&db, "gw/discovered", "default").unwrap().session_header.as_deref(), Some("X-Gw-Session"));
        assert_eq!(routable(&db, "gw/other", "default").unwrap().session_header, None);
        assert_eq!(routable(&db, "gw/optout", "default").unwrap().session_header, None);
    }
}

fn validate_policy(value: &Value, decisions: bool) -> ApiResult<()> {
    if decisions {
        if !value["fallback_models"]
            .as_array()
            .is_some_and(|a| a.len() <= 8 && a.iter().all(Value::is_string))
            || !value["overrides"].is_object()
        {
            return Err((400, "Invalid decision fallback or overrides".into()));
        }
        for (_, item) in value["overrides"].as_object().unwrap() {
            if item["threshold"]
                .as_f64()
                .is_some_and(|v| !(0.5..=1.0).contains(&v))
                || item["timeout_s"]
                    .as_f64()
                    .is_some_and(|v| !(0.1..=15.0).contains(&v))
                || item
                    .get("mode")
                    .is_some_and(|v| !matches!(v.as_str(), Some("off" | "shadow" | "active")))
            {
                return Err((400, "Invalid decision override".into()));
            }
        }
    } else {
        for key in ["models", "providers"] {
            for (_, rule) in value[key].as_object().unwrap() {
                if !rule.is_object()
                    || rule
                        .get("mode")
                        .is_some_and(|v| !matches!(v.as_str(), Some("normal" | "last" | "never")))
                    || rule.get("allow_fallback").is_some_and(|v| !v.is_boolean())
                {
                    return Err((400, "Invalid fallback rule".into()));
                }
            }
        }
    }
    Ok(())
}
