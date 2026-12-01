use super::{bearer, endpoints, read_grant, service, ApiResult};
use crate::{native_io, ui_credentials, ui_store as store, webui::Database};
use serde_json::{json, Value};
use std::{sync::atomic::AtomicBool, time::Duration};

const PROBES: &str = "google-read-access";
const MAX_AGE_MS: u64 = 15 * 60 * 1000;

pub(super) fn supports(id: &str) -> bool {
    matches!(service(id), "gmail" | "google-calendar" | "google-drive")
}

fn authority(connection: &rusqlite::Connection, id: &str) -> ApiResult<Option<String>> {
    let grant = store::get(connection, "integration", id)
        .map_err(store::db_error)?
        .unwrap_or_default();
    if !read_grant(connection, "main", id, &grant)? {
        return Ok(None);
    }
    ui_credentials::oauth_authority(connection, id)
}

pub(super) fn now_ms() -> u64 {
    kageha_credentials::crypto::now_ms()
}

pub(super) fn cached(
    connection: &rusqlite::Connection,
    id: &str,
    authority: &str,
) -> ApiResult<Option<Value>> {
    let record = store::get(connection, PROBES, id).map_err(store::db_error)?;
    Ok(record
        .filter(|record| {
            record["authorization_id"] == authority
                && record["access"]["checkedAt"]
                    .as_u64()
                    .is_some_and(|checked| now_ms().saturating_sub(checked) <= MAX_AGE_MS)
        })
        .map(|record| record["access"].clone()))
}

fn result(state: &str) -> Value {
    json!({"state":state,"checkedAt":now_ms()})
}

pub(super) fn check(db: &Database, id: &str) -> ApiResult<Value> {
    check_with(db, id, |provider, token| {
        let (resource, field, kind) = match provider {
            "gmail" => ("profile?fields=historyId", "historyId", None),
            "google-calendar" => (
                "calendars/primary/events?maxResults=1&fields=kind",
                "kind",
                Some("calendar#events"),
            ),
            "google-drive" => (
                "files?pageSize=1&fields=kind",
                "kind",
                Some("drive#fileList"),
            ),
            _ => unreachable!("only supported Google integrations can be checked"),
        };
        let config = endpoints(provider);
        let Some(base) = config["api"].as_str().filter(|base| !base.is_empty()) else {
            return "unavailable";
        };
        let url = format!("{}/{resource}", base.trim_end_matches('/'));
        let headers = [
            ("Authorization".into(), format!("Bearer {token}")),
            ("Accept".into(), "application/json".into()),
            ("User-Agent".into(), "Kageha-Rust".into()),
        ];
        let Ok(response) = native_io::http(
            &url,
            "GET",
            &headers,
            vec![],
            &AtomicBool::new(false),
            Duration::from_secs(8),
            128 * 1024,
        ) else {
            return "unavailable";
        };
        if !(200..300).contains(&response.status) {
            return provider_failure(response.status, &response.bytes);
        }
        let Ok(data) = serde_json::from_slice::<Value>(&response.bytes) else {
            return "unavailable";
        };
        if data[field].as_str().is_some_and(|value| {
            kind.map_or_else(
                || !value.is_empty() && value.bytes().all(|ch| ch.is_ascii_digit()),
                |expected| value == expected,
            )
        }) {
            "ready"
        } else {
            "unavailable"
        }
    })
}

fn check_with(
    db: &Database,
    id: &str,
    probe: impl FnOnce(&str, &str) -> &'static str,
) -> ApiResult<Value> {
    let started = now_ms();
    let initial = {
        let connection = db.lock().map_err(store::db_error)?;
        let Some(initial) = authority(&connection, id)? else {
            let has_sign_in = ui_credentials::oauth_authority(&connection, id)?.is_some();
            return Ok(result(if has_sign_in {
                "reconnect"
            } else {
                "disconnected"
            }));
        };
        initial
    };
    let state = match bearer(db, id) {
        Ok(token) => {
            if authority(&*db.lock().map_err(store::db_error)?, id)?.as_deref()
                != Some(initial.as_str())
            {
                return Ok(result("reconnect"));
            }
            probe(service(id), &token)
        }
        Err((status, error)) => {
            if matches!(status, 401 | 403 | 409) || error.contains("provider_error=invalid_grant") {
                "reconnect"
            } else {
                "unavailable"
            }
        }
    };
    Ok(publish(db, id, &initial, started, state)?.unwrap_or_else(|| result("reconnect")))
}

pub(super) fn publish(
    db: &Database,
    id: &str,
    initial: &str,
    started: u64,
    state: &str,
) -> ApiResult<Option<Value>> {
    let connection = db.lock().map_err(store::db_error)?;
    if authority(&connection, id)?.as_deref() != Some(initial) {
        return Ok(None);
    }
    if let Some(latest) = store::get(&connection, PROBES, id)
        .map_err(store::db_error)?
        .filter(|row| {
            row["authorization_id"] == initial
                && row["started_at"].as_u64().is_some_and(|t| t > started)
        })
    {
        return Ok(Some(latest["access"].clone()));
    }
    let access = result(state);
    store::put(
        &connection,
        PROBES,
        id,
        json!({"authorization_id":initial,"started_at":started,"access":access}),
    )
    .map_err(store::db_error)?;
    Ok(Some(access))
}

pub(super) fn provider_failure(status: u16, body: &[u8]) -> &'static str {
    match status {
        401 => return "reconnect",
        429 => return "rate_limited",
        403 => {}
        _ => return "unavailable",
    }
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    let reasons = ["/error/details", "/error/errors"]
        .into_iter()
        .filter_map(|path| body.pointer(path).and_then(Value::as_array))
        .flatten()
        .filter_map(|row| row["reason"].as_str());
    for reason in reasons {
        match reason {
            "SERVICE_DISABLED" | "accessNotConfigured" => return "provider_disabled",
            "ACCESS_TOKEN_SCOPE_INSUFFICIENT" | "insufficientPermissions" => return "reconnect",
            "RATE_LIMIT_EXCEEDED"
            | "rateLimitExceeded"
            | "userRateLimitExceeded"
            | "dailyLimitExceeded" => return "rate_limited",
            _ => {}
        }
    }
    "forbidden"
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCOUNT: &str = "google-calendar";

    fn database() -> Database {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        ui_credentials::initialize(&connection).unwrap();
        crate::agent_host::DatabaseState::open(connection).unwrap()
    }

    fn connect(db: &Database, id: &str, expected: u64) -> (String, u64) {
        let connection = db.lock().unwrap();
        let metadata = ui_credentials::oauth_store(
            &connection,
            id,
            &json!({"access_token":"probe-token"}),
            true,
            expected,
        )
        .unwrap();
        let authority = ui_credentials::oauth_authority(&connection, id)
            .unwrap()
            .unwrap();
        store::put(
            &connection,
            "integration",
            id,
            json!({"id":id,"authorization_id":authority}),
        )
        .unwrap();
        (authority, metadata.revision)
    }

    #[test]
    fn probe_is_bound_to_the_exact_account_and_retains_only_safe_results() {
        let db = database();
        assert_eq!(
            check_with(&db, ACCOUNT, |_, _| panic!("disconnected request")).unwrap()["state"],
            "disconnected"
        );
        let (old, revision) = connect(&db, ACCOUNT, 0);
        let (other, _) = connect(&db, "google-drive", 0);
        let access = check_with(&db, ACCOUNT, |provider, token| {
            assert_eq!((provider, token), (ACCOUNT, "probe-token"));
            provider_failure(403, br#"{"error":{"details":[{"reason":"SERVICE_DISABLED","metadata":{"consumer":"private-project"}}]}}"#)
        }).unwrap();
        assert_eq!(access["state"], "provider_disabled");
        assert_eq!(access.as_object().unwrap().len(), 2);
        assert_eq!(
            cached(&db.lock().unwrap(), ACCOUNT, &old).unwrap(),
            Some(access)
        );
        assert_eq!(
            cached(&db.lock().unwrap(), "google-drive", &other).unwrap(),
            None
        );
        let (new, _) = connect(&db, ACCOUNT, revision);
        assert_ne!(new, old);
        assert_eq!(cached(&db.lock().unwrap(), ACCOUNT, &new).unwrap(), None);
    }

    #[test]
    fn a_replaced_grant_cannot_publish_an_in_flight_probe() {
        let db = database();
        let (prior, revision) = connect(&db, ACCOUNT, 0);
        assert_eq!(
            check_with(&db, ACCOUNT, |_, _| {
                connect(&db, ACCOUNT, revision);
                "ready"
            })
            .unwrap()["state"],
            "reconnect"
        );
        assert!(cached(&db.lock().unwrap(), ACCOUNT, &prior)
            .unwrap()
            .is_none());
    }

    #[test]
    fn calendar_rejection_cannot_replace_a_newer_access_observation() {
        let db = database();
        let (current, _) = connect(&db, ACCOUNT, 0);
        let started = now_ms();
        let verified = publish(&db, ACCOUNT, &current, started + 1, "ready")
            .unwrap()
            .unwrap();

        assert_eq!(
            publish(&db, ACCOUNT, &current, started, "reconnect").unwrap(),
            Some(verified.clone())
        );
        assert_eq!(cached(&db.lock().unwrap(), ACCOUNT, &current).unwrap(), Some(verified));
    }
}
