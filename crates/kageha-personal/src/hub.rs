use super::*;
#[path = "workspace.rs"]
mod workspace;
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State},
    routing::{get, post},
    Router,
};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    sync::Arc,
};
use tokio_postgres::{Client, NoTls};
use tower_http::services::ServeDir;

#[derive(Deserialize)]
pub struct Slot {
    pub phone: String,
    pub gateway: String,
    pub token_file: String,
    pub inviter: String,
}
#[derive(Deserialize)]
pub struct Config {
    pub origin: String,
    pub line: String,
    pub frontend: String,
    #[serde(default)]
    pub imessage_signin: bool,
    #[serde(default)]
    pub mac_relay: bool,
    pub workspace: Option<workspace::Settings>,
    pub slots: HashMap<String, Slot>,
}
pub struct Hub {
    pub db: Client,
    pub http: reqwest::Client,
    pub config: Config,
    workspace: Option<workspace::Workspace>,
    tokens: HashMap<String, String>,
    pub signing: Vec<u8>,
    pub linq: String,
    pub linq_api: String,
    pub mac_token: Option<String>,
    verify_api: String,
    twilio: Option<Twilio>,
}
struct Twilio {
    verify: String,
    sid: String,
    auth: String,
}
pub type Shared = Arc<Hub>;
const REFERENCE_VIDEO_LIMIT: usize = 16 * 1024 * 1024;
const REFERENCE_UPLOAD_DATA_LIMIT: usize = REFERENCE_VIDEO_LIMIT.div_ceil(3) * 4;
const REFERENCE_UPLOAD_BODY_LIMIT: usize = REFERENCE_UPLOAD_DATA_LIMIT + 128 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceUpload {
    token: String,
    name: String,
    mime: String,
    data: String,
}

fn reference_upload_too_large() -> Fault {
    Fault(StatusCode::PAYLOAD_TOO_LARGE, "Choose a video up to 16 MiB.")
}

fn store(_: tokio_postgres::Error) -> Fault {
    offline()
}
fn phone(v: &str) -> bool {
    v.starts_with('+') && (8..=16).contains(&v.len()) && v[1..].bytes().all(|n| n.is_ascii_digit())
}
const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS personal_owners(id TEXT PRIMARY KEY, phone TEXT UNIQUE NOT NULL, invite TEXT UNIQUE, expires TIMESTAMPTZ,
 active BOOLEAN DEFAULT false, suspended BOOLEAN DEFAULT false, chat TEXT UNIQUE, last_code TIMESTAMPTZ);
ALTER TABLE personal_owners ADD COLUMN IF NOT EXISTS deletion_requested TIMESTAMPTZ;
CREATE TABLE IF NOT EXISTS personal_challenges(key TEXT PRIMARY KEY,owner TEXT REFERENCES personal_owners ON DELETE CASCADE,expires TIMESTAMPTZ NOT NULL,tries INT DEFAULT 0);
ALTER TABLE personal_challenges ADD COLUMN IF NOT EXISTS proof TEXT;
ALTER TABLE personal_challenges ADD COLUMN IF NOT EXISTS verified_chat TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS personal_challenges_proof ON personal_challenges(proof) WHERE proof IS NOT NULL;
CREATE TABLE IF NOT EXISTS personal_media(owner TEXT REFERENCES personal_owners ON DELETE CASCADE,delivery TEXT,remote_id TEXT,ready BOOLEAN DEFAULT false,PRIMARY KEY(owner,delivery));
CREATE TABLE IF NOT EXISTS personal_linq_inbound(
 owner TEXT REFERENCES personal_owners ON DELETE CASCADE, message TEXT,
 sequence BIGSERIAL NOT NULL, phone TEXT NOT NULL, chat TEXT NOT NULL,
 slot INTEGER, payload TEXT, attempts INTEGER NOT NULL DEFAULT 0,
 retry_at TIMESTAMPTZ NOT NULL DEFAULT now(), claim TEXT, claimed_until TIMESTAMPTZ,
 finished_at TIMESTAMPTZ, failed BOOLEAN NOT NULL DEFAULT false,
 PRIMARY KEY(owner,message), UNIQUE(owner,slot));
CREATE INDEX IF NOT EXISTS personal_linq_inbound_pending ON personal_linq_inbound(owner,sequence) WHERE payload IS NOT NULL;
CREATE TABLE IF NOT EXISTS personal_linq_sends(
 owner TEXT REFERENCES personal_owners ON DELETE CASCADE, delivery TEXT, chat TEXT NOT NULL,
 payload_digest TEXT NOT NULL, receipt TEXT, PRIMARY KEY(owner,delivery));
CREATE TABLE IF NOT EXISTS personal_mac_sends(owner TEXT REFERENCES personal_owners ON DELETE CASCADE,delivery TEXT,claimed_at TIMESTAMPTZ NOT NULL DEFAULT now(),state TEXT NOT NULL DEFAULT 'claimed',receipt TEXT,PRIMARY KEY(owner,delivery));
CREATE TABLE IF NOT EXISTS personal_sessions(key TEXT PRIMARY KEY, owner TEXT REFERENCES personal_owners ON DELETE CASCADE,expires TIMESTAMPTZ NOT NULL);
ALTER TABLE personal_sessions ADD COLUMN IF NOT EXISTS workspace_scope TEXT;
CREATE TABLE IF NOT EXISTS personal_workspace_oauth(service TEXT,session TEXT REFERENCES personal_sessions(key) ON DELETE CASCADE,proof TEXT NOT NULL,expires TIMESTAMPTZ NOT NULL,PRIMARY KEY(service,session));
CREATE TABLE IF NOT EXISTS personal_workspace_pairings(owner TEXT PRIMARY KEY REFERENCES personal_owners ON DELETE CASCADE, proof TEXT NOT NULL, expires TIMESTAMPTZ NOT NULL);";
pub async fn run(args: &[String]) -> std::result::Result<(), Failure> {
    let cfg: Config = serde_json::from_slice(&fs::read(
        args.get(1).ok_or("Provide the private hub config path")?,
    )?)?;
    let mut phones = HashSet::new();
    let mut endpoints = HashSet::new();
    let mut tokens = HashMap::new();
    let mut keys = HashSet::new();
    let public = reqwest::Url::parse(&cfg.origin)?;
    if !phone(&cfg.line)
        || public.scheme() != "https"
        || public.origin().ascii_serialization() != cfg.origin
        || cfg.mac_relay && !cfg.imessage_signin
    {
        return Err("Use HTTPS, a valid messaging line and iMessage sign-in for a Mac relay".into());
    }
    for (id, s) in &cfg.slots {
        let url = reqwest::Url::parse(&s.gateway)?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
        let token = fs::read_to_string(&s.token_file)?.trim().to_string();
        if !phone(&s.phone)
            || s.phone == cfg.line
            || !phones.insert(s.phone.clone())
            || !(url.scheme() == "https" || local && url.scheme() == "http")
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !endpoints.insert(url.origin().ascii_serialization())
            || token.len() < 32
            || !keys.insert(digest(&token))
        {
            return Err("Each owner needs a distinct private gateway, phone and credential".into());
        }
        tokens.insert(id.clone(), token);
    }
    let workspace = cfg.workspace.as_ref().map(|w| workspace::Workspace::load(w, &cfg, &keys)).transpose()?;
    let pg: tokio_postgres::Config = env::var("PERSONAL_DATABASE_URL")?.parse()?;
    if pg.get_hosts().is_empty()||pg.get_hosts().iter().any(|h|matches!(h,tokio_postgres::config::Host::Tcp(s) if !matches!(s.as_str(),"localhost"|"127.0.0.1"|"::1"))){return Err("Connect Postgres over a local socket or encrypted loopback tunnel".into())}
    let (db, io) = pg.connect(NoTls).await?;
    tokio::spawn(async move {
        if io.await.is_err() {
            eprintln!("Personal directory connection closed");
            std::process::exit(1)
        }
    });
    db.batch_execute(SCHEMA).await?;
    let mut linq_api = "https://api.linqapp.com/api/partner/v3".to_string();
    let mut verify_api = "https://verify.twilio.com/v2".to_string();
    if let Ok(fixture) = env::var("PERSONAL_PROVIDER_FIXTURE") {
        let url = reqwest::Url::parse(&fixture)?;
        if !cfg!(debug_assertions) || url.scheme() != "http" || url.host_str() != Some("127.0.0.1")
        {
            return Err("Provider fixtures require a debug build and numeric loopback".into());
        }
        linq_api = fixture.clone();
        verify_api = fixture;
    }
    if args[0] != "hub" {
        let id = args.get(2).ok_or("Provide an owner ID")?;
        let private = |route: &str| -> std::result::Result<reqwest::RequestBuilder, Failure> {
            let slot = cfg.slots.get(id).ok_or("Unknown owner slot")?;
            Ok(client()
                .post(format!(
                    "{}/hosted/{route}",
                    slot.gateway.trim_end_matches('/')
                ))
                .bearer_auth(&tokens[id])
                .header("x-personal-owner", &slot.phone)
                .json(&json!({})))
        };
        match args[0].as_str() {
            "pair-workspace" => {
                workspace.as_ref().ok_or("Enable a single-owner workspace first")?.issue(&db, id).await?;
            }
            "status" => {
                let row=db.query_one("SELECT active,suspended,deletion_requested IS NOT NULL FROM personal_owners WHERE id=$1",&[id]).await?;
                let metrics = private("metrics")?
                    .send()
                    .await?
                    .error_for_status()?
                    .json::<Value>()
                    .await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"enrolled":row.get::<_,bool>(0),"suspended":row.get::<_,bool>(1),"deletion_requested":row.get::<_,bool>(2),"metrics":metrics})
                    )?
                );
            }
            "invite" => {
                let slot = cfg.slots.get(id).ok_or("Unknown owner slot")?;
                let token = secret();
                if db.execute("INSERT INTO personal_owners(id,phone,invite,expires) VALUES($1,$2,$3,now()+interval '7 days') ON CONFLICT(id) DO UPDATE SET invite=excluded.invite, expires=excluded.expires WHERE NOT personal_owners.active AND NOT personal_owners.suspended AND personal_owners.phone=excluded.phone",&[id,&slot.phone,&digest(&token)]).await?!=1{return Err("This owner is active, suspended or has changed phone".into())}
                println!("{}/personal/#invite={}", cfg.origin, token);
            }
            "suspend" => {
                if db
                    .execute(
                        "UPDATE personal_owners SET suspended=true,invite=NULL WHERE id=$1",
                        &[id],
                    )
                    .await?
                    != 1
                {
                    return Err("Unknown owner".into());
                }
                private("suspend")?.send().await?.error_for_status()?;
            }
            "remove" => {
                let suspended = db
                    .query_opt(
                        "SELECT 1 FROM personal_owners WHERE id=$1 AND suspended",
                        &[id],
                    )
                    .await?;
                if suspended.is_none() {
                    return Err("Suspend the owner before removal".into());
                }
                for row in db.query("SELECT DISTINCT remote_id FROM personal_media WHERE owner=$1 AND remote_id IS NOT NULL",&[id]).await?{
                    let remote=uuid::Uuid::parse_str(row.get::<_,&str>(0))?;
                    let res=client().delete(format!("{linq_api}/attachments/{remote}")).bearer_auth(env::var("LINQ_API_TOKEN")?).send().await?;
                    if res.status()!=StatusCode::NOT_FOUND{res.error_for_status()?;}
                }
                if db
                    .execute(
                        "DELETE FROM personal_owners WHERE id=$1 AND suspended",
                        &[id],
                    )
                    .await?
                    != 1
                {
                    return Err("Suspend the owner before removing their directory record".into());
                }
            }
            _ => unreachable!(),
        }
        return Ok(());
    }
    use base64::Engine;
    let (signing, linq, mac_token) = if cfg.mac_relay {
        let token = env::var("PERSONAL_MAC_RELAY_TOKEN")?;
        if token.len() < 32 || keys.contains(&digest(&token)) {
            return Err("Provide a distinct Mac relay credential".into());
        }
        (Vec::new(), String::new(), Some(token))
    } else {
        let signing = env::var("LINQ_WEBHOOK_SECRET")?;
        let signing = base64::engine::general_purpose::STANDARD.decode(
            signing.strip_prefix("whsec_").ok_or("Expected whsec_ signing secret")?,
        )?;
        if signing.len() < 16 {
            return Err("Invalid signing secret".into());
        }
        (signing, env::var("LINQ_API_TOKEN")?, None)
    };
    let assets = cfg.frontend.clone();
    let twilio = if cfg.imessage_signin {
        None
    } else {
        Some(Twilio {
            verify: env::var("TWILIO_VERIFY_SERVICE")?,
            sid: env::var("TWILIO_ACCOUNT_SID")?,
            auth: env::var("TWILIO_AUTH_TOKEN")?,
        })
    };
    let s = Arc::new(Hub {
        db,
        http: client(),
        config: cfg,
        workspace,
        tokens,
        signing,
        linq_api,
        verify_api,
        linq,
        mac_token,
        twilio,
    });
    if !s.config.mac_relay {
        tokio::spawn(super::linq::dispatch(s.clone(), pg));
        tokio::spawn(super::linq::dispatch_inbound(s.clone()));
    }
    let app = Router::new()
        .route("/api/personal/invite", post(invite_info))
        .route("/api/personal/start", post(start))
        .route("/api/personal/verify", post(verify))
        .route("/api/personal/logout", post(logout))
        .route("/api/personal/desk", post(desk))
        .route(
            "/api/personal/reference-upload",
            post(reference_upload).layer(DefaultBodyLimit::max(REFERENCE_UPLOAD_BODY_LIMIT)),
        )
        .route("/api/personal/files/{id}", get(file))
        .route("/api/personal/instagram-preview/{id}/{index}", get(instagram_preview))
        .route("/api/personal/instagram-media/{slot}/{token}", get(instagram_media))
        .route("/api/integrations/{service}/callback", get(google_return))
        .route("/hooks/linq", post(super::linq::webhook))
        .route("/hooks/mac", post(super::mac::relay).layer(DefaultBodyLimit::max(24 * 1024 * 1024)))
        .route("/hooks/mac/attachment", post(super::mac::attachment))
        .route("/api/personal/pair-workspace", post(workspace::pair))
        .nest_service("/personal", ServeDir::new(assets))
        .fallback(workspace::relay)
        .layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        ))
        .layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
            axum::http::header::REFERRER_POLICY,
            axum::http::HeaderValue::from_static("no-referrer"),
        ))
        .with_state(s);
    axum::serve(
        tokio::net::TcpListener::bind((
            "127.0.0.1",
            env::var("PERSONAL_HUB_PORT")
                .unwrap_or_else(|_| "8893".into())
                .parse::<u16>()?,
        ))
        .await?,
        app,
    )
    .await?;
    Ok(())
}
impl Hub {
    pub async fn gateway(&self, id: &str, path: &str, v: &Value) -> Result<reqwest::Response> {
        let slot = self.config.slots.get(id).ok_or_else(denied)?;
        let request = self
            .http
            .post(format!(
                "{}/hosted/{}",
                slot.gateway.trim_end_matches('/'),
                path
            ))
            .bearer_auth(&self.tokens[id])
            .header("x-personal-owner", &slot.phone)
            .header("x-personal-slot", id)
            .json(v);
        // Video validation at the owner gateway has its own 20-second bound.
        let request = if path == "reference-upload" {
            request.timeout(Duration::from_secs(30))
        } else {
            request
        };
        let res = request
            .send()
            .await
            .map_err(|_| offline())?;
        match res.status().as_u16() {
            200 => Ok(res),
            403 if matches!(path, "delivery-video" | "reference-upload") => Err(denied()),
            409 => Err(conflict()),
            410 => Err(Fault(
                StatusCode::GONE,
                "This private link expired. Ask your assistant for a fresh copy.",
            )),
            404 => Err(Fault(StatusCode::NOT_FOUND, "This item is unavailable.")),
            400 => Err(invalid()),
            413 if path == "reference-upload" => Err(reference_upload_too_large()),
            _ => Err(offline()),
        }
    }
}
fn same_origin(s: &Hub, h: &HeaderMap) -> Result<()> {
    if h.get("origin").and_then(|v| v.to_str().ok()) != Some(s.config.origin.as_str()) {
        return Err(denied());
    }
    Ok(())
}
async fn invite_info(State(s): State<Shared>, Json(v): Json<Value>) -> Result<Json<Value>> {
    let row =
        s.db.query_opt(
            "SELECT id FROM personal_owners WHERE invite=$1 AND expires>now() AND NOT suspended",
            &[&digest(field(&v, "invite", 80)?)],
        )
        .await
        .map_err(store)?
        .ok_or_else(denied)?;
    let slot = s
        .config
        .slots
        .get(row.get::<_, &str>(0))
        .ok_or_else(denied)?;
    Ok(Json(json!({"inviter":slot.inviter})))
}
async fn start(State(s): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Result<Json<Value>> {
    same_origin(&s, &h)?;
    let phone = field(&v, "phone", 16)?;
    let token = digest(v["invite"].as_str().unwrap_or(""));
    let challenge = secret();
    let row=s.db.query_opt("UPDATE personal_owners SET last_code=now() WHERE phone=$1 AND NOT suspended AND (active OR (invite=$2 AND expires>now())) AND (last_code IS NULL OR last_code<now()-interval '60 seconds') RETURNING id",&[&phone,&token]).await.map_err(store)?;
    if s.config.imessage_signin {
        let proof = uuid::Uuid::new_v4().simple().to_string();
        if let Some(row) = row {
            s.db.execute("INSERT INTO personal_challenges(key,owner,expires,proof) VALUES($1,$2,now()+interval '10 minutes',$3)",
                &[&digest(&challenge),&row.get::<_, &str>(0),&digest(&proof)]).await.map_err(store)?;
        }
        return Ok(Json(
            json!({"challenge":challenge,"line":s.config.line,"message":format!("Sign in to my Kageha desk {proof}")}),
        ));
    }
    let twilio = s.twilio.as_ref().ok_or_else(offline)?;
    if let Some(row) = row {
        let owner: &str = row.get(0);
        let response = s
            .http
            .post(format!(
                "{}/Services/{}/Verifications",
                s.verify_api, twilio.verify
            ))
            .basic_auth(&twilio.sid, Some(&twilio.auth))
            .form(&[("To", phone), ("Channel", "sms")])
            .send()
            .await
            .map_err(|_| offline())?;
        if !response.status().is_success() {
            return Err(offline());
        }
        s.db.execute(
            "INSERT INTO personal_challenges(key,owner,expires,tries) VALUES($1,$2,now()+interval '10 minutes',0)",
            &[&digest(&challenge), &owner],
        )
        .await
        .map_err(store)?;
    }
    Ok(Json(json!({"challenge":challenge})))
}
async fn verify(State(s): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Result<Response> {
    same_origin(&s, &h)?;
    let key = digest(field(&v, "challenge", 80)?);
    if s.config.imessage_signin {
        return finish_signin(&s, &key).await;
    }
    let twilio = s.twilio.as_ref().ok_or_else(offline)?;
    let code = field(&v, "code", 10)?;
    if !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let row=s.db.query_opt("UPDATE personal_challenges c SET tries=tries+1 FROM personal_owners o WHERE c.key=$1 AND c.owner=o.id AND c.expires>now() AND c.proof IS NULL AND c.tries<5 AND NOT o.suspended AND (o.active OR o.expires>now()) RETURNING o.phone,o.id",&[&key]).await.map_err(store)?.ok_or_else(denied)?;
    let phone: &str = row.get(0);
    let id: &str = row.get(1);
    if s.config
        .slots
        .get(id)
        .is_none_or(|slot| slot.phone != phone)
    {
        return Err(denied());
    }
    let check = s
        .http
        .post(format!(
            "{}/Services/{}/VerificationCheck",
            s.verify_api, twilio.verify
        ))
        .basic_auth(&twilio.sid, Some(&twilio.auth))
        .form(&[("To", phone), ("Code", code)])
        .send()
        .await
        .map_err(|_| offline())?;
    if !check.status().is_success()
        || check.json::<Value>().await.map_err(|_| offline())?["status"] != "approved"
    {
        return Err(denied());
    }
    finish_signin(&s, &key).await
}
async fn finish_signin(s: &Hub, key: &str) -> Result<Response> {
    let session = secret();
    let owners: Vec<&str> = s.config.slots.keys().map(String::as_str).collect();
    let phones: Vec<&str> = owners
        .iter()
        .map(|id| s.config.slots[*id].phone.as_str())
        .collect();
    let issued = s.db.execute("WITH consumed AS (
        DELETE FROM personal_challenges c USING personal_owners o
        WHERE c.key=$1 AND c.expires>now() AND o.id=c.owner AND NOT o.suspended
        AND (o.active OR o.expires>now()) AND (o.id,o.phone) IN (SELECT * FROM unnest($4::text[],$5::text[]))
        AND (CASE WHEN $3 THEN c.proof IS NOT NULL AND c.verified_chat IS NOT NULL
            AND (o.chat IS NULL OR o.chat=c.verified_chat) ELSE c.proof IS NULL END)
        RETURNING c.owner,c.verified_chat
    ), enrolled AS (UPDATE personal_owners SET active=true,invite=NULL,chat=coalesce(personal_owners.chat,consumed.verified_chat)
        FROM consumed WHERE id=consumed.owner AND NOT suspended RETURNING id)
    INSERT INTO personal_sessions(key,owner,expires) SELECT $2,id,now()+interval '7 days' FROM enrolled",
        &[&key,&digest(&session),&s.config.imessage_signin,&owners,&phones]).await.map_err(store)?;
    if issued != 1 {
        return Err(denied());
    }
    Ok(([("set-cookie",format!("__Host-personal={session}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=604800"))],Json(json!({"line":s.config.line}))).into_response())
}
fn cookie(h: &HeaderMap) -> Result<String> {
    let raw = h
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.split(';')
                .find_map(|v| v.trim().strip_prefix("__Host-personal="))
        })
        .ok_or_else(denied)?;
    Ok(digest(raw))
}
async fn owner(s: &Hub, h: &HeaderMap) -> Result<String> {
    let row=s.db.query_opt("SELECT o.id,o.phone FROM personal_sessions s JOIN personal_owners o ON o.id=s.owner WHERE s.key=$1 AND s.expires>now() AND o.active AND NOT o.suspended",&[&cookie(h)?]).await.map_err(store)?.ok_or_else(denied)?;
    let id: String = row.get(0);
    if s.config
        .slots
        .get(&id)
        .is_none_or(|slot| slot.phone != row.get::<_, &str>(1))
    {
        return Err(denied());
    }
    Ok(id)
}
async fn logout(State(s): State<Shared>, h: HeaderMap) -> Result<Response> {
    same_origin(&s, &h)?;
    s.db.execute(
        "DELETE FROM personal_sessions WHERE key=$1",
        &[&cookie(&h)?],
    )
    .await
    .map_err(store)?;
    Ok((
        [(
            "set-cookie",
            "__Host-personal=; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
        )],
        Json(json!({})),
    )
        .into_response())
}
// Google returns by a top-level cross-site navigation. Resume in the owner desk,
// which checks the browser's pending state and posts using the strict session cookie.
async fn google_return(
    State(s): State<Shared>,
    Path(callback_service): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response> {
    let service = google_callback_service(&callback_service, query.get("state").map(String::as_str));
    if !matches!(service, "gmail" | "google-calendar" | "google-drive" | "instagram") {
        return Err(invalid());
    }
    if service != "instagram" && workspace::finish_oauth(&s, service, &callback_service, &query).await? {
        return Ok(axum::response::Redirect::to("/personal/#workspace").into_response());
    }
    let mut fragment = reqwest::Url::parse("https://localhost/").map_err(|_| invalid())?;
    {
        let mut pairs = fragment.query_pairs_mut();
        if service == "instagram" {
            pairs.append_pair("instagram", "1");
        } else {
            pairs.append_pair("google", service);
        }
        for (name, limit) in [("state", 200), ("code", 2048), ("error", 128)] {
            if let Some(value) = query.get(name).filter(|v| v.len() <= limit) {
                pairs.append_pair(name, value);
            }
        }
    }
    Ok(
        axum::response::Redirect::to(&format!("/personal/#{}", fragment.query().unwrap_or("")))
            .into_response(),
    )
}

fn google_callback_service<'a>(path: &'a str, state: Option<&str>) -> &'a str {
    let Some((account, _)) = state.filter(|_| path == "gmail").and_then(|state| state.split_once('.')) else {
        return path;
    };
    for (provider, primary) in [("google-calendar", "calendar"), ("google-drive", "drive")] {
        if account == primary || account.strip_prefix(provider).and_then(|suffix| suffix.strip_prefix('-'))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())) {
            return provider;
        }
    }
    path
}

#[cfg(test)]
#[test]
fn shared_google_return_selects_exact_secondary_calendar_service() {
    for (state, service) in [
        ("google-calendar-0123456789abcdef0123456789abcdef.state", "google-calendar"),
        ("google-calendar-xyz.state", "gmail"),
        ("calendar.state", "google-calendar"),
        ("google-drive-0123456789abcdef0123456789abcdef.state", "google-drive"),
        ("gmail-0123456789abcdef0123456789abcdef.state", "gmail"),
    ] {
        assert_eq!(google_callback_service("gmail",Some(state)),service);
        assert_eq!(google_callback_service("google-calendar",Some(state)),"google-calendar");
    }
}
async fn desk(State(s): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Result<Json<Value>> {
    same_origin(&s, &h)?;
    let id = owner(&s, &h).await?;
    if v["op"] == "request_deletion" {
        if v["confirm"] != "DELETE" {
            return Err(invalid());
        }
        s.db.execute("UPDATE personal_owners SET suspended=true,invite=NULL,deletion_requested=now() WHERE id=$1",&[&id]).await.map_err(store)?;
        // Suspension is durable even while a private instance is offline.
        let _ = s.gateway(&id, "suspend", &json!({})).await;
        return Ok(Json(json!({"deletion_requested":true})));
    }
    let mut response = s
        .gateway(&id, "desk", &v)
        .await?
        .json::<Value>()
        .await
        .map_err(|_| offline())?;
    if v["op"] == "list" && s.workspace.is_some() {
        response["workspace"] = json!(workspace::paired(&s, &id, &h).await?);
    }
    response["line"] = json!(s.config.line);
    Ok(Json(response))
}
async fn reference_upload(State(s): State<Shared>, request: Request) -> Result<Json<Value>> {
    same_origin(&s, request.headers())?;
    let id = owner(&s, request.headers()).await?;
    let Json(upload) = Json::<ReferenceUpload>::from_request(request, &s)
        .await
        .map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                reference_upload_too_large()
            } else {
                invalid()
            }
        })?;
    if upload.data.len() > REFERENCE_UPLOAD_DATA_LIMIT {
        return Err(reference_upload_too_large());
    }
    s.gateway(&id, "reference-upload", &json!({
        "token": upload.token, "name": upload.name, "mime": upload.mime, "data": upload.data,
    })).await?
        .json::<Value>()
        .await
        .map(Json)
        .map_err(|_| offline())
}

async fn file(State(s): State<Shared>, h: HeaderMap, Path(id): Path<String>) -> Result<Response> {
    let owner = match owner(&s, &h).await {
        Ok(id) => id,
        Err(Fault(StatusCode::FORBIDDEN, _))
            if id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-' || c == b'_') =>
        {
            return Ok(
                axum::response::Redirect::to(&format!("/personal/#file={id}")).into_response(),
            )
        }
        Err(e) => return Err(e),
    };
    let file = s.gateway(&owner, "file", &json!({"id":id})).await?;
    let mime = file
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = file.bytes().await.map_err(|_| offline())?;
    Ok(([("content-type",mime.as_str()),("x-content-type-options","nosniff"),("content-security-policy","sandbox; default-src 'none'; img-src data:; style-src 'unsafe-inline'; form-action 'none'; frame-ancestors 'none'")],Body::from(bytes)).into_response())
}

async fn instagram_preview(
    State(s): State<Shared>,
    h: HeaderMap,
    Path((id, index)): Path<(String, u8)>,
) -> Result<Response> {
    let owner = owner(&s, &h).await?;
    let id = uuid::Uuid::parse_str(&id).map_err(|_| invalid())?;
    instagram_jpeg(&s, &owner, "instagram-preview", json!({"id":id.to_string(),"index":index})).await
}
async fn instagram_media(
    State(s): State<Shared>,
    Path((slot, file)): Path<(String, String)>,
) -> Result<Response> {
    let missing = || Fault(StatusCode::NOT_FOUND, "This image is unavailable.");
    let token = file.strip_suffix(".jpg").ok_or_else(missing)?;
    if token.len() != 43 || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || !s.config.slots.contains_key(&slot) {
        return Err(missing());
    }
    let active = s.db.query_opt(
        "SELECT 1 FROM personal_owners WHERE id=$1 AND active AND NOT suspended", &[&slot],
    ).await.map_err(store)?;
    if active.is_none() {
        return Err(missing());
    }
    instagram_jpeg(&s, &slot, "instagram-media", json!({"token":token})).await
}
async fn instagram_jpeg(s: &Hub, owner: &str, route: &str, query: Value) -> Result<Response> {
    let response = s.gateway(owner, route, &query).await?;
    let bytes = response.bytes().await.map_err(|_| offline())?;
    Ok(([
        ("content-type", "image/jpeg"),
        ("x-content-type-options", "nosniff"),
        ("content-security-policy", "default-src 'none'; frame-ancestors 'none'"),
    ], Body::from(bytes)).into_response())
}
