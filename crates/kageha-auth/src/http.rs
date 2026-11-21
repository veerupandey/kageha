//! Compatibility adapter for the independent, pooled Rust integration transport.
use std::{io, sync::atomic::AtomicBool, time::Duration};
pub fn valid_url(url: &str) -> io::Result<()> {
    kageha_execution::integrations::valid_url(url).map(|_| ())
}
pub type Http = kageha_execution::integrations::Response;

#[derive(Debug)]
pub struct HttpStatusError(pub u16);

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(fmt, "Provider returned HTTP {}", self.0)
    }
}

impl std::error::Error for HttpStatusError {}

fn configuration(mutual_tls: bool) -> io::Result<kageha_execution::integrations::Config> {
    use std::io::Read;
    let path=std::env::var_os("KAGEHA_CA_BUNDLE").or_else(||std::env::var_os("CURL_CA_BUNDLE")).or_else(||std::env::var_os("SSL_CERT_FILE"));
    let ca_bundle_pem=if let Some(path)=path {
        let mut pem=Vec::new();
        std::fs::File::open(path).map_err(|_|io::Error::other("Configured integration CA bundle unavailable"))?
            .take(1024*1024+1).read_to_end(&mut pem).map_err(|_|io::Error::other("Cannot read integration CA bundle"))?;
        Some(pem)
    } else {None};
    let bypass=std::env::var("no_proxy").ok().or_else(||std::env::var("NO_PROXY").ok());
    let mut proxies=Vec::new();
    if !mutual_tls {
        for (scope,lower,upper) in [(kageha_execution::integrations::ProxyScope::Http,"http_proxy",None),
            (kageha_execution::integrations::ProxyScope::Https,"https_proxy",Some("HTTPS_PROXY")),
            (kageha_execution::integrations::ProxyScope::All,"all_proxy",Some("ALL_PROXY"))] {
            if let Some(endpoint)=std::env::var(lower).ok().or_else(||upper.and_then(|name|std::env::var(name).ok())).filter(|value|!value.is_empty()) {
                proxies.push(kageha_execution::integrations::ProxySetting {scope,endpoint,bypass:bypass.clone()});
            }
        }
    }
    Ok(kageha_execution::integrations::Config {ca_bundle_pem,proxies})
}
fn client() -> io::Result<kageha_execution::integrations::HttpClient> {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<Result<kageha_execution::integrations::HttpClient, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            kageha_execution::integrations::HttpClient::new(configuration(false).map_err(|e|e.to_string())?)
            .map_err(|e| e.to_string())
        })
        .as_ref()
        .cloned()
        .map_err(|e| io::Error::other(e.clone()))
}
pub fn http_mutual_tls(
    url:&str,method:&str,headers:&[(String,String)],body:Vec<u8>,cancel:&AtomicBool,timeout:Duration,limit:usize,
    identity_pem:&[u8],allowed_endpoint:&str,
) -> io::Result<Http> {
    kageha_execution::integrations::HttpClient::new_mutual_tls(configuration(true)?,identity_pem,allowed_endpoint)?.request(
        url,method,headers,body,&kageha_core::contracts::execution::Control{cancelled:cancel,deadline:None},timeout,limit)
}
pub fn http(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    cancel: &AtomicBool,
    timeout: Duration,
    limit: usize,
) -> io::Result<Http> {
    client()?.request(
        url,
        method,
        headers,
        body,
        &kageha_core::contracts::execution::Control {
            cancelled: cancel,
            deadline: None,
        },
        timeout,
        limit,
    )
}
pub fn json(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: &serde_json::Value,
    cancel: &AtomicBool,
) -> io::Result<serde_json::Value> {
    let mut headers = headers.to_vec();
    headers.push(("Content-Type".into(), "application/json".into()));
    let result = http(
        url,
        method,
        &headers,
        if method == "GET" {
            vec![]
        } else {
            serde_json::to_vec(body)?
        },
        cancel,
        Duration::from_secs(30),
        8 * 1024 * 1024,
    )?;
    if !(200..300).contains(&result.status) {
        return Err(io::Error::other(HttpStatusError(result.status)));
    }
    serde_json::from_slice(&result.bytes).map_err(io::Error::other)
}
