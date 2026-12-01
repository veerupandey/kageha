mod desk;
mod hub;
mod linq;
mod mac;

use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{env, error::Error, time::Duration};

type Failure = Box<dyn Error + Send + Sync>;
type Result<T> = std::result::Result<T, Fault>;
#[derive(Debug)]
struct Fault(StatusCode, &'static str);
impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
fn invalid() -> Fault {
    Fault(StatusCode::BAD_REQUEST, "Check the request details.")
}
fn denied() -> Fault {
    Fault(StatusCode::FORBIDDEN, "Sign in again to continue.")
}
fn conflict() -> Fault {
    Fault(
        StatusCode::CONFLICT,
        "This errand changed. Refresh it before continuing.",
    )
}
fn offline() -> Fault {
    Fault(
        StatusCode::SERVICE_UNAVAILABLE,
        "The personal service is temporarily unavailable.",
    )
}
fn digest(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}
fn secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
fn bearer(headers: &HeaderMap, token: &str) -> Result<()> {
    use hmac::{Hmac, Mac};
    let got = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(denied)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(b"kageha-personal").unwrap();
    let mut expected = mac.clone();
    mac.update(got.as_bytes());
    expected.update(token.as_bytes());
    mac.verify_slice(&expected.finalize().into_bytes())
        .map_err(|_| denied())
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap()
}
fn field<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    v[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= max)
        .ok_or_else(invalid)
}
#[tokio::main]
async fn main() -> std::result::Result<(), Failure> {
    let args: Vec<_> = env::args().collect();
    const USAGE: &str = "Usage: kageha-personal instance | hub CONFIG | pair-workspace CONFIG OWNER | invite CONFIG OWNER | status CONFIG OWNER | suspend CONFIG OWNER | remove CONFIG OWNER";
    match args.get(1).map(String::as_str) {
        Some("instance") => desk::serve().await?,
        Some("hub" | "pair-workspace" | "invite" | "status" | "suspend" | "remove") => hub::run(&args[1..]).await?,
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
