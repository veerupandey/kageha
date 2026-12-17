//! Native OAuth 2 authorization-code/PKCE and integration credentials.
use crate::{
    native_io, server, ui_settings,
    ui_store::{self as store, db_error, ApiResult},
    webui::{self, Database},
};
pub(crate) use kageha_auth::oauth::encode;
use kageha_auth::oauth::{self, gmail_is_attachment, granted_scope, nonce};
use kageha_core::contracts::credentials::CredentialState;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io,
    sync::atomic::AtomicBool,
    time::Duration,
};
use crate::http::{Header, Method, Request, Response};
pub(crate) mod account_search;
pub(crate) mod drive_content;
pub(crate) use kageha_auth::gmail_body;
mod google_read_access;
fn prefix(id: &str) -> String {
    format!("KAGEHA_OAUTH_{}", id.to_ascii_uppercase().replace('-', "_"))
}
const MULTI_ACCOUNT_SERVICES: [&str; 4] = ["gmail", "google-calendar", "google-drive", "github"];
const CALENDAR_API_DISABLED: &str = "Google Calendar API is disabled for this OAuth project.";
const GOOGLE_CALLBACK_RECEIPT: &str = "google-oauth-callback-receipt";

fn service(id: &str) -> &str {
    if let Some((provider, key)) = id.rsplit_once('-') {
        if multi_account(provider) && key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return provider;
        }
    }
    id
}

pub(crate) fn multi_account(provider: &str) -> bool {
    MULTI_ACCOUNT_SERVICES.contains(&provider)
}

fn service_name(provider: &str) -> &str {
    match provider {
        "gmail" => "Gmail",
        "google-calendar" => "Google Calendar",
        "google-drive" => "Google Drive",
        "github" => "GitHub",
        _ => provider,
    }
}

pub(crate) fn gmail_account(args: &Value) -> ApiResult<&str> {
    account_for("gmail", args)
}

pub(crate) fn account_for<'a>(provider: &'a str, args: &'a Value) -> ApiResult<&'a str> {
    if service(provider) != provider {
        return Err((400, "Name the integration separately from the account ID.".into()));
    }
    match args.get("account") {
        None => Ok(provider),
        Some(value) => value.as_str().filter(|id| multi_account(provider) && service(id) == provider)
            .ok_or_else(|| (400, format!("Use an account ID returned by {} status.", service_name(provider)))),
    }
}

pub(crate) fn account_ids(db: &rusqlite::Connection, provider: &str) -> ApiResult<Vec<String>> {
    let mut accounts = vec![provider.to_owned()];
    if !multi_account(provider) { return Ok(accounts); }
    let mut query = db.prepare("SELECT DISTINCT id FROM ui_documents
        WHERE kind IN ('integration','oauth-pending') AND id GLOB ? ORDER BY id")
        .map_err(db_error)?;
    let ids = query.query_map([format!("{provider}-*")], |row| row.get::<_, String>(0)).map_err(db_error)?;
    for id in ids {
        let id = id.map_err(db_error)?;
        if service(&id) == provider { accounts.push(id); }
    }
    Ok(accounts)
}

fn stored_account(db: &rusqlite::Connection, id: &str) -> ApiResult<bool> {
    Ok(store::get(db, "integration", id).map_err(db_error)?.is_some()
        || store::get(db, "oauth-pending", id).map_err(db_error)?.is_some())
}

fn endpoints(id: &str) -> Value {
    let id = service(id);
    let defaults = match id {
        "gmail" => (
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://oauth2.googleapis.com/token",
            "https://gmail.googleapis.com/gmail/v1/users/me/profile",
            "https://gmail.googleapis.com/gmail/v1/users/me",
            "https://www.googleapis.com/auth/gmail.readonly",
        ),
        "google-calendar" => (
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://oauth2.googleapis.com/token",
            "https://www.googleapis.com/oauth2/v3/userinfo",
            "https://www.googleapis.com/calendar/v3",
            "openid email https://www.googleapis.com/auth/calendar.readonly",
        ),
        "google-drive" => (
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://oauth2.googleapis.com/token",
            "https://www.googleapis.com/oauth2/v3/userinfo",
            "https://www.googleapis.com/drive/v3",
            "openid email https://www.googleapis.com/auth/drive.metadata.readonly",
        ),
        "github" => (
            "https://github.com/login/oauth/authorize",
            "https://github.com/login/oauth/access_token",
            "https://api.github.com/user",
            "https://api.github.com",
            "read:user repo",
        ),
        _ => ("", "", "", "", ""),
    };
    let p = prefix(id);
    let env = |key: &str, fallback: &str| {
        std::env::var(format!("{p}_{key}")).unwrap_or_else(|_| fallback.into())
    };
    json!({"authorization":env("AUTHORIZE_URL",defaults.0),"token":env("TOKEN_URL",defaults.1),"profile":env("PROFILE_URL",defaults.2),"api":env("API_URL",defaults.3),"scope":env("SCOPES",defaults.4),"model_base_url":env("MODEL_BASE_URL",""),"device":env("DEVICE_URL",if id=="github"{"https://github.com/login/device/code"}else{""})})
}
fn individual_configuration(connection: &rusqlite::Connection, id: &str) -> ApiResult<Value> {
    let row = store::get(connection, "oauth-config", id)
        .map_err(db_error)?
        .unwrap_or(json!({}));
    let p = prefix(id);
    let env = |key: &str| std::env::var(format!("{p}_{key}")).unwrap_or_default();
    let client = row["client_id"].as_str().unwrap_or("");
    let client = if client.is_empty() {
        env("CLIENT_ID")
    } else {
        client.into()
    };
    let redirect = row["redirect_uri"].as_str().unwrap_or("");
    let redirect = if redirect.is_empty() {
        env("REDIRECT_URI")
    } else {
        redirect.into()
    };
    Ok(json!({"client_id":client,"redirect_uri":redirect,"revision":row["revision"]}))
}
const GMAIL_READ_SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";
const CALENDAR_READ_SCOPE: &str = "https://www.googleapis.com/auth/calendar.readonly";
const CALENDAR_STATE_PREFIX: &str = "calendar.";
const DRIVE_READ_SCOPE: &str = "https://www.googleapis.com/auth/drive.metadata.readonly";
const DRIVE_CONTENT_SCOPE: &str = "https://www.googleapis.com/auth/drive.readonly";
const DRIVE_STATE_PREFIX: &str = "drive.";

fn configuration(db: &Database, id: &str) -> ApiResult<Value> {
    configuration_on(&*db.lock().map_err(db_error)?, id)
}

fn configuration_on(db: &rusqlite::Connection, id: &str) -> ApiResult<Value> {
    let mut config = configuration_metadata(db, id)?;
    let owner = if config["source"] == "shared_google_client" { "gmail" } else { service(id) };
    let secret = client_credential(db, owner, || {
        std::env::var(format!("{}_CLIENT_SECRET", prefix(owner))).unwrap_or_default()
    })?;
    config["client_secret"] = json!(secret);
    Ok(config)
}

fn configuration_metadata(db: &rusqlite::Connection, id: &str) -> ApiResult<Value> {
    let id = service(id);
    let own = individual_configuration(db, id)?;
    if matches!(id, "google-calendar" | "google-drive") && own["client_id"] == "" && own["redirect_uri"] == "" {
        let mut google = individual_configuration(db, "gmail")?;
        if public_config(&google)["configured"] == true
            && google["redirect_uri"].as_str().is_some_and(|uri| uri.ends_with("/api/integrations/gmail/callback"))
        {
            google["source"] = json!("shared_google_client");
            return Ok(google);
        }
    }
    Ok(own)
}

fn requested_scope_check(id: &str, send_requested: bool, drive_content_requested: bool, token: &Value) -> ApiResult<()> {
    if id == "gmail" && send_requested {
        if !granted_scope(token, crate::gmail_send::SCOPE) {
            return Err((403, "Google did not grant Gmail sending permission. Your existing Gmail connection was kept.".into()));
        }
        if !granted_scope(token, GMAIL_READ_SCOPE) {
            return Err((403, "Google did not include your existing Gmail read access. Choose the Gmail account already connected in Kageha.".into()));
        }
        if token["refresh_token"].as_str().is_none_or(str::is_empty) {
            return Err((403, "Google did not return an offline grant for Gmail sending. Your existing Gmail connection was kept.".into()));
        }
    }
    if id == "google-calendar" && !granted_scope(token, CALENDAR_READ_SCOPE) {
        return Err((403, "Google did not grant permission to read calendars and events.".into()));
    }
    if id == "google-drive" {
        if drive_content_requested {
            if !granted_scope(token, DRIVE_CONTENT_SCOPE) || token["refresh_token"].as_str().is_none_or(str::is_empty) {
                return Err((403, "Google did not grant offline permission to read Drive file contents. Your existing connection was kept.".into()));
            }
        } else if !granted_scope(token, DRIVE_READ_SCOPE) {
            return Err((403, "Google did not grant permission to read Drive file metadata.".into()));
        }
    }
    Ok(())
}

fn public_config(config: &Value) -> Value {
    json!({"client_id":config["client_id"],"redirect_uri":config["redirect_uri"],"secret_configured":config["client_secret"].as_str().is_some_and(|v|!v.is_empty()),"configured":config["client_id"].as_str().is_some_and(|v|!v.is_empty())&&config["redirect_uri"].as_str().is_some_and(|v|!v.is_empty()),"source":config["source"].as_str().unwrap_or("native"),"revision":config["revision"].as_u64().unwrap_or(0)})
}
fn effective_agents(info: &mut Value) {
    let mut agents = info["agents"].as_array().cloned().unwrap_or_default();
    if !agents.iter().any(|id| id == "main") {
        agents.push(json!("main"));
    }
    info["agents"] = json!(agents);
}
fn row(connection: &rusqlite::Connection, id: &str) -> ApiResult<Value> {
    let mut info = store::get(connection, "integration", id)
        .map_err(db_error)?
        .unwrap_or(json!({"id":id,"agents":[],"write_agents":[],"repositories":[]}));
    effective_agents(&mut info);
    Ok(info)
}
fn status(db: &Database, id: &str) -> ApiResult<Value> {
    let connection = db.lock().map_err(db_error)?;
    let mut value = row(&connection, id)?;
    let cfg = configuration_metadata(&connection, id)?;
    let credential = crate::ui_credentials::oauth_status(&connection, id)?;
    let scope = credential.authority.as_deref();
    value["connected"] = json!(credential.ready && (id.starts_with("provider-")
        || scope.is_some_and(|authority| value["authorization_id"].as_str() == Some(authority))));
    if value["connected"] == true && google_read_access::supports(id) {
        if let Some(access) = google_read_access::cached(&connection, id, scope.unwrap_or_default())? {
            value["read_access"] = access;
        }
    }
    let metadata = credential.metadata;
    let credential_revision = metadata.as_ref().map_or(0, |meta| meta.revision);
    value["credential_revision"] = json!(credential_revision);
    let account = crate::ui_credentials::account_metadata(&connection, id)?;
    let reconnect = metadata.as_ref().is_some_and(|meta| meta.state == CredentialState::RefreshUncertain)
        || (google_read_access::supports(id) && scope.is_none() && account["account_id"].is_string());
    value["needs_reconnect"] = json!(reconnect);
    value["needs_verification"] = json!((scope.is_some() || reconnect) && value["connected"] != true);
    if let Some(meta) = metadata {
        value["refreshable"] = json!(meta.refreshable);
        value["expires_at"] = json!(meta.expires_at_ms.map(|ms| ms as f64 / 1000.0));
    }
    for key in ["account_id", "login", "email", "name"] {
        value[key] = account[key].clone();
    }
    value["configured"] = public_config(&cfg)["configured"].clone();
    value["browser_auth_available"] =
        json!(service(id) == "github" && cfg["client_id"].as_str().is_some_and(|v| !v.is_empty()));
    value["send_enabled"] = json!(service(id) == "gmail"
        && scope.is_some_and(|authority| crate::gmail_send::permitted_with_authority(&value, authority, None)));
    if service(id) == "google-drive" {
        value["content_access"] = json!(value["connected"] == true && drive_content::matches_authority(&value, scope));
    }
    value["read_only"] = json!(value["send_enabled"] != true);
    value["runtime_available"] = json!(true);
    value["redirect_uri"] = cfg["redirect_uri"].clone();
    let pending = store::get(&connection, "oauth-pending", id).map_err(db_error)?
        .filter(|row| row["expires"].as_f64().is_some_and(|expires| expires > store::now()))
        .unwrap_or_else(|| json!({}));
    value["authorization_error"] = pending["authorization_error"].clone();
    value["setup_source"] = public_config(&cfg)["source"].clone();
    let _ = credential_revision;
    value["pending"] = json!(
        pending["expires"].is_number()
            && if verifies_connected_account(id) { pending["authorization_error"].is_null() } else { pending["claimed"] != true }
    );
    if service(id) == "github" {
        value["device_pending"] = json!(value["pending"] == true && pending["kind"] == "device");
    }
    if supports_browser_sign_in(id) && value["pending"] == true {
        value["sign_in_attempt"] = pending["generation"].clone();
        value["sign_in_can_resume"] = json!(pending["claimed"] != true);
    }
    Ok(value)
}
// Provider error descriptions are untrusted and may echo credentials. Keep only
// recognized protocol categories and fixed guidance; never include the raw body.
fn oauth_error_category(body: &[u8]) -> Option<&'static str> {
    if body.len() > 16 * 1024 {
        return None;
    }
    serde_json::from_slice::<Value>(body).ok().and_then(|value| {
        match value["error"].as_str() {
            Some("invalid_grant") => Some("invalid_grant"),
            Some("invalid_client") => Some("invalid_client"),
            Some("unauthorized_client") => Some("unauthorized_client"),
            Some("invalid_scope") => Some("invalid_scope"),
            Some("invalid_request") => Some("invalid_request"),
            Some("unsupported_grant_type") => Some("unsupported_grant_type"),
            Some("access_denied") => Some("access_denied"),
            Some("temporarily_unavailable") => Some("temporarily_unavailable"),
            Some("server_error") => Some("server_error"),
            _ => None,
        }
    })
}

fn is_transient_oauth_http(status: u16, body: &[u8]) -> bool {
    matches!(status, 408 | 429 | 500..=599)
        || matches!(
            oauth_error_category(body),
            Some("temporarily_unavailable" | "server_error")
        )
}

fn oauth_exchange_error(status: u16, body: &[u8], refreshing: bool) -> String {
    let category = oauth_error_category(body);
    let guidance = match category {
        Some("invalid_grant") if refreshing => "The provider rejected the refresh credential. Reconnect this integration; repeating the refresh will not repair it.",
        Some("invalid_grant") => "The authorization grant was rejected. Start a new authorization flow.",
        Some("invalid_client" | "unauthorized_client") => "Check this integration's client configuration before authorizing again.",
        Some("invalid_scope") => "Check the configured OAuth scopes.",
        Some("invalid_request" | "unsupported_grant_type") => "Check the OAuth request and provider configuration.",
        Some("access_denied") => "The provider denied authorization. Review account access before reconnecting.",
        Some("temporarily_unavailable" | "server_error") => "The provider is temporarily unavailable. Try again later.",
        _ => "",
    };
    match category {
        Some(category) => format!("OAuth exchange failed (HTTP {status}; provider_error={category}). {guidance}"),
        None => format!("OAuth exchange failed (HTTP {status})"),
    }
}

struct OAuthFormError {
    api: (u16, String),
    transient: bool,
}

fn form(url: &str, fields: &Value) -> ApiResult<Value> {
    form_with_auth_classified(url, fields, None).map_err(|error| error.api)
}

fn token_form(id: &str, fields: Value) -> ApiResult<Value> {
    token_form_classified(id, fields).map_err(|error| error.api)
}

fn token_form_classified(id: &str, fields: Value) -> Result<Value, OAuthFormError> {
    form_with_auth_classified(endpoints(id)["token"].as_str().unwrap_or(""), &fields, None)
}

fn form_with_auth_classified(url: &str, fields: &Value, auth: Option<String>) -> Result<Value, OAuthFormError> {
    let pairs = oauth::form_pairs(fields).ok_or_else(|| OAuthFormError {
        api: (400, "Invalid OAuth form".into()), transient: false,
    })?.map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>().join("&");
    if !url.starts_with("https://") {
        return Err(OAuthFormError {
            api: (400, "OAuth token endpoints require HTTPS".into()),
            transient: false,
        });
    }
    let mut headers = oauth::form_headers();
    if let Some(auth) = auth { headers.push(("Authorization".into(), auth)); }
    let result = oauth::exchange_form(url, &headers, pairs.into_bytes(), Duration::from_secs(20))
    .map_err(|_| OAuthFormError {
        api: (503, "OAuth endpoint could not be reached".into()),
        transient: true,
    })?;
    if !(200..300).contains(&result.status) {
        let transient = is_transient_oauth_http(result.status, &result.bytes);
        return Err(OAuthFormError {
            api: (
                if transient { 503 } else { 502 },
                oauth_exchange_error(result.status, &result.bytes, fields["grant_type"] == "refresh_token"),
            ),
            transient,
        });
    }
    serde_json::from_slice(&result.bytes).map_err(|_| OAuthFormError {
        api: (502, "OAuth response invalid".into()),
        transient: true,
    })
}
fn generation(connection:&rusqlite::Connection,id:&str)->ApiResult<u64>{crate::ui_credentials::oauth_generation(connection,id)}
fn bump(connection:&rusqlite::Connection,id:&str)->ApiResult<u64>{crate::ui_credentials::oauth_bump(connection,id)}
fn project_grant(connection:&rusqlite::Connection,id:&str,metadata:&kageha_core::contracts::credentials::CredentialMetadata)->ApiResult<()> {
    let mut info=store::get(connection,"integration",id).map_err(db_error)?.unwrap_or(json!({"id":id,"agents":[],"repositories":[],"write_agents":[]}));
    info["refreshable"]=json!(metadata.refreshable);info["expires_at"]=metadata.expires_at_ms.map(|v|json!(v as f64/1000.0)).unwrap_or(Value::Null);
    store::put(connection,"integration",id,info).map_err(db_error)?;Ok(())
}
fn store_token(db: &Database, id: &str, token: Value, fresh: bool, expected: u64) -> ApiResult<u64> {
    let token = crate::ui_credentials::SecretJson::new(token);
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    let revision = write_token(&tx, id, &token, fresh, expected)?;
    tx.commit().map_err(db_error)?;
    Ok(revision)
}

fn write_token(connection: &rusqlite::Connection, id: &str, token: &Value, fresh: bool, expected: u64) -> ApiResult<u64> {
    store::text(token, "access_token", 16384)?;
    let metadata = crate::ui_credentials::oauth_store(connection, id, token, fresh, expected)?;
    project_grant(connection, id, &metadata)?;
    if fresh && service(id) == "gmail" {
        let mut info = store::get(connection, "integration", id).map_err(db_error)?.unwrap_or_default();
        info["send_authority"] = if granted_scope(token, crate::gmail_send::SCOPE) {
            json!(crate::ui_credentials::oauth_authority(connection, id)?)
        } else {
            Value::Null
        };
        store::put(connection, "integration", id, info).map_err(db_error)?;
    }
    Ok(metadata.revision)
}
pub(crate) fn valid_google_authorization_id(id: &str) -> bool {
    (1..=512).contains(&id.len()) && id.bytes().all(|byte|
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-'))
}

const GOOGLE_AUTHORIZATION_CHANGED: &str = "The verified Google authorization changed before this read finished.";

pub(crate) fn google_authorization_changed(error: &(u16, String)) -> bool {
    error.0 == 403 && error.1 == GOOGLE_AUTHORIZATION_CHANGED
}

pub(crate) fn require_google_authorization(connection: &rusqlite::Connection, id: &str, expected: Option<&str>) -> ApiResult<()> {
    let Some(expected) = expected else { return Ok(()); };
    if !google_read_access::supports(id) || !valid_google_authorization_id(expected)
        || !store::get(connection,"integration",id).map_err(db_error)?.is_some_and(|grant| grant["authorization_id"] == expected)
        || crate::ui_credentials::oauth_authority(connection,id)?.as_deref() != Some(expected) {
        return Err((403, GOOGLE_AUTHORIZATION_CHANGED.into()));
    }
    Ok(())
}

pub(crate) fn verify_google_authorization(db: &Database,id: &str, expected: Option<&str>) -> ApiResult<()> {
    if expected.is_none() { return Ok(()); }
    require_google_authorization(&*db.lock().map_err(db_error)?,id,expected)
}

pub(crate) fn bearer(db:&Database,id:&str)->ApiResult<String> {
    bearer_with_authorization(db,id,None)
}

pub(crate) fn gmail_send_endpoint() -> String {
    format!("{}/messages/send", endpoints("gmail")["api"].as_str().unwrap().trim_end_matches('/'))
}

pub(crate) fn gmail_channel_get(
    db: &Database, account: &str, authority: &str, path: &str, query: &[(&str, &str)],
) -> ApiResult<Value> {
    let token = zeroize::Zeroizing::new(bearer_with_authorization(db, account, Some(authority))?);
    let settings = endpoints("gmail");
    let base = settings["api"].as_str().unwrap().trim_end_matches('/');
    let mut url = reqwest::Url::parse(&format!("{base}/{path}")).map_err(db_error)?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    let response = crate::native_io::http(url.as_str(), "GET",
        &[("Authorization".into(), format!("Bearer {}", &*token))], Vec::new(),
        &AtomicBool::new(false), std::time::Duration::from_secs(10), 24 * 1024 * 1024)
        .map_err(|_| (503, "Gmail is temporarily unavailable.".into()))?;
    verify_google_authorization(db, account, Some(authority))?;
    match response.status {
        200 => serde_json::from_slice(&response.bytes).map_err(|_| (502, "Invalid Gmail response.".into())),
        401 | 403 => Err((403, "Reconnect Gmail to resume email commands.".into())),
        404 => Err((404, "Gmail message or history position is unavailable.".into())),
        _ => Err((503, "Gmail is temporarily unavailable.".into())),
    }
}

pub(crate) fn bearer_with_authorization(db: &Database,id: &str,expected: Option<&str>)->ApiResult<String> {
    static LOCKS:std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String,std::sync::Arc<std::sync::Mutex<()>>>>>=std::sync::OnceLock::new();
    let lock=LOCKS.get_or_init(Default::default).lock().map_err(db_error)?.entry(id.to_owned()).or_default().clone();let _guard=lock.lock().map_err(db_error)?;
    let config=configuration(db,id)?;
    let metadata={let connection=db.lock().map_err(db_error)?;require_google_authorization(&connection,id,expected)?;let meta=crate::ui_credentials::oauth_refresh_recover_prepared(&connection,id)?.ok_or((409,"Connect this integration first".into()))?;meta};
    if metadata.state!=kageha_core::contracts::credentials::CredentialState::Active {return Err((409,"This OAuth grant needs reconnection or explicit recovery".into()));}
    if oauth::refresh_due(&metadata, kageha_credentials::crypto::now_ms())&&metadata.refreshable {
        let refresh={let connection=db.lock().map_err(db_error)?;require_google_authorization(&connection,id,expected)?;crate::ui_credentials::oauth_refresh_begin(&connection,id)?};
        let reply=token_form_classified(id,oauth::refresh_form(config["client_id"].as_str().unwrap_or(""), config["client_secret"].as_str().unwrap_or(""), refresh.refresh_token()));
        let token=match reply {
            Ok(value)=>crate::ui_credentials::SecretJson::new(value),
            Err(error)=>{
                let connection=db.lock().map_err(db_error)?;
                if error.transient && google_read_access::supports(id) {
                    if let Ok(restored)=crate::ui_credentials::oauth_refresh_abort_transient(&connection,&refresh) {
                        let _=project_grant(&connection,id,&restored);
                    }
                } else {
                    let _=crate::ui_credentials::oauth_refresh_failed(&connection,&refresh);
                }
                return Err(error.api);
            }
        };
        let connection=db.lock().map_err(db_error)?;
        let metadata=match crate::ui_credentials::oauth_refresh_finish(&connection,&refresh,&token){Ok(value)=>value,Err(error)=>{let _=crate::ui_credentials::oauth_refresh_failed(&connection,&refresh);return Err(error);}};
        project_grant(&connection,id,&metadata)?;
        if service(id) == "google-drive" && token.get("scope").is_some() && !granted_scope(&token, DRIVE_CONTENT_SCOPE) {
            let mut info = store::get(&connection, "integration", id).map_err(db_error)?.unwrap_or_default();
            info["drive_content_authority"] = Value::Null;
            store::put(&connection, "integration", id, info).map_err(db_error)?;
        }
        require_google_authorization(&connection,id,expected)?;
        return crate::ui_credentials::oauth_access_with_revision(&connection, id).map(|(_, token)| token);
    }
    let connection = db.lock().map_err(db_error)?;
    require_google_authorization(&connection, id, expected)?;
    crate::ui_credentials::oauth_access_with_revision(&connection, id).map(|(_, token)| token)
}
fn check(db: &Database, id: &str) -> ApiResult<Value> {
    let refresh_token=kageha_credentials::SecretBytes::new(bearer(db,id)?.into_bytes());drop(refresh_token);
    let (expected_generation,token)={let c=db.lock().map_err(db_error)?;crate::ui_credentials::oauth_access_with_revision(&c,id)?};
    let profile = oauth_profile(id, &token)?;
    record_profile(db, id, expected_generation, &profile)
}

fn gmail_identity_endpoint() -> Option<String> {
    if let Some(url) = std::env::var_os("KAGEHA_GMAIL_IDENTITY_URL") {
        return url.into_string().ok().filter(|url| native_io::valid_url(url).is_ok());
    }
    // A fixture or alternate provider must opt in to its own trusted identity endpoint.
    let customized = ["AUTHORIZE_URL", "TOKEN_URL", "PROFILE_URL", "API_URL"].iter()
        .any(|suffix| std::env::var_os(format!("{}_{suffix}", prefix("gmail"))).is_some());
    (!customized).then(|| "https://openidconnect.googleapis.com/v1/userinfo".into())
}

fn gmail_identity(token: &str) -> Option<String> {
    let endpoint = gmail_identity_endpoint()?;
    let response = native_io::http(&endpoint, "GET", &[
        ("Authorization".into(), format!("Bearer {token}")),
        ("Accept".into(), "application/json".into()),
    ], vec![], &AtomicBool::new(false), Duration::from_secs(5), 32 * 1024).ok()?;
    if !(200..300).contains(&response.status) { return None; }
    let profile: Value = serde_json::from_slice(&response.bytes).ok()?;
    google_subject(&profile["sub"]).map(str::to_owned)
}

fn google_subject(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| !id.is_empty() && id.len() <= 255
        && id.bytes().all(|byte| byte.is_ascii_graphic() && byte != b'@'))
}

fn historical_google_profile(connection: &rusqlite::Connection, account: &str, authority: &str)
    -> ApiResult<Option<crate::ui_credentials::SecretJson>>
{
    let reference = connection.query_row(
        "SELECT json_extract(body,'$.account_ref') FROM ui_document_history
         WHERE kind='integration' AND id=?1 AND json_extract(body,'$.authorization_id')=?2
           AND json_type(body,'$.account_ref')='text' ORDER BY revision DESC LIMIT 1",
        [account, authority], |row| row.get::<_, String>(0),
    ).optional().map_err(db_error)?;
    let Some(reference) = reference.filter(|name| name.starts_with(&format!("oauth:{account}:account:"))) else {
        return Ok(None);
    };
    let encoded = crate::ui_credentials::secret(connection, &reference)?;
    if encoded.is_empty() { return Ok(None); }
    crate::ui_credentials::SecretJson::parse(encoded.as_bytes()).map(Some)
}

pub(crate) fn same_gmail_identity(
    db: &rusqlite::Connection,
    account: &str,
    previous_authority: &str,
    verified: &Value,
) -> ApiResult<bool> {
    let Some(subject) = google_subject(&verified["google_subject"]) else {
        return Ok(false);
    };
    Ok(historical_google_profile(db, account, previous_authority)?
        .is_some_and(|profile| google_subject(&profile["google_subject"]) == Some(subject)))
}

fn oauth_profile(id: &str, token: &str) -> ApiResult<Value> {
    let endpoint = endpoints(id);
    let url = endpoint["profile"].as_str().unwrap_or("");
    let mut profile = native_io::json(
        url,
        "GET",
        &[
            ("Authorization".into(), format!("Bearer {token}")),
            ("Accept".into(), "application/json".into()),
            ("User-Agent".into(), "Kageha-Rust".into()),
        ],
        &json!({}),
        &AtomicBool::new(false),
    )
    .map_err(|_| (502, "Integration account check failed".into()))?;
    if service(id) == "github" {
        if let Some(id) = profile["id"].as_u64() { profile["id"] = json!(id.to_string()); }
    }
    if service(id) == "gmail" && store::text(&profile, "emailAddress", 254).is_ok() {
        if let Some(mailbox) = profile.as_object_mut() {
            // Only the separate Google identity endpoint can attest Gmail's subject.
            mailbox.insert("sub".into(), json!(gmail_identity(token)));
        }
    }
    Ok(profile)
}

fn record_profile(db: &Database, id: &str, expected_generation: u64, profile: &Value) -> ApiResult<Value> {
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    if generation(&tx,id)?!=expected_generation{return Err((409,"OAuth grant changed while checking its account".into()));}
    write_profile(&tx, id, profile)?;
    tx.commit().map_err(db_error)?;
    drop(connection);
    status(db, id)
}

fn profile_account(provider: &str, profile: &Value) -> ApiResult<Value> {
    let identity = if provider == "gmail" {
        store::text(profile, "emailAddress", 254)
            .map_err(|_| (502, "Google did not return a verified Gmail address.".into()))?
    } else {
        profile["id"].as_str()
            .or_else(|| profile["emailAddress"].as_str())
            .or_else(|| profile["sub"].as_str())
            .or_else(|| profile["login"].as_str())
            .unwrap_or("")
    };
    if identity.is_empty(){return Err((502,"Integration account identity is unavailable".into()));}
    let mut account = json!({"account_id":identity,"login":profile["login"],
        "email":profile.get("emailAddress").or_else(||profile.get("email")).cloned().unwrap_or(Value::Null),"name":profile["name"]});
    if matches!(provider, "gmail" | "google-calendar") {
        account["google_subject"] = json!(google_subject(&profile["sub"]));
    }
    Ok(account)
}

fn same_account(provider: &str, old: &Value, new: &Value) -> bool {
    if provider == "gmail" {
        if let Some((old, new)) = google_subject(&old["google_subject"]).zip(google_subject(&new["google_subject"])) {
            return old == new;
        }
        if let Some((old, new)) = old["email"].as_str().zip(new["email"].as_str()) {
            return old.eq_ignore_ascii_case(new);
        }
    }
    if old["account_id"] == new["account_id"] { return true; }
    // Older GitHub connections stored the login as the account ID.
    provider == "github" && old["account_id"] == old["login"]
        && old["login"].as_str().zip(new["login"].as_str()).is_some_and(|(old, new)| old.eq_ignore_ascii_case(new))
}

fn write_profile(db: &rusqlite::Connection, id: &str, profile: &Value) -> ApiResult<()> {
    let old_account = crate::ui_credentials::account_metadata(db, id)?;
    let provider = service(id);
    let mut account = profile_account(provider, profile)?;
    let mut info = store::get(db, "integration", id).map_err(db_error)?.unwrap_or(json!({"id":id}));
    let authority = crate::ui_credentials::oauth_authority(db, id)?;
    if provider == "gmail" && authority.as_deref().is_some_and(|id| info["authorization_id"] == id) {
        if let Some(old_subject) = google_subject(&old_account["google_subject"]) {
            if google_subject(&account["google_subject"]).is_some_and(|subject| subject != old_subject) {
                return Err((409, "The verified Gmail identity changed during the account check.".into()));
            }
            // An optional identity lookup may fail later. Preserve earlier proof for this grant only.
            account["google_subject"] = json!(old_subject);
        }
    }
    if old_account["account_id"].is_string() && !same_account(provider, &old_account, &account) {
        info["agents"] = json!([]);
        info["write_agents"] = json!([]);
        info["repositories"] = json!([]);
        info["label"] = Value::Null;
    }
    let revision=info["revision"].as_u64().unwrap_or(0)+1;let reference=crate::ui_credentials::save_account_metadata(db,id,&account,revision)?;for key in ["account_id","login","email","name"]{if let Some(v)=info.as_object_mut(){v.remove(key);}}info["account_ref"]=json!(reference);
    info["authorization_id"] = json!(authority);
    store::put(db, "integration", id, info).map_err(db_error)?;
    if let Some(authority) = authority.as_deref().filter(|_| provider == "gmail") {
        crate::ui_email::renew_gmail_binding(db, id, authority, &account)?;
    }
    Ok(())
}
fn start_pending(db: &rusqlite::Connection, id: &str, new_account: bool) -> ApiResult<u64> {
    if service(id) != id {
        if new_account {
            for account in account_ids(db, service(id))?.into_iter().skip(1) {
                let pending = store::get(db, "oauth-pending", &account).map_err(db_error)?;
                if pending.is_some_and(|row| row["expires"].as_f64().is_some_and(|expiry| expiry <= store::now())) {
                    bump(db, &account)?;
                    crate::ui_credentials::pending_delete(db, &account)?;
                }
            }
        } else if !stored_account(db, id)? {
            return Err((404, "Integration account not found".into()));
        }
    }
    bump(db, id)
}

fn start_authorization(db: &Database, id: &str, payload: &Value, new_account: bool) -> ApiResult<Value> {
    let config = configuration(db, id)?;
    if public_config(&config)["configured"] != true {
        return Err((
            409,
            "Configure the OAuth client and redirect URI first".into(),
        ));
    }
    let endpoints = endpoints(id);
    let auth = endpoints["authorization"].as_str().unwrap_or("");
    if !auth.starts_with("https://") {
        return Err((
            409,
            "Configure an HTTPS OAuth authorization endpoint on the server".into(),
        ));
    }
    let state = nonce().map_err(db_error)?;
    let state = if service(id) != id {
        format!("{id}.{state}")
    } else if matches!(id, "google-calendar" | "google-drive") && config["source"] == "shared_google_client" {
        let prefix = if id == "google-drive" { DRIVE_STATE_PREFIX } else { CALENDAR_STATE_PREFIX };
        format!("{prefix}{state}")
    } else {
        state
    };
    let verifier = nonce().map_err(db_error)?;
    let (authorization_url, attempt) = {
        let mut connection = db.lock().map_err(db_error)?;
        let tx = connection.transaction().map_err(db_error)?;
        let provider = service(id);
        let google = google_read_access::supports(id);
        let previous = if google && !new_account {
            store::get(&tx, "integration", id).map_err(db_error)?.unwrap_or_default()
        } else {
            Value::Null
        };
        let authority = previous["authorization_id"].as_str();
        // The saved grant only selects scopes for consent here. The callback
        // still verifies the Google account and the newly granted scopes.
        let request_send = provider == "gmail" && (payload["enable_send"] == true
            || authority.is_some_and(|id| crate::gmail_send::permitted_with_authority(&previous, id, None))
            || crate::ui_email::paired_sender(&tx, id)?);
        let request_drive_content = provider == "google-drive"
            && payload["enable_drive_content"].as_bool()
                .unwrap_or_else(|| drive_content::matches_authority(&previous, authority));
        let account = if google { crate::ui_credentials::account_metadata(&tx, id)? } else { Value::Null };
        let epoch = start_pending(&tx, id, new_account)?;
        let mut pending = json!({"state":state,"verifier":verifier,"generation":epoch,"expires":store::now()+600.0,"config":config,"claimed":false,"gmail_send_requested":request_send,"drive_content_requested":request_drive_content});
        let url = authorization_url(id, &endpoints, &pending, account["email"].as_str());
        if supports_browser_sign_in(id) {
            pending["authorization_url"] = json!(url);
        }
        crate::ui_credentials::pending_put(&tx, id, pending)?;
        tx.commit().map_err(db_error)?;
        (url, epoch)
    };
    let mut response = json!({"ok":true,"authorization_url":authorization_url});
    if supports_browser_sign_in(id) {
        response["sign_in_attempt"] = json!(attempt);
    }
    Ok(response)
}

fn authorization_url(id: &str, endpoints: &Value, pending: &Value, email: Option<&str>) -> String {
    let config = &pending["config"];
    let verifier = pending["verifier"].as_str().unwrap_or_default();
    let challenge = oauth::pkce_challenge(verifier);
    let mut fields = json!({"client_id":config["client_id"],"redirect_uri":config["redirect_uri"],"response_type":"code","scope":endpoints["scope"],"access_type":"offline","state":pending["state"],"code_challenge":challenge,"code_challenge_method":"S256"});
    if pending["gmail_send_requested"] == true {
        fields["scope"] = json!(format!("{GMAIL_READ_SCOPE} {}", crate::gmail_send::SCOPE));
        fields["include_granted_scopes"] = json!("true");
    }
    if service(id) == "gmail" && gmail_identity_endpoint().is_some() {
        let scope = fields["scope"].as_str().unwrap_or_default();
        if !scope.split_whitespace().any(|scope| scope == "openid") {
            fields["scope"] = json!(format!("{scope} openid"));
        }
    }
    if service(id) == "google-drive" {
        let scope = if pending["drive_content_requested"] == true { DRIVE_CONTENT_SCOPE } else { DRIVE_READ_SCOPE };
        fields["scope"] = json!(format!("openid email {scope}"));
        fields["include_granted_scopes"] = json!("false");
    }
    if let Some(email) = email.filter(|email| !email.is_empty()) {
        fields["login_hint"] = json!(email);
    }
    if matches!(service(id), "gmail" | "google-calendar" | "google-drive") {
        // Reconnecting an existing Google account needs consent to issue a new refresh token.
        fields["prompt"] = json!(if service(id) != id && fields["login_hint"].is_null() { "select_account consent" } else { "consent" });
    }
    let query = fields
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v.as_str().unwrap_or(""))))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}?{query}", endpoints["authorization"].as_str().unwrap_or_default())
}

fn supports_browser_sign_in(id: &str) -> bool {
    google_read_access::supports(id)
}

fn pending_browser_sign_in(db: &Database, id: &str, request_url: &str) -> ApiResult<Value> {
    let connection = db.lock().map_err(db_error)?;
    let unavailable = || (409, format!("This {} sign-in has already ended or changed. Return to Settings.", service_name(service(id))));
    let saved = store::get(&connection, "oauth-pending", id).map_err(db_error)?.ok_or_else(unavailable)?;
    let attempt = webui::query(request_url, "attempt").parse::<u64>().map_err(|_| unavailable())?;
    if attempt == 0 || saved["generation"] != attempt {
        return Err(unavailable());
    }
    if saved["claimed"] == true || !saved["authorization_error"].is_null()
        || saved["expires"].as_f64().is_none_or(|expires| expires <= store::now())
        || saved["generation"].as_u64() != Some(generation(&connection, id)?)
    {
        return Err(unavailable());
    }
    let pending = crate::ui_credentials::SecretJson::new(
        crate::ui_credentials::pending_get(&connection, id)?.ok_or_else(unavailable)?
    );
    if pending["generation"] != saved["generation"] || pending["expires"] != saved["expires"]
        || pending["claimed"] == true || !pending["authorization_error"].is_null()
        || pending["config"] != configuration_on(&connection, id)?
    {
        return Err(unavailable());
    }
    let endpoints = endpoints(id);
    let url = if let Some(url) = pending["authorization_url"].as_str() {
        url.to_owned()
    } else {
        // An in-flight request from before the upgrade still owns its state, verifier, and scopes.
        let account = if google_read_access::supports(id) { crate::ui_credentials::account_metadata(&connection, id)? } else { Value::Null };
        authorization_url(id, &endpoints, &pending, account["email"].as_str())
    };
    let parsed = url::Url::parse(&url).map_err(|_| unavailable())?;
    let issuer = url::Url::parse(endpoints["authorization"].as_str().unwrap_or_default()).map_err(|_| unavailable())?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some()
        || parsed.origin() != issuer.origin() || parsed.path() != issuer.path() {
        return Err(unavailable());
    }
    Ok(json!({"authorization_url":parsed.as_str()}))
}

fn connect_account(db: &Database, id: &str, token: Value, expected: u64, drive_content_requested: bool,
    state_hash: Option<&str>) -> ApiResult<()> {
    let token = crate::ui_credentials::SecretJson::new(token);
    let access_token = store::text(&token, "access_token", 16384)?;
    if access_token.chars().any(char::is_control) { return Err((400, "Invalid access token".into())); }
    let profile = oauth_profile(id, access_token)?;
    commit_connected_account(db, id, &token, expected, drive_content_requested, state_hash, &profile)
}

fn verifies_connected_account(id: &str) -> bool {
    multi_account(service(id))
}

fn commit_connected_account(db: &Database, id: &str, token: &Value, expected: u64,
    drive_content_requested: bool, state_hash: Option<&str>, profile: &Value) -> ApiResult<()> {
    let provider = service(id);
    let identity = profile_account(provider, profile)?;
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    if multi_account(provider) {
        for account in account_ids(&tx, provider)? {
            let old = crate::ui_credentials::account_metadata(&tx, &account)?;
            if !old["account_id"].is_string() { continue; }
            let same = same_account(provider, &old, &identity);
            if account == id && !same {
                return Err((409, format!("Choose the {} account already connected here, or add another account.", service_name(provider))));
            }
            if account != id && same {
                return Err((409, format!("This {} account is already connected. Select it in Integrations.", service_name(provider))));
            }
        }
    }
    write_token(&tx, id, token, true, expected)?;
    write_profile(&tx, id, profile)?;
    if provider == "google-drive" {
        let mut info = store::get(&tx, "integration", id).map_err(db_error)?.unwrap_or_default();
        info["drive_content_authority"] = if drive_content_requested && granted_scope(token, DRIVE_CONTENT_SCOPE) {
            info["authorization_id"].clone()
        } else { Value::Null };
        store::put(&tx, "integration", id, info).map_err(db_error)?;
    }
    if let Some(state_hash) = state_hash.filter(|_| google_read_access::supports(id)) {
        let grant = store::get(&tx, "integration", id).map_err(db_error)?.unwrap_or_default();
        let authority = grant["authorization_id"].as_str()
            .ok_or_else(|| (500, "The verified Google authorization has no identifier".into()))?;
        let drive_content = provider == "google-drive" && drive_content::matches_authority(&grant, Some(authority));
        store::put(&tx, GOOGLE_CALLBACK_RECEIPT, id,
            json!({"state_hash":state_hash,"authorization_id":authority,"drive_content":drive_content})).map_err(db_error)?;
    }
    crate::ui_credentials::pending_delete(&tx, id)?;
    tx.commit().map_err(db_error)?;
    Ok(())
}

fn google_callback_receipt(db: &Database, id: &str, payload: &Value) -> ApiResult<Value> {
    let state_hash = payload.as_object().filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("state_hash")).and_then(Value::as_str)
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')))
        .ok_or_else(|| (400, "Use an exact Google sign-in state hash".into()))?;
    let connection = db.lock().map_err(db_error)?;
    let receipt = store::get(&connection, GOOGLE_CALLBACK_RECEIPT, id).map_err(db_error)?;
    let Some(receipt) = receipt.filter(|receipt| receipt["state_hash"] == state_hash) else {
        return Ok(json!({"status":"absent"}));
    };
    let grant = store::get(&connection, "integration", id).map_err(db_error)?.unwrap_or_default();
    let authority = crate::ui_credentials::oauth_authority(&connection, id)?;
    if let Some(authority) = authority.as_deref().filter(|authority|
        grant["authorization_id"] == *authority && receipt["authorization_id"] == *authority) {
        let drive_content = service(id) == "google-drive" && drive_content::matches_authority(&grant, Some(authority));
        if receipt["drive_content"] == drive_content && crate::ui_credentials::oauth_ready(&connection, id)? {
            return Ok(json!({"status":"committed","authorization_id":authority,"drive_content":drive_content}));
        }
    }
    Ok(json!({"status":"superseded"}))
}

pub(crate) fn callback(db: &Database, id: &str, url: &str) -> ApiResult<Value> {
    let state = webui::form_decode(&webui::query(url, "state")).unwrap_or_default();
    let code = webui::form_decode(&webui::query(url, "code")).unwrap_or_default();
    let error = webui::query(url, "error");
    let pending = {
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        let mut pending = crate::ui_credentials::pending_get(&tx,id)?
            .ok_or((400, "OAuth flow missing or already consumed".into()))?;
        if supports_browser_sign_in(id) || service(id) != id {
            let redirect = pending["config"]["redirect_uri"].as_str().and_then(|uri| url::Url::parse(uri).ok());
            let path = url.split('?').next().unwrap_or("");
            if !redirect.is_some_and(|uri| uri.path() == path) {
                return Err((400, "OAuth state belongs to a different callback path".into()));
            }
        }
        if !oauth::pending_state_valid(&pending, &state, store::now())
        {
            return Err((400, "OAuth state invalid, expired or already used".into()));
        }
        pending["claimed"] = json!(true);
        crate::ui_credentials::pending_put(&tx,id,pending.clone())?;
        tx.commit().map_err(db_error)?;
        pending
    };
    let result: ApiResult<Value> = (|| {
        if !error.is_empty() || code.is_empty() {
            return Err((400, "Authorization was cancelled or denied".into()));
        }
        let config = configuration(db, id)?;
        if config != pending["config"] {
            return Err((409, "OAuth configuration changed; start again".into()));
        }
        let token = token_form(
            id,
            json!({"grant_type":"authorization_code","code":code,"client_id":config["client_id"],"client_secret":config["client_secret"],"redirect_uri":config["redirect_uri"],"code_verifier":pending["verifier"]}),
        )?;
        let drive_content_requested = pending["drive_content_requested"] == true;
        requested_scope_check(service(id), pending["gmail_send_requested"] == true, drive_content_requested, &token)?;
        let expected = pending["generation"].as_u64().unwrap_or(0);
        if verifies_connected_account(id) {
            let state_hash = google_read_access::supports(id).then(|| format!("{:x}", Sha256::digest(state.as_bytes())));
            connect_account(db, id, token, expected, drive_content_requested, state_hash.as_deref())?;
            return Ok(json!({"ok":true,"message":"Connected. Return to Kageha Settings; you can close this tab."}));
        }
        store_token(
            db,
            id,
            token,
            true,
            expected,
        )?;
        if let Some(provider) = id.strip_prefix("provider-") {
            let base = endpoints(id)["model_base_url"]
                .as_str()
                .unwrap_or("")
                .to_owned();
            native_io::valid_url(&base)
                .map_err(|_| (400, "Model OAuth endpoint is not configured".into()))?;
            let model = std::env::var(format!("{}_MODEL", prefix(id)))
                .map_err(|_| (409, "Configure the OAuth model ID on the server".into()))?;
            store::put(&*db.lock().map_err(db_error)?,"model",&format!("{provider}/{model}"),json!({"id":format!("{provider}/{model}"),"provider":provider,"model":model,"base_url":base,"protocol":"openai_compat","oauth_id":id})).map_err(db_error)?;
        } else {
            check(db,id)?;
        }
        let connection = db.lock().map_err(db_error)?;
        if store::get(&connection, "oauth-pending", id).map_err(db_error)?
            .is_some_and(|current| current["generation"] == expected && current["claimed"] == true) {
            crate::ui_credentials::pending_delete(&connection, id)?;
        }
        Ok(json!({"ok":true,"message":"Connected. Return to Kageha Settings; you can close this tab."}))
    })();
    if let Err((_, message)) = &result {
        let connection = db.lock().map_err(db_error)?;
        if let Some(mut current) = crate::ui_credentials::pending_get(&connection, id)?
            .filter(|current| current["state"] == state && current["generation"] == pending["generation"])
        {
            current["authorization_error"] = json!(message);
            crate::ui_credentials::pending_put(&connection, id, current)?;
        }
    }
    result
}
pub(crate) fn callback_id(url: &str) -> Option<&str> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let id = path
        .strip_prefix("/api/integrations/")?
        .strip_suffix("/callback")?;
    let state = query.split('&').find_map(|item| item.strip_prefix("state=")).unwrap_or_default();
    if id == "gmail" && state.starts_with(CALENDAR_STATE_PREFIX) {
        return Some("google-calendar");
    }
    if id == "gmail" && state.starts_with(DRIVE_STATE_PREFIX) {
        return Some("google-drive");
    }
    if let Some((account, _)) = state.split_once('.') {
        let provider = service(account);
        if provider != account && (id == provider || (id == "gmail" && matches!(provider, "google-calendar" | "google-drive"))) {
            return Some(account);
        }
    }
    (server::identifier(id) && service(id) == id).then_some(id)
}
pub(crate) fn handle(mut request: Request, db: &Database) -> io::Result<()> {
    let url = request.url().to_owned();
    let path = url.split('?').next().unwrap_or("");
    let rest = path.trim_start_matches("/api/integrations/");
    let (id, action) = rest.split_once('/').unwrap_or((rest, ""));
    let method = request.method().clone();
    let body = if matches!(method, Method::Post | Method::Put | Method::Delete) {
        webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))
    } else {
        Ok(json!({}))
    };
    let result = body.and_then(|p| integration_request(db, id, action, &url, &method, p));
    match result {
        Ok(value) if method == Method::Get && action.rsplit('/').next() == Some("sign-in") => {
            let location = value["authorization_url"].as_str().unwrap_or_default();
            let Ok(location) = Header::from_bytes("Location", location) else {
                server::response(request, 409, json!({"error":"The sign-in link is unavailable."}));
                return Ok(());
            };
            let _ = request.respond(Response::empty(303).with_header(location)
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
                .with_header(Header::from_bytes("Referrer-Policy", "no-referrer").unwrap()));
        }
        Ok(value) => server::response(request, 200, value),
        Err((code, error)) => server::response(request, code, json!({"error":error})),
    }
    Ok(())
}

fn integration_request(db: &Database, provider: &str, action: &str, url: &str, method: &Method, payload: Value) -> ApiResult<Value> {
    if service(provider) != provider { return Err((404, "Integration operation not available".into())); }
    if multi_account(provider) && action == "accounts" && method == &Method::Post {
        let account = format!("{provider}-{}", uuid::Uuid::new_v4().simple());
        let mut result = if provider == "github" {
            if payload["device"] == true {
                device_start(db, &account, true)?
            } else {
                connect_account(db, &account, json!({"access_token":payload["token"]}), 0, false, None)?;
                status(db, &account)?
            }
        } else {
            let options = if provider == "google-drive" { payload } else { json!({}) };
            start_authorization(db, &account, &options, true)?
        };
        result["account"] = json!(account);
        return Ok(result);
    }
    if let Some(account_path) = action.strip_prefix("accounts/").filter(|_| multi_account(provider)) {
        let (account, action) = account_path.split_once('/').unwrap_or((account_path, ""));
        let receipt = action == "callback-receipt" && method == &Method::Post && google_read_access::supports(provider);
        let allowed = matches!(action, "" | "connect" | "check" | "access" | "cancel" | "label")
            || receipt
            || (matches!(action, "check-access" | "sign-in") && google_read_access::supports(provider))
            || (provider == "github" && matches!(action, "repositories" | "device" | "device/poll"))
            || (provider == "gmail" && (action == "outbox" || action.starts_with("outbox/")));
        if !allowed || account == provider || service(account) != provider
            || !receipt && !stored_account(&*db.lock().map_err(db_error)?, account)? {
            return Err((404, "Integration account or operation not found".into()));
        }
        return operation(db, account, action, url, method, payload);
    }
    operation(db, provider, action, url, method, payload)
}

fn operation(
    db: &Database,
    id: &str,
    action: &str,
    url: &str,
    method: &Method,
    payload: Value,
) -> ApiResult<Value> {
    if !server::identifier(id) {
        return Err((400, "Invalid integration ID".into()));
    }
    if service(id) == "gmail" && (action == "outbox" || action.starts_with("outbox/")) {
        return crate::gmail_send::route(db, id, action, method);
    }
    match (action, method) {
        ("exact-name", &Method::Post) if id == "google-drive" => {
            let (name, resource, authorization) = drive_exact_name_resource(&payload)?;
            let result = read_google_with_authorization(db, "main", id, &resource, authorization, &AtomicBool::new(false));
            Ok(drive_exact_name_result(name, result))
        }
        ("check-access", &Method::Post) if google_read_access::supports(id) =>
            google_read_access::check(db, id),
        ("sign-in", &Method::Get) if supports_browser_sign_in(id) => pending_browser_sign_in(db, id, url),
        ("callback-receipt", &Method::Post) if google_read_access::supports(id) =>
            google_callback_receipt(db, id, &payload),
        ("setup", &Method::Get) => Ok(public_config(&configuration(db, id)?)),
        ("setup", &Method::Put) => {
            let client = store::text(&payload, "client_id", 512)?;
            let redirect = store::text(&payload, "redirect_uri", 2048)?;
            native_io::valid_url(redirect).map_err(|_| (400, "Invalid redirect URI".into()))?;
            if !redirect.ends_with(&format!("/api/integrations/{id}/callback"))
                || redirect.contains('#')
                || redirect.contains('?')
                || !redirect.starts_with("https://")
                    && !(redirect.starts_with("http://localhost:")
                        || redirect.starts_with("http://127.0.0.1:"))
            {
                return Err((
                    400,
                    "Use HTTPS or a loopback callback ending in this integration's callback path"
                        .into(),
                ));
            }
            let mut c = db.lock().map_err(db_error)?;
            let tx = c.transaction().map_err(db_error)?;
            let old = configuration_on(&tx, id)?;
            let revision = old["revision"].as_u64().unwrap_or(0);
            let source = old["source"].as_str().unwrap_or("native");
            let stale_revision = payload.get("expected_revision").is_some()
                && payload["expected_revision"].as_u64() != Some(revision);
            let stale_source = payload.get("expected_source")
                .is_some_and(|expected| expected.as_str() != Some(source));
            if stale_revision || stale_source {
                return Err((409, "OAuth setup changed. Reload the saved setup before saving.".into()));
            }
            let secret = payload["client_secret"].as_str().unwrap_or("");
            if source == "shared_google_client" && secret.is_empty()
                && old["client_secret"].as_str().is_some_and(|value| !value.is_empty()) {
                return Err((400, "Enter the client secret to use a separate Google OAuth setup.".into()));
            }
            let mut accounts = account_ids(&tx, id)?;
            if id == "gmail" {
                for provider in ["google-calendar", "google-drive"] {
                    if configuration_metadata(&tx, provider)?["source"] == "shared_google_client" {
                        accounts.extend(account_ids(&tx, provider)?);
                    }
                }
            }
            if !secret.is_empty() {
                ui_settings::save_secret(&tx, &format!("oauth:{id}:client"), secret)?;
            } else if old["client_id"] != client {
                ui_settings::save_secret(&tx, &format!("oauth:{id}:client"), "")?;
            }
            for account in accounts {
                if old["client_id"] != client {
                    crate::ui_credentials::oauth_disconnect(&tx, &account)?;
                }
                crate::ui_credentials::pending_delete(&tx, &account)?;
                bump(&tx, &account)?;
            }
            store::put(
                &tx,
                "oauth-config",
                id,
                json!({"client_id":client,"redirect_uri":redirect}),
            )
            .map_err(db_error)?;
            tx.commit().map_err(db_error)?;
            drop(c);
            Ok(public_config(&configuration(db, id)?))
        }
        ("", &Method::Get) => {
            let mut value = status(db, id)?;
            if multi_account(id) {
                let accounts = account_ids(&*db.lock().map_err(db_error)?, id)?;
                let mut others = Vec::new();
                for account in accounts.into_iter().skip(1) {
                    let row = status(db, &account)?;
                    if row["connected"] == true || row["needs_verification"] == true || row["pending"] == true || row["account_id"].is_string() {
                        others.push(row);
                    }
                }
                value["accounts"] = json!(others);
            }
            Ok(value)
        }
        ("connect", &Method::Post) => {
            if let Some(token) = payload["token"].as_str().filter(|s| !s.is_empty()) {
                if service(id) == "google-drive" && payload["enable_drive_content"] == true {
                    return Err((400, "Use Google sign-in to grant Drive file content access.".into()));
                }
                let epoch = {
                    let c = db.lock().map_err(db_error)?;
                    generation(&c, id)?
                };
                if multi_account(service(id)) {
                    if service(id) != "github" && id != service(id) {
                        return Err((400, "Connect this Google account with Google sign-in.".into()));
                    }
                    connect_account(db, id, json!({"access_token":token}), epoch, false, None)?;
                    return status(db, id);
                }
                let url = endpoints(id)["profile"].as_str().unwrap_or("").to_owned();
                native_io::json(
                    &url,
                    "GET",
                    &[
                        ("Authorization".into(), format!("Bearer {token}")),
                        ("User-Agent".into(), "Kageha-Rust".into()),
                    ],
                    &json!({}),
                    &AtomicBool::new(false),
                )
                .map_err(|_| (502, "Integration credential validation failed".into()))?;
                store_token(db, id, json!({"access_token":token}), true, epoch)?;
                check(db, id)
            } else {
                start_authorization(db, id, &payload, false)
            }
        }
        ("device", &Method::Post) if service(id) == "github" => device_start(db, id, false),
        ("device", &Method::Get) if service(id) == "github" => device_status(db, id),
        ("device/poll", &Method::Post) if service(id) == "github" => device_poll(db, id, &payload),
        ("check", &Method::Post) => check(db, id),
        ("callback", &Method::Get) => callback(db, id, url),
        ("cancel", &Method::Post) => {
            {
                let mut c = db.lock().map_err(db_error)?;
                let tx = c.transaction().map_err(db_error)?;
                if supports_browser_sign_in(id) {
                    let attempt = payload["attempt"].as_u64().filter(|attempt| *attempt > 0)
                        .ok_or((400, "A sign-in attempt identifier is required.".into()))?;
                    let pending = store::get(&tx, "oauth-pending", id).map_err(db_error)?.unwrap_or_default();
                    if pending["generation"] != attempt || generation(&tx, id)? != attempt {
                        return Err((409, "This sign-in has already ended or changed.".into()));
                    }
                }
                if service(id) == "github" {
                    let pending = store::get(&tx, "oauth-pending", id).map_err(db_error)?.unwrap_or_default();
                    if pending["kind"] == "device" || payload.get("flow").is_some() {
                        let flow = requested_device_flow(&payload)?;
                        if pending["kind"] != "device" || pending["generation"] != flow {
                            return Err((409, "This GitHub sign-in has already ended or changed.".into()));
                        }
                    }
                }
                bump(&tx, id)?;
                crate::ui_credentials::pending_delete(&tx,id)?;
                tx.commit().map_err(db_error)?;
            }
            status(db, id)
        }
        ("label", &Method::Put) if multi_account(service(id)) => {
            let mut connection = db.lock().map_err(db_error)?;
            let tx = connection.transaction().map_err(db_error)?;
            if !crate::ui_credentials::account_metadata(&tx, id)?["account_id"].is_string() {
                return Err((409, "Connect and verify the account before naming it.".into()));
            }
            let provider = service(id);
            let result = crate::ui_account_labels::save(&tx, "integration", id, account_ids(&tx, provider)?,
                &payload, |label| service(label) == provider)?;
            tx.commit().map_err(db_error)?;
            Ok(result)
        }
        ("access", &Method::Put) => {
            let connection = db.lock().map_err(db_error)?;
            let stored = store::get(&connection, "integration", id).map_err(db_error)?;
            if service(id) != id && stored.is_none() {
                return Err((409, "Connect this account before assigning agents.".into()));
            }
            let mut info = stored.unwrap_or(json!({"id":id,"agents":[],"write_agents":[],"repositories":[]}));
            effective_agents(&mut info);
            if payload.get("expected_agents").is_some_and(|expected| expected != &info["agents"]) {
                return Err((409, "Agent access changed. Reload this account and review the current assignments.".into()));
            }
            if payload.get("expected_repositories").is_some_and(|expected| expected != &info["repositories"]) {
                return Err((409, "Repository access changed. Reload this account and review the current assignments.".into()));
            }
            for key in ["agents", "write_agents", "repositories"] {
                if let Some(value) = payload.get(key) {
                    let rows = value
                        .as_array()
                        .filter(|v| v.len() <= 256)
                        .ok_or((400, "Invalid integration access list".into()))?;
                    if !rows.iter().all(|v| {
                        v.as_str()
                            .is_some_and(|s| s.len() <= 256 && !s.chars().any(char::is_control))
                    }) {
                        return Err((400, "Invalid access identity".into()));
                    }
                    info[key] = value.clone();
                }
            }
            effective_agents(&mut info);
            store::put(&connection, "integration", id, info)
                .map_err(db_error)?;
            drop(connection);
            status(db, id)
        }
        ("", &Method::Delete) => {
            let mut connection = db.lock().map_err(db_error)?;
            let c = connection.transaction().map_err(db_error)?;
            if payload["expected_revision"].as_u64() != Some(generation(&c, id)?) {
                return Err((409, "This connection changed. Review the current account before disconnecting.".into()));
            }
            bump(&c, id)?;
            crate::ui_credentials::oauth_disconnect(&c, id)?;
            crate::ui_credentials::pending_delete(&c,id)?;
            c.execute(
                "DELETE FROM ui_documents WHERE id=? AND kind IN ('integration','oauth-pending')",
                [id],
            )
            .map_err(db_error)?;
            c.commit().map_err(db_error)?;
            drop(connection);
            status(db, id)
        }
        ("repositories", &Method::Get) if service(id) == "github" => {
            let token = bearer(db, id)?;
            let page = webui::query(url, "page")
                .parse::<u32>()
                .unwrap_or(1)
                .clamp(1, 100);
            let result = native_io::json(
                &format!(
                    "{}/user/repos?per_page=100&page={page}",
                    endpoints(id)["api"].as_str().unwrap()
                ),
                "GET",
                &[
                    ("Authorization".into(), format!("Bearer {token}")),
                    ("User-Agent".into(), "Kageha-Rust".into()),
                ],
                &json!({}),
                &AtomicBool::new(false),
            )
            .map_err(|_| (502, "Repository request failed".into()))?;
            let more = page < 100 && result.as_array().is_some_and(|repos| repos.len() == 100);
            Ok(json!({"repositories":result,"has_more":more}))
        }
        _ => Err((404, "Integration operation not available".into())),
    }
}

pub(crate) fn model_start(db: &Database, provider: &str) -> ApiResult<Value> {
    let configured: Vec<String> = std::env::var("KAGEHA_OAUTH_MODEL_PROVIDERS")
        .ok()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    if !configured.iter().any(|v| v == provider) {
        return Err((409,"Register this provider's OAuth client and endpoints in the native server configuration first".into()));
    }
    start_authorization(db, &format!("provider-{provider}"), &json!({}), false)
}
pub(crate) fn model_inventory() -> Vec<String> {
    std::env::var("KAGEHA_OAUTH_MODEL_PROVIDERS")
        .ok()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

static CATALOG_INTEGRATIONS_CACHE: std::sync::OnceLock<
    std::sync::Mutex<
        std::collections::HashMap<
            (String, String, u64, u64),
            (std::time::Instant, Vec<String>, Vec<String>, bool),
        >,
    >,
> = std::sync::OnceLock::new();
const CATALOG_INTEGRATIONS_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Single-pass integration readiness + Gmail label/send snapshot for tool catalog construction.
/// Keyed by `(db_key, agent, vault_generation, integration_docs_hash)` so credential or
/// integration changes invalidate immediately while warm turns avoid repeated vault IPC
/// and never hold the SQLite writer mutex during vault socket calls.
pub(crate) fn catalog_integrations(db: &Database, agent: &str) -> (Vec<String>, Vec<String>, bool) {
    use std::hash::{Hash, Hasher};
    let read_state = |conn: &rusqlite::Connection| -> (Option<u64>, Vec<Value>, u64) {
        let vgen = crate::ui_credentials::vault_generation_readonly(conn).ok().flatten();
        let docs = store::list(conn, "integration").unwrap_or_default();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for d in &docs {
            d.to_string().hash(&mut h);
        }
        (vgen, docs, h.finish())
    };
    let (vgen, docs, docs_hash, engine) = {
        let Ok(c) = db.read_lock() else { return (vec![], vec![], false) };
        let (vgen, docs, docs_hash) = read_state(&c);
        let eng = crate::ui_credentials::cached_engine(&c);
        (vgen, docs, docs_hash, eng)
    };
    let cache_key = vgen.and_then(|g| db.events_key.as_ref().map(|k| (k.clone(), agent.to_owned(), g, docs_hash)));
    if let Some(ref key) = cache_key {
        if let Ok(guard) = CATALOG_INTEGRATIONS_CACHE.get_or_init(Default::default).lock() {
            if let Some((at, services, labels, send_enabled)) = guard.get(key) {
                if at.elapsed() < CATALOG_INTEGRATIONS_TTL {
                    return (services.clone(), labels.clone(), *send_enabled);
                }
            }
        }
    }
    let engine = engine.or_else(|| db.lock().ok().and_then(|c| crate::ui_credentials::probe_engine(&c)));
    let mut services = std::collections::BTreeSet::new();
    let mut gmail_labels = Vec::new();
    let mut gmail_send_enabled = false;
    if let Some(eng) = engine {
        // Unlocked vault probe path: never holds db.lock() across vault socket IPC.
        for v in &docs {
            let Some(id) = v["id"].as_str() else { continue };
            let svc = service(id);
            if !matches!(svc, "gmail" | "github" | "google-calendar" | "google-drive")
                || !assigned_to(agent, v)
                || (svc == "github" && v["repositories"].as_array().is_none_or(Vec::is_empty))
            {
                continue;
            }
            let explicit_label = v["label"].as_str().filter(|s| !s.is_empty());
            let acct_ref = (svc == "gmail" && explicit_label.is_none())
                .then(|| v["account_ref"].as_str())
                .flatten();
            let Ok((Some(authority), true, email)) =
                crate::ui_credentials::oauth_catalog_probe_unlocked(&eng, id, acct_ref)
            else {
                continue;
            };
            if v["authorization_id"] != authority {
                continue;
            }
            services.insert(svc.to_owned());
            if svc == "gmail" {
                gmail_send_enabled |= crate::gmail_send::permitted_with_authority(v, &authority, Some(agent));
                if let Some(label) = explicit_label {
                    gmail_labels.push(label.to_owned());
                } else if let Some(email) = email {
                    gmail_labels.push(email);
                }
            }
        }
    }
    let services: Vec<String> = services.into_iter().collect();
    if let Some(key) = cache_key {
        let unchanged = db
            .read_lock()
            .ok()
            .map(|c| {
                let (cur_vgen, _, cur_hash) = read_state(&c);
                cur_vgen == vgen && cur_hash == docs_hash
            })
            .unwrap_or(false);
        if unchanged {
            if let Ok(mut guard) = CATALOG_INTEGRATIONS_CACHE.get_or_init(Default::default).lock() {
                if guard.len() > 64 {
                    guard.retain(|_, (at, _, _, _)| at.elapsed() < CATALOG_INTEGRATIONS_TTL);
                }
                guard.insert(key, (std::time::Instant::now(), services.clone(), gmail_labels.clone(), gmail_send_enabled));
            }
        }
    }
    (services, gmail_labels, gmail_send_enabled)
}

pub(crate) fn readable(db: &Database, agent: &str) -> Vec<String> {
    catalog_integrations(db, agent).0
}

fn assigned_to(agent: &str, info: &Value) -> bool {
    agent == "main" || info["agents"].as_array().is_some_and(|agents| agents.iter().any(|id| id == agent))
}

fn read_grant(db: &rusqlite::Connection, agent: &str, id: &str, info: &Value) -> ApiResult<bool> {
    Ok(read_authority(db, agent, id, info)?.is_some())
}

fn read_authority(db: &rusqlite::Connection, agent: &str, id: &str, info: &Value) -> ApiResult<Option<String>> {
    if !assigned_to(agent, info)
        || (service(id) == "github" && info["repositories"].as_array().is_none_or(Vec::is_empty)) {
        return Ok(None);
    }
    let credential = crate::ui_credentials::oauth_status(db, id)?;
    Ok(credential.authority.filter(|authority| credential.ready && info["authorization_id"] == *authority))
}

pub(crate) fn read_account_status(db: &Database, agent: &str, provider: &str, args: &Value) -> ApiResult<Value> {
    let account = account_for(provider, args)?;
    let connection = db.lock().map_err(db_error)?;
    let ids = if args.get("account").is_some() { vec![account.to_owned()] } else { account_ids(&connection, provider)? };
    let mut accounts = Vec::new();
    for id in ids {
        let Some(info) = store::get(&connection, "integration", &id).map_err(db_error)? else { continue };
        if !read_grant(&connection, agent, &id, &info)? { continue; }
        let profile = crate::ui_credentials::account_metadata(&connection, &id)?;
        let mut view = json!({"id":id,"primary":id == provider});
        if let Some(label) = info["label"].as_str() {
            view["label"] = json!(label);
        }
        if provider == "github" {
            view["login"] = profile["login"].clone();
            view["repositories"] = info["repositories"].clone();
        } else {
            view["email"] = profile["email"].clone();
            view["name"] = profile["name"].clone();
        }
        if provider == "google-drive" {
            view["content_access"] = json!(drive_content::matches_authority(&info, info["authorization_id"].as_str()));
        }
        if google_read_access::supports(provider) {
            if let Some(authority) = info["authorization_id"].as_str() {
                if let Some(access) = google_read_access::cached(&connection, &id, authority)? {
                    view["read_access"] = access;
                }
            }
        }
        accounts.push(view);
    }
    Ok(json!({"status":if accounts.is_empty() { "unavailable" } else { "ready" }, "accounts":accounts}))
}
pub(crate) fn account_label_argument(args: &Value) -> Option<&str> {
    let provider = args["integration"].as_str()?;
    args["account"].as_str().filter(|label| {
        multi_account(provider) && !label.trim().is_empty()
            && label.chars().count() <= 64 && !label.chars().any(char::is_control)
            && account_for(provider, args).is_err()
    })
}

pub(crate) fn resolve_account_label(db: &Database, agent: &str, provider: &str, label: &str) -> ApiResult<String> {
    let connection = db.lock().map_err(db_error)?;
    let mut found = None;
    let mut accessible = Vec::new();
    for id in account_ids(&connection, provider)? {
        let Some(info) = store::get(&connection, "integration", &id).map_err(db_error)? else { continue };
        if !read_grant(&connection, agent, &id, &info)? {
            continue;
        }
        let account_label = info["label"].as_str().map(str::trim).filter(|s| !s.is_empty());
        accessible.push(match account_label {
            Some(lbl) => format!("{id} ({lbl})"),
            None => id.clone(),
        });
        if !crate::ui_account_labels::matches(&info["label"], label.trim()) {
            continue;
        }
        if found.is_some() {
            return Err((409, "More than one accessible account matches that label. Use its account ID.".into()));
        }
        found = Some(id);
    }
    found.ok_or_else(|| {
        let hint = if accessible.is_empty() {
            "Check the account label in Integrations.".to_owned()
        } else {
            format!("Accessible accounts: {}.", accessible.join(", "))
        };
        (404, format!("No accessible {} account has that label. {hint}", service_name(provider)))
    })
}

pub(crate) fn gmail_access_for(db: &Database, agent: &str, id: &str) -> ApiResult<Value> {
    gmail_access_on(&*db.lock().map_err(db_error)?, agent, id)
}

fn gmail_access_on(connection: &rusqlite::Connection, agent: &str, id: &str) -> ApiResult<Value> {
    let mut info = store::get(connection, "integration", id).map_err(db_error)?
        .unwrap_or(json!({}));
    effective_agents(&mut info);
    let credential = crate::ui_credentials::oauth_status(connection, id)?;
    let authority = credential.authority;
    let verified = authority.as_deref().is_some_and(|id| info["authorization_id"].as_str() == Some(id));
    let assigned = info["agents"].as_array().is_some_and(|agents| agents.iter().any(|id| id == agent));
    let (status, next_step) = if authority.is_none() {
        ("disconnected", "Connect Gmail in Settings → Integrations → Gmail.")
    } else if !credential.ready || !verified {
        ("needs_verification", "Check or reconnect Gmail in Settings → Integrations → Gmail.")
    } else if !assigned {
        ("agent_not_assigned", "Select this agent and save its access in Settings → Integrations → Gmail.")
    } else {
        ("ready", "Search the connected mailbox with operation search.")
    };
    let revision = credential.metadata.map_or(0, |meta| meta.revision);
    Ok(json!({"status":status,"next_step":next_step,"revision":revision,"agents":info["agents"]}))
}

pub(crate) fn gmail_read_accounts(db: &Database, agent: &str) -> ApiResult<Vec<Value>> {
    let connection = db.lock().map_err(db_error)?;
    let mut accounts = Vec::new();
    for id in account_ids(&connection, "gmail")? {
        let info = store::get(&connection, "integration", &id).map_err(db_error)?.unwrap_or_default();
        if let Some(authority) = read_authority(&connection, agent, &id, &info)? {
            let profile = crate::ui_credentials::account_metadata(&connection, &id)?;
            let mut account = json!({"id":id,"email":profile["email"],
                "send_enabled":crate::gmail_send::permitted_with_authority(&info, &authority, Some(agent))});
            if let Some(label) = info["label"].as_str() {
                account["label"] = json!(label);
            }
            accounts.push(account);
        }
    }
    Ok(accounts)
}

const GMAIL_ATTACHMENT_LIMIT: usize = crate::ui_uploads::MAX_BYTES;
// Base64url expansion plus room for the message's MIME tree and body text.
const GMAIL_ATTACHMENT_JSON_LIMIT: usize = GMAIL_ATTACHMENT_LIMIT.div_ceil(3) * 4 + 2 * 1024 * 1024;
fn gmail_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn gmail_parts(payload: &Value) -> impl Iterator<Item = &Value> {
    let mut pending = vec![payload];
    std::iter::from_fn(move || {
        let part = pending.pop()?;
        if let Some(children) = part["parts"].as_array() {
            pending.extend(children.iter().rev());
        }
        Some(part)
    }).filter(|part| gmail_is_attachment(part))
}

fn gmail_filename(part: &Value) -> &str {
    part["filename"].as_str().filter(|name| !name.is_empty()).unwrap_or("attachment")
}

fn gmail_part_id(part: &Value) -> Option<&str> {
    match part["partId"].as_str() {
        Some("") => Some("root"),
        Some(id) if id.len() <= 256 && !id.chars().any(char::is_control) => Some(id),
        _ => None,
    }
}

fn gmail_attachment_metadata(message: &Value) -> Value {
    let attachments: Vec<_> = gmail_parts(&message["payload"]).filter_map(|part| {
        Some(json!({
            "part_id":gmail_part_id(part)?,
            "filename":gmail_filename(part),
            "mime_type":part["mimeType"],
            "size":part["body"]["size"],
            "downloadable":part["body"]["size"].as_u64().is_some_and(|n| n <= GMAIL_ATTACHMENT_LIMIT as u64)
        }))
    }).collect();
    json!({"attachments":attachments,"max_download_bytes":GMAIL_ATTACHMENT_LIMIT})
}

fn gmail_attachment_with(
    message_id: &str,
    part_id: &str,
    mut get: impl FnMut(&str) -> ApiResult<Value>,
) -> ApiResult<(String, Vec<u8>)> {
    if !gmail_id(message_id) || message_id.len() > 128 || part_id.is_empty() || part_id.len() > 256 {
        return Err((400, "Use the Gmail message ID and the part ID from its attachment list.".into()));
    }
    let message = get(&format!("messages/{message_id}?format=full"))?;
    let mut parts = gmail_parts(&message["payload"]).filter(|part| gmail_part_id(part) == Some(part_id));
    let part = parts.next().ok_or((404, "This Gmail message has no attachment with that part ID.".into()))?;
    if parts.next().is_some() {
        return Err((502, "Gmail returned ambiguous attachment parts.".into()));
    }
    let body = &part["body"];
    let size = body["size"].as_u64().ok_or((502, "Gmail did not report the attachment size.".into()))?;
    if size > GMAIL_ATTACHMENT_LIMIT as u64 {
        return Err((413, "The attachment exceeds the 64 MiB workspace download limit.".into()));
    }
    let external;
    let source = if let Some(id) = body["attachmentId"].as_str().filter(|id| !id.is_empty()) {
        if id.len() > 2048 || !gmail_id(id) {
            return Err((502, "Gmail returned an invalid attachment reference.".into()));
        }
        external = get(&format!("messages/{message_id}/attachments/{id}"))?;
        if external["size"].as_u64() != Some(size) {
            return Err((502, "Gmail attachment size changed during download.".into()));
        }
        &external
    } else {
        body
    };
    let data = match source["data"].as_str() {
        Some(data) => data,
        None if size == 0 && source["data"].is_null() => "",
        None => return Err((502, "Gmail did not return the attachment bytes.".into())),
    };
    if data.len() > (size as usize).div_ceil(3) * 4 {
        return Err((502, "Gmail attachment data exceeds its reported size.".into()));
    }
    let decoded = if data.ends_with('=') {
        data_encoding::BASE64URL.decode(data.as_bytes())
    } else {
        data_encoding::BASE64URL_NOPAD.decode(data.as_bytes())
    }.map_err(|_| (502, "Gmail returned invalid attachment encoding.".into()))?;
    if decoded.len() as u64 != size {
        return Err((502, "Gmail attachment data does not match its reported size.".into()));
    }
    Ok((gmail_filename(part).to_owned(), decoded))
}

pub(crate) fn gmail_attachment_authority(db: &Database, id: &str) -> ApiResult<String> {
    let connection = db.lock().map_err(db_error)?;
    crate::ui_credentials::oauth_authority(&connection, id)?
        .ok_or((403, "Verify Gmail access in Settings.".into()))
}

pub(crate) fn gmail_attachment(
    db: &Database, agent: &str, id: &str, message: &str, part: &str, cancel: &AtomicBool,
) -> ApiResult<(String, Vec<u8>)> {
    gmail_attachment_with_authority(db, agent, id, message, part, None, cancel)
}

pub(crate) fn gmail_attachment_with_authority(
    db: &Database, agent: &str, id: &str, message: &str, part: &str, expected: Option<&str>, cancel: &AtomicBool,
) -> ApiResult<(String, Vec<u8>)> {
    verify_google_authorization(db,id,expected)?;
    let access = gmail_access_for(db, agent, id)?;
    if access["status"] != "ready" {
        verify_google_authorization(db,id,expected)?;
        return Err((403, access["next_step"].as_str().unwrap_or("Verify Gmail access in Settings.").into()));
    }
    let authority = gmail_attachment_authority(db, id)?;
    if expected.is_some_and(|expected| expected != authority) {
        return Err((403, GOOGLE_AUTHORIZATION_CHANGED.into()));
    }
    let result = gmail_attachment_with(message, part, |resource| {
        read_with_gmail_attachment(db, agent, id, resource, Some(&authority), cancel)
    });
    verify_google_authorization(db,id,expected)?;
    result
}

fn gmail_resource(args: &Value) -> ApiResult<Option<String>> {
    match args["operation"].as_str() {
        Some("status") => Ok(None),
        Some("search") => {
            let query = store::text(args, "query", 512)?;
            let mut path = format!("messages?q={}&maxResults=10", encode(query));
            if let Some(cursor) = args["cursor"]
                .as_str()
                .or_else(|| args["page_token"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
            {
                path.push_str("&pageToken=");
                path.push_str(&encode(cursor));
            }
            Ok(Some(path))
        }
        Some(operation @ ("message" | "thread" | "attachments")) => {
            let id = store::text(args, "id", 128)?;
            if !gmail_id(id) {
                return Err((400, "Use the message or thread ID returned by Gmail search.".into()));
            }
            let collection = if operation == "thread" { "threads" } else { "messages" };
            let format = if operation == "attachments" { "?format=full" } else { "" };
            Ok(Some(format!("{collection}/{id}{format}")))
        }
        _ => Err((400, "Use status, search, message, thread, or attachments.".into())),
    }
}

pub(crate) fn gmail_read(db: &Database, agent: &str, args: &Value, cancel: &AtomicBool) -> ApiResult<Value> {
    gmail_read_with_authority(db, agent, args, None, cancel)
}

pub(crate) fn gmail_read_with_authority(
    db: &Database, agent: &str, args: &Value, expected: Option<&str>, cancel: &AtomicBool,
) -> ApiResult<Value> {
    let resource = gmail_resource(args)?;
    let id = gmail_account(args)?;
    verify_google_authorization(db,id,expected)?;
    let access = gmail_access_for(db, agent, id)?;
    let mut result = match resource {
        Some(resource) if access["status"] == "ready" => {
            let response = if args["operation"] == "attachments" {
                let authority = gmail_attachment_authority(db, id)?;
                if expected.is_some_and(|expected| expected != authority) {
                    return Err((403, GOOGLE_AUTHORIZATION_CHANGED.into()));
                }
                read_with_gmail_attachment(db, agent, id, &resource, Some(&authority), cancel)
                    .map(|message| gmail_attachment_metadata(&message))
            } else {
                read_with_authority(db, agent, id, &resource, expected, false, cancel)
            };
            match response {
                Err(error) if gmail_rejected_read(&error) => {
                    let mut result = gmail_reconnect_read(id, args["operation"].as_str().unwrap_or("read"));
                    result["connector_outcome"]["revision"] = access["revision"].clone();
                    result["connector_outcome"]["agents"] = access["agents"].clone();
                    return Ok(result);
                }
                other => Ok(json!({"status":"ok","data":other?})),
            }
        },
        _ => Ok(access.clone()),
    }?;
    verify_google_authorization(db,id,expected)?;
    if args["operation"] == "status" && args.get("account").is_none() {
        let accounts = gmail_read_accounts(db, agent)?;
        if !accounts.is_empty() && access["status"] != "ready" {
            result["status"] = json!("ready");
            result["next_step"] = json!("Pass an account ID from accounts when reading Gmail.");
        }
        result["accounts"] = json!(accounts);
    } else {
        result["account"] = json!(id);
    }
    let blocked = matches!(result["status"].as_str(), Some("disconnected" | "needs_verification" | "agent_not_assigned"));
    result["connector_outcome"] = json!({"connector":"gmail","state":result["status"],"revision":access["revision"],"agents":access["agents"],"operation":args["operation"],
        "recovery":blocked.then_some("manage_access")});
    if id != "gmail" {
        result["connector_outcome"]["account"] = json!(id);
    }
    if blocked {
        result["guidance"] = json!(GMAIL_BLOCKED_GUIDANCE);
    }
    Ok(result)
}

const GMAIL_BLOCKED_GUIDANCE: &str = "No mailbox data was read. Chat already shows how to restore access. Continue independent work using the user's request. Do not look for this mailbox data in workspace files, past chats, desktop apps, or a browser unless the user asks for that source.";
const GMAIL_REJECTED_READ: &str = "Gmail rejected this account's read credential. Reconnect Gmail to finish this read.";

fn gmail_rejected_read(error: &(u16, String)) -> bool {
    error.0 == 401 && error.1 == GMAIL_REJECTED_READ
}

fn gmail_reconnect_read(account: &str, operation: &str) -> Value {
    json!({"status":"needs_verification", "account":account, "summary":GMAIL_REJECTED_READ,
        "guidance":GMAIL_BLOCKED_GUIDANCE, "connector_outcome":{
            "connector":"gmail", "account":account, "state":"needs_verification", "operation":operation,
            "recovery":"manage_access", "message":GMAIL_REJECTED_READ
        }})
}

pub(crate) fn gmail_path_read(db: &Database, agent: &str, id: &str, path: &str, cancel: &AtomicBool) -> ApiResult<Value> {
    match read(db, agent, id, path, cancel) {
        Err(error) if gmail_rejected_read(&error) => Ok(gmail_reconnect_read(id, "read")),
        other => other,
    }
}

pub(crate) fn read(
    db: &Database,
    agent: &str,
    id: &str,
    path: &str,
    cancel: &AtomicBool,
) -> ApiResult<Value> {
    read_with_authority(db, agent, id, path, None, false, cancel)
}

pub(crate) fn read_google_with_authorization(db: &Database,agent: &str,id: &str,path: &str,
    expected: Option<&str>,cancel: &AtomicBool) -> ApiResult<Value> {
    read_with_authority(db,agent,id,path,expected,false,cancel)
}

fn read_with_gmail_attachment(
    db: &Database, agent: &str, id: &str, path: &str, gmail_authority: Option<&str>, cancel: &AtomicBool,
) -> ApiResult<Value> {
    read_with_authority(db, agent, id, path, gmail_authority, true, cancel)
}

fn read_with_authority(
    db: &Database,
    agent: &str,
    id: &str,
    path: &str,
    expected: Option<&str>,
    gmail_attachment: bool,
    cancel: &AtomicBool,
) -> ApiResult<Value> {
    verify_google_authorization(db,id,expected)?;
    let info = row(&*db.lock().map_err(db_error)?, id)?;
    if !info["agents"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == agent))
    {
        return Err((403, "This agent has no access to the integration".into()));
    }
    if path.contains("..")
        || path.contains('#')
        || path.contains("\\")
        || path.contains("://")
        || path.chars().any(char::is_control)
        || path.len() > 4096
    {
        return Err((400, "Invalid integration resource path".into()));
    }
    let resource = path.trim_start_matches('/');
    if resource.split('?').next().unwrap_or("").contains('%') {
        return Err((400, "Encoded resource paths are not accepted".into()));
    }
    let accepted = match service(id) {
        "google-calendar" => calendar_resource(resource),
        "google-drive" => drive_resource(resource),
        "gmail" => matches!(
            resource.split(['?', '/']).next(),
            Some("profile" | "messages" | "threads" | "labels")
        ) && (gmail_attachment || !resource.split('?').next().unwrap_or("").split('/').any(|part| part == "attachments")),
        "github" => {
            let parts: Vec<_> = resource.split('/').collect();
            parts.len() >= 3
                && parts[0] == "repos"
                && info["repositories"].as_array().is_some_and(|repos| {
                    repos
                        .iter()
                        .any(|v| v == &format!("{}/{}", parts[1], parts[2]))
                })
        }
        _ => false,
    };
    if !accepted {
        let hint = match service(id) {
            "gmail" => "allowed paths: profile, messages, threads, labels (or use operation='status'|'search'|'message'|'thread'|'attachments')",
            "google-calendar" => "allowed paths: users/me/calendarList, calendars/primary/events (maxResults<=250)",
            "google-drive" => "allowed paths: files, files/<id> (or use operation='read_content')",
            "github" => "allowed paths: repos/<owner>/<repo>/... for authorized repositories",
            _ => "check integration_read(operation='status') for accessible scopes",
        };
        return Err((
            403,
            format!("Resource is outside this integration's read-only access grant ({hint})"),
        ));
    }
    let token = match bearer_with_authorization(db,id,expected) {
        Ok(token) => token,
        Err(error) if google_authorization_changed(&error) => return Err(error),
        Err(error) => {
            verify_google_authorization(db,id,expected)?;
            if service(id) == "google-calendar" {
                let connection = db.lock().map_err(db_error)?;
                if let Some(outcome) = calendar_read_block(&connection,agent,id)? {
                    return Ok(outcome);
                }
            }
            if service(id) == "google-drive" {
                let connection = db.lock().map_err(db_error)?;
                if let Some(outcome) = drive_content::connection_block(&connection, agent, id, "read")? {
                    return Ok(outcome);
                }
            }
            return Err(error);
        }
    };
    let authority = {
        let connection = db.lock().map_err(db_error)?;
        require_google_authorization(&connection,id,expected)?;
        let scope = crate::ui_credentials::oauth_authority(&connection, id)?;
        let Some(scope) = scope.filter(|scope| info["authorization_id"] == *scope) else {
            if service(id) == "google-calendar" {
                if let Some(outcome) = calendar_read_block(&connection,agent,id)? {
                    return Ok(outcome);
                }
            }
            if service(id) == "google-drive" {
                if let Some(outcome) = drive_content::connection_block(&connection, agent, id, "read")? {
                    return Ok(outcome);
                }
            }
            return Err((403, "Verify the current OAuth account before reusing integration access grants".into()));
        };
        let current = store::get(&connection, "integration", id).map_err(db_error)?.unwrap_or_default();
        if current["authorization_id"] != info["authorization_id"] || !assigned_to(agent, &current)
            || (service(id) == "github" && current["repositories"] != info["repositories"]) {
            return Err((403, "Integration access changed while preparing the read".into()));
        }
        scope
    };
    let url = format!("{}/{}", endpoints(id)["api"].as_str().unwrap_or(""), resource);
    let headers = [
        ("Authorization".into(), format!("Bearer {token}")),
        ("User-Agent".into(), "Kageha-Rust".into()),
    ];
    if service(id) == "gmail" {
        let mut headers = headers.to_vec();
        let (prefix, limit) = if gmail_attachment {
            ("Gmail attachment read failed", GMAIL_ATTACHMENT_JSON_LIMIT)
        } else {
            headers.push(("Content-Type".into(), "application/json".into()));
            ("Integration read failed", 8 * 1024 * 1024)
        };
        let started = google_read_access::now_ms();
        let response = native_io::http(&url, "GET", &headers, vec![], cancel,
            Duration::from_secs(30), limit)
            .map_err(|error| (502, format!("{prefix}: {error}")))?;
        verify_google_authorization(db,id,expected)?;
        google_read_access::observe_read_failure(db, id, &authority, started, &response)?;
        if response.status == 401 {
            return Err((401, GMAIL_REJECTED_READ.into()));
        }
        if response.status == 404 && expected.is_some() && gmail_attachment {
            return Err((404, "Gmail could not find the requested message or attachment.".into()));
        }
        if !(200..300).contains(&response.status) {
            return Err((502, format!("{prefix}: Provider returned HTTP {}", response.status)));
        }
        return serde_json::from_slice(&response.bytes).map_err(|error| (502, if expected.is_some() && gmail_attachment {
            format!("{prefix}: Gmail returned invalid attachment JSON")
        } else {
            format!("{prefix}: {error}")
        }));
    }
    if matches!(service(id), "google-calendar" | "google-drive") {
        let mut headers = headers.to_vec();
        headers.push(("Content-Type".into(), "application/json".into()));
        let started = google_read_access::now_ms();
        let response = native_io::http(&url, "GET", &headers, vec![], cancel,
            Duration::from_secs(30), 8 * 1024 * 1024)
            .map_err(|error| (502, format!("Integration read failed: {error}")))?;
        verify_google_authorization(db,id,expected)?;
        google_read_access::observe_read_failure(db, id, &authority, started, &response)?;
        if service(id) == "google-drive" {
            return drive_metadata_response(id, response.status, &response.bytes);
        }
        return calendar_read_response(id, resource, response.status, &response.bytes);
    }
    native_io::json(&url, "GET", &headers, &json!({}), cancel)
    // Keep the transport's own message ("Provider returned HTTP 503", "Integration transport
    // failed", a deadline) so the Host can tell a transient failure from a refusal
    // (ui_tool_errors). The messages carry no token or response body.
    .map_err(|error| (502, format!("Integration read failed: {error}")))
}

fn drive_metadata_response(id: &str, status: u16, body: &[u8]) -> ApiResult<Value> {
    if status == 401 {
        return Ok(drive_content::connection_recovery(id, "read", "needs_verification"));
    }
    if !(200..300).contains(&status) {
        return Err((502, format!("Integration read failed: Provider returned HTTP {status}")));
    }
    let mut value: Value = serde_json::from_slice(body)
        .map_err(|error| (502, format!("Integration read failed: {error}")))?;
    if let Some(object) = value.as_object_mut() {
        object.remove("connector_outcome");
    }
    Ok(value)
}

fn drive_exact_name_resource(payload: &Value) -> ApiResult<(&str, String, Option<&str>)> {
    let invalid = || (400, "Provide one nonempty exact Google Drive filename.".into());
    let name = payload.as_object().filter(|fields| fields.keys().all(|key| matches!(key.as_str(),"name" | "authorization_id")))
        .and_then(|fields| fields.get("name")).and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty() && name.len() <= 512 && !name.chars().any(char::is_control))
        .ok_or_else(invalid)?;
    let authorization = payload.get("authorization_id").map(|value|
        value.as_str().filter(|id| valid_google_authorization_id(id))
            .ok_or_else(|| (400,"Use the verified Google Drive authorization ID.".into()))).transpose()?;
    let escaped = name.replace('\\', "\\\\").replace('\'', "\\'");
    let q = format!("trashed = false and name = '{escaped}' and mimeType != 'application/vnd.google-apps.folder'");
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("q", &q)
        .append_pair("fields", "nextPageToken,incompleteSearch,files(id,name)")
        .append_pair("pageSize", "100")
        .finish();
    // Literal dots in a query value are valid even when the path guard rejects double dots.
    let resource = format!("files?{}", query.replace('.', "%2E"));
    if !drive_resource(&resource) || resource.len() > 4096 {
        return Err(invalid());
    }
    Ok((name, resource, authorization))
}

fn drive_exact_name_result(name: &str, result: ApiResult<Value>) -> Value {
    let unavailable = || json!({"state":"unavailable"});
    let result = match result {
        Ok(result) => result,
        Err(error) if google_authorization_changed(&error) => return json!({"state":"reconnect","authorization_changed":true}),
        Err(_) => return unavailable(),
    };
    let outcome = &result["connector_outcome"];
    if outcome["connector"] == "google-drive" && outcome["account"] == "google-drive"
        && outcome["operation"] == "read" && outcome["recovery"] == "manage_access"
        && matches!(outcome["state"].as_str(), Some("disconnected" | "needs_verification"))
    {
        return json!({"state":"reconnect"});
    }
    let Some(files) = result["files"].as_array() else { return unavailable() };
    let complete = match (result.get("nextPageToken"), result.get("incompleteSearch")) {
        (None, None | Some(Value::Bool(false))) => true,
        (None, Some(Value::Bool(true))) => false,
        (Some(Value::String(token)), None | Some(Value::Bool(_))) if !token.is_empty() => false,
        _ => return unavailable(),
    };
    let mut ids = std::collections::BTreeSet::new();
    for file in files {
        let Some(id) = file["id"].as_str().filter(|id| drive_content::valid_file_id(id)) else {
            return unavailable();
        };
        if file["name"].as_str() != Some(name) {
            return unavailable();
        }
        ids.insert(id);
    }
    json!({"state":"ok","ids":ids,"complete":complete})
}

fn calendar_disabled_outcome(partial: bool) -> Value {
    let mut outcome = json!({"connector":"google-calendar", "state":"provider_disabled",
        "operation":"read", "message":CALENDAR_API_DISABLED});
    if partial {
        outcome["partial"] = json!(true);
        outcome["message"] = json!("Google Calendar API is disabled for one or more requested accounts.");
    }
    outcome
}

fn calendar_read_block(connection: &rusqlite::Connection,agent: &str,account: &str) -> ApiResult<Option<Value>> {
    let saved = store::get(connection, "integration", account).map_err(db_error)?;
    if account != "google-calendar" && saved.is_none() && !stored_account(connection,account)? {
        return Ok(None);
    }
    let info = saved.unwrap_or_default();
    if !assigned_to(agent,&info) { return Ok(None); }
    let credential = crate::ui_credentials::oauth_status(connection, account)?;
    if credential.ready && credential.authority.as_deref().is_some_and(|id| info["authorization_id"] == id) {
        return Ok(None);
    }
    let state = if credential.authority.is_some() || info["authorization_id"].is_string() {
        "needs_verification"
    } else {
        "disconnected"
    };
    Ok(Some(calendar_recovery(account,state)))
}

fn calendar_recovery(account: &str,state: &str) -> Value {
    let message = if state == "disconnected" {
        "Connect Google Calendar to finish this read."
    } else {
        "Verify or reconnect Google Calendar to finish this read."
    };
    json!({"status":state, "summary":message, "connector_outcome":{
        "connector":"google-calendar", "account":account, "operation":"read",
        "state":state, "recovery":"manage_access", "message":message
    }, "guidance":"No Calendar events were verified by this read. Complete any independent parts using their own sources."})
}

fn calendar_read_response(id: &str, resource: &str, status: u16, body: &[u8]) -> ApiResult<Value> {
    if !(200..300).contains(&status) {
        let failure = google_read_access::provider_failure(status, body);
        if failure == "provider_disabled" {
            let mut outcome = calendar_disabled_outcome(false);
            outcome["account"] = json!(id);
            return Ok(json!({"status":"provider_disabled", "summary":CALENDAR_API_DISABLED,
                "connector_outcome":outcome}));
        }
        if status == 401 {
            return Ok(calendar_recovery(id,"needs_verification"));
        }
        return Err((502, format!("Integration read failed: Provider returned HTTP {status}")));
    }
    let mut result: Value = serde_json::from_slice(body)
        .map_err(|error| (502, format!("Integration read failed: {error}")))?;
    if let Some(object) = result.as_object_mut() {
        // Only the adapter can publish a trusted connector outcome.
        object.remove("connector_outcome");
    }
    if resource.split('?').next() == Some("calendars/primary/events") {
        calendar_display_times(&mut result);
    }
    Ok(result)
}

// The provider records an offset for each endpoint of a timed event. Format
// those offsets directly, including meetings that straddle a clock change.
fn calendar_display_times(result: &mut Value) {
    if let Some(items) = result["items"].as_array_mut() {
        for item in items {
            for key in ["start", "end"] {
                let Some(time) = item[key]["dateTime"].as_str()
                    .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok()) else {
                    continue;
                };
                item[key]["localDisplayTime"] = json!(time.format("%Y-%m-%d %H:%M UTC%:z").to_string());
            }
        }
    }
}

/// The generic Drive path exposes only file listings and metadata.
pub(crate) fn drive_resource(resource: &str) -> bool {
    let (path, query) = resource.split_once('?').unwrap_or((resource, ""));
    let listing = path == "files";
    let item = path.strip_prefix("files/").is_some_and(drive_content::valid_file_id);
    if !listing && !item { return false; }
    let mut names = std::collections::BTreeSet::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if !names.insert(key.to_string()) || value.len() > 1024 || value.chars().any(char::is_control) { return false; }
        let valid = match key.as_ref() {
            "fields" => !value.is_empty(),
            "q" | "orderBy" | "pageToken" => listing && !value.is_empty(),
            "pageSize" => listing && value.parse::<u32>().is_ok_and(|n| (1..=100).contains(&n)),
            _ => false,
        };
        if !valid { return false; }
    }
    true
}

/// Limit Calendar access to listing calendars and events in the signed-in
/// account's primary calendar. The integration grants no write operations.
pub(crate) fn calendar_resource(resource: &str) -> bool {
    let (path, query) = resource.split_once('?').unwrap_or((resource, ""));
    if !matches!(path, "users/me/calendarList" | "calendars/primary/events") { return false; }
    let mut names = std::collections::BTreeSet::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if !names.insert(key.to_string()) || value.len() > 1024 || value.chars().any(char::is_control) { return false; }
        let valid = match key.as_ref() {
            "maxResults" => value.parse::<u32>().is_ok_and(|n| (1..=250).contains(&n)),
            "timeMin" | "timeMax" => path == "calendars/primary/events" && !value.is_empty() && value.len() <= 64,
            "singleEvents" | "showDeleted" => matches!(value.as_ref(), "true" | "false"),
            "orderBy" => path == "calendars/primary/events" && matches!(value.as_ref(), "startTime" | "updated"),
            "pageToken" => !value.is_empty(),
            _ => false,
        };
        if !valid { return false; }
    }
    true
}

#[cfg(test)]
mod token_tests {
    use super::*;

    fn auth_conn() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&c).unwrap();
        crate::ui_credentials::initialize(&c).unwrap();
        crate::ui_approvals::initialize(&c).unwrap();
        c
    }
    fn disposable_conn() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&c).unwrap();
        crate::ui_credentials::use_disposable_key(&c).unwrap();
        c
    }

    #[test]
    fn status_hides_the_error_from_an_expired_sign_in() {
        let connection = disposable_conn();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let id = "google-calendar";
        let mut pending = json!({"authorization_error":"Authorization was cancelled", "expires":store::now()+600.0});
        crate::ui_credentials::pending_put(&*db.lock().unwrap(), id, pending.clone()).unwrap();
        assert_eq!(status(&db, id).unwrap()["authorization_error"], pending["authorization_error"]);
        pending["expires"] = json!(store::now()-1.0);
        crate::ui_credentials::pending_put(&*db.lock().unwrap(), id, pending).unwrap();
        let current = status(&db, id).unwrap();
        assert_eq!(current["pending"], false);
        assert!(current["authorization_error"].is_null());
    }

    #[test]
    fn drive_exact_name_encodes_a_literal_and_limits_metadata() {
        let name = r"Quinn's café\one..two & #draft.pdf";
        let payload = json!({"name":name});
        let (decoded_name, resource, authority) = drive_exact_name_resource(&payload).unwrap();
        assert_eq!(decoded_name, name);
        assert_eq!(authority,None);
        assert!(!resource.contains("..") && !resource.contains(['#', '\\']));
        assert!(drive_resource(&resource));
        let (path, query) = resource.split_once('?').unwrap();
        assert_eq!(path, "files");
        let query = url::form_urlencoded::parse(query.as_bytes()).into_owned()
            .collect::<std::collections::BTreeMap<_,_>>();
        assert_eq!(query.len(), 3);
        assert_eq!(query["q"], r"trashed = false and name = 'Quinn\'s café\\one..two & #draft.pdf' and mimeType != 'application/vnd.google-apps.folder'");
        assert_eq!(query["fields"], "nextPageToken,incompleteSearch,files(id,name)");
        assert_eq!(query["pageSize"], "100");
        for invalid in [
            json!({}), json!({"name":"  "}), json!({"name":"file\nname"}),
            json!({"name":"report","account":"google-drive-other"}),
            json!({"name":"x".repeat(513)}), json!({"name":"\\".repeat(512)}),
        ] {
            assert_eq!(drive_exact_name_resource(&invalid).unwrap_err().0, 400);
        }
    }

    #[test]
    fn drive_exact_name_exposes_only_verified_ids_and_completion() {
        let name = "Exact report";
        let reply = |body| drive_exact_name_result(name, Ok(body));
        assert_eq!(reply(json!({"files":[{"name":name,"id":"file-1","description":"private"}]})),
            json!({"state":"ok","ids":["file-1"],"complete":true}));
        assert_eq!(reply(json!({"files":[]})), json!({"state":"ok","ids":[],"complete":true}));
        for partial in [json!({"files":[],"nextPageToken":"opaque"}),json!({"files":[],"incompleteSearch":true})] {
            assert_eq!(reply(partial), json!({"state":"ok","ids":[],"complete":false}));
        }
        for invalid in [
            json!({}), json!({"files":null}), json!({"files":[],"incompleteSearch":"true"}),
            json!({"files":[],"nextPageToken":false}),
            json!({"files":[{"id":"unrelated","name":"Other report"}]}),
            json!({"files":[{"id":"../../bad","name":name}]}),
        ] {
            assert_eq!(reply(invalid), json!({"state":"unavailable"}));
        }
        let blocked = drive_content::connection_recovery("google-drive", "read", "needs_verification");
        assert_eq!(reply(blocked), json!({"state":"reconnect"}));
        assert_eq!(drive_exact_name_result(name, Err((502, "private error body".into()))), json!({"state":"unavailable"}));
    }

    #[test]
    fn connector_recovery_authorization_binds_exact_filename_before_provider_access() {
        let connection = auth_conn();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let name = "Invoice.pdf";
        let authority = "verified-but-replaced";
        let lookup = json!({"name":name,"authorization_id":authority});
        assert_eq!(drive_exact_name_resource(&lookup).unwrap().2,Some(authority));
        assert_eq!(operation(&db,"google-drive","exact-name","",&Method::Post,lookup).unwrap(),
            json!({"state":"reconnect","authorization_changed":true}));
        assert_eq!(operation(&db,"google-drive","exact-name","",&Method::Post,json!({"name":name})).unwrap(),
            json!({"state":"reconnect"}));
        for invalid in [json!(null),json!("opaque id"),json!("a".repeat(513))] {
            assert_eq!(drive_exact_name_resource(&json!({"name":name,"authorization_id":invalid})).unwrap_err().0,400);
        }
    }

    #[test]
    fn google_scope_upgrade_rejects_partial_grants() {
        let read_only = json!({"scope":GMAIL_READ_SCOPE,"refresh_token":"fixture"});
        assert_eq!(requested_scope_check("gmail", true, false, &read_only).unwrap_err().0, 403);
        assert!(requested_scope_check("gmail", false, false, &read_only).is_ok());
        let send_only = json!({"scope":crate::gmail_send::SCOPE,"refresh_token":"fixture"});
        assert_eq!(requested_scope_check("gmail", true, false, &send_only).unwrap_err().0, 403);
        let combined = format!("{GMAIL_READ_SCOPE} {}", crate::gmail_send::SCOPE);
        assert!(requested_scope_check("gmail", true, false, &json!({"scope":combined,"refresh_token":"fixture"})).is_ok());
        assert_eq!(requested_scope_check("google-calendar", false, false, &read_only).unwrap_err().0, 403);
        assert!(requested_scope_check("google-calendar", false, false, &json!({"scope":CALENDAR_READ_SCOPE})).is_ok());
    }

    #[test]
    fn calendar_timed_events_keep_the_source_offset_and_all_day_dates() {
        let mut result = json!({"items":[
            {"start":{"dateTime":"2026-11-24T09:30:00-08:00","timeZone":"America/Vancouver"},
             "end":{"dateTime":"2026-11-24T10:15:00-08:00"}},
            {"start":{"date":"2026-11-24"},"end":{"date":"2026-11-25"}}
        ]});
        calendar_display_times(&mut result);
        assert_eq!(result["items"][0]["start"]["localDisplayTime"], "2026-11-24 09:30 UTC-08:00");
        assert_eq!(result["items"][0]["end"]["localDisplayTime"], "2026-11-24 10:15 UTC-08:00");
        assert!(result["items"][1]["start"].get("localDisplayTime").is_none());
    }

    #[test]
    fn calendar_read_reports_only_confirmed_google_project_disablement() {
        let account = "google-calendar";
        let resource = "calendars/primary/events?maxResults=10";
        let denial = br#"{"error":{"details":[{"reason":"SERVICE_DISABLED","metadata":{"consumer":"private-project"}}]}}"#;
        let result = calendar_read_response(account, resource, 403, denial).unwrap();
        assert_eq!(result["status"], "provider_disabled");
        let outcome = &result["connector_outcome"];
        assert_eq!(outcome["state"], "provider_disabled");
        assert_eq!(outcome["connector"], "google-calendar");
        assert_eq!(outcome["message"], CALENDAR_API_DISABLED);
        assert!(outcome.get("recovery").is_none());
        assert!(!result.to_string().contains("private-project"));
        assert_eq!(calendar_read_response(account, resource, 403, br#"{"error":{"errors":[{"reason":"insufficientPermissions"}]}}"#).unwrap_err().1,
            "Integration read failed: Provider returned HTTP 403");
        assert_eq!(calendar_read_response(account, resource, 429, denial).unwrap_err().1,
            "Integration read failed: Provider returned HTTP 429");
        let success = calendar_read_response(account, resource, 200, br#"{"items":[],"connector_outcome":{"connector":"google-calendar","state":"provider_disabled"}}"#).unwrap();
        assert_eq!(success, json!({"items":[]}));
    }

    #[test]
    fn calendar_read_surfaces_recovery_for_primary_and_exact_known_secondary_accounts() {
        let connection = disposable_conn();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let account = "google-calendar";
        let secondary = format!("{account}-{}", "a".repeat(32));
        let resource = "calendars/primary/events?maxResults=10";
        let cancel = AtomicBool::new(false);
        let invoke = |args: Value| -> Value {
            let result = crate::ui_tools::integration_read(&db, "main", &args, &cancel).unwrap();
            serde_json::from_str(&result).unwrap()
        };
        let disconnected = invoke(json!({"integration":account,"path":resource}));
        assert_eq!(disconnected["connector_outcome"], calendar_recovery(account,"disconnected")["connector_outcome"]);
        assert_eq!(invoke(json!({"integration":account,"operation":"status"}))["connector_outcome"], Value::Null);
        assert!(read(&db, "main", &secondary, resource, &cancel).is_err());
        assert!(read(&db, "main", account, "calendars/other/events", &cancel).is_err());

        {
            let guard = db.lock().unwrap();
            store::put(&guard,"integration",&secondary,json!({"id":secondary,"agents":["fixture-agent"]})).unwrap();
            crate::ui_credentials::oauth_store(&guard, account, &json!({"access_token":"expired-fixture","expires_in":0}), true, 0).unwrap();
            store::put(&guard, "integration", account, json!({"authorization_id":"original-fixture-auth"})).unwrap();
        }
        let secondary_read = || invoke(json!({"integration":account,"account":secondary,"path":resource}));
        assert_eq!(secondary_read()["connector_outcome"],calendar_recovery(&secondary,"disconnected")["connector_outcome"]);
        assert!(read(&db,"unassigned-agent",&secondary,resource,&cancel).is_err());
        assert_eq!(invoke(json!({"integration":account,"account":secondary,"operation":"status"}))["connector_outcome"],Value::Null);
        {
            let guard = db.lock().unwrap();
            store::put(&guard,"integration",&secondary,json!({"id":secondary,"authorization_id":"expired-secondary"})).unwrap();
        }
        assert_eq!(secondary_read()["connector_outcome"],calendar_recovery(&secondary,"needs_verification")["connector_outcome"]);
        let expired = invoke(json!({"integration":account,"account":account,"path":resource}));
        assert_eq!(expired["connector_outcome"], calendar_recovery(account,"needs_verification")["connector_outcome"]);
        let rejected = calendar_read_response(account, resource, 401, br#"{"error":{"message":"redacted"}}"#).unwrap();
        assert_eq!(rejected["connector_outcome"], expired["connector_outcome"]);
        assert!(!rejected.to_string().contains("redacted"));
        let rejected = calendar_read_response(&secondary,resource,401,b"{}").unwrap();
        assert_eq!(rejected["connector_outcome"],calendar_recovery(&secondary,"needs_verification")["connector_outcome"]);
        let disabled = calendar_read_response(&secondary,resource,403,br#"{"error":{"details":[{"reason":"SERVICE_DISABLED"}]}}"#).unwrap();
        assert_eq!(disabled["connector_outcome"]["account"],secondary);
        assert!(disabled["connector_outcome"].get("recovery").is_none());
    }

    #[test]
    fn google_calendar_shared_callback_does_not_claim_gmail() {
        assert_eq!(callback_id("/api/integrations/gmail/callback?state=calendar.random"), Some("google-calendar"));
        assert_eq!(callback_id("/api/integrations/gmail/callback?state=random"), Some("gmail"));
        assert_eq!(callback_id("/api/integrations/google-calendar/callback?state=random"), Some("google-calendar"));
        assert_eq!(callback_id("/api/integrations/gmail/callback?state=drive.random"), Some("google-drive"));
    }

    #[test]
    fn calendar_sign_in_uses_and_validates_the_registered_callback_path() {
        let connection = auth_conn();
        let shared = "/api/integrations/gmail/callback";
        let dedicated = "/api/integrations/google-calendar/callback";
        store::put(&connection,"oauth-config","gmail",json!({"client_id":"shared-fixture",
            "redirect_uri":format!("https://fixture.example.test{shared}")})).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let account = "google-calendar-44444444444444444444444444444444";
        for (path,wrong) in [(shared,dedicated),(dedicated,shared)] {
            if path == dedicated {
                store::put(&*db.lock().unwrap(),"oauth-config","google-calendar",json!({"client_id":"calendar-fixture",
                    "redirect_uri":format!("https://fixture.example.test{dedicated}")})).unwrap();
            }
            for slot in ["google-calendar", account] {
                let start = start_authorization(&db, slot, &json!({}), slot == account).unwrap();
                let url = url::Url::parse(start["authorization_url"].as_str().unwrap()).unwrap();
                let fields: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(fields["redirect_uri"], format!("https://fixture.example.test{path}"));
                let callback_url = |path| format!("{path}?state={}&error=access_denied", fields["state"]);
                assert_eq!(callback_id(&callback_url(path)), Some(slot));
                assert_eq!(callback(&db, slot, &callback_url(wrong)).unwrap_err().1,
                    "OAuth state belongs to a different callback path");
                assert_eq!(callback(&db, slot, &callback_url(path)).unwrap_err().1,
                    "Authorization was cancelled or denied");
            }
        }
    }

    #[test]
    fn google_callback_receipt_survives_reopen_and_respects_exact_grant_and_scope() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("native.sqlite");
        let open = || {
            let connection = rusqlite::Connection::open(&file).unwrap();
            store::initialize(&connection).unwrap();
            crate::ui_credentials::initialize(&connection).unwrap();
            connection
        };
        let cases = [
            ("gmail", "gmail", GMAIL_READ_SCOPE, false),
            ("gmail", "gmail-11111111111111111111111111111111", GMAIL_READ_SCOPE, false),
            ("google-calendar", "google-calendar", CALENDAR_READ_SCOPE, false),
            ("google-calendar", "google-calendar-33333333333333333333333333333333", CALENDAR_READ_SCOPE, false),
            ("google-drive", "google-drive", DRIVE_READ_SCOPE, false),
            ("google-drive", "google-drive-22222222222222222222222222222222", DRIVE_CONTENT_SCOPE, true),
        ];
        let receipt_action = |provider: &str, slot: &str| if provider == slot {
            "callback-receipt".into()
        } else { format!("accounts/{slot}/callback-receipt") };
        let state = |slot: &str| format!("disposable-oauth-state-for-{slot}");
        let body = |slot: &str| json!({"state_hash":format!("{:x}",Sha256::digest(state(slot).as_bytes()))});
        let get = |db: &Database, provider: &str, slot: &str, payload: Value|
            integration_request(db, provider, &receipt_action(provider,slot), "", &Method::Post, payload);

        let connection = open();
        crate::ui_credentials::use_disposable_key(&connection).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let mut authorities = Vec::new();
        for (index, (provider,slot,scope,drive_content)) in cases.iter().copied().enumerate() {
            let epoch = {
                let connection = db.lock().unwrap();
                let epoch = bump(&connection,slot).unwrap();
                crate::ui_credentials::pending_put(&connection,slot,
                    json!({"state":state(slot),"claimed":true,"generation":epoch,"expires":store::now()+600.0})).unwrap();
                epoch
            };
            assert_eq!(get(&db,provider,slot,body(slot)).unwrap(),json!({"status":"absent"}));
            let token = json!({"access_token":"disposable-access","refresh_token":"disposable-refresh","scope":scope});
            let profile = json!({"emailAddress":format!("{index}@example.test"),"sub":format!("fixture-subject-{index}")});
            let payload = body(slot);
            commit_connected_account(&db,slot,&token,epoch,drive_content,payload["state_hash"].as_str(),&profile).unwrap();
            let connection = db.lock().unwrap();
            assert!(crate::ui_credentials::pending_get(&connection,slot).unwrap().is_none());
            authorities.push(crate::ui_credentials::oauth_authority(&connection,slot).unwrap().unwrap());
        }
        drop(db);

        let db = crate::agent_host::DatabaseState::open(open()).unwrap();
        for ((provider,slot,_,drive_content), authority) in cases.iter().copied().zip(&authorities) {
            assert_eq!(get(&db,provider,slot,body(slot)).unwrap(),
                json!({"status":"committed","authorization_id":authority,"drive_content":drive_content}));
            assert_eq!(get(&db,provider,slot,body("another-account")).unwrap(),json!({"status":"absent"}));
        }
        for invalid in [json!({}),json!({"state_hash":"A".repeat(64)}), json!({"state_hash":"a".repeat(63)}),
            json!({"state_hash":"a".repeat(64),"code":"unexpected"})] {
            assert_eq!(get(&db,"gmail","gmail",invalid).unwrap_err().0,400);
        }
        let (provider,slot,_,_) = *cases.last().unwrap();
        assert_eq!(get(&db,"gmail","gmail",body(slot)).unwrap(),json!({"status":"absent"}));
        let epoch = generation(&*db.lock().unwrap(),"gmail").unwrap();
        let refreshed = json!({"access_token":"disposable-refresh-result","scope":GMAIL_READ_SCOPE});
        let epoch = store_token(&db,"gmail",refreshed.clone(),false,epoch).unwrap();
        assert_eq!(get(&db,"gmail","gmail",body("gmail")).unwrap()["authorization_id"],authorities[0]);
        store_token(&db,"gmail",refreshed,true,epoch).unwrap();
        assert_eq!(get(&db,"gmail","gmail",body("gmail")).unwrap(),json!({"status":"superseded"}));

        let revision = status(&db, slot).unwrap()["credential_revision"].clone();
        integration_request(&db,provider,&format!("accounts/{slot}"),"",&Method::Delete,
            json!({"expected_revision":revision})).unwrap();
        assert_eq!(get(&db,provider,slot,body(slot)).unwrap(),json!({"status":"superseded"}));
    }

    #[test]
    fn disconnect_rejects_a_replaced_credential_and_requires_a_saved_revision() {
        let connection = auth_conn();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let accounts = ["github", "gmail-2890bb71bfe646708c11ead26bc8288d"];
        for account in accounts {
            let old = store_token(&db, account, json!({"access_token":"first-fixture"}), true, 0).unwrap();
            record_profile(&db, account, old, &json!({"login":"original", "emailAddress":"original@example.test"})).unwrap();
            let displayed = status(&db, account).unwrap();
            assert_eq!(displayed["credential_revision"], old);
            let replacement = store_token(&db, account, json!({"access_token":"replacement-fixture"}), true, old).unwrap();
            record_profile(&db, account, replacement, &json!({"login":"replacement", "emailAddress":"replacement@example.test"})).unwrap();
            let provider = service(account);
            let action = if provider == account { String::new() } else { format!("accounts/{account}") };
            for payload in [json!({}), json!({"expected_revision":old})] {
                assert_eq!(integration_request(&db,provider,&action,"",&Method::Delete,payload).unwrap_err().0,409);
                assert_eq!(bearer(&db,account).unwrap(),"replacement-fixture");
                assert_eq!(status(&db,account).unwrap()["credential_revision"],replacement);
            }
            let disconnected = integration_request(&db,provider,&action,"",&Method::Delete,
                json!({"expected_revision":replacement})).unwrap();
            assert_eq!(disconnected["connected"],false);
            assert!(bearer(&db,account).is_err());
        }
    }

    #[test]
    fn account_discovery_enforces_agent_and_repository_grants() {
        let connection = auth_conn();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let work = "github-d149b16f91684462ab7bbbf0fefff707";
        for (id, login, agent) in [("github", "personal", "private-agent"), (work, "work", "researcher")] {
            let revision = store_token(&db, id, json!({"access_token":format!("token-{login}")}), true, 0).unwrap();
            record_profile(&db, id, revision, &json!({"login":login})).unwrap();
            operation(&db, id, "access", "", &Method::Put,
                json!({"agents":[agent],"repositories":[format!("{login}/repo")]})).unwrap();
        }
        let status = read_account_status(&db, "researcher", "github", &json!({})).unwrap();
        assert_eq!(status["accounts"], json!([{"id":work,"login":"work","primary":false,"repositories":["work/repo"]}]));
        assert_eq!(readable(&db, "researcher"), ["github"]);
        operation(&db, "github", "label", "", &Method::Put, json!({"label":"Personal"})).unwrap();
        operation(&db, work, "label", "", &Method::Put, json!({"label":"Work"})).unwrap();
        assert_eq!(resolve_account_label(&db, "researcher", "github", "wOrK").unwrap(), work);
        assert_eq!(resolve_account_label(&db, "researcher", "github", "Personal").unwrap_err().0, 404);
        assert_eq!(operation(&db, work, "label", "", &Method::Put, json!({"label":"personal"})).unwrap_err().0, 409);
        operation(&db, work, "label", "", &Method::Put, json!({"label":""})).unwrap();
        assert_eq!(resolve_account_label(&db, "researcher", "github", "Work").unwrap_err().0, 404);
        assert_eq!(read_account_status(&db, "researcher", "github", &json!({"account":"github"})).unwrap()["accounts"], json!([]));
        assert!(account_for("google-drive", &json!({"account":work})).is_err());
        assert!(account_for(work, &json!({})).is_err());
    }

    #[test]
    fn google_reconnect_requests_offline_consent() {
        let connection = auth_conn();
        for id in ["gmail", "google-calendar", "google-drive", "github"] {
            store::put(&connection, "oauth-config", id, json!({
                "client_id":"pilot", "redirect_uri":"https://example.com/callback"
            })).unwrap();
        }
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        for id in ["gmail", "google-calendar", "google-drive", "github"] {
            let result = start_authorization(&db, id, &json!({}), false).unwrap();
            let url = url::Url::parse(result["authorization_url"].as_str().unwrap()).unwrap();
            let fields: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(fields.get("prompt").map(|v| v.as_ref()), (id != "github").then_some("consent"));
            assert_eq!(fields["access_type"], "offline");
            assert_eq!(fields["code_challenge_method"], "S256");
            assert!(!fields["state"].is_empty());
        }
    }

    #[test]
    fn google_reconnect_requests_the_selected_accounts_previous_scopes_after_an_uncertain_refresh() {
        let connection = disposable_conn();
        store::put(&connection, "oauth-config", "gmail", json!({
            "client_id":"fixture", "redirect_uri":"https://fixture.example.test/api/integrations/gmail/callback"
        })).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let drive = "google-drive-22222222222222222222222222222222";
        let gmail_scope = format!("{GMAIL_READ_SCOPE} {}", crate::gmail_send::SCOPE);
        let cases = [
            ("gmail", "gmail", gmail_scope.as_str(), false, json!({"emailAddress":"mail@example.test","sub":"mail"})),
            ("google-drive", drive, DRIVE_CONTENT_SCOPE, true, json!({"email":"drive@example.test","sub":"drive"})),
        ];
        for (provider, id, scopes, content, profile) in cases {
            let grant = json!({"access_token":"original","refresh_token":"synthetic-refresh","scope":scopes});
            commit_connected_account(&db, id, &grant, 0, content, None, &profile).unwrap();
            {
                let connection = db.lock().unwrap();
                let refresh = crate::ui_credentials::oauth_refresh_begin(&connection, id).unwrap();
                crate::ui_credentials::oauth_refresh_failed(&connection, &refresh).unwrap();
            }
            let offline = status(&db, id).unwrap();
            assert_eq!(offline["needs_reconnect"], true);
            assert_eq!(offline["connected"], false);
            assert_ne!(offline["send_enabled"], true);
            assert_ne!(offline["content_access"], true);
            let action = if id == provider { "connect".into() } else { format!("accounts/{id}/connect") };
            let started = integration_request(&db, provider, &action, "", &Method::Post, json!({})).unwrap();
            let authorization = url::Url::parse(started["authorization_url"].as_str().unwrap()).unwrap();
            let params: std::collections::HashMap<_, _> = authorization.query_pairs().collect();
            let requested = params["scope"].split_whitespace().collect::<Vec<_>>();
            assert!(scopes.split_whitespace().all(|scope| requested.contains(&scope)));
            assert_eq!(params["login_hint"], offline["email"].as_str().unwrap());
        }
        let authorization_scopes = |action: &str, payload: Value| {
            let result = integration_request(&db, "google-drive", action, "", &Method::Post, payload).unwrap();
            let url = url::Url::parse(result["authorization_url"].as_str().unwrap()).unwrap();
            url.query_pairs().find(|(key, _)| key == "scope").unwrap().1.into_owned()
        };
        for (action, payload) in [
            (format!("accounts/{drive}/connect"), json!({"enable_drive_content":false})),
            ("accounts".into(), json!({})),
        ] {
            let scopes = authorization_scopes(&action, payload);
            assert!(scopes.split_whitespace().any(|scope| scope == DRIVE_READ_SCOPE));
            assert!(!scopes.split_whitespace().any(|scope| scope == DRIVE_CONTENT_SCOPE));
        }
    }

    #[test]
    fn google_setup_reuses_registration_with_separate_scopes_and_state() {
        let connection = auth_conn();
        let redirect = "http://localhost:5173/api/integrations/gmail/callback";
        store::put(&connection, "oauth-config", "gmail", json!({
            "client_id":"pilot","redirect_uri":redirect
        })).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        assert_eq!(configuration(&db, "google-calendar").unwrap()["source"], "shared_google_client");
        for id in ["gmail", "google-calendar"] {
            let result = start_authorization(&db, id, &json!({"enable_send":id == "gmail"}), false).unwrap();
            let url = url::Url::parse(result["authorization_url"].as_str().unwrap()).unwrap();
            let fields: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(fields["redirect_uri"], redirect);
            if id == "gmail" {
                let scopes: Vec<_> = fields["scope"].split_whitespace().collect();
                assert!(scopes.contains(&crate::gmail_send::SCOPE));
                assert_eq!(scopes.contains(&"openid"), gmail_identity_endpoint().is_some());
                assert_eq!(fields["include_granted_scopes"], "true");
            } else {
                assert!(fields["scope"].split_whitespace().any(|v| v == CALENDAR_READ_SCOPE));
                assert!(!fields["scope"].contains("gmail"));
                assert!(fields["state"].starts_with(CALENDAR_STATE_PREFIX));
            }
        }
        let result = start_authorization(&db, "gmail", &json!({}), false).unwrap();
        let url = url::Url::parse(result["authorization_url"].as_str().unwrap()).unwrap();
        let fields: std::collections::HashMap<_, _> = url.query_pairs().collect();
        let scopes: Vec<_> = fields["scope"].split_whitespace().collect();
        assert!(scopes.contains(&GMAIL_READ_SCOPE));
        assert!(!scopes.contains(&crate::gmail_send::SCOPE));
        assert_eq!(scopes.contains(&"openid"), gmail_identity_endpoint().is_some());
    }

    #[test]
    fn gmail_historical_subject_requires_explicit_identity_on_the_exact_grant() {
        let db = auth_conn();
        let historical_gmail_subject = |authority: &str| -> Option<String> {
            historical_google_profile(&db, "gmail", authority)
                .unwrap()
                .and_then(|profile| google_subject(&profile["google_subject"]).map(str::to_owned))
        };
        let token = |name| json!({"access_token":name,"scope":GMAIL_READ_SCOPE});
        let first = write_token(&db, "gmail", &token("disposable-first"), true, 0).unwrap();
        let old = crate::ui_credentials::oauth_authority(&db, "gmail").unwrap().unwrap();
        let mailbox = json!({"emailAddress":"same@example.test"});
        write_profile(&db, "gmail", &mailbox).unwrap();
        assert_eq!(historical_gmail_subject(&old), None);
        let profile = |subject| json!({"emailAddress":"same@example.test","sub":subject});
        write_profile(&db, "gmail", &profile("oidc-first")).unwrap();
        assert_eq!(historical_gmail_subject(&old).as_deref(), Some("oidc-first"));
        write_profile(&db, "gmail", &mailbox).unwrap();
        assert_eq!(historical_gmail_subject(&old).as_deref(), Some("oidc-first"));
        assert_eq!(write_profile(&db, "gmail", &profile("oidc-conflict")).unwrap_err().0, 409);

        write_token(&db, "gmail", &token("disposable-fresh"), true, first).unwrap();
        let current = crate::ui_credentials::oauth_authority(&db, "gmail").unwrap().unwrap();
        assert_ne!(current, old);
        write_profile(&db, "gmail", &mailbox).unwrap();
        assert_eq!(historical_gmail_subject(&current), None);
        write_profile(&db, "gmail", &profile("oidc-second")).unwrap();
        assert_eq!(historical_gmail_subject(&current).as_deref(), Some("oidc-second"));
        assert_eq!(historical_gmail_subject(&old).as_deref(), Some("oidc-first"));
        let account = crate::ui_credentials::account_metadata(&db, "gmail").unwrap();
        assert_eq!(account["account_id"], "same@example.test");
        assert!(store::get(&db, "integration", "gmail").unwrap().unwrap()["google_subject"].is_null());
        assert!(!same_account("gmail", &account, &profile_account("gmail", &profile("oidc-first")).unwrap()));
        assert!(profile_account("gmail", &json!({"sub":"oidc-only"})).is_err());
    }

    #[test]
    fn drive_resources_are_limited_to_metadata_reads() {
        assert!(requested_scope_check("google-drive", false, false, &json!({"scope":DRIVE_READ_SCOPE})).is_ok());
        assert!(requested_scope_check("google-drive", false, false, &json!({"scope":GMAIL_READ_SCOPE})).is_err());
        assert!(requested_scope_check("google-drive", false, true, &json!({"scope":DRIVE_READ_SCOPE,"refresh_token":"fixture"})).is_err());
        assert!(requested_scope_check("google-drive", false, true, &json!({"scope":DRIVE_CONTENT_SCOPE})).is_err());
        assert!(requested_scope_check("google-drive", false, true, &json!({"scope":DRIVE_CONTENT_SCOPE,"refresh_token":"fixture"})).is_ok());
        assert!(drive_resource("files?pageSize=20&q=trashed%3Dfalse&fields=files%28id%2Cname%29"));
        assert!(drive_resource("files/Abc_123-x?fields=id%2Cname"));
        for rejected in ["files/../other", "files/a/export", "files/a?alt=media", "files?pageSize=101",
            "files/a?pageToken=abc", "files?pageSize=3&pageSize=2", "files?q=%0a", "changes"] {
            assert!(!drive_resource(rejected), "{rejected}");
        }
        assert!(endpoints("google-drive")["scope"].as_str().unwrap().contains("drive.metadata.readonly"));
    }
    #[test]
    fn drive_reads_require_agent_grant() {
        let conn = auth_conn();
        store::put(&conn,"integration","google-drive",json!({"id":"google-drive","agents":["other"]})).unwrap();
        let db=crate::agent_host::DatabaseState::open(conn).unwrap();
        assert_eq!(read(&db,"research","google-drive","files",&AtomicBool::new(false)).unwrap_err().0,403);
        assert!(!readable(&db,"research").contains(&"google-drive".to_owned()));
    }
    #[test]
    fn calendar_resources_are_strictly_scoped_to_read_only_paths() {
        assert!(calendar_resource("users/me/calendarList?maxResults=20"));
        assert!(calendar_resource("calendars/primary/events?timeMin=2026-01-01T00%3A00%3A00Z&singleEvents=true&maxResults=20"));
        assert!(calendar_resource(&crate::ui_tools::with_page_token(
            "calendars/primary/events",
            &json!({"cursor": "CpYB+abc/123=="}),
        )));
        let gmail_paged = gmail_resource(&json!({"operation": "search", "query": "interview", "cursor": "tok+1"})).unwrap().unwrap();
        assert_eq!(gmail_paged, "messages?q=interview&maxResults=10&pageToken=tok%2B1");
        for rejected in ["calendars/other/events", "calendars/primary", "users/me/calendarList?timeMin=now",
            "calendars/primary/events?maxResults=251", "calendars/primary/events?singleEvents=true&singleEvents=false",
            "calendars/primary/events?alt=media", "calendars/primary/events?timeMin=%0a"] {
            assert!(!calendar_resource(rejected), "{rejected}");
        }
    }
    #[test]
    fn calendar_reads_still_require_the_agent_grant() {
        let conn = auth_conn();
        store::put(&conn,"integration","google-calendar",json!({"id":"google-calendar","agents":["other"]})).unwrap();
        let db=crate::agent_host::DatabaseState::open(conn).unwrap();
        let error=read(&db,"research","google-calendar","calendars/primary/events",&AtomicBool::new(false)).unwrap_err();
        assert_eq!(error.0,403);
        assert!(!readable(&db,"research").contains(&"google-calendar".to_owned()));
    }
    #[test]
    fn gmail_status_distinguishes_connection_from_agent_access() {
        let connection = auth_conn();
        crate::ui_credentials::oauth_store(
            &connection, "gmail", &json!({"access_token":"fixture-token"}), true, 0,
        ).unwrap();
        let authority = crate::ui_credentials::oauth_authority(&connection, "gmail").unwrap();
        store::put(&connection, "integration", "gmail", json!({
            "id":"gmail", "agents":[], "authorization_id":authority
        })).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let result = gmail_read(
            &db, "specialist", &json!({"operation":"search","query":"Seequent"}), &AtomicBool::new(false),
        ).unwrap();
        assert_eq!(gmail_access_for(&db, "main", "gmail").unwrap()["status"], "ready");
        assert_eq!(result["status"], "agent_not_assigned");
        assert!(result["next_step"].as_str().unwrap().contains("save its access"));
    }

    #[test]
    fn gmail_tools_construct_only_supported_resources() {
        assert_eq!(gmail_resource(&json!({"operation":"status"})).unwrap(), None);
        assert_eq!(gmail_resource(&json!({"operation":"search","query":"Seequent & interview"})).unwrap(),
            Some("messages?q=Seequent%20%26%20interview&maxResults=10".into()));
        assert!(gmail_resource(&json!({"operation":"message","id":"../profile"})).is_err());
    }

    #[test]
    fn gmail_attachments_list_named_parts_and_download_inline_or_external_bytes() {
        let message = json!({"payload":{"partId":"","parts":[
            {"partId":"0", "filename":"", "body":{"size":5,"data":"aGVsbG8"}},
            {"partId":"1", "parts":[
                {"partId":"1.0","filename":"same.pdf","body":{"size":3,"attachmentId":"lookup_opaque"}}
            ]},
            {"partId":"mime-2","filename":"same.pdf","body":{"size":2,"data":"-_8="}}
        ]}});
        let metadata = gmail_attachment_metadata(&message);
        assert_eq!(metadata["attachments"].as_array().unwrap().len(), 2);
        assert_eq!(metadata["attachments"][0]["part_id"], "1.0");
        assert!(!metadata.to_string().contains("lookup_opaque"));
        assert!(!metadata.to_string().contains("-_8="));
        assert_eq!(gmail_attachment_with("msg", "1.0", |resource| {
            match resource {
                "messages/msg?format=full" => Ok(message.clone()),
                "messages/msg/attachments/lookup_opaque" => Ok(json!({"size":3,"data":"_-4A"})),
                _ => panic!("unexpected provider GET"),
            }
        }).unwrap(), ("same.pdf".into(), vec![255, 238, 0]));
        assert_eq!(gmail_attachment_with("msg", "mime-2", |resource| {
            assert_eq!(resource, "messages/msg?format=full");
            Ok(message.clone())
        }).unwrap(), ("same.pdf".into(), vec![251, 255]));
    }

    #[test]
    fn gmail_attachment_rejects_mismatched_bytes_invalid_references_and_oversize() {
        let check = |body: Value| {
            gmail_attachment_with("msg", "root", |resource| {
                assert_eq!(resource, "messages/msg?format=full");
                Ok(json!({"payload":{"partId":"","filename":"one.pdf","body":body}}))
            }).unwrap_err()
        };
        assert_eq!(check(json!({"size":3,"data":"QQ"})).0, 502);
        assert_eq!(check(json!({"size":2,"data":"%^&"})).0, 502);
        assert_eq!(check(json!({"size":1,"attachmentId":"bad/id"})).0, 502);
        assert_eq!(check(json!({"size":GMAIL_ATTACHMENT_LIMIT+1,"attachmentId":"large"})).0, 413);
        assert_eq!(gmail_attachment_with("../msg", "root", |_| panic!("invalid message ID was read")).unwrap_err().0, 400);
    }

    #[test]
    fn gmail_send_authority_requires_granted_scope_and_verified_account() {
        let db = crate::agent_host::DatabaseState::open(
            rusqlite::Connection::open_in_memory().unwrap(),
        ).unwrap();
        store::initialize(&db.lock().unwrap()).unwrap();
        store_token(&db, "gmail", json!({"access_token":"send-token","scope":crate::gmail_send::SCOPE}), true, 0).unwrap();
        {
            let c = db.lock().unwrap();
            let mut integration = store::get(&c, "integration", "gmail").unwrap().unwrap();
            let authority = crate::ui_credentials::oauth_authority(&c, "gmail").unwrap().unwrap();
            assert_eq!(integration["send_authority"], authority);
            assert!(crate::gmail_send::permitted(&c, "gmail", None).unwrap().is_none());
            integration["authorization_id"] = json!(authority);
            integration["agents"] = json!(["main"]);
            integration["write_agents"] = json!(["main", "other"]);
            store::put(&c, "integration", "gmail", integration).unwrap();
            assert!(crate::gmail_send::permitted(&c, "gmail", Some("main")).unwrap().is_some());
            assert!(crate::gmail_send::permitted(&c, "gmail", Some("other")).unwrap().is_none());
        }
        store_token(&db, "gmail", json!({"access_token":"readonly-token"}), true, 1).unwrap();
        assert!(crate::gmail_send::permitted(&db.lock().unwrap(), "gmail", None).unwrap().is_none());
    }

    #[test]
    fn gmail_outbox_requires_the_account_that_prepared_each_message() {
        let connection = auth_conn();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let other = "gmail-d149b16f91684462ab7bbbf0fefff707";
        for (id, email) in [("gmail", "primary@example.test"), (other, "work@example.test")] {
            let revision = store_token(&db, id, json!({"access_token":format!("{id}-token"),
                "scope":crate::gmail_send::SCOPE}), true, 0).unwrap();
            record_profile(&db, id, revision, &json!({"emailAddress":email})).unwrap();
            operation(&db, id, "access", "", &Method::Put,
                json!({"agents":["main"], "write_agents":["main"]})).unwrap();
        }
        let draft = json!({"account":other,"to":"recipient@example.test","subject":"Fixture draft",
            "body":"Review this message first.","request_key":"draft-1"});
        let result = crate::gmail_send::prepare(&db, "main", &draft).unwrap();
        let review = format!("outbox/{}", result["id"].as_str().unwrap());
        let primary = crate::gmail_send::route(&db, "gmail", "outbox", &Method::Get).unwrap();
        let secondary = crate::gmail_send::route(&db, other, "outbox", &Method::Get).unwrap();
        assert_eq!(primary["messages"], json!([]));
        assert_eq!(secondary["messages"][0]["message"]["from"], "work@example.test");
        assert_eq!(crate::gmail_send::route(&db, "gmail", &review, &Method::Post).unwrap_err().0, 404);
        assert_eq!(crate::gmail_send::route(&db, "gmail", &format!("{review}/check-delivery"), &Method::Post).unwrap_err().0, 404);
        assert_eq!(crate::gmail_send::route(&db, other, "outbox", &Method::Get).unwrap()["messages"][0]["status"],
            "pending_review");
    }

    #[test]
    fn disconnected_credentials_cannot_be_restored_by_a_late_refresh() {
        let db = crate::agent_host::DatabaseState::open(
            rusqlite::Connection::open_in_memory().unwrap(),
        ).unwrap();
        store::initialize(&db.lock().unwrap()).unwrap();
        store_token(&db, "fixture", json!({"access_token":"first"}), true, 0).unwrap();
        {
            let c = db.lock().unwrap();
            bump(&c, "fixture").unwrap();
            crate::ui_credentials::oauth_disconnect(&c, "fixture").unwrap();
        }
        assert_eq!(
            store_token(&db, "fixture", json!({"access_token":"late"}), false, 1)
                .unwrap_err()
                .0,
            409
        );
        assert!(!crate::ui_credentials::oauth_ready(&db.lock().unwrap(), "fixture").unwrap());
    }
}

fn device_start(db: &Database, id: &str, new_account: bool) -> ApiResult<Value> {
    let config = configuration(db, id)?;
    if config["client_id"].as_str().is_none_or(|v| v.is_empty()) {
        return Err((409, "Configure the GitHub OAuth client ID first".into()));
    }
    let reply = form(
        endpoints(id)["device"].as_str().unwrap_or(""),
        &json!({"client_id":config["client_id"],"scope":endpoints(id)["scope"]}),
    )?;
    let code = store::text(&reply, "device_code", 4096)?;
    let user_code = store::text(&reply, "user_code", 128)?;
    let uri = store::text(&reply, "verification_uri", 2048)?;
    if !url::Url::parse(uri).is_ok_and(|uri| uri.scheme() == "https" && uri.host_str().is_some()
        && uri.username().is_empty() && uri.password().is_none()) {
        return Err((502, "Invalid verification URL".into()));
    }
    let expires = reply["expires_in"]
        .as_f64()
        .unwrap_or(900.0)
        .clamp(30.0, 1800.0);
    let interval = reply["interval"].as_f64().unwrap_or(5.0).clamp(1.0, 60.0);
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let epoch = start_pending(&tx, id, new_account)?;
    let pending = json!({"kind":"device","code":code,"user_code":user_code,"verification_uri":uri,
        "config":config,"expires":store::now()+expires,"interval":interval,"next_poll":0,"generation":epoch});
    let pending = crate::ui_credentials::SecretJson::new(pending);
    crate::ui_credentials::pending_put(&tx,id,(*pending).clone())?;
    tx.commit().map_err(db_error)?;
    Ok(device_public(&pending))
}

fn device_public(pending: &Value) -> Value {
    let remaining = pending["expires"].as_f64().unwrap_or_default() - store::now();
    json!({"ok":true,"flow":pending["generation"],"user_code":pending["user_code"],
        "verification_uri":pending["verification_uri"],"expires_in":remaining.max(0.0),"interval":pending["interval"]})
}

fn device_status(db: &Database, id: &str) -> ApiResult<Value> {
    let c = db.lock().map_err(db_error)?;
    let pending = crate::ui_credentials::pending_get(&c, id)?
        .map(crate::ui_credentials::SecretJson::new)
        .filter(|row| row["kind"] == "device" && row["expires"].as_f64().is_some_and(|expires| expires > store::now()))
        .ok_or((404, "No active GitHub device sign-in.".into()))?;
    Ok(device_public(&pending))
}

fn requested_device_flow(payload: &Value) -> ApiResult<u64> {
    payload["flow"].as_u64().filter(|flow| *flow > 0)
        .ok_or((400, "A GitHub device sign-in identifier is required.".into()))
}

fn device_poll(db: &Database, id: &str, payload: &Value) -> ApiResult<Value> {
    let flow = requested_device_flow(payload)?;
    let pending = {
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        let mut pending = crate::ui_credentials::pending_get(&tx,id)?
            .filter(|v| v["kind"] == "device")
            .filter(|v| v["generation"] == flow)
            .ok_or((409, "Start device sign-in first".into()))?;
        if pending["expires"].as_f64().is_none_or(|v| v < store::now()) {
            bump(&tx, id)?;
            crate::ui_credentials::pending_delete(&tx, id)?;
            tx.commit().map_err(db_error)?;
            return Err((409, "Device sign-in expired".into()));
        }
        let now = store::now();
        if pending["poll_until"].as_u64().is_some_and(|expiry| expiry > now as u64)
            || pending["next_poll"]
            .as_f64()
            .is_some_and(|v| v > now)
        {
            return Ok(json!({"ok":false,"pending":true,"interval":pending["interval"],"detail":"Waiting for authorization"}));
        }
        pending["next_poll"] = json!(now + pending["interval"].as_f64().unwrap_or(5.0));
        // One token exchange per device attempt, including overlapping tabs.
        // The window covers both provider calls and expires if the host stops.
        pending["poll_until"] = json!(now as u64 + 60);
        crate::ui_credentials::pending_put(&tx,id,pending.clone())?;
        tx.commit().map_err(db_error)?;
        crate::ui_credentials::SecretJson::new(pending)
    };
    let outcome = device_exchange(db, id, flow, &pending);
    let restored = (|| {
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        if let Some(mut current) = crate::ui_credentials::pending_get(&tx, id)?.filter(|row|
            row["generation"] == pending["generation"] && row["poll_until"] == pending["poll_until"])
        {
            current["poll_until"] = Value::Null;
            crate::ui_credentials::pending_put(&tx, id, current)?;
        }
        tx.commit().map_err(db_error)
    })();
    outcome.and_then(|reply| restored.map(|()| reply))
}

fn retire_device_flow(db: &Database, id: &str, flow: u64) -> ApiResult<()> {
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let current = store::get(&tx, "oauth-pending", id).map_err(db_error)?.unwrap_or_default();
    if current["kind"] == "device" && current["generation"] == flow {
        bump(&tx, id)?;
        crate::ui_credentials::pending_delete(&tx, id)?;
    }
    tx.commit().map_err(db_error)
}

fn device_exchange(db: &Database, id: &str, flow: u64, pending: &Value) -> ApiResult<Value> {
    let config = configuration(db, id)?;
    if config != pending["config"] {
        retire_device_flow(db, id, flow)?;
        return Err((409, "OAuth client changed; restart sign-in".into()));
    }
    let reply = form(
        endpoints(id)["token"].as_str().unwrap_or(""),
        &json!({"client_id":config["client_id"],"device_code":pending["code"],"grant_type":"urn:ietf:params:oauth:grant-type:device_code"}),
    )?;
    let mut interval = pending["interval"].as_f64().unwrap_or(5.0);
    if reply["error"] == "slow_down" {
        let connection = db.lock().map_err(db_error)?;
        if let Some(mut current) = crate::ui_credentials::pending_get(&connection,id)?
            .filter(|v| v["generation"] == pending["generation"])
        {
            interval = (current["interval"].as_f64().unwrap_or(5.0) + 5.0).min(120.0);
            current["interval"] = json!(interval);
            current["next_poll"] = json!(store::now() + interval);
            crate::ui_credentials::pending_put(&connection,id,current)?;
        }
    }
    if matches!(
        reply["error"].as_str(),
        Some("authorization_pending" | "slow_down")
    ) {
        return Ok(json!({"ok":false,"pending":true,"interval":interval,"detail":"Waiting for authorization"}));
    }
    if reply.get("error").is_some() {
        retire_device_flow(db, id, flow)?;
        return Err((409, "Device sign-in was rejected or expired".into()));
    }
    if let Err(error) = connect_account(db, id, reply, flow, false, None) {
        // The provider has already exchanged the device code. Keep the last
        // verified connection and retire only this attempt.
        retire_device_flow(db, id, flow)?;
        return Err(error);
    }
    status(db, id)
}

fn client_credential(db:&rusqlite::Connection,id:&str,environment:impl FnOnce()->String)->ApiResult<String>{let name=format!("oauth:{id}:client");let secret=ui_settings::secret(db,&name)?;if secret.is_empty()&&!crate::ui_credentials::managed(db,&name)?{Ok(environment())}else{Ok(secret)}}
#[cfg(test)]mod credential_authority_tests {use super::*;#[test]fn revoked_client_secrets_never_select_an_old_environment_value(){let db=rusqlite::Connection::open_in_memory().unwrap();store::initialize(&db).unwrap();crate::ui_credentials::initialize(&db).unwrap();ui_settings::save_secret(&db,"oauth:fixture:client","new-client-secret").unwrap();crate::ui_credentials::delete(&db,"oauth:fixture:client").unwrap();assert!(client_credential(&db,"fixture",||panic!("revocation selected the environment")).unwrap().is_empty());assert_eq!(client_credential(&db,"explicit-source",||"read-only-environment".into()).unwrap(),"read-only-environment");}
#[test]fn new_authorization_cannot_inherit_unverified_account_access(){let db=rusqlite::Connection::open_in_memory().unwrap();store::initialize(&db).unwrap();crate::ui_credentials::initialize(&db).unwrap();crate::ui_credentials::oauth_store(&db,"gmail",&json!({"access_token":"first-token"}),true,0).unwrap();let previous=crate::ui_credentials::oauth_authority(&db,"gmail").unwrap().unwrap();store::put(&db,"integration","gmail",json!({"id":"gmail","agents":["main"],"authorization_id":previous})).unwrap();crate::ui_credentials::oauth_store(&db,"gmail",&json!({"access_token":"new-account-token"}),true,1).unwrap();let current=crate::ui_credentials::oauth_authority(&db,"gmail").unwrap().unwrap();assert_ne!(current,previous);crate::ui_credentials::oauth_store(&db,"gmail",&json!({"access_token":"refreshed-token"}),false,2).unwrap();assert_eq!(crate::ui_credentials::oauth_authority(&db,"gmail").unwrap().unwrap(),current);let db=crate::agent_host::DatabaseState::open(db).unwrap();let denied=read(&db,"main","gmail","profile",&AtomicBool::new(false)).unwrap_err();assert_eq!(denied.0,403);assert!(denied.1.contains("Verify the current OAuth account"));}}

#[cfg(test)]
mod oauth_diagnostic_tests {
    use super::{is_transient_oauth_http, oauth_exchange_error};
    use crate::{ui_credentials, ui_store as store};
    use kageha_core::contracts::credentials::CredentialState;
    use serde_json::json;

    #[test]
    fn recognized_errors_explain_the_required_recovery_without_remote_text() {
        let body = br#"{"error":"invalid_grant","error_description":"secret-token and private@example.test","refresh_token":"secret-refresh"}"#;
        let refresh = oauth_exchange_error(400, body, true);
        assert!(refresh.contains("HTTP 400; provider_error=invalid_grant"));
        assert!(refresh.contains("Reconnect"));
        assert!(!refresh.contains("secret") && !refresh.contains("private@"));
        let authorization = oauth_exchange_error(400, body, false);
        assert!(authorization.contains("new authorization flow"));
        let client = oauth_exchange_error(401, br#"{"error":"invalid_client"}"#, true);
        assert!(client.contains("client configuration"));
    }

    #[test]
    fn unknown_malformed_oversized_and_non_json_bodies_are_never_exposed() {
        for body in [br#"{"error":"secret-token","error_description":"private"}"#.to_vec(),
            b"<html>secret-refresh</html>".to_vec(), b"{".to_vec(),
            vec![b'x'; 16 * 1024 + 1]] {
            assert_eq!(oauth_exchange_error(400, &body, true), "OAuth exchange failed (HTTP 400)");
        }
    }

    #[test]
    fn transient_refresh_errors_are_separated_from_terminal_rejections() {
        assert!(is_transient_oauth_http(503, b"Service Unavailable"));
        assert!(is_transient_oauth_http(502, b"Bad Gateway"));
        assert!(is_transient_oauth_http(429, b"Rate limited"));
        assert!(is_transient_oauth_http(408, b"Timeout"));
        assert!(is_transient_oauth_http(400, br#"{"error":"temporarily_unavailable"}"#));
        assert!(is_transient_oauth_http(400, br#"{"error":"server_error"}"#));
        assert!(!is_transient_oauth_http(400, br#"{"error":"invalid_grant"}"#));
        assert!(!is_transient_oauth_http(401, br#"{"error":"invalid_client"}"#));
        assert!(!is_transient_oauth_http(403, br#"{"error":"access_denied"}"#));
    }

    #[test]
    fn transient_refresh_restore_preserves_google_refresh_token_and_allows_retry() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        ui_credentials::initialize(&db).unwrap();
        ui_credentials::oauth_store(
            &db,
            "gmail",
            &json!({"access_token": "old-access", "refresh_token": "keep-refresh", "expires_in": 1}),
            true,
            0,
        )
        .unwrap();
        let first = ui_credentials::oauth_refresh_begin(&db, "gmail").unwrap();
        assert_eq!(first.refresh_token(), "keep-refresh");
        let restored = ui_credentials::oauth_refresh_abort_transient(&db, &first).unwrap();
        assert_eq!(restored.state, CredentialState::Active);
        assert!(restored.refreshable);
        // A follow-up refresh succeeds with the preserved refresh token.
        let second = ui_credentials::oauth_refresh_begin(&db, "gmail").unwrap();
        assert_eq!(second.refresh_token(), "keep-refresh");
        let finished = ui_credentials::oauth_refresh_finish(
            &db,
            &second,
            &json!({"access_token": "new-access", "expires_in": 3600}),
        )
        .unwrap();
        assert_eq!(finished.state, CredentialState::Active);
        assert!(finished.refreshable);
        let (_, access) = ui_credentials::oauth_access_with_revision(&db, "gmail").unwrap();
        assert_eq!(access, "new-access");
    }
}
