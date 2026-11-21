//! Unix-socket credential service adapter for the UI compatibility boundary.
use crate::ui_credentials::SecretJson;
use kageha_core::contracts::{credentials::*, execution::Control, ErrorCode, Result, ServiceError};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, io::Read, path::{Path, PathBuf}, time::Duration};
use zeroize::Zeroizing;

pub(crate) struct RemoteCredentialBackend {
    workloads: BTreeMap<String, Workload>,
}
struct Workload {
    http: reqwest::Client,
    token: SecretBytes,
}
#[derive(Deserialize)]
struct Backend {
    device_id: String,
    workloads: BTreeMap<String, Endpoint>,
}
#[derive(Deserialize)]
struct Endpoint {
    transport: String,
    socket: PathBuf,
    token_file: PathBuf,
}
fn err(code: ErrorCode, message: &str) -> ServiceError { ServiceError::new(code, message) }
fn invalid() -> ServiceError { err(ErrorCode::VerificationFailed, "Invalid credential service response") }
fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| invalid())
}
fn secret(value: &Value, field: &str) -> Result<SecretBytes> {
    data_encoding::BASE64.decode(value[field].as_str().ok_or_else(invalid)?.as_bytes())
        .map(SecretBytes::new).map_err(|_| invalid())
}
fn check(c: &Control<'_>) -> Result<()> {
    c.check().map_err(|e| err(if e.kind() == std::io::ErrorKind::TimedOut {
        ErrorCode::Deadline
    } else { ErrorCode::Cancelled }, "Credential operation interrupted"))
}
fn lost_response(read_only: bool) -> ServiceError {
    let mut e = err(if read_only { ErrorCode::Unavailable } else { ErrorCode::Uncertain },
        "Credential response unavailable; query the original operation ID before retrying a mutation");
    e.retryable = read_only;
    e
}
fn status_error(status: u16, read_only: bool) -> ServiceError {
    let mut e = err(match status {
        401 | 403 => ErrorCode::Unauthorized, 404 => ErrorCode::NotFound,
        400 => ErrorCode::Invalid, 409 => ErrorCode::Conflict, 504 => ErrorCode::Deadline,
        _ => ErrorCode::Unavailable,
    }, "Credential service rejected the operation");
    e.retryable = read_only && matches!(status, 502..=504);
    e
}
fn repeatable_read(path: &str, body: &Value) -> bool {
    matches!(path, "/v1/info" | "/v1/metadata" | "/v1/resolve" | "/v1/check" | "/v1/operation" | "/v1/audit")
        || (path == "/v1/control" && body["call"]["action"] == "export_record")
}
impl RemoteCredentialBackend {
    pub(crate) fn from_env_path(path: &Path, owner: &str) -> Result<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path).and_then(|f| f.take(1024 * 1024 + 1).read_to_end(&mut bytes))
            .map_err(|_| err(ErrorCode::Unavailable, "Credential backend configuration unavailable"))?;
        if bytes.len() > 1024 * 1024 { return Err(err(ErrorCode::Invalid, "Credential backend configuration exceeds limit")); }
        let mut backends: Vec<Backend> = serde_json::from_slice(&bytes)
            .map_err(|_| err(ErrorCode::Invalid, "Invalid credential backend configuration"))?;
        let index = backends.iter().position(|b| b.device_id == owner).unwrap_or(0);
        if backends.is_empty() { return Err(err(ErrorCode::Unavailable, "No credential backend configured")); }
        let backend = backends.remove(index);
        let mut workloads = BTreeMap::new();
        for (principal, endpoint) in backend.workloads {
            if endpoint.transport != "unix" || endpoint.socket.as_os_str().is_empty() {
                return Err(err(ErrorCode::Invalid, "Credential backend requires a Unix socket"));
            }
            let token = Zeroizing::new(std::fs::read_to_string(endpoint.token_file)
                .map_err(|_| err(ErrorCode::Unavailable, "Credential workload token unavailable"))?);
            let token = token.trim();
            if token.is_empty() || reqwest::header::HeaderValue::from_str(&Zeroizing::new(format!("Bearer {token}"))).is_err() {
                return Err(err(ErrorCode::Invalid, "Invalid credential workload token"));
            }
            let http = reqwest::Client::builder().unix_socket(PathBuf::from(endpoint.socket))
                .redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(25)).build()
                .map_err(|_| err(ErrorCode::Unavailable, "Credential IPC client unavailable"))?;
            workloads.insert(principal, Workload { http, token: SecretBytes::new(token.as_bytes().to_vec()) });
        }
        if workloads.is_empty() { return Err(err(ErrorCode::Unavailable, "No credential workloads configured")); }
        Ok(Self { workloads })
    }
    pub(crate) async fn verify_ready(&self, control: &Control<'_>) -> Result<()> {
        self.binding_generation(control).await.map(|_| ())
    }
    fn query(a: &CredentialAccess, r: &CredentialRef) -> Value {
        json!({"reference":r,"purpose":a.purpose,"destination":a.destination})
    }
    async fn request(&self, a: Option<&CredentialAccess>, path: &str, body: Value, c: &Control<'_>) -> Result<SecretJson> {
        let body = SecretJson::new(body);
        check(c)?;
        let workload = match a {
            Some(a) => self.workloads.get(&a.principal).ok_or_else(|| err(ErrorCode::Unauthorized, "Credential workload has no authenticated client"))?,
            None => self.workloads.get("models").or_else(|| self.workloads.values().next())
                .ok_or_else(|| err(ErrorCode::Unavailable, "Credential management client unavailable"))?,
        };
        let read_only = repeatable_read(path, &body);
        let builder = workload.http.post(format!("http://localhost{path}")).json(&*body)
            .bearer_auth(std::str::from_utf8(workload.token.expose()).map_err(|_| err(ErrorCode::Invalid, "Invalid credential token"))?);
        drop(body);
        let retry = if read_only { builder.try_clone() } else { None };
        let mut dispatched = false;
        let operation = async {
            dispatched = true;
            let first = Self::receive(builder, read_only).await;
            if let (Err(e), Some(retry)) = (&first, retry) {
                if e.retryable {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    check(c)?;
                    return Self::receive(retry, true).await;
                }
            }
            first
        };
        let interrupted = async {
            loop {
                if let Err(e) = check(c) { break e; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let (result, interrupted) = tokio::select! {
            result = operation => (result, false), error = interrupted => (Err(error), true)
        };
        if interrupted && !read_only && dispatched { return Err(lost_response(false)); }
        result
    }
    async fn receive(builder: reqwest::RequestBuilder, read_only: bool) -> Result<SecretJson> {
        let mut response = builder.send().await.map_err(|_| lost_response(read_only))?;
        let status = response.status().as_u16();
        if status == 204 { return Ok(SecretJson::new(Value::Null)); }
        if !(200..300).contains(&status) {
            return Err(status_error(status, read_only));
        }
        let mut bytes = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(|_| lost_response(read_only))? {
            if bytes.len() + chunk.len() > 256 * 1024 { return Err(invalid()); }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map(SecretJson::new).map_err(|_| invalid())
    }
    async fn call(&self, a: &CredentialAccess, path: &str, body: Value, c: &Control<'_>) -> Result<SecretJson> {
        self.request(Some(a), path, body, c).await
    }
    async fn oauth(&self, a: &CredentialAccess, r: &CredentialRef, call: Value, c: &Control<'_>) -> Result<SecretJson> {
        self.call(a, "/v1/oauth", json!({"query":Self::query(a,r),"call":call}), c).await
    }
    async fn control(&self, a: &CredentialAccess, r: &CredentialRef, call: Value, c: &Control<'_>) -> Result<SecretJson> {
        self.call(a, "/v1/control", json!({"query":Self::query(a,r),"call":call}), c).await
    }
}
#[async_trait::async_trait]
impl CredentialResolver for RemoteCredentialBackend {
    async fn resolve(&self, a: &CredentialAccess, r: &CredentialRef, c: &Control<'_>) -> Result<SecretLease> {
        let value = self.call(a, "/v1/resolve", Self::query(a,r), c).await?;
        let metadata: CredentialMetadata = parse(&value["metadata"])?;
        let valid_until_ms = value["valid_until_ms"].as_u64().ok_or_else(invalid)?;
        let now = kageha_credentials::crypto::now_ms();
        if metadata.reference != *r || valid_until_ms <= now || valid_until_ms > now.saturating_add(60000) { return Err(invalid()); }
        Ok(SecretLease { secret: secret(&value, "secret_base64")?, metadata, valid_until_ms })
    }
    async fn validate_lease(&self, a: &CredentialAccess, l: &SecretLease, c: &Control<'_>) -> Result<()> {
        let mut q = Self::query(a,&l.metadata.reference);
        q["metadata"] = json!(l.metadata); q["valid_until_ms"] = json!(l.valid_until_ms);
        self.call(a, "/v1/check", q, c).await?; Ok(())
    }
}
#[async_trait::async_trait]
impl CredentialAdmin for RemoteCredentialBackend {
    async fn metadata(&self, a: &CredentialAccess, r: &CredentialRef, c: &Control<'_>) -> Result<CredentialMetadata> {
        parse(&*self.call(a, "/v1/metadata", Self::query(a,r), c).await?)
    }
    async fn put(&self, a: &CredentialAccess, w: CredentialWrite, c: &Control<'_>) -> Result<CredentialOperation> {
        let mut q = Self::query(a,&w.reference);
        q["operation_id"] = json!(w.operation_id); q["expected_revision"] = json!(w.expected_revision);
        q["kind"] = json!(w.kind); q["expires_at_ms"] = json!(w.expires_at_ms);
        let encoded = Zeroizing::new(data_encoding::BASE64.encode(w.secret.expose()));
        q["secret_base64"] = json!(&*encoded);
        parse(&*self.call(a, "/v1/put", q, c).await?)
    }
    async fn revoke(&self, a: &CredentialAccess, r: &CredentialRef, rev: u64, id: &str, delete: bool, c: &Control<'_>) -> Result<CredentialOperation> {
        let mut q = Self::query(a,r);
        q["operation_id"] = json!(id); q["expected_revision"] = json!(rev); q["delete"] = json!(delete);
        parse(&*self.call(a, "/v1/revoke", q, c).await?)
    }
    async fn operation(&self, a: &CredentialAccess, r: &CredentialRef, id: &str, c: &Control<'_>) -> Result<Option<CredentialOperation>> {
        let mut q = Self::query(a,r); q["operation_id"] = json!(id);
        parse(&*self.call(a, "/v1/operation", q, c).await?)
    }
}
#[async_trait::async_trait]
impl CredentialRefresh for RemoteCredentialBackend {
    async fn begin_refresh(&self, a: &CredentialAccess, r: &CredentialRef, rev: u64, id: &str, c: &Control<'_>) -> Result<RefreshTicket> {
        parse(&self.oauth(a,r,json!({"action":"begin","expected_revision":rev,"operation_id":id}),c).await?["ticket"])
    }
    async fn dispatch_refresh(&self, a: &CredentialAccess, t: &RefreshTicket, id: &str, c: &Control<'_>) -> Result<(RefreshTicket, SecretBytes)> {
        let value = self.oauth(a,&t.reference,json!({"action":"dispatch","ticket":t,"operation_id":id}),c).await?;
        Ok((parse(&value["ticket"])?, secret(&value,"grant_base64")?))
    }
    async fn complete_refresh(&self, a: &CredentialAccess, t: &RefreshTicket, id: &str, grant: SecretBytes, expiry: Option<u64>, c: &Control<'_>) -> Result<CredentialOperation> {
        let encoded = Zeroizing::new(data_encoding::BASE64.encode(grant.expose()));
        parse(&self.oauth(a,&t.reference,json!({"action":"complete","ticket":t,"operation_id":id,"grant_base64":&*encoded,"expires_at_ms":expiry}),c).await?["operation"])
    }
    async fn recover_refresh(&self, a: &CredentialAccess, r: &CredentialRef, rev: u64, id: &str, c: &Control<'_>) -> Result<CredentialOperation> {
        parse(&self.oauth(a,r,json!({"action":"recover","expected_revision":rev,"operation_id":id}),c).await?["operation"])
    }
}
#[async_trait::async_trait]
impl CredentialControl for RemoteCredentialBackend {
    async fn revoke_workload(&self, a: &CredentialAccess, p: &str, rev: u64, id: &str, c: &Control<'_>) -> Result<CredentialOperation> {
        parse(&*self.control(a,&CredentialRef { namespace:"system".into(), id:"vault".into() },json!({"action":"revoke_workload","principal":p,"expected_revision":rev,"operation_id":id}),c).await?)
    }
    async fn binding_generation(&self, c: &Control<'_>) -> Result<u64> {
        self.request(None,"/v1/info",Value::Null,c).await?["generation"].as_u64().ok_or_else(invalid)
    }
    async fn authentication_generation(&self, c: &Control<'_>) -> Result<u64> {
        self.request(None,"/v1/info",Value::Null,c).await?["authentication_generation"].as_u64().ok_or_else(invalid)
    }
    async fn fence(&self, a: &CredentialAccess, r: &CredentialRef, rev: u64, id: &str, c: &Control<'_>) -> Result<CredentialOperation> {
        parse(&*self.control(a,r,json!({"action":"fence","expected_revision":rev,"operation_id":id}),c).await?)
    }
    async fn fail_refresh(&self, a: &CredentialAccess, t: &RefreshTicket, id: &str, c: &Control<'_>) -> Result<CredentialOperation> {
        parse(&*self.control(a,&t.reference,json!({"action":"fail_refresh","ticket":t,"operation_id":id}),c).await?)
    }
    async fn export_record(&self, a: &CredentialAccess, r: &CredentialRef, c: &Control<'_>) -> Result<(CredentialMetadata, SecretBytes)> {
        let value = self.control(a,r,json!({"action":"export_record"}),c).await?;
        Ok((parse(&value["metadata"])?,secret(&value,"secret_base64")?))
    }
    async fn audits(&self, a: &CredentialAccess, namespace: &str, after: u64, c: &Control<'_>) -> Result<Vec<CredentialAudit>> {
        parse(&*self.call(a,"/v1/audit",json!({"namespace":namespace,"purpose":a.purpose,"destination":a.destination,"after":after}),c).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn configuration_selection_validation_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("backends.json");
        let token = dir.path().join("models.token");
        std::fs::write(&token,"  test-token\n").unwrap();
        let endpoint = json!({"transport":"unix","socket":dir.path().join("vault.sock"),"token_file":token});
        std::fs::write(&config,json!([
            {"device_id":"first","workloads":{"oauth":endpoint}},
            {"device_id":"owner","workloads":{"models":endpoint}}
        ]).to_string()).unwrap();
        let selected = RemoteCredentialBackend::from_env_path(&config,"owner").unwrap();
        assert_eq!(selected.workloads["models"].token.expose(),b"test-token");
        assert!(RemoteCredentialBackend::from_env_path(&config,"unknown").unwrap().workloads.contains_key("oauth"));
        for (config_value, code) in [
            (json!([]), ErrorCode::Unavailable),
            (json!([{"device_id":"owner","workloads":{}}]), ErrorCode::Unavailable),
            (json!([{"device_id":"owner","workloads":{"models":{"transport":"tcp","socket":"invalid","token_file":token}}}]), ErrorCode::Invalid),
            (json!([{"device_id":"owner","workloads":{"models":{"transport":"unix","socket":"socket","token_file":dir.path().join("absent")}}}]), ErrorCode::Unavailable),
        ] {
            std::fs::write(&config,config_value.to_string()).unwrap();
            assert_eq!(RemoteCredentialBackend::from_env_path(&config,"owner").err().unwrap().code,code);
        }
        std::fs::write(&config,json!([{"device_id":"owner","workloads":{"models":endpoint}}]).to_string()).unwrap();
        for invalid_token in [" \n", "bad\ntoken"] {
            std::fs::write(&token,invalid_token).unwrap();
            assert_eq!(RemoteCredentialBackend::from_env_path(&config,"owner").err().unwrap().code,ErrorCode::Invalid);
        }
        std::fs::write(&config,vec![b' ';1024*1024+1]).unwrap();
        assert_eq!(RemoteCredentialBackend::from_env_path(&config,"owner").err().unwrap().code,ErrorCode::Invalid);
    }

    #[test]
    fn http_errors_and_repeatable_reads() {
        for (status, code) in [(400,ErrorCode::Invalid),(401,ErrorCode::Unauthorized),(403,ErrorCode::Unauthorized),
            (404,ErrorCode::NotFound),(409,ErrorCode::Conflict),(504,ErrorCode::Deadline),(500,ErrorCode::Unavailable),
            (502,ErrorCode::Unavailable),(503,ErrorCode::Unavailable)] {
            for read_only in [false,true] {
                let e = status_error(status,read_only);
                assert_eq!(e.code,code);
                assert_eq!(e.retryable,read_only && matches!(status,502..=504));
            }
        }
        for path in ["/v1/info","/v1/metadata","/v1/resolve","/v1/check","/v1/operation","/v1/audit"] {
            assert!(repeatable_read(path,&Value::Null));
        }
        assert!(repeatable_read("/v1/control",&json!({"call":{"action":"export_record"}})));
        for path in ["/v1/put","/v1/revoke","/v1/oauth","/v1/control"] {
            assert!(!repeatable_read(path,&Value::Null));
        }
    }

    #[tokio::test]
    async fn unix_socket_credential_contract() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("vault.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let reference = CredentialRef { namespace: "owner/models".into(), id: "provider".into() };
        let metadata = json!({"reference":reference,"kind":"api_key","revision":1,
            "authority_generation":3,"expires_at_ms":null,"state":"active"});
        let receipt = json!({"operation_id":"write","metadata":metadata});
        let q = json!({"reference":reference,"purpose":"compat","destination":"local"});
        let mut put = q.clone();
        put.as_object_mut().unwrap().extend(json!({"operation_id":"write","expected_revision":0,
            "kind":"api_key","expires_at_ms":null,"secret_base64":"c2VjcmV0"}).as_object().unwrap().clone());
        let mut revoke = q.clone();
        revoke.as_object_mut().unwrap().extend(json!({"operation_id":"revoke","expected_revision":1,"delete":true}).as_object().unwrap().clone());
        let mut revoked = receipt.clone();
        revoked["operation_id"] = json!("revoke"); revoked["metadata"]["state"] = json!("deleted");
        let mut check_query = q.clone();
        let expiry = kageha_credentials::crypto::now_ms() + 30000;
        check_query["metadata"] = metadata.clone(); check_query["valid_until_ms"] = json!(expiry);
        let responses = vec![
            ("/v1/info", Value::Null, 503, Value::Null),
            ("/v1/info", Value::Null, 200, json!({"generation":3,"authentication_generation":4})),
            ("/v1/info", Value::Null, 200, json!({"generation":3,"authentication_generation":4})),
            ("/v1/metadata", q.clone(), 200, metadata.clone()),
            ("/v1/resolve", q.clone(), 200, json!({"metadata":metadata,"secret_base64":"c2VjcmV0","valid_until_ms":expiry})),
            ("/v1/check", check_query, 204, Value::Null),
            ("/v1/put", put, 200, receipt),
            ("/v1/revoke", revoke, 200, revoked),
            ("/v1/metadata", q.clone(), 404, Value::Null),
            ("/v1/resolve", q.clone(), 200, json!({"metadata":metadata,"secret_base64":"c2VjcmV0","valid_until_ms":0})),
            ("/v1/resolve", q.clone(), 200, json!({"metadata":metadata,"secret_base64":"c2VjcmV0","valid_until_ms":u64::MAX})),
            ("/v1/resolve", q.clone(), 200, json!({"metadata":{"reference":{"namespace":"wrong","id":"provider"},"kind":"api_key","revision":1,"authority_generation":3,"expires_at_ms":null,"state":"active"},"secret_base64":"c2VjcmV0","valid_until_ms":expiry})),
            ("/v1/put", { let mut q = q.clone(); q.as_object_mut().unwrap().extend(json!({"operation_id":"write","expected_revision":0,"kind":"api_key","expires_at_ms":null,"secret_base64":"c2VjcmV0"}).as_object().unwrap().clone()); q }, 503, Value::Null),
        ];
        let server = tokio::spawn(async move {
            for (path, expected, status, response) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Zeroizing::new(Vec::new());
                let (header_end, length) = loop {
                    let mut buffer = [0; 1024];
                    let count = stream.read(&mut buffer).await.unwrap(); assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                    if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = std::str::from_utf8(&bytes[..end]).unwrap().to_ascii_lowercase();
                        assert!(headers.starts_with(&format!("post {path} http/1.1\r\n")));
                        assert!(headers.contains("\r\nauthorization: bearer test-token"));
                        let length: usize = headers.lines().find_map(|l| l.strip_prefix("content-length: ")).unwrap().parse().unwrap();
                        break (end + 4, length);
                    }
                };
                while bytes.len() < header_end + length {
                    let mut buffer = [0; 1024];
                    let count = stream.read(&mut buffer).await.unwrap(); assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                }
                assert_eq!(serde_json::from_slice::<Value>(&bytes[header_end..]).unwrap(), expected);
                let body = if status == 204 { String::new() } else { response.to_string() };
                stream.write_all(format!("HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        let token = dir.path().join("models.token"); std::fs::write(&token,"  test-token\n").unwrap();
        let config = dir.path().join("backends.json");
        let endpoint = json!({"transport":"unix","socket":socket,"token_file":token});
        std::fs::write(&config,json!([
            {"device_id":"other","workloads":{"models":{"transport":"tcp","socket":"bad","token_file":"bad"}}},
            {"device_id":"owner","workloads":{"models":endpoint}}
        ]).to_string()).unwrap();
        let remote = RemoteCredentialBackend::from_env_path(&config,"owner").unwrap();
        let flag = AtomicBool::new(false);
        let c = Control { cancelled:&flag, deadline:Some(std::time::Instant::now()+Duration::from_secs(10)) };
        let a = CredentialAccess { principal:"models".into(),purpose:"compat".into(),destination:"local".into() };
        remote.verify_ready(&c).await.unwrap();
        assert_eq!(remote.authentication_generation(&c).await.unwrap(),4);
        assert_eq!(remote.metadata(&a,&reference,&c).await.unwrap().revision,1);
        let lease = remote.resolve(&a,&reference,&c).await.unwrap(); assert_eq!(lease.secret.expose(),b"secret");
        remote.validate_lease(&a,&lease,&c).await.unwrap();
        let write = || CredentialWrite { operation_id:"write".into(),reference:reference.clone(),expected_revision:0,
            kind:"api_key".into(),expires_at_ms:None,secret:SecretBytes::new(b"secret".to_vec()) };
        assert_eq!(remote.put(&a,write(),&c).await.unwrap().operation_id,"write");
        assert_eq!(remote.revoke(&a,&reference,1,"revoke",true,&c).await.unwrap().metadata.state,CredentialState::Deleted);
        assert_eq!(remote.metadata(&a,&reference,&c).await.unwrap_err().code,ErrorCode::NotFound);
        for _ in 0..3 { assert_eq!(remote.resolve(&a,&reference,&c).await.unwrap_err().code,ErrorCode::VerificationFailed); }
        let e = remote.put(&a,write(),&c).await.unwrap_err(); assert_eq!(e.code,ErrorCode::Unavailable); assert!(!e.retryable);
        let unknown = CredentialAccess { principal:"oauth".into(), ..a };
        assert_eq!(remote.metadata(&unknown,&reference,&c).await.unwrap_err().code,ErrorCode::Unauthorized);
        server.await.unwrap();
        std::fs::write(&config,json!([{"device_id":"other","workloads":{"oauth":endpoint}}]).to_string()).unwrap();
        assert!(RemoteCredentialBackend::from_env_path(&config,"owner").unwrap().workloads.contains_key("oauth"));
        std::fs::write(&config, vec![b' ';1024*1024+1]).unwrap();
        assert_eq!(RemoteCredentialBackend::from_env_path(&config,"owner").err().unwrap().code,ErrorCode::Invalid);
    }
}
