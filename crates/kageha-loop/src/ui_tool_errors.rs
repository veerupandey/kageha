//! Structured tool error envelopes, preserving adapter codes and failed-call identities.
use serde_json::{json, Value};
use std::io;

/// Largest `excerpt` of the underlying error, stderr or response body, in bytes.
pub(crate) const EXCERPT_BYTES: usize = 2048;
const SUMMARY_CHARS: usize = 300;

fn code(value: &Value) -> Option<&str> {
    value["error_code"].as_str().or_else(|| value["error"]["code"].as_str()).or_else(|| value["detail"]["code"].as_str())
}

/// Whether `text` already is a structured tool error: a JSON object with an error code.
pub(crate) fn is_structured(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|value| value.is_object() && code(&value).is_some())
}

/// The first [`EXCERPT_BYTES`] of `text`, cut at a character boundary.
pub(crate) fn excerpt(text: &str) -> &str {
    let mut end = text.len().min(EXCERPT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Wraps a plain-text failure of `tool` in the standard envelope, keeping its kind.
/// Structured errors are returned unchanged.
pub(crate) fn normalize(tool: &str, error: io::Error) -> io::Error {
    let text = error.to_string();
    if is_structured(&text) {
        return error;
    }
    let first = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let summary = if first.is_empty() {
        format!("{tool} failed without an error message.")
    } else {
        let mut line: String = first.chars().take(SUMMARY_CHARS).collect();
        if line.len() < first.len() {
            line.push('…');
        }
        format!("{tool} failed: {line}")
    };
    let mut envelope = json!({"error_code":"tool_failed","retryable":false,"summary":summary});
    if !text.trim().is_empty() {
        envelope["excerpt"] = json!(excerpt(&text));
    }
    io::Error::new(error.kind(), envelope.to_string())
}

/// Expose the exact failed-attempt reference in the result body as well as in
/// protocol metadata.
pub(crate) fn normalize_call(call: &kageha_core::contracts::execution::ToolCall, error: io::Error) -> io::Error {
    let error = normalize(&call.name, error);
    let mut value: Value = serde_json::from_str(&error.to_string()).expect("normalized tool error");
    value["tool_call_id"] = json!(call.id);
    io::Error::new(error.kind(), value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(error: &io::Error) -> Value {
        serde_json::from_str(&error.to_string()).unwrap()
    }

    #[test]
    fn failed_attempt_reference_keeps_tool_and_adapter_identities_distinct() {
        let call = kageha_core::contracts::execution::ToolCall{id:"call-original".into(),name:"browser_open".into(),arguments:json!({})};
        let error=normalize_call(&call,io::Error::other(json!({"error_code":"browser_binding_changed","request_id":"rpc-only"}).to_string()));
        assert_eq!(body(&error)["tool_call_id"],"call-original");
        assert_eq!(body(&error)["request_id"],"rpc-only");
        let error=normalize_call(&call,io::Error::other("Observed control changed"));
        assert_eq!(body(&error)["tool_call_id"],"call-original");
    }
    #[test]
    fn plain_failures_become_the_envelope_with_an_excerpt_and_keep_their_kind() {
        let long = format!("permission check failed\n{}", "é".repeat(3000));
        let error = normalize("web_fetch", io::Error::new(io::ErrorKind::PermissionDenied, long.clone()));
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let value = body(&error);
        assert_eq!((value["error_code"].as_str(), value["retryable"].as_bool()), (Some("tool_failed"), Some(false)));
        assert_eq!(value["summary"], "web_fetch failed: permission check failed");
        let excerpt = value["excerpt"].as_str().unwrap();
        assert!(excerpt.len() <= EXCERPT_BYTES && excerpt.len() > EXCERPT_BYTES - 4 && long.starts_with(excerpt));
        // A JSON body without a code is not structured, so it is wrapped too.
        let value = body(&normalize("mcp_call", io::Error::other(r#"{"error":"boom"}"#)));
        assert_eq!((value["error_code"].as_str(), value["excerpt"].as_str()), (Some("tool_failed"), Some(r#"{"error":"boom"}"#)));
        assert!(body(&normalize("x", io::Error::other(""))).get("excerpt").is_none());
    }

    #[test]
    fn structured_errors_are_not_wrapped_again() {
        for text in [
            json!({"error_code":"edit_not_found","retryable":false,"summary":"no"}).to_string(),
            json!({"error":{"code":"invalid_params"}}).to_string(),
            json!({"error_code":"browser_request_failed","detail":{"code":"stale"}}).to_string(),
        ] {
            assert_eq!(normalize("t", io::Error::other(text.clone())).to_string(), text);
        }
        let once = normalize("t", io::Error::other("plain"));
        let twice = normalize("t", io::Error::other(once.to_string()));
        assert_eq!(once.to_string(), twice.to_string());
    }

}
