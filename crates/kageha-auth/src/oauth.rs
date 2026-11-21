//! Shared OAuth mechanics; callers retain provider policy and durable refresh fencing.
use serde_json::Value;

pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub fn granted_scope(token: &Value, required: &str) -> bool {
    token["scope"]
        .as_str()
        .is_some_and(|scopes| scopes.split_whitespace().any(|scope| scope == required))
}

pub fn gmail_is_attachment(part: &Value) -> bool {
    part["filename"]
        .as_str()
        .is_some_and(|name| !name.is_empty())
        || part["headers"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|header| {
                header["name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("Content-Disposition"))
                    && header["value"]
                        .as_str()
                        .and_then(|value| value.split(';').next())
                        .is_some_and(|value| value.trim().eq_ignore_ascii_case("attachment"))
            })
}

/// 256 bits of OS entropy, encoded as an RFC 7636-compatible verifier/state.
pub fn nonce() -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(data_encoding::BASE64URL_NOPAD.encode(&bytes))
}

pub fn pkce_challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    data_encoding::BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes()))
}

/// The caller must claim the matching pending record atomically before exchange.
pub fn pending_state_valid(pending: &Value, state: &str, now: f64) -> bool {
    !state.is_empty()
        && pending["state"] == state
        && pending["claimed"] != true
        && pending["expires"]
            .as_f64()
            .is_some_and(|expires| expires >= now)
}

pub fn form_pairs(values: &Value) -> Option<impl Iterator<Item = (&str, &str)>> {
    Some(values.as_object()?.iter().filter_map(|(key, value)| {
        value
            .as_str()
            .filter(|value| !value.is_empty())
            .map(|value| (key.as_str(), value))
    }))
}

pub fn form_headers() -> Vec<(String, String)> {
    vec![
        (
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into(),
        ),
        ("Accept".into(), "application/json".into()),
    ]
}

/// Endpoint trust/issuer checks and client authentication belong to the caller.
/// The shared transport bounds responses and never retries token exchanges.
pub fn exchange_form(
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    timeout: std::time::Duration,
) -> std::io::Result<crate::http::Http> {
    crate::http::http(
        url,
        "POST",
        headers,
        body,
        &std::sync::atomic::AtomicBool::new(false),
        timeout,
        1024 * 1024,
    )
}

pub fn refresh_due(
    metadata: &kageha_core::contracts::credentials::CredentialMetadata,
    now_ms: u64,
) -> bool {
    metadata
        .expires_at_ms
        .is_some_and(|expiry| expiry <= now_ms.saturating_add(30_000))
}

pub fn refresh_form(client: &str, secret: &str, refresh_token: &str) -> Value {
    serde_json::json!({"grant_type":"refresh_token", "refresh_token":refresh_token,
        "client_id":client, "client_secret":secret})
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pkce_matches_rfc7636_and_nonce_has_256_bits() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let first = nonce().unwrap();
        assert_eq!(first.len(), 43);
        assert_eq!(
            data_encoding::BASE64URL_NOPAD
                .decode(first.as_bytes())
                .unwrap()
                .len(),
            32
        );
        assert_ne!(first, nonce().unwrap());
    }

    #[test]
    fn pending_state_requires_match_expiry_and_unclaimed_record() {
        let mut pending = json!({"state":"expected", "expires":100.0, "claimed":false});
        assert!(pending_state_valid(&pending, "expected", 100.0));
        for state in ["", "different"] {
            assert!(!pending_state_valid(&pending, state, 99.0));
        }
        assert!(!pending_state_valid(&pending, "expected", 100.1));
        pending["claimed"] = json!(true);
        assert!(!pending_state_valid(&pending, "expected", 99.0));
        pending["claimed"] = json!(false);
        pending["expires"] = Value::Null;
        assert!(!pending_state_valid(&pending, "expected", 99.0));
    }
}
