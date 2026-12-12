//! Native media adapters and immutable voice references behind the existing WebUI API.

use crate::{
    native_io, server, ui_settings,
    ui_store::{self as store, db_error, ApiResult},
    ui_uploads,
    webui::Database,
};
use kageha_core::contracts::execution::Control;
use rusqlite::params;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    sync::atomic::AtomicBool,
    time::Duration,
};
use crate::http::{Header, Method, Request, Response};
const KIND: &str = "media-provider";
const GEMINI_IMAGES: &str = "gemini";
const GEMINI_IMAGES_CREDENTIAL: &str = "media:gemini";
const GEMINI_IMAGES_MODEL: &str = "gemini-nano-banana-3";
const GEMINI_IMAGE_MODELS: &[(&str, &str)] = &[
    ("gemini-nano-banana-3", "Gemini Nano Banana 3.0"),
    ("gemini-3.1-flash-image", "Gemini 3.1 Flash Image (Nano Banana 2)"),
    ("gemini-3-pro-image", "Gemini 3 Pro Image (Nano Banana Pro)"),
];
const OPENAI_IMAGES: &str = "openai-images";
const OPENAI_IMAGES_MODEL: &str = "gpt-image-2.5-flare";
const OPENAI_IMAGE_MODELS: &[(&str, &str)] = &[
    ("gpt-image-2.6-sunburst", "GPT Image 2.6 Sunburst"),
    ("gpt-image-2.6-flare", "GPT Image 2.6 Flare"),
    ("gpt-image-2.5-sunburst", "GPT Image 2.5 Sunburst"),
    ("gpt-image-2.5-flare", "GPT Image 2.5 Flare"),
    ("gpt-image-1", "GPT Image 1"),
];
const CODEX_IMAGES: &str = "codex-images";
const CODEX_IMAGES_MODEL: &str = "codex-image-generation";
const IMAGE_SETTING_KEY: &str = "image_generation";
pub(crate) const MAX_IMAGE_REFERENCES: usize = 3;
// Base64 images and the prompt fit in the Gemini inline request limit.
const MAX_IMAGE_REFERENCE_BYTES: usize = 14 * 1024 * 1024;
pub(crate) fn initialize(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_turn_artifacts(chat_id TEXT NOT NULL,turn_id TEXT NOT NULL,
         path TEXT NOT NULL,sha256 TEXT,PRIMARY KEY(chat_id,turn_id,path));",
    )?;
    let has_version: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ui_turn_artifacts') WHERE name='sha256')",
        [],
        |row| row.get(0),
    )?;
    if !has_version {
        db.execute("ALTER TABLE ui_turn_artifacts ADD COLUMN sha256 TEXT", [])?;
    }
    if let Ok(raw) = std::env::var("KAGEHA_MEDIA_CONFIG") {
        let rows: Vec<Value> = serde_json::from_str(&raw)
            .map_err(|_| rusqlite::Error::ToSqlConversionFailure(Box::new(io::Error::other("Invalid media provider configuration"))))?;
        for mut row in rows {
            let id = row["id"].as_str().unwrap_or("").to_owned();
            if !server::identifier(&id) {
                continue;
            }
            if let Some(key)=row["api_key"].as_str(){seed_key(db,&id,key)?;}
            row.as_object_mut().unwrap().remove("api_key");
            if store::get(db, KIND, &id)?.is_none() {
                store::put(db, KIND, &id, row)?;
            }
        }
    }
    Ok(())
}
fn valid_model_chars(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 160
        && model.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

fn valid_gemini_image_model(model: &str) -> bool {
    valid_model_chars(model)
        && model.starts_with("gemini-")
        && (model.contains("-image") || model.contains("nano-banana"))
}

fn valid_openai_image_model(model: &str) -> bool {
    valid_model_chars(model) && (model.starts_with("gpt-image-") || model == "chatgpt-image-latest")
}

pub(crate) fn saved_image_generation_setting(db: &rusqlite::Connection) -> ApiResult<Value> {
    let raw = store::get(db, "setting", IMAGE_SETTING_KEY)
        .map_err(db_error)?
        .unwrap_or_else(|| json!({}));
    let provider = match raw["provider"].as_str() {
        Some(p @ ("auto" | GEMINI_IMAGES | OPENAI_IMAGES | CODEX_IMAGES)) => p,
        _ => "auto",
    };
    let gemini_model = raw["models"][GEMINI_IMAGES]
        .as_str()
        .filter(|m| valid_gemini_image_model(m))
        .unwrap_or(GEMINI_IMAGES_MODEL);
    let openai_model = raw["models"][OPENAI_IMAGES]
        .as_str()
        .filter(|m| valid_openai_image_model(m))
        .unwrap_or(OPENAI_IMAGES_MODEL);
    Ok(json!({
        "provider": provider,
        "models": {
            GEMINI_IMAGES: gemini_model,
            OPENAI_IMAGES: openai_model,
        }
    }))
}

pub(crate) fn configured_image_default(db: &rusqlite::Connection) -> String {
    if let Ok(setting) = saved_image_generation_setting(db) {
        if let Some(p) = setting["provider"].as_str().filter(|p| !p.is_empty() && *p != "auto") {
            return p.to_owned();
        }
    }
    std::env::var("KAGEHA_DEFAULT_IMAGE_PROVIDER").unwrap_or_default()
}

fn active_connection_id<'a>(active: Option<&'a ui_settings::Provider>, provider_name: &str) -> Option<&'a str> {
    let src = active?.source.as_ref()?;
    if src.provider == provider_name {
        ui_settings::connection_id(&src.id)
    } else {
        None
    }
}

// Reuse the saved OpenAI API credential only at its official API origin (including named connections).
fn openai_image_for(
    db: &rusqlite::Connection,
    active: Option<&ui_settings::Provider>,
    model_override: Option<&str>,
) -> ApiResult<Option<Value>> {
    let preferred_conn = active_connection_id(active, "openai");
    let mut key = if let Some(cid) = preferred_conn {
        ui_settings::provider_connection_key(db, "openai", Some(cid))?.unwrap_or_default()
    } else {
        String::new()
    };
    if key.is_empty() {
        key = ui_settings::model_key(
            db,
            &json!({"provider":"openai","base_url":"https://api.openai.com/v1","api_key_env":"OPENAI_API_KEY"}),
        )?;
    }
    if key.is_empty() {
        if let Some(conn_key) = ui_settings::provider_connection_key(db, "openai", None)? {
            key = conn_key;
        }
    }
    let chosen_model = model_override
        .filter(|m| valid_openai_image_model(m))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            saved_image_generation_setting(db)
                .ok()
                .and_then(|s| s["models"][OPENAI_IMAGES].as_str().map(str::to_owned))
                .unwrap_or_else(|| OPENAI_IMAGES_MODEL.to_owned())
        });
    Ok((!key.is_empty()).then(|| json!({
        "id": OPENAI_IMAGES,
        "protocol": "openai_compat",
        "base_url": "https://api.openai.com/v1",
        "api_key": key,
        "models": {"image": chosen_model}
    })))
}

fn default_gemini_images() -> Value {
    json!({"id":GEMINI_IMAGES,"protocol":"gemini","base_url":GEMINI_API,"models":{"image":GEMINI_IMAGES_MODEL}})
}

fn gemini_image_keys_for(
    db: &rusqlite::Connection,
    active: Option<&ui_settings::Provider>,
) -> ApiResult<Vec<String>> {
    let mut keys = Vec::new();
    let mut push_unique = |k: String| {
        if !k.is_empty() && !keys.contains(&k) {
            keys.push(k);
        }
    };
    let dedicated = ui_settings::secret(db, GEMINI_IMAGES_CREDENTIAL)?;
    if dedicated.is_empty() && crate::ui_credentials::managed(db, GEMINI_IMAGES_CREDENTIAL)? {
        return Ok(keys);
    }
    push_unique(dedicated);
    if let Some(cid) = active_connection_id(active, "gemini") {
        if let Some(conn_key) = ui_settings::provider_connection_key(db, "gemini", Some(cid))? {
            push_unique(conn_key);
        }
    }
    push_unique(ui_settings::secret(db, "gemini")?);
    if let Some(conn_key) = ui_settings::provider_connection_key(db, "gemini", None)? {
        push_unique(conn_key);
    }
    if let Some(env_key) = ui_settings::model_env("GEMINI_API_KEY").filter(|key| {
        !key.trim().is_empty() && key.len() <= 8192 && !key.chars().any(char::is_control)
    }) {
        push_unique(env_key);
    }
    Ok(keys)
}

fn gemini_image_key_for(
    db: &rusqlite::Connection,
    active: Option<&ui_settings::Provider>,
) -> ApiResult<String> {
    Ok(gemini_image_keys_for(db, active)?.into_iter().next().unwrap_or_default())
}

fn gemini_image_key(db: &rusqlite::Connection) -> ApiResult<String> {
    gemini_image_key_for(db, None)
}

fn gemini_image_candidates_for(
    db: &rusqlite::Connection,
    active: Option<&ui_settings::Provider>,
    model_override: Option<&str>,
) -> ApiResult<Vec<Value>> {
    let base = store::get(db, KIND, GEMINI_IMAGES)
        .map_err(db_error)?
        .unwrap_or_else(default_gemini_images);
    if base["enabled"] == false || base["protocol"] != "gemini" {
        return Ok(Vec::new());
    }
    let saved_model = saved_image_generation_setting(db)
        .ok()
        .and_then(|s| s["models"][GEMINI_IMAGES].as_str().map(str::to_owned));
    let effective_model = model_override
        .filter(|m| valid_gemini_image_model(m))
        .map(str::to_owned)
        .or(saved_model)
        .or_else(|| {
            let stored = base["models"]["image"].as_str()?;
            if stored == "gemini-3.1-flash-image" {
                Some(GEMINI_IMAGES_MODEL.to_owned())
            } else {
                Some(stored.to_owned())
            }
        })
        .unwrap_or_else(|| GEMINI_IMAGES_MODEL.to_owned());
    let keys = gemini_image_keys_for(db, active)?;
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut models = vec![effective_model.clone()];
    if model_override.is_none() {
        for &(id, _) in GEMINI_IMAGE_MODELS {
            if !models.iter().any(|m| m == id) {
                models.push(id.to_owned());
            }
        }
    }
    let mut out = Vec::new();
    for key in &keys {
        for model in &models {
            let mut row = base.clone();
            row["models"]["image"] = json!(model);
            if validate_gemini(&row).is_ok() {
                row["api_key"] = json!(key);
                out.push(row);
            }
        }
    }
    Ok(out)
}

fn gemini_image_for(
    db: &rusqlite::Connection,
    active: Option<&ui_settings::Provider>,
    model_override: Option<&str>,
) -> ApiResult<Option<Value>> {
    Ok(gemini_image_candidates_for(db, active, model_override)?.into_iter().next())
}

fn codex_home_from_provider(provider: &ui_settings::Provider) -> Option<Option<std::path::PathBuf>> {
    if provider.protocol != "codex_app_server" {
        return None;
    }
    if provider.url == "codex://local" {
        return Some(None);
    }
    reqwest::Url::parse(&provider.url)
        .ok()
        .and_then(|url| url.to_file_path().ok())
        .map(Some)
}

fn codex_image_for(
    db: &rusqlite::Connection,
    active: Option<&ui_settings::Provider>,
    allow_blocking_probe: bool,
) -> Option<Value> {
    if std::env::var("KAGEHA_DISABLE_LOCAL_CODEX").as_deref() == Ok("1") {
        return None;
    }
    let build = |home: Option<&std::path::Path>, model: &str| {
        json!({
            "id": CODEX_IMAGES,
            "protocol": "codex_image",
            "codex_home": home.map(|p| p.to_string_lossy().into_owned()),
            "models": {"image": if model.is_empty() { CODEX_IMAGES_MODEL } else { model }}
        })
    };
    if let Some(provider) = active {
        if let Some(home) = codex_home_from_provider(provider) {
            return Some(build(home.as_deref(), &provider.model));
        }
    }
    let candidates = std::iter::once(None)
        .chain(ui_settings::codex_homes_conn(db).into_iter().map(Some));
    for home in candidates {
        let inv = if allow_blocking_probe {
            kageha_models::codex::inventory_for(home.as_deref(), false)
        } else {
            kageha_models::codex::inventory_nonblocking(home.as_deref(), None)
        };
        if let Some(first) = inv.models.first() {
            return Some(build(home.as_deref(), &first.id));
        }
    }
    None
}

fn active_image_family(active: Option<&ui_settings::Provider>) -> Option<&'static str> {
    let provider = active?;
    if provider.protocol == "codex_app_server" {
        return Some(CODEX_IMAGES);
    }
    if provider.source.as_ref().is_some_and(|s| s.provider == "gemini")
        || provider.url.contains("generativelanguage.googleapis.com")
    {
        return Some(GEMINI_IMAGES);
    }
    if provider.source.as_ref().is_some_and(|s| s.provider == "openai")
        || provider.url.starts_with("https://api.openai.com/")
    {
        return Some(OPENAI_IMAGES);
    }
    None
}

fn configured_media(db: &rusqlite::Connection) -> ApiResult<Vec<Value>> {
    let mut rows = store::list(db, KIND).map_err(db_error)?;
    if !rows.iter().any(|row| row["id"] == GEMINI_IMAGES)
        && gemini_image_key(db).is_ok_and(|key| !key.is_empty())
    {
        rows.push(default_gemini_images());
    }
    Ok(rows)
}

pub(crate) fn gemini_image_status(db: &rusqlite::Connection) -> ApiResult<Value> {
    let saved = saved_image_generation_setting(db)?;
    let model = saved["models"][GEMINI_IMAGES].as_str().unwrap_or(GEMINI_IMAGES_MODEL);
    let ready = gemini_image_for(db, None, Some(model))?.is_some();
    Ok(json!({"ready": ready, "model": model}))
}

pub(crate) fn image_generation_status(db: &rusqlite::Connection) -> ApiResult<Value> {
    let setting = saved_image_generation_setting(db)?;
    let selected = setting["provider"].as_str().unwrap_or("auto");
    let gemini_model = setting["models"][GEMINI_IMAGES].as_str().unwrap_or(GEMINI_IMAGES_MODEL);
    let openai_model = setting["models"][OPENAI_IMAGES].as_str().unwrap_or(OPENAI_IMAGES_MODEL);
    let gemini_ready = gemini_image_for(db, None, Some(gemini_model))?.is_some();
    let openai_ready = openai_image_for(db, None, Some(openai_model))?.is_some();
    let codex_ready = codex_image_for(db, None, false).is_some();
    let model_list = |items: &[(&str, &str)]| -> Vec<Value> {
        items.iter().map(|(id, label)| json!({"id": id, "label": label})).collect()
    };

    Ok(json!({
        "selected": selected,
        "models": { GEMINI_IMAGES: gemini_model, OPENAI_IMAGES: openai_model },
        "options": [
            {
                "id": "auto",
                "label": "Auto",
                "description": "Matches active thread model (Codex → Codex Image, Gemini → Gemini, OpenAI → OpenAI); otherwise Gemini or any ready provider.",
                "ready": gemini_ready || openai_ready || codex_ready,
                "models": []
            },
            {
                "id": GEMINI_IMAGES,
                "label": "Gemini Image",
                "description": "Google Nano Banana 3.0 & Gemini image models (uses Gemini API key).",
                "ready": gemini_ready,
                "model": gemini_model,
                "models": model_list(GEMINI_IMAGE_MODELS)
            },
            {
                "id": OPENAI_IMAGES,
                "label": "OpenAI Image",
                "description": "OpenAI GPT Image 2.6 / 2.5 / 1 models (uses OpenAI API key).",
                "ready": openai_ready,
                "model": openai_model,
                "models": model_list(OPENAI_IMAGE_MODELS)
            },
            {
                "id": CODEX_IMAGES,
                "label": "Codex Image",
                "description": "Codex built-in image generation using your signed-in ChatGPT/Codex account.",
                "ready": codex_ready,
                "model": CODEX_IMAGES_MODEL,
                "models": []
            }
        ]
    }))
}

pub(crate) fn save_image_generation_setting(db: &rusqlite::Connection, payload: &Value) -> ApiResult<Value> {
    let mut current = saved_image_generation_setting(db)?;
    if let Some(provider) = payload.get("provider").and_then(Value::as_str) {
        if !matches!(provider, "auto" | GEMINI_IMAGES | OPENAI_IMAGES | CODEX_IMAGES) {
            return Err((400, "Choose Auto, Gemini, OpenAI, or Codex for image generation".into()));
        }
        current["provider"] = json!(provider);
    }
    let set_model = |current: &mut Value, provider: &str, model: &str| -> ApiResult<()> {
        match provider {
            GEMINI_IMAGES if valid_gemini_image_model(model) => {
                current["models"][GEMINI_IMAGES] = json!(model);
                Ok(())
            }
            GEMINI_IMAGES => Err((400, "Unsupported Gemini image model ID".into())),
            OPENAI_IMAGES if valid_openai_image_model(model) => {
                current["models"][OPENAI_IMAGES] = json!(model);
                Ok(())
            }
            OPENAI_IMAGES => Err((400, "Unsupported OpenAI image model ID".into())),
            _ if valid_gemini_image_model(model) => {
                current["models"][GEMINI_IMAGES] = json!(model);
                Ok(())
            }
            _ if valid_openai_image_model(model) => {
                current["models"][OPENAI_IMAGES] = json!(model);
                Ok(())
            }
            _ if model == CODEX_IMAGES_MODEL => Ok(()),
            _ => Err((400, "Unsupported image model ID".into())),
        }
    };
    if let Some(models_obj) = payload.get("models").and_then(Value::as_object) {
        for provider in [GEMINI_IMAGES, OPENAI_IMAGES] {
            if let Some(m) = models_obj.get(provider).and_then(Value::as_str) {
                set_model(&mut current, provider, m)?;
            }
        }
    }
    if let Some(model) = payload.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()) {
        let target = payload
            .get("provider")
            .and_then(Value::as_str)
            .or_else(|| current["provider"].as_str())
            .unwrap_or("auto")
            .to_owned();
        set_model(&mut current, &target, model)?;
    }
    if let Some(mut row) = store::get(db, KIND, GEMINI_IMAGES).map_err(db_error)? {
        if row["protocol"] == "gemini" {
            row["models"]["image"] = current["models"][GEMINI_IMAGES].clone();
            let _ = store::put(db, KIND, GEMINI_IMAGES, row);
        }
    }
    store::put(db, "setting", IMAGE_SETTING_KEY, current).map_err(db_error)?;
    image_generation_status(db)
}

pub(crate) fn connect_gemini_images(db: &Database, key: &str) -> ApiResult<Value> {
    save_gemini_images(db, key, verify_gemini_images)
}

fn save_gemini_images(db: &Database, key: &str, verify: impl FnOnce(&str, &str) -> ApiResult<()>) -> ApiResult<Value> {
    if key.is_empty() || key.len() > 8192 || key.chars().any(char::is_control) {
        return Err((400, "Enter a valid Google AI Studio API key".into()));
    }
    let previous = store::get(&*db.lock().map_err(db_error)?, KIND, GEMINI_IMAGES).map_err(db_error)?;
    let mut row = previous.clone().unwrap_or_else(default_gemini_images);
    if row["protocol"] != "gemini" || validate_gemini(&row).is_err() {
        return Err((409, "A different media provider already uses the Gemini name".into()));
    }
    verify(row["models"]["image"].as_str().unwrap_or(GEMINI_IMAGES_MODEL), key)?;
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    if previous != store::get(&tx, KIND, GEMINI_IMAGES).map_err(db_error)? {
        return Err((409, "Gemini settings changed. Refresh and try again.".into()));
    }
    ui_settings::save_secret(&tx, GEMINI_IMAGES_CREDENTIAL, key)?;
    row["enabled"] = json!(true);
    store::put(&tx, KIND, GEMINI_IMAGES, row).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    gemini_image_status(&connection)
}

fn verify_gemini_images(model: &str, key: &str) -> ApiResult<()> {
    let response = native_io::http(
        &format!("{GEMINI_API}/models/{model}"),
        "GET",
        &[("x-goog-api-key".into(), key.into())],
        Vec::new(),
        &AtomicBool::new(false),
        Duration::from_secs(12),
        64 * 1024,
    ).map_err(|_| (502, "Could not reach Google to check the Gemini image connection. Try again.".into()))?;
    let error = match response.status {
        200 => {
            let model_info: Value = serde_json::from_slice(&response.bytes).unwrap_or_default();
            if model_info["supportedGenerationMethods"].as_array().is_some_and(|methods| methods.iter().any(|method| method == "generateContent")) {
                return Ok(());
            }
            (502, "Google returned an unexpected response for the Gemini image model")
        }
        400 | 401 | 403 => (403, "Google rejected the key or project. Check the Google AI Studio API key and its API restrictions."),
        404 => (404, "The Gemini image model is unavailable to this Google AI Studio project."),
        429 => (429, "Google rate-limited the Gemini key check. Try again shortly."),
        _ => (502, "Google could not check the Gemini image key. Try again shortly."),
    };
    Err((error.0, error.1.into()))
}

pub(crate) fn catalog(db: &Database) -> ApiResult<Value> {
    let connection = db.lock().map_err(db_error)?;
    let rows = configured_media(&connection)?;
    let mut result = json!({"image":[],"vision":[],"tts":[],"stt":[]});
    let image_setting = saved_image_generation_setting(&connection)?;
    let gemini_selected_model = image_setting["models"][GEMINI_IMAGES]
        .as_str()
        .unwrap_or(GEMINI_IMAGES_MODEL);
    let openai_selected_model = image_setting["models"][OPENAI_IMAGES]
        .as_str()
        .unwrap_or(OPENAI_IMAGES_MODEL);
    for row in rows {
        let credential = format!("media:{}", row["id"].as_str().unwrap_or(""));
        let ready = row["enabled"] != false && if row["protocol"] == "gemini" && row["id"] == GEMINI_IMAGES {
            validate_gemini(&row).is_ok() && gemini_image_key(&connection).is_ok_and(|key| !key.is_empty())
        } else {
            (row["protocol"] != "gemini" || crate::ui_credentials::managed(&connection, &credential)?)
                && crate::ui_credentials::usable_or_anonymous(&connection, &credential)
        };
        for kind in ["image", "tts", "stt"] {
            if let Some(model) = row["models"][kind].as_str().filter(|s| !s.is_empty()) {
                if kind == "image" && row["id"] == GEMINI_IMAGES && row["protocol"] == "gemini" {
                    let all_models: Vec<&str> = GEMINI_IMAGE_MODELS.iter().map(|(id, _)| *id).collect();
                    result[kind].as_array_mut().unwrap().push(json!({
                        "id": row["id"], "protocol": row["protocol"], "ready": ready,
                        "voice_cloning": false, "models": all_models, "default_model": gemini_selected_model
                    }));
                } else {
                    result[kind].as_array_mut().unwrap().push(json!({"id":row["id"],"protocol":row["protocol"],"ready":ready,"voice_cloning":row["protocol"]=="audio8_http","models":[model],"default_model":model}));
                }
            }
        }
    }
    if !result["image"].as_array().is_some_and(|arr| arr.iter().any(|p| p["id"] == OPENAI_IMAGES))
        && openai_image_for(&connection, None, Some(openai_selected_model)).is_ok_and(|cfg| cfg.is_some())
    {
        let all_models: Vec<&str> = OPENAI_IMAGE_MODELS.iter().map(|(id, _)| *id).collect();
        result["image"].as_array_mut().unwrap().push(json!({
            "id": OPENAI_IMAGES, "protocol": "openai_compat", "ready": true,
            "models": all_models, "default_model": openai_selected_model
        }));
    }
    if codex_image_for(&connection, None, false).is_some() {
        result["image"].as_array_mut().unwrap().push(json!({
            "id": CODEX_IMAGES, "protocol": "codex_image", "ready": true,
            "models": [CODEX_IMAGES_MODEL], "default_model": CODEX_IMAGES_MODEL
        }));
    }
    result["video"] = json!([]);
    Ok(json!({"ok":true,"providers":result,"image_generation":image_generation_status(&connection)?}))
}

fn resolve_image_candidates(
    db: &Database,
    id: &str,
    active: Option<&ui_settings::Provider>,
) -> ApiResult<Vec<Value>> {
    let connection = db.lock().map_err(db_error)?;
    let requested = id.trim();
    if matches!(requested, "" | "auto") {
        let mut order: Vec<&'static str> = Vec::with_capacity(4);
        if let Some(family) = active_image_family(active) {
            order.push(family);
        }
        for fallback in [GEMINI_IMAGES, OPENAI_IMAGES, CODEX_IMAGES] {
            if !order.contains(&fallback) {
                order.push(fallback);
            }
        }
        let mut out = Vec::new();
        for candidate in order {
            match candidate {
                GEMINI_IMAGES => out.extend(gemini_image_candidates_for(&connection, active, None)?),
                OPENAI_IMAGES => {
                    if let Some(cfg) = openai_image_for(&connection, active, None)? {
                        out.push(cfg);
                    }
                }
                CODEX_IMAGES => {
                    if let Some(cfg) = codex_image_for(&connection, active, false) {
                        out.push(cfg);
                    }
                }
                _ => {}
            }
        }
        for mut row in configured_media(&connection)? {
            let row_id = row["id"].as_str().unwrap_or("");
            if matches!(row_id, GEMINI_IMAGES | OPENAI_IMAGES | CODEX_IMAGES) {
                continue;
            }
            if row["enabled"] != false && row["models"]["image"].as_str().is_some_and(|s| !s.is_empty()) {
                let key = ui_settings::secret(&connection, &format!("media:{row_id}"))?;
                if !key.is_empty() || !crate::ui_credentials::managed(&connection, &format!("media:{row_id}"))? {
                    row["api_key"] = json!(key);
                    out.push(row);
                }
            }
        }
        if out.is_empty() {
            return Err((409, "Configure an image provider first (Gemini, OpenAI, or Codex in Settings → Models)".into()));
        }
        return Ok(out);
    }
    let alias = requested.to_ascii_lowercase().replace([' ', '-', '_'], "");
    if valid_gemini_image_model(requested)
        || matches!(alias.as_str(), "gemini" | "nanobanana" | "nanobanana3" | "nanobanana2" | "gemininanobanana" | "geminiimage")
    {
        let model_override = valid_gemini_image_model(requested).then_some(requested);
        let candidates = gemini_image_candidates_for(&connection, active, model_override)?;
        if !candidates.is_empty() {
            return Ok(candidates);
        }
        return Err((409, "Gemini Image is not configured. Add a Gemini API key in Settings → Models.".into()));
    }
    drop(connection);
    Ok(vec![resolve_image_config(db, id, active)?])
}

fn resolve_image_config(
    db: &Database,
    id: &str,
    active: Option<&ui_settings::Provider>,
) -> ApiResult<Value> {
    let requested = id.trim();
    if matches!(requested, "" | "auto") {
        return resolve_image_candidates(db, id, active)?
            .into_iter()
            .next()
            .ok_or((409, "Configure an image provider first (Gemini, OpenAI, or Codex in Settings → Models)".into()));
    }
    let connection = db.lock().map_err(db_error)?;
    let alias = requested.to_ascii_lowercase().replace([' ', '-', '_'], "");

    // 2. Explicit Gemini provider or explicit Gemini image model ID.
    if valid_gemini_image_model(requested)
        || matches!(alias.as_str(), "gemini" | "nanobanana" | "nanobanana3" | "nanobanana2" | "gemininanobanana" | "geminiimage")
    {
        let model_override = valid_gemini_image_model(requested).then_some(requested);
        if let Some(cfg) = gemini_image_for(&connection, active, model_override)? {
            return Ok(cfg);
        }
        return Err((409, "Gemini Image is not configured. Add a Gemini API key in Settings → Models.".into()));
    }

    // 3. Explicit OpenAI provider or explicit OpenAI image model ID.
    if valid_openai_image_model(requested)
        || matches!(alias.as_str(), "openai" | "openaiimages" | "openaiimage")
    {
        let model_override = valid_openai_image_model(requested).then_some(requested);
        if let Some(cfg) = openai_image_for(&connection, active, model_override)? {
            return Ok(cfg);
        }
        return Err((409, "OpenAI Image is not configured. Add an OpenAI API key in Settings → Models.".into()));
    }

    // 4. Explicit Codex Image provider.
    if matches!(alias.as_str(), "codex" | "codeximages" | "codeximage" | "codeximagegeneration") {
        if let Some(cfg) = codex_image_for(&connection, active, true) {
            return Ok(cfg);
        }
        return Err((409, "Codex Image is unavailable. Sign in to a Codex account in Settings → Models.".into()));
    }

    // 5. Custom configured media-provider row by exact ID.
    drop(connection);
    config(db, requested, "image")
}

fn config(db: &Database, id: &str, kind: &str) -> ApiResult<Value> {
    if kind == "image" && matches!(id, "" | "auto" | GEMINI_IMAGES | OPENAI_IMAGES | CODEX_IMAGES) {
        return resolve_image_config(db, id, None);
    }
    let connection = db.lock().map_err(db_error)?;
    let rows = configured_media(&connection)?;
    let eligible: Vec<_> = rows.iter().filter(|row| {
        row["enabled"] != false && row["models"][kind].as_str().is_some_and(|s| !s.is_empty())
    }).collect();
    let row = if matches!(id, "" | "auto") {
        eligible.first().copied()
    } else {
        eligible.iter().copied().find(|row| row["id"] == id)
    };
    let Some(mut row) = row.cloned() else {
        if !eligible.is_empty() {
            let ids = eligible.iter().filter_map(|v| v["id"].as_str()).collect::<Vec<_>>().join(", ");
            return Err((409, format!("Unknown {kind} provider. Configured IDs: {ids}")));
        }
        return Err((409, format!("Configure a native {kind} provider first")));
    };
    let key = if row["id"] == GEMINI_IMAGES && row["protocol"] == "gemini" && kind == "image" {
        validate_gemini(&row)?;
        gemini_image_key(&connection)?
    } else {
        ui_settings::secret(&connection, &format!("media:{}", row["id"].as_str().unwrap_or("")))?
    };
    if key.is_empty()&&crate::ui_credentials::managed(&connection,&format!("media:{}",row["id"].as_str().unwrap_or("")))?{return Err((403,"Media credential is revoked or unavailable".into()));}
    row["api_key"] = json!(key);
    Ok(row)
}
fn headers(cfg: &Value) -> Vec<(String, String)> {
    let mut result = vec![];
    if let Some(key) = cfg["api_key"].as_str().filter(|s| !s.is_empty()) {
        result.push(("Authorization".into(), format!("Bearer {key}")));
    }
    result
}
fn endpoint(cfg: &Value, path: &str) -> ApiResult<String> {
    let base = store::text(cfg, "base_url", 2048)?;
    native_io::valid_url(base).map_err(|_| (400, "Invalid media endpoint".into()))?;
    Ok(format!("{}{path}", base.trim_end_matches('/')))
}
fn wav(bytes: &[u8]) -> ApiResult<f64> {
    if bytes.len() < 44 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err((400, "Use a valid 16-bit PCM WAV recording".into()));
    }
    let declared = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize + 8;
    if declared != bytes.len() {
        return Err((400, "Reference WAV is truncated".into()));
    }
    let mut at = 12;
    let mut format = None;
    let mut size = None;
    while at + 8 <= bytes.len() {
        let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let end = at
            .checked_add(8)
            .and_then(|v| v.checked_add(len))
            .filter(|v| *v <= bytes.len())
            .ok_or((400, "Invalid WAV chunk".into()))?;
        let chunk = &bytes[at + 8..end];
        if &bytes[at..at + 4] == b"fmt " && len >= 16 {
            format = Some((
                u16::from_le_bytes(chunk[..2].try_into().unwrap()),
                u16::from_le_bytes(chunk[2..4].try_into().unwrap()),
                u32::from_le_bytes(chunk[4..8].try_into().unwrap()),
                u16::from_le_bytes(chunk[14..16].try_into().unwrap()),
            ));
        }
        if &bytes[at..at + 4] == b"data" {
            size = Some(len);
        }
        at = end + (len % 2);
    }
    let (f, ch, rate, bits) = format.ok_or((400, "WAV format missing".into()))?;
    if f != 1 || !matches!(ch, 1 | 2) || !(8000..=192000).contains(&rate) || bits != 16 {
        return Err((400, "Use mono/stereo, 8–192 kHz, 16-bit PCM WAV".into()));
    }
    let size = size.ok_or((400, "WAV data missing".into()))?;
    if size % (ch as usize * 2) != 0 {
        return Err((400, "WAV data misaligned".into()));
    }
    let duration = size as f64 / (ch as f64 * rate as f64 * 2.0);
    if !(1.0..=30.0).contains(&duration) {
        return Err((400, "Reference recording must be 1–30 seconds".into()));
    }
    Ok(duration)
}
fn reference(db: &Database, id: &str) -> ApiResult<Value> {
    let connection = db.lock().map_err(db_error)?;
    let row = store::get(&connection, "voice", id)
        .map_err(db_error)?
        .ok_or((404, "Voice reference not found".into()))?;
    let encoded = ui_settings::secret(&connection, &format!("voice:{id}"))?;
    let data = data_encoding::BASE64
        .decode(encoded.as_bytes())
        .map_err(|_| (500, "Voice reference invalid".into()))?;
    if format!("{:x}", Sha256::digest(data)) != row["sha256"].as_str().unwrap_or("") {
        return Err((409, "Voice recording changed".into()));
    }
    Ok(json!({"audio_base64":encoded,"text":row["transcript"]}))
}
pub(crate) fn speech(
    db: &Database,
    provider: &str,
    text: &str,
    voice: &str,
    cancel: &AtomicBool,
) -> ApiResult<Vec<u8>> {
    if text.is_empty() || text.len() > 16000 {
        return Err((400, "Speech text must contain 1–16000 bytes".into()));
    }
    let cfg = match config(db, provider, "tts") {
        Ok(cfg) => cfg,
        Err(err) if matches!(provider.trim(), "" | "auto") => {
            #[cfg(target_os = "macos")]
            {
                if let Ok(wav_bytes) = macos_say_wav(text, voice) {
                    return Ok(wav_bytes);
                }
            }
            #[cfg(target_os = "linux")]
            {
                if let Ok(wav_bytes) = linux_espeak_wav(text, voice) {
                    return Ok(wav_bytes);
                }
            }
            return Err(err);
        }
        Err(err) => return Err(err),
    };
    let cloned = cfg["protocol"] == "audio8_http";
    let mut body = json!({"model":cfg["models"]["tts"],"input":text,"voice":if voice.is_empty(){"alloy"}else{voice},"response_format":"wav"});
    if cloned {
        body = json!({"model":cfg["models"]["tts"],"text":text});
        if !voice.is_empty() {
            body["voice_profile"] = reference(db, voice)?;
        }
    } else if !voice.is_empty()
        && store::get(&*db.lock().map_err(db_error)?, "voice", voice)
            .map_err(db_error)?
            .is_some()
    {
        return Err((
            400,
            "This provider does not support reference voice cloning".into(),
        ));
    }
    let mut h = headers(&cfg);
    h.push(("Content-Type".into(), "application/json".into()));
    let out = native_io::http(
        &endpoint(&cfg, if cloned { "/tts" } else { "/audio/speech" })?,
        "POST",
        &h,
        serde_json::to_vec(&body).map_err(db_error)?,
        cancel,
        Duration::from_secs(120),
        16 * 1024 * 1024,
    )
    .map_err(|_| (502, "Speech request failed or was cancelled".into()))?;
    if !(200..300).contains(&out.status) {
        return Err((502, format!("Speech provider returned HTTP {}", out.status)));
    }
    if out.bytes.len() < 12 || &out.bytes[..4] != b"RIFF" || &out.bytes[8..12] != b"WAVE" {
        return Err((502, "Speech provider did not return WAV audio".into()));
    }
    Ok(out.bytes)
}
pub(crate) fn transcribe(
    db: &Database,
    provider: &str,
    bytes: &[u8],
    filename: &str,
    cancel: &AtomicBool,
) -> ApiResult<String> {
    if bytes.len() > 16 * 1024 * 1024 {
        return Err((400, "Audio exceeds 16 MiB".into()));
    }
    let cfg = config(db, provider, "stt")?;
    let boundary = format!("kageha{}", crate::browser_client::unique_id());
    let name = filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(80)
        .collect::<String>();
    let mut body=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n",cfg["models"]["stt"].as_str().unwrap_or("")).into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let mut h = headers(&cfg);
    h.push((
        "Content-Type".into(),
        format!("multipart/form-data; boundary={boundary}"),
    ));
    let response = native_io::http(
        &endpoint(&cfg, "/audio/transcriptions")?,
        "POST",
        &h,
        body,
        cancel,
        Duration::from_secs(120),
        1024 * 1024,
    )
    .map_err(|_| (502, "Transcription request failed".into()))?;
    if !(200..300).contains(&response.status) {
        return Err((
            502,
            format!("Transcription provider returned HTTP {}", response.status),
        ));
    }
    let value: Value = serde_json::from_slice(&response.bytes).map_err(db_error)?;
    Ok(store::text(&value, "text", 262144)?.into())
}
pub(crate) fn artifact(
    db: &Database,
    chat: &str,
    turn: &str,
    bytes: &[u8],
    filename: &str,
) -> io::Result<Value> {
    let mut files = artifact_batch(db, chat, turn, &[(filename, bytes)])?;
    files.pop().ok_or_else(|| io::Error::other("Artifact was not stored"))
}

/// Publish a set together, so a failed export never makes a partial deck visible.
pub(crate) fn artifact_batch(
    db: &Database,
    chat: &str,
    turn: &str,
    files: &[(&str, &[u8])],
) -> io::Result<Vec<Value>> {
    use std::os::unix::fs::OpenOptionsExt;
    let root = ui_uploads::root(db, chat)?;
    let folder = root.join("artifacts");
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)?;
    }
    crate::browser_client::private(&folder)?;
    let mut created = Vec::with_capacity(files.len());
    let output = (|| {
        let mut artifacts = Vec::with_capacity(files.len());
        for (filename, bytes) in files {
            let path = format!("artifacts/{}-{filename}", crate::browser_client::unique_id());
            let full_path = root.join(&path);
            let mut file = std::fs::OpenOptions::new()
                .write(true).create_new(true).mode(0o600).open(&full_path)?;
            created.push(full_path);
            file.write_all(bytes)?;
            file.sync_all()?;
            let hash = format!("{:x}", Sha256::digest(bytes));
            artifacts.push(json!({"path":path,"filename":filename,"sha256":hash,
                "content_type":ui_uploads::mime(filename),"bytes":bytes.len()}));
        }
        let mut connection = db
            .lock()
            .map_err(|_| io::Error::other("Database unavailable"))?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        for artifact in &artifacts {
            tx.execute(
                "INSERT INTO ui_uploads VALUES (?,?,?,?,?,?)",
                params![chat, artifact["path"].as_str(), artifact["filename"].as_str(),
                    artifact["content_type"].as_str(), artifact["sha256"].as_str(), artifact["bytes"].as_u64()],
            ).map_err(io::Error::other)?;
            tx.execute("INSERT INTO ui_turn_artifacts(chat_id,turn_id,path,sha256) VALUES (?,?,?,?)",
                params![chat, turn, artifact["path"].as_str(), artifact["sha256"].as_str()]).map_err(io::Error::other)?;
        }
        tx.commit().map_err(io::Error::other)?;
        Ok(artifacts)
    })();
    if output.is_err() {
        for file in created {
            let _ = std::fs::remove_file(file);
        }
    }
    output
}
pub(crate) fn decode_image(bytes: &[u8]) -> io::Result<(image::DynamicImage, image::ImageFormat)> {
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(io::Error::other("Each image must be at most 16 MiB"));
    }
    let format = image::guess_format(bytes).map_err(io::Error::other)?;
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP) {
        return Err(io::Error::other("Use a PNG, JPEG, or WebP image"));
    }
    let mut reader = image::ImageReader::with_format(io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(io::Error::other)?;
    Ok((image, format))
}

pub(crate) fn image_provider<'a>(requested: Option<&'a str>, preferences: &'a Value, default: &'a str) -> &'a str {
    [requested, preferences["image_generation"].as_str(), preferences["image"].as_str(), Some(default)]
        .into_iter().flatten().find(|id| !id.is_empty() && *id != "auto").unwrap_or("auto")
}

pub(crate) struct ImageReference {
    pub(crate) sha256: String,
    bytes: Vec<u8>,
    format: image::ImageFormat,
}

pub(crate) fn pin_image_references(
    db: &Database,
    chat: &str,
    paths: &Value,
    control: &Control<'_>,
) -> io::Result<Vec<ImageReference>> {
    let paths = paths
        .as_array()
        .filter(|paths| (1..=MAX_IMAGE_REFERENCES).contains(&paths.len()))
        .ok_or_else(|| io::Error::other(format!("Provide 1 to {MAX_IMAGE_REFERENCES} reference image paths")))?;
    let mut remaining = MAX_IMAGE_REFERENCE_BYTES;
    let mut seen = std::collections::HashSet::new();
    let mut references = Vec::with_capacity(paths.len());
    for path in paths {
        control.check()?;
        let path = path
            .as_str()
            .filter(|path| {
                path.len() <= 1024
                    && !path.contains('\\')
                    && !path.chars().any(char::is_control)
                    && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
                    && ["artifacts/", "inputs/", "workspace/"]
                        .iter()
                        .any(|prefix| path.starts_with(prefix))
            })
            .ok_or_else(|| io::Error::other("Use a registered reference image path from this chat"))?;
        if !seen.insert(path) {
            return Err(io::Error::other("Use each reference path once"));
        }
        let (source, metadata) = ui_uploads::pinned(db, chat, path)?;
        let bytes = metadata["bytes"]
            .as_u64()
            .and_then(|len| usize::try_from(len).ok())
            .filter(|len| (1..=remaining).contains(len))
            .ok_or_else(|| io::Error::other("Reference images must total at most 14 MiB"))?;
        let mime = metadata["content_type"]
            .as_str()
            .filter(|mime| matches!(*mime, "image/png" | "image/jpeg" | "image/webp"))
            .ok_or_else(|| io::Error::other("Use a PNG, JPEG, or WebP reference image"))?;
        let digest = metadata["sha256"]
            .as_str()
            .ok_or_else(|| io::Error::other("Reference image has no verified hash"))?;
        let snapshot = kageha_workspace::file_snapshot(&source, Some(digest), control)?;
        let (_, format) = decode_image(&snapshot.bytes)?;
        if format.to_mime_type() != mime {
            return Err(io::Error::other("Reference image does not match its registered format"));
        }
        remaining -= bytes;
        references.push(ImageReference {
            sha256: snapshot.sha256,
            bytes: snapshot.bytes,
            format,
        });
    }
    Ok(references)
}

pub(crate) struct ImageEditProvider(Value);

impl ImageEditProvider {
    #[cfg(test)]
    pub(crate) fn resolve(db: &Database, provider: &str) -> ApiResult<Self> {
        Self::resolve_for(db, provider, None)
    }

    pub(crate) fn resolve_for(
        db: &Database,
        provider: &str,
        active: Option<&ui_settings::Provider>,
    ) -> ApiResult<Self> {
        let cfg = resolve_image_config(db, provider, active)?;
        let model = store::text(&cfg["models"], "image", 160)?;
        match cfg["protocol"].as_str() {
            Some("gemini") if valid_gemini_image_model(model) => {
                validate_gemini(&cfg)?;
                store::text(&cfg, "api_key", 8192)
                    .map_err(|_| (403, "Gemini's image credential is unavailable".into()))?;
            }
            Some("openai_compat") if valid_openai_image_model(model) => {
                endpoint(&cfg, "/images/edits")?;
            }
            Some("codex_image") => {}
            _ => return Err((400, "The selected image provider does not support reference edits through this adapter".into())),
        }
        Ok(Self(cfg))
    }

    pub(crate) fn scope(&self) -> Value {
        let cfg = &self.0;
        json!({
            "id":cfg["id"],
            "protocol":cfg["protocol"],
            "model":cfg["models"]["image"],
            "base_url_sha256":format!("{:x}", Sha256::digest(cfg["base_url"].as_str().unwrap_or(""))),
        })
    }

    pub(crate) fn edit(&self, prompt: &str, references: &[ImageReference], cancel: &AtomicBool)
        -> ApiResult<(Vec<u8>, &'static str)>
    {
        image_with_config(&self.0, prompt, references, cancel)
    }
}

#[cfg(target_os = "macos")]
fn macos_say_wav(text: &str, voice: &str) -> io::Result<Vec<u8>> {
    let dir = tempfile::tempdir()?;
    let (aiff, wav) = (dir.path().join("speech.aiff"), dir.path().join("speech.wav"));
    let voice = (!voice.is_empty() && voice.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'-')).then_some(voice);
    let mut ok = false;
    for v in [voice, None] {
        let mut cmd = std::process::Command::new("/usr/bin/say");
        if let Some(v) = v { cmd.arg("-v").arg(v); }
        if cmd.arg("-o").arg(&aiff).arg("--").arg(text).status().is_ok_and(|s| s.success()) { ok = true; break; }
        if v.is_none() { break; }
    }
    if !ok { return Err(io::Error::other("macOS say failed")); }
    let st = std::process::Command::new("/usr/bin/afconvert").args(["-f", "WAVE", "-d", "LEI16"]).arg(&aiff).arg(&wav).status()?;
    if !st.success() { return Err(io::Error::other("macOS afconvert failed")); }
    std::fs::read(&wav)
}

#[cfg(target_os = "linux")]
fn linux_espeak_wav(text: &str, voice: &str) -> io::Result<Vec<u8>> {
    let dir = tempfile::tempdir()?;
    let wav = dir.path().join("speech.wav");
    let voice = (!voice.is_empty() && voice.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'_'))).then_some(voice);
    for bin in ["espeak-ng", "espeak"] {
        for v in [voice, None] {
            let mut cmd = std::process::Command::new(bin);
            if let Some(v) = v { cmd.arg("-v").arg(v); }
            if cmd.arg("-w").arg(&wav).arg("--").arg(text).status().is_ok_and(|s| s.success()) {
                let bytes = std::fs::read(&wav)?;
                if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" { return Ok(bytes); }
            }
            if v.is_none() { break; }
        }
    }
    Err(io::Error::other("Linux espeak-ng/espeak unavailable"))
}

pub(crate) fn validate_image_prompt(prompt: &str) -> ApiResult<()> {
    if prompt.trim().is_empty() || prompt.len() > 16000 {
        return Err((400, "A bounded image prompt is required".into()));
    }
    Ok(())
}

pub(crate) fn image_for(
    db: &Database,
    provider: &str,
    active: Option<&ui_settings::Provider>,
    prompt: &str,
    cancel: &AtomicBool,
) -> ApiResult<(Vec<u8>, &'static str)> {
    validate_image_prompt(prompt)?;
    let candidates = resolve_image_candidates(db, provider, active)?;
    let mut last_err = None;
    for cfg in candidates {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err((499, "Image generation cancelled".into()));
        }
        match image_with_config(&cfg, prompt, &[], cancel) {
            Ok(out) => return Ok(out),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or((409, "Configure an image provider first".into())))
}

fn image_with_config(cfg: &Value, prompt: &str, references: &[ImageReference], cancel: &AtomicBool)
    -> ApiResult<(Vec<u8>, &'static str)>
{
    if cfg["protocol"] == "codex_image" {
        let home = cfg["codex_home"].as_str().map(std::path::PathBuf::from);
        let model = cfg["models"]["image"]
            .as_str()
            .filter(|m| !m.is_empty() && *m != CODEX_IMAGES_MODEL);
        let refs: Vec<(&[u8], &str)> = references
            .iter()
            .map(|r| (r.bytes.as_slice(), r.format.extensions_str()[0]))
            .collect();
        let control = Control { cancelled: cancel, deadline: None };
        return kageha_models::codex::generate_image(home.as_deref(), model, prompt, &refs, &control)
            .map_err(|e| (502, e.to_string()));
    }
    let (url, body, request_headers) = image_request(cfg, prompt, references)?;
    let gemini = cfg["protocol"] == "gemini";
    let response = native_io::http(
        &url,
        "POST",
        &request_headers,
        body,
        cancel,
        Duration::from_secs(120),
        24 * 1024 * 1024,
    )
    .map_err(|_| (502, "Image provider connection failed or timed out".into()))?;
    if !(200..300).contains(&response.status) {
        if gemini && response.status == 429 {
            return Err((429, gemini_quota_error(&response.bytes).into()));
        }
        let detail = serde_json::from_slice::<Value>(&response.bytes)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
            .map(|m| m.chars().take(160).collect::<String>())
            .filter(|m| !m.is_empty());
        return Err((502, match detail {
            Some(msg) => format!("Image provider returned HTTP {}: {msg}", response.status),
            None => format!("Image provider returned HTTP {}", response.status),
        }));
    }
    let response: Value = serde_json::from_slice(&response.bytes)
        .map_err(|_| (502, "Image provider returned invalid JSON".into()))?;
    image_bytes(&response, gemini)
}

fn image_request(
    cfg: &Value,
    prompt: &str,
    references: &[ImageReference],
) -> ApiResult<(String, Vec<u8>, Vec<(String, String)>)> {
    let model = store::text(&cfg["models"], "image", 160)?;
    let (url, request, mut request_headers) = if cfg["protocol"] == "gemini" {
        validate_gemini(cfg)?;
        let key = store::text(cfg, "api_key", 8192)
            .map_err(|_| (403, "Gemini's image credential is unavailable".into()))?;
        let mut parts = vec![json!({"text":prompt})];
        parts.extend(references.iter().map(|reference| json!({"inlineData":{
            "mimeType":reference.format.to_mime_type(),"data":data_encoding::BASE64.encode(&reference.bytes)
        }})));
        (
            format!("{GEMINI_API}/models/{model}:generateContent"),
            json!({"contents":[{"parts":parts}],"generationConfig":{"responseModalities":["TEXT","IMAGE"]}}),
            vec![("x-goog-api-key".into(), key.to_owned())],
        )
    } else if !references.is_empty() {
        let boundary = format!("kageha{}", uuid::Uuid::new_v4().simple());
        let mut body = Vec::new();
        for (name, value) in [("model", model), ("prompt", prompt), ("output_format", "png")] {
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
        }
        for reference in references {
            let extension = reference.format.extensions_str()[0];
            let mime = reference.format.to_mime_type();
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"image[]\"; filename=\"reference.{extension}\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
            body.extend_from_slice(&reference.bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        let mut request_headers = headers(cfg);
        request_headers.push((
            "Content-Type".into(),
            format!("multipart/form-data; boundary={boundary}"),
        ));
        return Ok((endpoint(cfg, "/images/edits")?, body, request_headers));
    } else {
        let mut body = json!({"model":model,"prompt":prompt,"n":1});
        if !model.starts_with("gpt-image-") {
            body["response_format"] = json!("b64_json");
        }
        (endpoint(cfg, "/images/generations")?, body, headers(cfg))
    };
    request_headers.push(("Content-Type".into(), "application/json".into()));
    let body = serde_json::to_vec(&request).map_err(|_| (500, "Could not encode image request".into()))?;
    Ok((url, body, request_headers))
}

const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";

fn gemini_quota_error(body: &[u8]) -> &'static str {
    let error: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let zero = error["error"]["message"].as_str().unwrap_or("").lines()
        .any(|line| line.contains("limit: 0,") || line.trim_end().ends_with("limit: 0"));
    if zero {
        "Gemini is connected, but this Google API project has zero quota for the image model. Enable image quota in Google AI Studio or connect a project with image quota. Retrying with this project will not produce an image."
    } else {
        "Gemini is connected, but Google reports an image quota or rate limit for this project."
    }
}

fn validate_gemini(cfg: &Value) -> ApiResult<()> {
    let model = store::text(&cfg["models"], "image", 160)?;
    if cfg["base_url"].as_str().unwrap_or("").trim_end_matches('/') != GEMINI_API
        || !model.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
        || ["stt", "tts"].iter().any(|kind| cfg["models"][kind].is_string())
    {
        return Err((400, "Use Google's Gemini API endpoint and an image model ID".into()));
    }
    Ok(())
}

fn image_bytes(response: &Value, gemini: bool) -> ApiResult<(Vec<u8>, &'static str)> {
    let encoded = if gemini {
        response["candidates"][0]["content"]["parts"].as_array().into_iter().flatten()
            .filter(|part| part["thought"] != true)
            .find_map(|part| part["inlineData"]["data"].as_str())
            .ok_or((502, "Gemini did not return a finished image".into()))?
    } else {
        response["data"][0]["b64_json"].as_str()
            .ok_or((502, "Image provider must return inline b64_json".into()))?
    };
    let bytes = data_encoding::BASE64.decode(encoded.as_bytes())
        .map_err(|_| (502, "Image bytes invalid".into()))?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err((502, "Image exceeds the 16 MiB limit".into()));
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok((bytes, "image.png"))
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Ok((bytes, "image.jpg"))
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Ok((bytes, "image.webp"))
    } else {
        Err((502, "Image provider returned an unsupported image format".into()))
    }
}
pub(crate) fn handles(path: &str) -> bool {
    path == "/api/media-providers"
        || path == "/api/voice-profiles"
        || path.starts_with("/api/voice-profiles/")
        || path == "/api/voice-preview"
        || path.starts_with("/api/sessions/") && (path.ends_with("/tts") || path.ends_with("/stt"))
}
pub(crate) fn handle(mut request: Request, db: &Database) -> io::Result<()> {
    let path = request.url().split('?').next().unwrap_or("").to_owned();
    let method = request.method().clone();
    let parts: Vec<_> = path.split('/').collect();
    let chat = if parts.len() == 5 && parts[2] == "sessions" {
        parts[3]
    } else {
        ""
    };
    if !chat.is_empty() && ui_uploads::root(db, chat).is_err() {
        server::response(request, 404, json!({"error":"Chat not found"}));
        return Ok(());
    }
    if path.ends_with("/stt") && method == Method::Post {
        let result = ui_uploads::upload(&mut request, db, chat)
            .map_err(|e| (400, e.to_string()))
            .and_then(|upload| {
                let (file, _) = ui_uploads::pinned(db, chat, upload["path"].as_str().unwrap_or(""))
                    .map_err(db_error)?;
                let bytes = std::fs::read(file).map_err(db_error)?;
                let prefs = store::get(
                    &*db.lock().map_err(db_error)?,
                    "capability-preferences",
                    chat,
                )
                .map_err(db_error)?
                .unwrap_or(json!({}));
                let text = transcribe(
                    db,
                    prefs["stt"].as_str().unwrap_or("auto"),
                    &bytes,
                    upload["filename"].as_str().unwrap_or("voice.webm"),
                    &AtomicBool::new(false),
                )?;
                Ok(json!({"session_id":chat,"text":text}))
            });
        match result {
            Ok(v) => server::response(request, 200, v),
            Err((c, e)) => server::response(request, c, json!({"error":e})),
        }
        return Ok(());
    }
    let body = if matches!(method, Method::Post | Method::Put) {
        let mut bytes = Vec::new();
        request
            .as_reader()
            .take(17 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 17 * 1024 * 1024 {
            Err((400, "Media request exceeds limit".into()))
        } else {
            serde_json::from_slice(&bytes).map_err(|_| (400, "Invalid JSON".into()))
        }
    } else {
        Ok(json!({}))
    };
    if path == "/api/voice-preview" || path.ends_with("/tts") {
        let audio = body.and_then(|p| {
            let prefs = if chat.is_empty() {
                json!({})
            } else {
                store::get(
                    &*db.lock().map_err(db_error)?,
                    "capability-preferences",
                    chat,
                )
                .map_err(db_error)?
                .unwrap_or(json!({}))
            };
            speech(
                db,
                p["provider"]
                    .as_str()
                    .or_else(|| prefs["tts"].as_str())
                    .unwrap_or("auto"),
                p["text"]
                    .as_str()
                    .unwrap_or("Hello, I am Kageha. Your local voice assistant is ready."),
                p["voice"]
                    .as_str()
                    .or_else(|| prefs["tts_voice"].as_str())
                    .unwrap_or(""),
                &AtomicBool::new(false),
            )
        });
        match audio {
            Ok(bytes) => {
                let _ = request.respond(
                    Response::from_data(bytes)
                        .with_header(Header::from_bytes("Content-Type", "audio/wav").unwrap())
                        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
                );
            }
            Err((c, e)) => server::response(request, c, json!({"error":e})),
        }
        return Ok(());
    }
    let result=body.and_then(|payload|{if path=="/api/media-providers"{if method==Method::Post{let id=store::text(&payload,"id",64)?;if !server::identifier(id)||!matches!(payload["protocol"].as_str(),Some("openai_compat"|"audio8_http"|"gemini")){return Err((400,"Choose a native media protocol and valid provider ID".into()));}native_io::valid_url(store::text(&payload,"base_url",2048)?).map_err(|_|(400,"Invalid media URL".into()))?;if payload["protocol"]=="gemini"{validate_gemini(&payload)?;}let mut public=payload.clone();let key=public.as_object_mut().unwrap().remove("api_key").and_then(|v|v.as_str().map(str::to_owned));let connection=db.lock().map_err(db_error)?;if let Some(key)=key{ui_settings::save_secret(&connection,&format!("media:{id}"),&key)?;}store::put(&connection,KIND,id,public).map_err(db_error)?;}return catalog(db);}
 if path=="/api/voice-profiles"{if method==Method::Get{return Ok(json!({"profiles":store::list(&*db.lock().map_err(db_error)?,"voice").map_err(db_error)?}));}if method==Method::Post{let name=store::text(&payload,"name",100)?;let transcript=store::text(&payload,"transcript",2000)?;let encoded=store::text(&payload,"audio_base64",16*1024*1024+4)?;let bytes=data_encoding::BASE64.decode(encoded.as_bytes()).map_err(|_|(400,"Reference recording is not valid base64".into()))?;if bytes.len()>12*1024*1024{return Err((400,"Reference WAV exceeds 12 MiB".into()));}let duration=wav(&bytes)?;let id=crate::browser_client::unique_id();let profile=json!({"id":id,"name":name,"transcript":transcript,"duration_seconds":duration,"sha256":format!("{:x}",Sha256::digest(bytes))});let mut connection=db.lock().map_err(db_error)?;let tx=connection.transaction().map_err(db_error)?;ui_settings::save_secret(&tx,&format!("voice:{id}"),encoded)?;store::put(&tx,"voice",&id,profile.clone()).map_err(db_error)?;tx.commit().map_err(db_error)?;return Ok(json!({"ok":true,"profile":profile}));}}
 if let Some(id)=path.strip_prefix("/api/voice-profiles/").filter(|_|method==Method::Delete){let mut c=db.lock().map_err(db_error)?;let tx=c.transaction().map_err(db_error)?;tx.execute("DELETE FROM ui_documents WHERE kind='voice' AND id=?",[id]).map_err(db_error)?;crate::ui_credentials::delete(&tx,&format!("voice:{id}"))?;tx.commit().map_err(db_error)?;return Ok(json!({"ok":true}));}Err((405,"Unsupported media operation".into()))});
    match result {
        Ok(v) => server::response(request, 200, v),
        Err((c, e)) => server::response(request, c, json!({"error":e})),
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_image(format: image::ImageFormat, color: [u8; 3]) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(3, 2, image::Rgb(color));
        let mut output = io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image).write_to(&mut output, format).unwrap();
        output.into_inner()
    }

    #[test]
    fn gemini_setup_uses_the_vault_key_in_image_dispatch_and_preserves_it_on_failed_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let connection = rusqlite::Connection::open(directory.path().join("chats.sqlite")).unwrap();
        crate::ui_credentials::use_disposable_key(&connection).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let key = "gemini-media-fixture-key";
        let status = save_gemini_images(&db, key, |model, credential| {
            assert_eq!(model, GEMINI_IMAGES_MODEL);
            assert_eq!(credential, key);
            Ok(())
        }).unwrap();
        assert_eq!(status, json!({"ready":true,"model":GEMINI_IMAGES_MODEL}));
        assert!(!catalog(&db).unwrap().to_string().contains(key));
        let new_key = "rejected-gemini-media-fixture-key";
        let rejected = save_gemini_images(&db, new_key, |_, _| Err((403, "Rejected".into())));
        assert_eq!(rejected.unwrap_err().0, 403);
        let cfg = config(&db, "gemini", "image").unwrap();
        let (url, body, headers) = image_request(&cfg, "Draw a red rectangle", &[]).unwrap();
        assert_eq!(url, format!("{GEMINI_API}/models/{GEMINI_IMAGES_MODEL}:generateContent"));
        assert_eq!(headers[0], ("x-goog-api-key".into(), key.into()));
        assert!(!String::from_utf8(body).unwrap().contains(key));
        let connection = db.lock().unwrap();
        assert!(!store::get(&connection, KIND, GEMINI_IMAGES).unwrap().unwrap().to_string().contains(key));
        assert!(ui_settings::secret(&connection, "gemini").unwrap().is_empty());
    }

    #[test]
    fn reference_images_are_ordered_exact_snapshots_of_registered_chat_files() {
        let directory = tempfile::tempdir().unwrap();
        let connection = rusqlite::Connection::open(directory.path().join("chats.sqlite")).unwrap();
        ui_uploads::initialize(&connection).unwrap();
        crate::ui_legacy::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        connection.execute_batch(
            "CREATE TABLE ui_sessions(id TEXT PRIMARY KEY);
             INSERT INTO ui_sessions(id) VALUES ('owner'),('other');",
        ).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let png = fixture_image(image::ImageFormat::Png, [12, 34, 56]);
        let jpeg = fixture_image(image::ImageFormat::Jpeg, [65, 43, 21]);
        let portrait = artifact(&db, "owner", "preview", &png, "preview.png").unwrap();
        let bowl = artifact(&db, "owner", "preview", &jpeg, "bowl.jpg").unwrap();
        let disguised = artifact(&db, "owner", "preview", &png, "wrong.jpg").unwrap();
        let path = portrait["path"].as_str().unwrap();
        let bowl_path = bowl["path"].as_str().unwrap();
        let control = Control { cancelled: &AtomicBool::new(false), deadline: None };
        let references = pin_image_references(&db, "owner", &json!([bowl_path,path]), &control).unwrap();
        assert_eq!(references[0].bytes, jpeg);
        assert_eq!(references[1].bytes, png);
        assert_eq!(references[0].sha256, bowl["sha256"]);
        assert_eq!(references[1].sha256, portrait["sha256"]);
        for paths in [
            json!([]),
            json!([path,path]),
            json!(["artifacts/../preview.png"]),
            json!(["artifacts/unregistered.png"]),
            json!([disguised["path"]]),
        ] {
            assert!(pin_image_references(&db, "owner", &paths, &control).is_err(), "{paths}");
        }
        assert!(pin_image_references(&db, "other", &json!([path]), &control).is_err());
        let (file, _) = ui_uploads::pinned(&db, "owner", path).unwrap();
        std::fs::write(file, b"changed").unwrap();
        assert!(pin_image_references(&db, "owner", &json!([path]), &control).is_err());
        assert_eq!(references[1].bytes, png);
    }

    #[test]
    fn openai_reference_edits_and_text_generation_have_distinct_wire_requests() {
        let cfg = json!({
            "id":"fixture","base_url":"https://example.test/v1","protocol":"openai_compat",
            "models":{"image":"gpt-image-1"},"api_key":"fixture-key"
        });
        let png = fixture_image(image::ImageFormat::Png, [12, 34, 56]);
        let webp = fixture_image(image::ImageFormat::WebP, [65, 43, 21]);
        let references = [
            ImageReference {bytes:png.clone(),format:image::ImageFormat::Png,sha256:String::new()},
            ImageReference {bytes:webp.clone(),format:image::ImageFormat::WebP,sha256:String::new()},
        ];
        let prompt = "Keep the same woman and bowl";
        let (url, body, headers) = image_request(&cfg, prompt, &references).unwrap();
        assert_eq!(url, "https://example.test/v1/images/edits");
        assert_eq!(headers[0], ("Authorization".into(), "Bearer fixture-key".into()));
        let boundary = headers[1].1.strip_prefix("multipart/form-data; boundary=").unwrap();
        let field = |name: &str, value: &str| format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        );
        let part = |extension: &str, mime: &str| format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"image[]\"; filename=\"reference.{extension}\"\r\nContent-Type: {mime}\r\n\r\n"
        );
        let mut expected = format!("{}{}{}{}", field("model","gpt-image-1"),field("prompt",prompt),
            field("output_format","png"),part("png","image/png")).into_bytes();
        expected.extend_from_slice(&png);
        expected.extend_from_slice(format!("\r\n{}", part("webp","image/webp")).as_bytes());
        expected.extend_from_slice(&webp);
        expected.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        assert_eq!(body, expected);

        let (url, body, headers) = image_request(&cfg, prompt, &[]).unwrap();
        assert_eq!(url, "https://example.test/v1/images/generations");
        assert_eq!(headers[1], ("Content-Type".into(), "application/json".into()));
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"model":"gpt-image-1","prompt":prompt,"n":1}));
    }

    #[test]
    fn gemini_reference_edits_send_inline_bytes_to_the_google_image_model() {
        let cfg = json!({
            "id":"fixture","base_url":GEMINI_API,"protocol":"gemini",
            "models":{"image":"gemini-2.5-flash-image"},"api_key":"fixture-key"
        });
        let png = fixture_image(image::ImageFormat::Png, [12, 34, 56]);
        let prompt = "Keep the same woman and bowl";
        let references = [ImageReference {
            bytes: png.clone(), format: image::ImageFormat::Png, sha256: String::new(),
        }];
        let (url, body, headers) = image_request(&cfg, prompt, &references).unwrap();
        assert_eq!(url, format!("{GEMINI_API}/models/gemini-2.5-flash-image:generateContent"));
        assert_eq!(headers[0], ("x-goog-api-key".into(), "fixture-key".into()));
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({
            "contents":[{"parts":[
                {"text":prompt},
                {"inlineData":{"mimeType":"image/png","data":data_encoding::BASE64.encode(&png)}}
            ]}],
            "generationConfig":{"responseModalities":["TEXT","IMAGE"]}
        }));
    }

    #[test]
    fn configured_legacy_generation_models_cannot_silently_drop_edit_references() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        crate::ui_credentials::initialize(&connection).unwrap();
        for (id, model) in [("legacy","dall-e-3"),("modern","gpt-image-1")] {
            store::put(&connection, KIND, id, json!({
                "id":id,"base_url":"https://example.test/v1","protocol":"openai_compat",
                "models":{"image":model}
            })).unwrap();
        }
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let Err((400, error)) = ImageEditProvider::resolve(&db, "legacy") else {
            panic!("the selected legacy model must reject reference edits");
        };
        assert!(error.contains("does not support reference edits"));
        let provider = ImageEditProvider::resolve(&db, "modern").unwrap();
        assert_eq!(provider.scope()["id"], "modern");
        assert_eq!(provider.scope()["model"], "gpt-image-1");
    }

    #[test]
    fn image_selection_honors_the_webui_field_legacy_sessions_and_operator_default() {
        let prefs = json!({"image_generation":"openai-images", "image":"legacy"});
        assert_eq!(image_provider(None, &prefs, "gemini"), "openai-images");
        assert_eq!(image_provider(Some("auto"), &prefs, "gemini"), "openai-images");
        assert_eq!(image_provider(Some("gemini"), &prefs, "openai-images"), "gemini");
        assert_eq!(image_provider(None, &json!({"image":"legacy"}), "auto"), "legacy");
        assert_eq!(image_provider(None, &json!({"image_generation":"auto"}), "openai-images"), "openai-images");
        assert_eq!(image_provider(None, &Value::Null, ""), "auto");
    }

    #[test]
    fn gemini_returns_the_finished_image_with_its_real_extension() {
        let response = json!({"candidates":[{"content":{"parts":[
            {"thought":true,"inlineData":{"data":"aWdub3Jl"}},
            {"text":"done"},
            {"inlineData":{"mimeType":"image/jpeg","data":"/9j/2Q=="}}
        ]}}]});
        let (bytes, name) = image_bytes(&response, true).unwrap();
        assert_eq!(bytes, [0xff, 0xd8, 0xff, 0xd9]);
        assert_eq!(name, "image.jpg");
        assert!(image_bytes(&json!({"candidates":[]}), true).is_err());
        assert!(validate_gemini(&json!({"base_url":"https://example.com","models":{"image":"gemini"}})).is_err());
    }

    #[test]
    fn zero_image_quota_is_distinct_from_temporary_rate_limiting() {
        let zero = br#"{"error":{"message":"Quota exceeded for a model, limit: 0, model: gemini"}}"#;
        assert!(gemini_quota_error(zero).contains("zero quota"));
        assert!(!gemini_quota_error(b"Too many requests").contains("zero quota"));
    }

    #[test]
    fn invalid_voice_references_are_rejected() {
        assert!(wav(b"not a wave").is_err());
        let mut bytes=b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\0\0\0\0".to_vec();
        assert!(wav(&bytes).is_err());
        bytes.extend_from_slice(&[0; 4]);
        assert!(wav(&bytes).is_err());
    }

    fn test_provider(provider: &str, url: &str, model: &str, protocol: &str, db: &Database) -> ui_settings::Provider {
        ui_settings::Provider {
            url: url.into(),
            key: String::new(),
            model: model.into(),
            protocol: protocol.into(),
            source: (protocol != "codex_app_server").then(|| crate::ui_credentials::ModelSource {
                db: db.clone(),
                id: model.into(),
                provider: provider.into(),
                model: model.into(),
                protocol: protocol.into(),
                url: url.into(),
                destination: "example.test".into(),
            }),
            context_window: None,
            reasoning_effort: None,
            supported_reasoning_efforts: Vec::new(),
        }
    }

    #[test]
    fn auto_routing_matches_active_provider_and_falls_back_to_gemini_then_any_ready() {
        let dir = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("chats.sqlite")).unwrap();
        crate::ui_credentials::use_disposable_key(&conn).unwrap();
        // Configure both Gemini and OpenAI keys via standard provider settings.
        ui_settings::save_secret(&conn, "gemini", "gem-key-1").unwrap();
        ui_settings::save_secret(&conn, "openai", "oai-key-1").unwrap();
        let db = crate::agent_host::DatabaseState::open(conn).unwrap();

        let codex_home = dir.path().join("mapleveda-codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        let codex_url: String = reqwest::Url::from_file_path(&codex_home).unwrap().into();

        let codex_active = test_provider("openai-codex-app", &codex_url, "gpt-6.1-terra", "codex_app_server", &db);
        let gemini_active = test_provider("gemini", "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions", "gemini-neon", "openai_compat", &db);
        let openai_active = test_provider("openai", "https://api.openai.com/v1/responses", "gpt-6.1-terra", "openai_responses", &db);
        let anthropic_active = test_provider("anthropic", "https://api.anthropic.com/v1/messages", "claude-opus-5", "anthropic_compat", &db);

        // 1. Codex thread -> Codex Image using that exact Codex connection home.
        let cfg = resolve_image_config(&db, "auto", Some(&codex_active)).unwrap();
        assert_eq!(cfg["id"], CODEX_IMAGES);
        assert_eq!(cfg["protocol"], "codex_image");
        assert_eq!(cfg["codex_home"], codex_home.to_string_lossy().as_ref());
        assert_eq!(cfg["models"]["image"], "gpt-6.1-terra");
        assert!(ImageEditProvider::resolve_for(&db, "auto", Some(&codex_active)).is_ok());

        // 2. Gemini thread -> Gemini Nano Banana 3.0 (works for both generation and reference edits).
        let cfg = resolve_image_config(&db, "auto", Some(&gemini_active)).unwrap();
        assert_eq!(cfg["id"], GEMINI_IMAGES);
        assert_eq!(cfg["models"]["image"], "gemini-nano-banana-3");
        assert_eq!(cfg["api_key"], "gem-key-1");
        assert!(ImageEditProvider::resolve_for(&db, "auto", Some(&gemini_active)).is_ok());

        // 3. OpenAI thread -> OpenAI Image.
        let cfg = resolve_image_config(&db, "auto", Some(&openai_active)).unwrap();
        assert_eq!(cfg["id"], OPENAI_IMAGES);
        assert_eq!(cfg["models"]["image"], "gpt-image-2.5-flare");
        assert_eq!(cfg["api_key"], "oai-key-1");
        assert!(ImageEditProvider::resolve_for(&db, "auto", Some(&openai_active)).is_ok());

        // 4. Anything else (Anthropic / Z.AI / Command Code) -> Gemini first when configured.
        let cfg = resolve_image_config(&db, "auto", Some(&anthropic_active)).unwrap();
        assert_eq!(cfg["id"], GEMINI_IMAGES);
        assert_eq!(cfg["models"]["image"], "gemini-nano-banana-3");

        // 5. Catalog exposes BOTH Gemini and OpenAI simultaneously with all supported models.
        let cat = catalog(&db).unwrap();
        let img_providers = cat["providers"]["image"].as_array().unwrap();
        assert!(img_providers.iter().any(|p| p["id"] == GEMINI_IMAGES && p["models"].as_array().unwrap().len() == GEMINI_IMAGE_MODELS.len()));
        assert!(img_providers.iter().any(|p| p["id"] == OPENAI_IMAGES && p["models"].as_array().unwrap().len() == OPENAI_IMAGE_MODELS.len()));

        // 6. When Gemini key is deleted, Anthropic thread falls back cleanly to OpenAI Image.
        {
            let conn = db.lock().unwrap();
            crate::ui_credentials::delete(&conn, "gemini").unwrap();
        }
        let cfg = resolve_image_config(&db, "auto", Some(&anthropic_active)).unwrap();
        assert_eq!(cfg["id"], OPENAI_IMAGES);
    }

    #[test]
    fn image_generation_setting_supports_all_provider_models_and_validates_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("chats.sqlite")).unwrap();
        store::initialize(&conn).unwrap();
        crate::ui_credentials::use_disposable_key(&conn).unwrap();
        ui_settings::save_secret(&conn, "gemini", "gem-key").unwrap();
        ui_settings::save_secret(&conn, "openai", "oai-key").unwrap();

        // Save per-provider models while staying in Auto mode.
        let status = save_image_generation_setting(&conn, &json!({
            "provider": "auto",
            "models": {
                "gemini": "gemini-3-pro-image",
                "openai-images": "gpt-image-2.6-sunburst"
            }
        })).unwrap();
        assert_eq!(status["selected"], "auto");
        assert_eq!(status["models"]["gemini"], "gemini-3-pro-image");
        assert_eq!(status["models"]["openai-images"], "gpt-image-2.6-sunburst");

        // Switch explicit provider to OpenAI Image with GPT Image 2.6 Flare.
        let status = save_image_generation_setting(&conn, &json!({
            "provider": "openai-images",
            "model": "gpt-image-2.6-flare"
        })).unwrap();
        assert_eq!(status["selected"], "openai-images");
        assert_eq!(status["models"]["openai-images"], "gpt-image-2.6-flare");
        assert_eq!(configured_image_default(&conn), "openai-images");

        // Reject invalid provider or invalid model.
        assert_eq!(save_image_generation_setting(&conn, &json!({"provider": "unknown"})).unwrap_err().0, 400);
        assert_eq!(save_image_generation_setting(&conn, &json!({"provider": "gemini", "model": "dall-e-2"})).unwrap_err().0, 400);

        // Explicit model IDs resolve directly through resolve_image_config.
        let db = crate::agent_host::DatabaseState::open(conn).unwrap();
        for model in ["gemini-nano-banana-3", "gemini-3.1-flash-image", "gemini-3-pro-image"] {
            let cfg = resolve_image_config(&db, model, None).unwrap();
            assert_eq!(cfg["id"], GEMINI_IMAGES);
            assert_eq!(cfg["models"]["image"], model);
        }
        for model in ["gpt-image-2.6-sunburst", "gpt-image-2.6-flare", "gpt-image-2.5-sunburst", "gpt-image-2.5-flare", "gpt-image-1"] {
            let cfg = resolve_image_config(&db, model, None).unwrap();
            assert_eq!(cfg["id"], OPENAI_IMAGES);
            assert_eq!(cfg["models"]["image"], model);
        }
    }
}

fn turn_artifact_paths(db: &rusqlite::Connection, chat: &str, turn: &str) -> rusqlite::Result<Vec<String>> {
    let mut query = db.prepare("SELECT path FROM ui_turn_artifacts WHERE chat_id=? AND turn_id=? ORDER BY path")?;
    let rows = query.query_map(params![chat, turn], |r| r.get::<_, String>(0))?;
    rows.collect()
}

pub(crate) fn turn_artifacts(db: &rusqlite::Connection, chat: &str, turn: &str) -> rusqlite::Result<Value> {
    Ok(json!(turn_artifact_paths(db, chat, turn)?))
}

pub(crate) fn curated_chat_artifacts(db: &rusqlite::Connection, chat: &str, turn: &str) -> rusqlite::Result<Value> {
    turn_artifacts(db, chat, turn)
}

pub(crate) fn turn_artifact_hashes(
    db: &rusqlite::Connection,
    chat: &str,
    turn: &str,
) -> rusqlite::Result<Value> {
    let mut query = db.prepare_cached(
        "SELECT path,sha256 FROM ui_turn_artifacts WHERE chat_id=? AND turn_id=?
         AND length(sha256)=64 AND sha256 NOT GLOB '*[^a-f0-9]*'
         AND (path LIKE 'workspace/outputs/%' OR path LIKE 'artifacts/%')",
    )?;
    let hashes = query
        .query_map(params![chat, turn], |row| Ok((row.get(0)?, Value::String(row.get(1)?))))?
        .collect::<rusqlite::Result<serde_json::Map<String, Value>>>()?;
    Ok(Value::Object(hashes))
}

fn seed_key(db:&rusqlite::Connection,id:&str,key:&str)->rusqlite::Result<()>{let name=format!("media:{id}");if !crate::ui_credentials::managed(db,&name).map_err(|(_,e)|rusqlite::Error::InvalidParameterName(e))?{ui_settings::save_secret(db,&name,key).map_err(|(_,e)|rusqlite::Error::InvalidParameterName(e))?;}Ok(())}
#[cfg(test)]mod credential_tests {use super::*;#[test]fn startup_and_dispatch_cannot_resurrect_revoked_media_keys(){let db=rusqlite::Connection::open_in_memory().unwrap();store::initialize(&db).unwrap();crate::ui_credentials::initialize(&db).unwrap();seed_key(&db,"fixture","old-environment-key").unwrap();crate::ui_credentials::delete(&db,"media:fixture").unwrap();seed_key(&db,"fixture","old-environment-key").unwrap();assert!(ui_settings::secret(&db,"media:fixture").unwrap().is_empty());store::put(&db,KIND,"fixture",json!({"id":"fixture","enabled":true,"models":{"tts":"fixture"},"base_url":"https://example.test"})).unwrap();let db=crate::agent_host::DatabaseState::open(db).unwrap();assert_eq!(config(&db,"fixture","tts").unwrap_err().0,403);}

#[test]
fn registered_artifacts_are_exposed_without_filename_filtering_and_scoped_to_the_turn() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    initialize(&db).unwrap();
    let paths = ["workspace/outputs/package.json", "workspace/outputs/src/main.ts", "workspace/outputs/tsconfig.json"];
    for path in paths {
        db.execute("INSERT INTO ui_turn_artifacts(chat_id,turn_id,path) VALUES ('chat','turn',?)", [path]).unwrap();
    }
    db.execute("INSERT INTO ui_turn_artifacts(chat_id,turn_id,path) VALUES ('other-chat','turn','secret'),('chat','other-turn','old')", []).unwrap();
    assert_eq!(turn_artifacts(&db, "chat", "turn").unwrap(), json!(paths));
    assert_eq!(curated_chat_artifacts(&db, "chat", "turn").unwrap(), json!(paths));
}

}
