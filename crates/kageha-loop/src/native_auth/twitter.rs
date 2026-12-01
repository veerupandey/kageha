use crate::ui_store::{self as store, ApiResult};
use serde_json::Value;

pub(super) const ID: &str = "twitter";
pub(super) const SCOPES: &str = "tweet.read users.read offline.access";
const POST_FIELDS: &str = "tweet.fields=author_id,created_at,public_metrics";

fn numeric_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 20 && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn username(value: &str) -> bool {
    !value.is_empty() && value.len() <= 15
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn provider_path(path: &str) -> bool {
    match path.split('/').collect::<Vec<_>>().as_slice() {
        ["users", "me"] | ["tweets", "search", "recent"] => true,
        ["users", "by", "username", handle] => username(handle),
        ["tweets", id] | ["users", id, "tweets" | "mentions"] => numeric_id(id),
        _ => false,
    }
}

pub(super) fn allowed_resource(resource: &str) -> bool {
    provider_path(resource.split('?').next().unwrap_or_default())
}

pub(super) fn resource(args: &Value) -> ApiResult<String> {
    let identifier = || {
        let id = store::text(args, "id", 20)?;
        if !numeric_id(id) {
            return Err((400, "Use the numeric user or post ID returned by X.".into()));
        }
        Ok(id)
    };
    let cursor = || match args.get("cursor") {
        None | Some(Value::Null) => Ok(None),
        _ => {
            let token = store::text(args, "cursor", 512)?;
            if token.chars().any(char::is_control) {
                return Err((400, "Use the pagination token returned by X.".into()));
            }
            Ok(Some(super::encode(token)))
        }
    };
    match args["operation"].as_str() {
        Some("profile") => Ok("users/me".into()),
        Some("user") => {
            let handle = store::text(args, "username", 64)?.trim();
            let handle = handle.strip_prefix('@').unwrap_or(handle);
            if !username(handle) { return Err((400, "Use an X username such as @example.".into())); }
            Ok(format!("users/by/username/{handle}?user.fields=description,public_metrics"))
        }
        Some("post") => Ok(format!("tweets/{}?{POST_FIELDS}", identifier()?)),
        Some(operation @ ("posts" | "mentions")) => {
            let collection = if operation == "posts" { "tweets" } else { "mentions" };
            let mut path = format!("users/{}/{collection}?max_results=10&{POST_FIELDS}", identifier()?);
            if let Some(cursor) = cursor()? { path.push_str(&format!("&pagination_token={cursor}")); }
            Ok(path)
        }
        Some("search") => {
            let query = store::text(args, "query", 512)?;
            if query.chars().any(char::is_control) { return Err((400, "Use a single-line X search query.".into())); }
            let mut path = format!("tweets/search/recent?query={}&max_results=10&{POST_FIELDS}", super::encode(query));
            if let Some(cursor) = cursor()? { path.push_str(&format!("&next_token={cursor}")); }
            Ok(path)
        }
        _ => Err((400, "Use profile, user, post, posts, mentions, or search for X.".into())),
    }
}

pub(super) fn scoped_token(token: &Value) -> ApiResult<()> {
    if !SCOPES.split_whitespace().all(|scope| super::granted_scope(token, scope))
        || token["refresh_token"].as_str().is_none_or(str::is_empty) {
        return Err((403, "X did not grant read access with offline refresh. Reconnect and approve the requested scopes.".into()));
    }
    Ok(())
}

pub(super) fn response_error(error: std::io::Error) -> (u16, String) {
    let message = error.to_string();
    let guidance = match message.as_str() {
        "Provider returned HTTP 401" => "Reconnect X in Settings → Extensions.",
        "Provider returned HTTP 402" => "Check the app’s X API credits in the Developer Console.",
        "Provider returned HTTP 403" => "Check the developer app’s API access and permissions for this operation.",
        "Provider returned HTTP 404" => "The requested X account or post is unavailable.",
        "Provider returned HTTP 429" => "X rate-limited this request. Try again later.",
        _ => "Check the X API connection and try again.",
    };
    (502, format!("X API request failed: {message}. {guidance}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn endpoints_are_read_only_and_encode_user_input() {
        assert_eq!(resource(&json!({"operation":"user","username":" @Example "})).unwrap(),
            "users/by/username/Example?user.fields=description,public_metrics");
        let search = resource(&json!({"operation":"search","query":"from:hi & q=x","cursor":"abc&next_token=x"})).unwrap();
        assert!(search.contains("from%3Ahi%20%26%20q%3Dx"));
        assert!(search.ends_with("next_token=abc%26next_token%3Dx"));
        assert!(allowed_resource(&search));
        assert!(resource(&json!({"operation":"posts","id":"1/../me"})).is_err());
        assert!(resource(&json!({"operation":"publish"})).is_err());
        assert!(!allowed_resource("dm_events"));
        assert!(!allowed_resource("users/123/bookmarks"));
    }

    #[test]
    fn initial_grant_requires_read_and_refresh() {
        assert!(scoped_token(&json!({"scope":SCOPES,"refresh_token":"fixture"})).is_ok());
        assert!(scoped_token(&json!({"scope":"tweet.read users.read"})).is_err());
    }
}
