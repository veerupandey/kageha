//! Anonymous reads of model-supplied public HTTPS URLs.
use kageha_core::contracts::execution::Control;
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    header, Url,
};
use std::{
    collections::HashMap,
    error::Error as StdError,
    fmt, io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

const MAX_REDIRECTS: usize = 4;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
const UNSPECIFIED_RETRY_DELAY: Duration = Duration::from_secs(60);

pub struct PublicHttpsResponse {
    pub url: Url,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub struct PublicHttpsRateLimit {
    pub host: String,
    pub retry_after_seconds: u64,
    pub resource: &'static str,
}

impl fmt::Display for PublicHttpsRateLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} rate-limited the {} request (HTTP 429). Retry after {} seconds.",
            self.host, self.resource, self.retry_after_seconds)
    }
}

impl std::error::Error for PublicHttpsRateLimit {}

#[derive(Default)]
struct OriginCooldowns(HashMap<String, (Instant, Duration)>);

impl OriginCooldowns {
    fn remaining(&mut self, host: &str, now: Instant) -> Option<Duration> {
        self.0.retain(|_, (start, duration)| now.saturating_duration_since(*start) < *duration);
        self.0.get(host).map(|&(start, duration)| duration.saturating_sub(now.saturating_duration_since(start)))
    }

    fn observe(&mut self, host: &str, now: Instant, delay: Duration) -> Duration {
        // A concurrent response with a shorter delay cannot replace a longer hold.
        let delay = delay.max(self.remaining(host, now).unwrap_or_default());
        if !delay.is_zero() {
            self.0.insert(host.to_owned(), (now, delay));
        }
        delay
    }
}

static ORIGIN_COOLDOWNS: OnceLock<Mutex<OriginCooldowns>> = OnceLock::new();

fn retry_delay(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    httpdate::parse_http_date(value).ok().map(|time| time.duration_since(now).unwrap_or_default())
}

fn limited(host: &str, accept: &str, delay: Duration) -> io::Error {
    let resource = if accept.starts_with("image/") { "image" }
        else if accept.starts_with("text/html") { "page" }
        else { "resource" };
    io::Error::new(io::ErrorKind::WouldBlock, PublicHttpsRateLimit {
        host: host.to_owned(), resource,
        retry_after_seconds: delay.as_secs().saturating_add(u64::from(delay.subsec_nanos() > 0)),
    })
}

/// URL shape only. The destination must also resolve exclusively to public addresses.
pub fn public_https_url(raw: &str) -> io::Result<Url> {
    let url = super::valid_url(raw)?;
    let domain = url.domain().unwrap_or("");
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !domain.contains('.')
        || domain.ends_with('.')
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|suffix| domain.ends_with(suffix))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Use a public HTTPS domain on port 443",
        ));
    }
    Ok(url)
}

fn public_address(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(ip) => {
            let [first, second, third, _] = ip.octets();
            !ip.is_private()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(first, 0 | 127 | 224..=255)
                && !matches!(
                    (first, second, third),
                    (100, 64..=127, _) | (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _)
                )
        }
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&first)
                && first != 0x2002
                && !(first == 0x2001 && (second <= 0x01ff || second == 0x0db8))
                && !(first == 0x3fff && second < 0x1000)
        }
    }
}

fn public_addresses(addrs: impl Iterator<Item = SocketAddr>) -> io::Result<Vec<SocketAddr>> {
    let addrs: Vec<_> = addrs.take(65).collect();
    if addrs.is_empty() || addrs.len() > 64 || addrs.iter().any(|addr| !public_address(addr.ip())) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Domain did not resolve exclusively to public addresses",
        ));
    }
    Ok(addrs)
}

fn redirect_target(url: &Url, location: &str) -> io::Result<Url> {
    if location.len() > 4096 || location.chars().any(char::is_control) {
        return Err(io::Error::other("Invalid public HTTPS redirect"));
    }
    let target = url
        .join(location)
        .map_err(|_| io::Error::other("Invalid public HTTPS redirect"))?;
    public_https_url(target.as_str())
}

struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 443))
                .await
                .map_err(|_| -> Box<dyn StdError + Send + Sync> {
                    Box::new(io::Error::other("Public domain could not be resolved"))
                })?;
            let checked = public_addresses(addrs)
                .map_err(|e| -> Box<dyn StdError + Send + Sync> { Box::new(e) })?;
            let iter: Addrs = Box::new(checked.into_iter());
            Ok(iter)
        })
    }
}

fn shared_public_client() -> io::Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .dns_resolver(Arc::new(PublicOnlyResolver))
                .pool_max_idle_per_host(8)
                .pool_idle_timeout(Duration::from_secs(60))
                .user_agent("KagehaAgent/0.4")
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|_| io::Error::other("Public HTTPS client unavailable"))
}

fn map_public_client_error(err: reqwest::Error) -> io::Error {
    let mut source = err.source();
    while let Some(cause) = source {
        if let Some(io_err) = cause.downcast_ref::<io::Error>() {
            if io_err.kind() == io::ErrorKind::PermissionDenied {
                return io::Error::new(io::ErrorKind::PermissionDenied, io_err.to_string());
            }
        }
        source = cause.source();
    }
    io::Error::other("Public HTTPS connection failed")
}

async fn read_public(mut url: Url, accept: &str, limit: usize) -> io::Result<PublicHttpsResponse> {
    let cooldowns = ORIGIN_COOLDOWNS.get_or_init(Mutex::default);
    let client = shared_public_client()?;
    for hop in 0..=MAX_REDIRECTS {
        let host = url.domain().expect("validated public domain");
        let remaining = cooldowns.lock().map_err(|_| io::Error::other("Public HTTPS rate-limit state unavailable"))?
            .remaining(host, Instant::now());
        if let Some(delay) = remaining {
            return Err(limited(host, accept, delay));
        }
        // PublicOnlyResolver validates every DNS lookup exclusively to public IPs
        // before opening any socket while reusing TLS cert stores and verified pools.
        let mut response = client
            .get(url.clone())
            .header(header::ACCEPT, accept)
            .send()
            .await
            .map_err(map_public_client_error)?;
        let status = response.status().as_u16();
        if status == 429 {
            let delay = response.headers().get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| retry_delay(value, SystemTime::now()))
                .unwrap_or(UNSPECIFIED_RETRY_DELAY);
            let delay = cooldowns.lock().map_err(|_| io::Error::other("Public HTTPS rate-limit state unavailable"))?
                .observe(host, Instant::now(), delay);
            return Err(limited(host, accept, delay));
        }
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECTS {
                return Err(io::Error::other("Too many public HTTPS redirects"));
            }
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    io::Error::other("Public HTTPS redirect has no valid destination")
                })?;
            url = redirect_target(&url, location)?;
            continue;
        }
        if status != 200 {
            return Err(io::Error::other(format!(
                "Public HTTPS source returned HTTP {status}"
            )));
        }
        let too_large = || {
            io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Public HTTPS response exceeds the byte limit",
            )
        };
        if response
            .content_length()
            .is_some_and(|size| size > limit as u64)
        {
            return Err(too_large());
        }
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .filter(|value| value.len() <= 256)
            .and_then(|value| value.split(';').next())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| io::Error::other("Public HTTPS response was interrupted"))?
        {
            if chunk.len() > limit - bytes.len() {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(PublicHttpsResponse {
            url,
            content_type,
            bytes,
        });
    }
    unreachable!("redirect loop returns at its last hop")
}

/// Anonymous GET with link, DNS, redirect, TLS, byte, and time boundaries.
pub fn get_public_https(
    raw: &str,
    accept: &str,
    limit: usize,
    control: &Control<'_>,
) -> io::Result<PublicHttpsResponse> {
    control.check()?;
    let url = public_https_url(raw)?;
    if !(1..=MAX_BYTES).contains(&limit)
        || accept.len() > 256
        || accept.chars().any(char::is_control)
    {
        return Err(io::Error::other("Invalid public HTTPS request bounds"));
    }
    static RUNTIME: OnceLock<io::Result<tokio::runtime::Runtime>> = OnceLock::new();
    let runtime = RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|_| io::Error::other("Public HTTPS runtime unavailable"))?;
    let end = Instant::now() + TIMEOUT;
    let deadline = end.min(control.deadline.unwrap_or(end));
    let invoke = || {
        runtime.block_on(async {
        tokio::select! {
            result = read_public(url, accept, limit) => result,
            _ = async {
                while control.check().is_ok() {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            } => { control.check()?; Err(io::Error::new(io::ErrorKind::Interrupted, "Public HTTPS request cancelled")) },
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) =>
                Err(io::Error::new(io::ErrorKind::TimedOut, "Public HTTPS request timed out")),
        }
    })
    };
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(invoke)
        }
        Ok(_) => Err(io::Error::other(
            "Use a blocking worker for public HTTPS requests",
        )),
        Err(_) => invoke(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_accepts_delay_and_http_date_without_shortening() {
        let now = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        assert_eq!(retry_delay(" 600 ", now), Some(Duration::from_secs(600)));
        assert_eq!(retry_delay("Sun, 06 Nov 1994 09:49:37 GMT", now), Some(Duration::from_secs(3600)));
        assert_eq!(retry_delay("Sun, 06 Nov 1994 08:49:36 GMT", now), Some(Duration::ZERO));
        assert_eq!(retry_delay("99999999999999999999999999", now), Some(Duration::from_secs(u64::MAX)));
        assert_eq!(retry_delay("-12", now), None);
    }

    #[test]
    fn a_rate_limit_holds_the_requested_origin_and_keeps_the_longest_delay() {
        let mut cooldowns = OriginCooldowns::default();
        let now = Instant::now();
        let seconds = Duration::from_secs;
        cooldowns.observe("shop.example", now, seconds(300));
        assert_eq!(cooldowns.remaining("other.example", now), None);
        assert_eq!(cooldowns.observe("shop.example", now + seconds(60), seconds(15)), seconds(240));
        assert_eq!(cooldowns.remaining("shop.example", now + seconds(299)), Some(seconds(1)));
        assert_eq!(cooldowns.remaining("shop.example", now + seconds(300)), None);
        let error = limited("shop.example", "image/png", Duration::from_millis(1200));
        let typed = error.get_ref().unwrap().downcast_ref::<PublicHttpsRateLimit>().unwrap();
        assert_eq!((typed.host.as_str(), typed.resource, typed.retry_after_seconds), ("shop.example", "image", 2));
    }

    #[test]
    fn a_held_origin_is_rejected_before_resolving_its_address() {
        let host = "storefront-cooldown-fixture.invalid";
        ORIGIN_COOLDOWNS.get_or_init(Mutex::default).lock().unwrap()
            .observe(host, Instant::now(), Duration::from_secs(240));
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let result = get_public_https(&format!("https://{host}/product"), "text/html", 1024,
            &Control { cancelled: &cancelled, deadline: None });
        let Err(error) = result else { panic!("A held origin must not reach DNS") };
        let limit = error.get_ref().unwrap().downcast_ref::<PublicHttpsRateLimit>().unwrap();
        assert_eq!((limit.host.as_str(), limit.resource), (host, "page"));
        assert!(limit.retry_after_seconds > 230);
    }

    #[test]
    fn unsafe_redirects_and_local_or_mixed_dns_are_rejected() {
        let page = public_https_url("https://shop.example.com/products/item").unwrap();
        assert_eq!(
            redirect_target(&page, "//cdn.example.com/item.jpg")
                .unwrap()
                .domain(),
            Some("cdn.example.com")
        );
        for location in [
            "http://cdn.example.com/a",
            "https://127.0.0.1/a",
            "https://[::1]/a",
            "https://169.254.169.254/a",
            "https://0x7f000001/a",
            "https://internal.local/a",
            "https://shop.example.com:8443/a",
            "https://login@shop.example.com/a",
        ] {
            assert!(redirect_target(&page, location).is_err(), "{location}");
        }
        let public = "8.8.8.8:443".parse().unwrap();
        let private = "10.0.0.1:443".parse().unwrap();
        assert_eq!(
            public_addresses([public].into_iter()).unwrap(),
            vec![public]
        );
        assert!(public_addresses([public, private].into_iter()).is_err());
        assert!(public_addresses(std::iter::empty()).is_err());
    }

    #[test]
    fn non_public_address_families_and_translation_ranges_are_rejected() {
        for ip in [
            "0.0.0.0",
            "10.7.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.8.1",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.2",
            "203.0.113.2",
            "255.255.255.255",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "2002:7f00:1::",
            "3fff::1",
        ] {
            assert!(!public_address(ip.parse().unwrap()), "{ip}");
        }
        assert!(public_address("2606:4700::1111".parse().unwrap()));
    }
}
