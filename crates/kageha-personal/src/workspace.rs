//! Optional full native WebUI for a self-hosted, single-owner installation.
use super::*;
use axum::extract::Request;
use axum::http::{header, Method};
use hmac::{Hmac, Mac};
use sha2::Sha256;

#[derive(Deserialize)]
pub struct Settings {
    owner: String,
    backend: String,
    token_file: String,
}

pub struct Workspace {
    owner: String,
    origin: String,
    cookie: String,
    scope: String,
    client: reqwest::Client,
}

impl Workspace {
    pub fn load(
        w: &Settings,
        cfg: &Config,
        other_keys: &HashSet<String>,
    ) -> std::result::Result<Self, Failure> {
        let url = reqwest::Url::parse(&w.backend)?;
        if cfg.slots.len() != 1
            || !cfg.slots.contains_key(&w.owner)
            || url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || url.origin().ascii_serialization() != w.backend
        {
            return Err("The full workspace requires one owner and a dedicated numeric loopback backend origin".into());
        }
        let token = fs::read_to_string(&w.token_file)?;
        let token = token.trim();
        if token.len() < 32 || other_keys.contains(&digest(token)) {
            return Err("Provide the private native backend token file".into());
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(token.as_bytes())?;
        mac.update(b"kageha-webui-session-v1");
        let signed = hex::encode(mac.finalize().into_bytes());
        let scope = digest(&format!(
            "{}/{}/{}/{signed}",
            cfg.origin, w.owner, w.backend
        ));
        Ok(Self {
            owner: w.owner.clone(),
            origin: w.backend.clone(),
            scope,
            cookie: format!("kageha_auth={signed}"),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .read_timeout(Duration::from_secs(180))
                .build()?,
        })
    }

    pub async fn issue(&self, db: &Client, id: &str) -> std::result::Result<(), Failure> {
        if self.owner != id {
            return Err("Unknown workspace owner".into());
        }
        let code = uuid::Uuid::new_v4().simple().to_string()[..16].to_owned();
        let proof = digest(&format!("{}:{code}", self.scope));
        let changed = db.execute("INSERT INTO personal_workspace_pairings(owner,proof,expires)
            SELECT id,$2,now()+interval '10 minutes' FROM personal_owners WHERE id=$1 AND active AND NOT suspended
            ON CONFLICT(owner) DO UPDATE SET proof=excluded.proof,expires=excluded.expires", &[&id,&proof]).await?;
        if changed != 1 {
            return Err("Enroll the owner before pairing a workspace".into());
        }
        println!("{code}");
        Ok(())
    }
}

pub async fn paired(s: &Hub, id: &str, h: &HeaderMap) -> Result<bool> {
    let Some(w) = &s.workspace else {
        return Ok(false);
    };
    if id != w.owner {
        return Ok(false);
    }
    Ok(s.db.query_opt("SELECT 1 FROM personal_sessions WHERE key=$1 AND owner=$2 AND workspace_scope=$3 AND expires>now()",
        &[&cookie(h)?,&id,&w.scope]).await.map_err(store)?.is_some())
}

pub async fn pair(
    State(s): State<Shared>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    same_origin(&s, &h)?;
    let id = owner(&s, &h).await?;
    let w = s
        .workspace
        .as_ref()
        .filter(|w| w.owner == id)
        .ok_or_else(denied)?;
    let code = field(&v, "code", 16)?;
    if code.len() != 16 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let proof = digest(&format!("{}:{}", w.scope, code.to_ascii_lowercase()));
    let changed = s.db.execute("WITH used AS (DELETE FROM personal_workspace_pairings WHERE owner=$1 AND proof=$2 AND expires>now() RETURNING owner)
        UPDATE personal_sessions s SET workspace_scope=$4 FROM used WHERE s.key=$3 AND s.owner=used.owner AND s.expires>now()",
        &[&id,&proof,&cookie(&h)?,&w.scope]).await.map_err(store)?;
    if changed != 1 {
        return Err(Fault(
            StatusCode::FORBIDDEN,
            "That workspace code has expired or was already used.",
        ));
    }
    Ok(Json(json!({"paired":true})))
}

// Google returns in a new tab without the Strict browser cookie. Only a state
// observed on an authenticated native connect response may use this path.
// Native OAuth independently verifies its expiring state and PKCE verifier.
pub async fn finish_oauth(s: &Hub, service: &str, callback_service: &str, query: &HashMap<String, String>) -> Result<bool> {
    let Some(w) = &s.workspace else {
        return Ok(false);
    };
    let Some(state) = query
        .get("state")
        .filter(|v| !v.is_empty() && v.len() <= 200)
    else {
        return Ok(false);
    };
    let proof = digest(state);
    let claimed = s.db.execute("DELETE FROM personal_workspace_oauth a USING personal_sessions b, personal_owners o
        WHERE a.service=$1 AND a.proof=$2 AND a.expires>now() AND a.session=b.key AND b.expires>now() AND b.workspace_scope=$3
        AND b.owner=o.id AND o.id=$4 AND o.phone=$5 AND o.active AND NOT o.suspended",
        &[&service,&proof,&w.scope,&w.owner,&s.config.slots[&w.owner].phone]).await.map_err(store)?;
    if claimed == 0 {
        return Ok(false);
    }
    let mut url = reqwest::Url::parse(&format!("{}/api/integrations/{callback_service}/callback", w.origin))
        .map_err(|_| invalid())?;
    {
        let mut params = url.query_pairs_mut();
        params.append_pair("state", state);
        for (key, limit) in [("code", 2048), ("error", 128)] {
            if let Some(v) = query.get(key).filter(|v| v.len() <= limit) {
                params.append_pair(key, v);
            }
        }
    }
    let response = w
        .client
        .get(url)
        .header(header::COOKIE, &w.cookie)
        .send()
        .await
        .map_err(|_| offline())?;
    if !response.status().is_success() {
        return Err(Fault(
            StatusCode::BAD_REQUEST,
            "Sign-in did not finish. Open your workspace and connect again.",
        ));
    }
    Ok(true)
}

fn workspace_signin(query: Option<&str>) -> String {
    let mut source = reqwest::Url::parse("https://localhost/").expect("valid URL");
    source.set_query(query);
    let mut safe = source.clone();
    safe.set_query(None);
    {
        let mut params = safe.query_pairs_mut();
        params.append_pair("workspace", "");
        for (key, value) in source.query_pairs() {
            let valid = match key.as_ref() {
                "session" | "turn" | "workItem" => {
                    !value.is_empty()
                        && value.len() <= 128
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                }
                "focus" => matches!(value.as_ref(), "question" | "result"),
                _ => false,
            };
            if valid {
                params.append_pair(&key, &value);
            }
        }
    }
    format!(
        "/personal/#{}",
        safe.query()
            .unwrap_or("workspace")
            .replacen("workspace=", "workspace", 1)
    )
}

pub async fn relay(State(s): State<Shared>, request: Request) -> Result<Response> {
    let missing = || Fault(StatusCode::NOT_FOUND, "Page unavailable.");
    let w = s.workspace.as_ref().ok_or_else(missing)?;
    let path = request.uri().path();
    let entry = matches!(path, "/" | "/workspace" | "/workspace/");
    let asset = path.starts_with("/assets/")
        || matches!(
            path,
            "/favicon.svg" | "/favicon.ico" | "/gemini-live-worklet.js"
        );
    let data = path.starts_with("/api/") && !path.starts_with("/api/personal/")
        || path.starts_with("/chats/");
    if !entry && !asset && !data {
        return Err(missing());
    }
    let h = request.headers();
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::POST | Method::PUT | Method::DELETE | Method::PATCH
    ) {
        return Err(invalid());
    }
    let method = request.method().clone();
    if !matches!(method, Method::GET | Method::HEAD) {
        if !data {
            return Err(invalid());
        }
        same_origin(&s, h)?;
    }
    let document_entry = entry && method == Method::GET
        && h.get("sec-fetch-mode").is_some_and(|v| v == "navigate")
        && h.get("sec-fetch-dest").is_some_and(|v| v == "document");
    if (!document_entry && h.get("sec-fetch-site")
        .is_some_and(|v| v == "cross-site" || v == "same-site"))
        || h.get(header::ORIGIN)
            .is_some_and(|v| v.as_bytes() != s.config.origin.as_bytes())
        || h.contains_key("service-worker")
    {
        return Err(denied());
    }
    let signin_location = entry.then(|| workspace_signin(request.uri().query()));
    let signin = || axum::response::Redirect::to(signin_location.as_deref().unwrap_or("/personal/#workspace")).into_response();
    let id = match owner(&s, h).await {
        Err(Fault(StatusCode::FORBIDDEN, _)) if entry => return Ok(signin()),
        result => result?,
    };
    if !paired(&s, &id, h).await? {
        return if entry { Ok(signin()) } else { Err(denied()) };
    }
    let target = if entry { "/" } else { path };
    let mut url = reqwest::Url::parse(&format!("{}{target}", w.origin)).map_err(|_| invalid())?;
    if url.origin().ascii_serialization() != w.origin || url.path() != target {
        return Err(invalid());
    }
    url.set_query(request.uri().query());
    let oauth_service = if method == Method::POST {
        match path {
            "/api/integrations/gmail/connect" => Some("gmail"),
            "/api/integrations/google-calendar/connect" | "/api/integrations/google-calendar/accounts" => Some("google-calendar"),
            "/api/integrations/google-drive/connect" | "/api/integrations/google-drive/accounts" => Some("google-drive"),
            path if path.strip_prefix("/api/integrations/google-drive/accounts/google-drive-")
                .and_then(|tail| tail.strip_suffix("/connect"))
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())) => Some("google-drive"),
            path if path.strip_prefix("/api/integrations/google-calendar/accounts/google-calendar-")
                .and_then(|tail| tail.strip_suffix("/connect"))
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())) => Some("google-calendar"),
            _ => None,
        }
    } else {
        None
    };
    let browser_session = oauth_service.map(|_| cookie(h)).transpose()?;
    let mut out = w
        .client
        .request(method.clone(), url)
        .header(header::COOKIE, &w.cookie);
    for key in [header::CONTENT_TYPE, header::ACCEPT, header::RANGE] {
        if let Some(value) = h.get(&key) {
            out = out.header(key, value);
        }
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        let bytes = axum::body::to_bytes(request.into_body(), 64 * 1024 * 1024)
            .await
            .map_err(|_| {
                Fault(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Upload exceeds the workspace limit.",
                )
            })?;
        out = out.body(bytes);
    }
    let upstream = out.send().await.map_err(|_| offline())?;
    if upstream.status().is_redirection() {
        return Err(offline());
    }
    let mut reply = Response::builder()
        .status(upstream.status())
        .header("x-content-type-options", "nosniff")
        .header("x-frame-options", "DENY");
    for key in [
        header::CONTENT_TYPE,
        header::CONTENT_DISPOSITION,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
    ] {
        if let Some(value) = upstream.headers().get(&key) {
            reply = reply.header(key, value);
        }
    }
    if data {
        reply = reply.header(
            "content-security-policy",
            "sandbox; default-src 'none'; frame-ancestors 'none'",
        );
    }
    if let (Some(service), Some(session)) = (oauth_service, browser_session) {
        if upstream.status().is_success() {
            let data: Value = upstream.json().await.map_err(|_| offline())?;
            let url = data["authorization_url"]
                .as_str()
                .and_then(|v| reqwest::Url::parse(v).ok())
                .filter(|u| u.origin().ascii_serialization() == "https://accounts.google.com")
                .ok_or_else(offline)?;
            let state = url
                .query_pairs()
                .find(|(k, _)| k == "state")
                .map(|(_, v)| v.into_owned())
                .filter(|v| !v.is_empty() && v.len() <= 200)
                .ok_or_else(offline)?;
            s.db.execute("INSERT INTO personal_workspace_oauth(service,session,proof,expires) VALUES($1,$2,$3,now()+interval '10 minutes')
                ON CONFLICT(service,session) DO UPDATE SET proof=excluded.proof,expires=excluded.expires",
                &[&service,&session,&digest(&state)]).await.map_err(store)?;
            return reply
                .body(Body::from(data.to_string()))
                .map_err(|_| offline());
        }
    }
    reply
        .body(Body::from_stream(upstream.bytes_stream()))
        .map_err(|_| offline())
}

#[cfg(test)]
mod handoff_signin_tests {
    use super::workspace_signin;

    #[test]
    fn keeps_exact_workspace_target_across_sign_in() {
        let signin = workspace_signin(Some("session=chat-123&turn=turn-456&workItem=question-789&focus=question&redirect=https%3A%2F%2Funtrusted.example"));
        assert_eq!(signin,"/personal/#workspace&session=chat-123&turn=turn-456&workItem=question-789&focus=question");
        assert_eq!(workspace_signin(Some("session=%2F%2Fevil.test&focus=browser&workItem=%0D%0Aforged")),
            "/personal/#workspace");
    }
}
