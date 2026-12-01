//! Read the one Primary Calendar event corresponding to a followed invitation.
use super::{bearer, endpoints, google_subject, historical_google_profile, native_io, read_grant, store, ApiResult, Database};
#[cfg(test)]
use crate::ui_credentials;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

const CALENDAR: &str = "google-calendar";
const PROOFS: &str = "calendar-follow-identity";
const EVENTS: &str = "calendars/primary/events";
const EVENT_FIELDS: &str = "id,iCalUID,organizer(email),sequence,summary,status,start(date,dateTime,timeZone),recurrence,recurringEventId,originalStartTime,updated";
const LOOKUP_LIMIT: Duration = Duration::from_secs(10);
const RESPONSE_LIMIT: usize = 256 * 1024;
const MAX_PAGES: usize = 4;

#[derive(Clone, Copy)]
struct Binding<'a> {
    authorization_id: &'a str,
    id: &'a str,
}

struct Follow<'a> {
    uid: &'a str,
    organizer: &'a str,
    binding: Option<Binding<'a>>,
}

impl<'a> Follow<'a> {
    fn parse(args: &'a Value) -> ApiResult<Self> {
        let invalid = || {
            (
                400,
                "Provide the exact invitation UID and organizer.".into(),
            )
        };
        let uid = args["uid"]
            .as_str()
            .filter(|uid| {
                !uid.trim().is_empty()
                    && uid.chars().count() <= 450
                    && !uid.chars().any(char::is_control)
            })
            .ok_or_else(invalid)?;
        let organizer = args["organizer"]
            .as_str()
            .filter(|address| valid_organizer(address))
            .ok_or_else(invalid)?;
        let binding = match args.get("binding") {
            None | Some(Value::Null) => None,
            Some(binding) => {
                let invalid = || {
                    (
                        400,
                        "Use the exact Calendar binding returned by the lookup.".into(),
                    )
                };
                let authorization_id = binding["authorizationId"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                    .ok_or_else(invalid)?;
                let id = binding["id"]
                    .as_str()
                    .filter(|id| valid_event_id(id))
                    .ok_or_else(invalid)?;
                Some(Binding {
                    authorization_id,
                    id,
                })
            }
        };
        Ok(Self {
            uid,
            organizer,
            binding,
        })
    }

    fn identity_matches(&self, item: &Value, sparse_cancellation: bool) -> bool {
        let matches_uid = item
            .get("iCalUID")
            .map_or(sparse_cancellation, |value| value == self.uid);
        let matches_organizer = item
            .get("organizer")
            .and_then(|organizer| organizer.get("email"))
            .map_or(sparse_cancellation, |value| {
                value
                    .as_str()
                    .is_some_and(|email| email.eq_ignore_ascii_case(self.organizer))
            });
        matches_uid && matches_organizer
    }

    fn proof_key(&self, authority: &str, id: &str) -> String {
        let binding = json!([authority, id, self.uid, self.organizer.to_ascii_lowercase()]);
        format!("{:x}", Sha256::digest(binding.to_string()))
    }
}

fn valid_organizer(value: &str) -> bool {
    value.len() <= 254
        && value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.is_empty()
                && local
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
                && domain
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        })
}

fn valid_event_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

fn current_authority(connection: &rusqlite::Connection) -> ApiResult<String> {
    let grant = store::get(connection, "integration", CALENDAR)
        .map_err(store::db_error)?
        .unwrap_or_default();
    if read_grant(connection, "main", CALENDAR, &grant)? {
        if let Some(authority) = grant["authorization_id"].as_str() {
            return Ok(authority.into());
        }
    }
    Err((
        403,
        "Connect and verify read-only access to the primary Google Calendar.".into(),
    ))
}

fn ensure_current(connection: &rusqlite::Connection, authority: &str) -> ApiResult<()> {
    if current_authority(connection)? != authority {
        return Err((
            409,
            "Google Calendar authorization changed during the lookup.".into(),
        ));
    }
    Ok(())
}

fn subject_from_profile(profile: &Value) -> Option<&str> {
    if let Some(value) = profile.get("google_subject") {
        return google_subject(value);
    }
    // Older Calendar profiles recorded Google's numeric userinfo subject as
    // the account ID. Do not treat an email or a login fallback as a subject.
    let id = google_subject(&profile["account_id"])?;
    (id.bytes().all(|byte| byte.is_ascii_digit())
        && profile["email"].as_str().is_some_and(|email| email != id)
        && profile["login"].is_null())
    .then_some(id)
}

fn historical_subject(
    connection: &rusqlite::Connection,
    authority: &str,
) -> ApiResult<Option<String>> {
    let profile = historical_google_profile(connection, CALENDAR, authority)?;
    Ok(profile.as_ref().and_then(|profile| subject_from_profile(profile)).map(str::to_owned))
}

fn check_binding<'a>(
    connection: &rusqlite::Connection,
    follow: &Follow<'a>,
    authority: &str,
) -> ApiResult<Option<&'a str>> {
    let Some(binding) = follow.binding else {
        return Ok(None);
    };
    let unverified = || {
        (
            409,
            "Verify this event on the current Google Calendar connection.".into(),
        )
    };
    let prior = binding.authorization_id;
    if store::get(connection, PROOFS, &follow.proof_key(prior, binding.id))
        .map_err(store::db_error)?
        .is_none()
    {
        return Err(unverified());
    }
    if prior == authority {
        return Ok(None);
    }
    let previous = historical_subject(connection, prior)?.ok_or_else(unverified)?;
    let current = historical_subject(connection, authority)?.ok_or_else(unverified)?;
    if previous != current {
        return Err(unverified());
    }
    Ok(Some(prior))
}

fn provider_denial(status: u16, body: &[u8]) -> (u16, String) {
    if status == 401 {
        return (
            403,
            "Google rejected this Calendar credential. Reconnect Google Calendar.".into(),
        );
    }
    let (status, message) = match super::google_read_access::provider_failure(status, body) {
        "provider_disabled" => (
            403,
            super::CALENDAR_API_DISABLED,
        ),
        "reconnect" => (
            403,
            "The current Google grant does not allow Calendar reads. Reconnect Google Calendar.",
        ),
        "rate_limited" => (
            429,
            "Google Calendar limited the request rate. Try again later.",
        ),
        _ => (403, "Google Calendar read access needs attention."),
    };
    (status, message.into())
}

pub(super) fn lookup(db: &Database, request: &Value) -> ApiResult<Value> {
    let follow = Follow::parse(request)?;
    let (authority, rebound_from) = {
        let connection = db.lock().map_err(store::db_error)?;
        let authority = current_authority(&connection)?;
        let rebound_from = check_binding(&connection, &follow, &authority)?;
        (authority, rebound_from)
    };
    // A rotated grant must prove the full invitation identity in a new
    // primary-calendar search. The old provider ID cannot authorize a sparse
    // cancellation on a different grant.
    let follow = Follow {
        binding: if rebound_from.is_some() {
            None
        } else {
            follow.binding
        },
        ..follow
    };
    let token = bearer(db, CALENDAR)?;
    let endpoint = endpoints(CALENDAR);
    let base = endpoint["api"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or((503, "Google Calendar API is unavailable.".into()))?;
    let deadline = Instant::now() + LOOKUP_LIMIT;
    let headers = [
        ("Authorization".into(), format!("Bearer {token}")),
        ("Accept".into(), "application/json".into()),
        ("User-Agent".into(), "Kageha-Rust".into()),
    ];
    let cancel = AtomicBool::new(false);
    let observation = observe(&follow, |resource| {
        ensure_current(&*db.lock().map_err(store::db_error)?, &authority)?;
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return Err((502, "Google Calendar event lookup timed out.".into()));
        }
        let response = native_io::http(
            &format!("{}/{resource}", base.trim_end_matches('/')),
            "GET",
            &headers,
            vec![],
            &cancel,
            timeout,
            RESPONSE_LIMIT,
        )
        .map_err(|_| (502, "Could not read the event from Google Calendar.".into()))?;
        match response.status {
            200..=299 => serde_json::from_slice(&response.bytes)
                .map(Some)
                .map_err(|_| {
                    (
                        502,
                        "Google Calendar returned an invalid event response.".into(),
                    )
                }),
            404 | 410 if follow.binding.is_some() => Ok(None),
            401 | 403 | 429 => Err(provider_denial(response.status, &response.bytes)),
            _ => Err((
                502,
                format!(
                    "Google Calendar event lookup returned HTTP {}.",
                    response.status
                ),
            )),
        }
    })?;
    let connection = db.lock().map_err(store::db_error)?;
    ensure_current(&connection, &authority)?;
    match observation {
        Observation::Event { id, event } => {
            if follow.binding.is_none() {
                let key = follow.proof_key(&authority, &id);
                if store::get(&connection, PROOFS, &key)
                    .map_err(store::db_error)?
                    .is_none()
                {
                    store::put(&connection, PROOFS, &key, json!({})).map_err(store::db_error)?;
                }
            }
            let mut result = json!({"status":"matched","binding":{"authorizationId":authority,"id":id},"event":event});
            if let Some(prior) = rebound_from {
                result["reboundFromAuthorizationId"] = json!(prior);
            }
            Ok(result)
        }
        Observation::Absent => Ok(json!({"status":"absent"})),
        Observation::Ambiguous => Ok(json!({"status":"ambiguous"})),
    }
}

#[derive(Debug)]
enum Observation {
    Event { id: String, event: Value },
    Absent,
    Ambiguous,
}

fn observe(
    follow: &Follow<'_>,
    mut get: impl FnMut(&str) -> ApiResult<Option<Value>>,
) -> ApiResult<Observation> {
    if let Some(binding) = follow.binding {
        let resource = format!(
            "{EVENTS}/{}?fields={}",
            binding.id,
            super::encode(EVENT_FIELDS)
        );
        let Some(item) = get(&resource)? else {
            return Ok(Observation::Absent);
        };
        return Ok(
            if item["id"] == binding.id
                && follow.identity_matches(&item, item["status"] == "cancelled")
            {
                project_event(follow, &item)
            } else {
                Observation::Ambiguous
            },
        );
    }

    let list_fields = super::encode(&format!("kind,nextPageToken,items({EVENT_FIELDS})"));
    let resource = format!(
        "{EVENTS}?iCalUID={}&showDeleted=true&maxResults=25&fields={list_fields}",
        super::encode(follow.uid)
    );
    let mut matched = None;
    let mut unknown_candidate = false;
    let mut cursors = HashSet::new();
    let mut page = String::new();
    for _ in 0..MAX_PAGES {
        let response = get(&format!("{resource}{page}"))?
            .ok_or((502, "Google Calendar lookup did not return a list.".into()))?;
        let items = match response.get("items") {
            Some(Value::Array(items)) => items.as_slice(),
            None if response["kind"] == "calendar#events" => &[],
            _ => {
                return Err((
                    502,
                    "Google Calendar lookup did not return an event list.".into(),
                ))
            }
        };
        for item in items {
            if !follow.identity_matches(item, false) {
                // Google's unbound tombstones may omit the iCalendar identity
                // needed to associate them with an existing invitation.
                if item["iCalUID"] == follow.uid || item["status"] == "cancelled" {
                    unknown_candidate = true;
                }
                continue;
            }
            if matched.as_ref().is_some_and(|old: &Value| old != item) {
                return Ok(Observation::Ambiguous);
            }
            matched = Some(item.clone());
        }
        let Some(cursor) = response.get("nextPageToken") else {
            return Ok(match matched {
                Some(item) => project_event(follow, &item),
                None if unknown_candidate => Observation::Ambiguous,
                None => Observation::Absent,
            });
        };
        let cursor = cursor
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
            .ok_or((
                502,
                "Google Calendar returned an invalid page cursor.".into(),
            ))?;
        if !cursors.insert(cursor.to_owned()) {
            return Err((
                502,
                "Google Calendar repeated the event page cursor.".into(),
            ));
        }
        page = format!("&pageToken={}", super::encode(cursor));
    }
    Err((
        502,
        "Google Calendar did not complete the exact event lookup.".into(),
    ))
}

fn offset_time(time: &Value) -> Option<&str> {
    time.as_str()
        .filter(|s| s.len() <= 64 && chrono::DateTime::parse_from_rfc3339(s).is_ok())
}

fn project_event(follow: &Follow<'_>, item: &Value) -> Observation {
    let Some(id) = item["id"].as_str().filter(|id| valid_event_id(id)) else {
        return Observation::Ambiguous;
    };
    if ["recurrence", "recurringEventId", "originalStartTime"]
        .iter()
        .any(|key| item.get(*key).is_some_and(|value| !value.is_null()))
    {
        return Observation::Ambiguous;
    }
    let cancelled = item["status"] == "cancelled";
    if !item["status"].is_null()
        && !matches!(
            item["status"].as_str(),
            Some("cancelled" | "confirmed" | "tentative")
        )
    {
        return Observation::Ambiguous;
    }
    let start = if cancelled {
        None
    } else {
        offset_time(&item["start"]["dateTime"])
    };
    if !cancelled && (start.is_none() || !item["start"]["date"].is_null()) {
        return Observation::Ambiguous;
    }
    let title = item["summary"].as_str().map(|text| {
        text.chars()
            .take(160)
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .collect::<String>()
    });
    let zone = item["start"]["timeZone"].as_str().filter(|value| {
        !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
    });
    Observation::Event {
        id: id.into(),
        event: json!({"uid":follow.uid,"organizer":follow.organizer.to_ascii_lowercase(),
            "sequence":item["sequence"].as_u64().filter(|n| *n <= i32::MAX as u64),
            "title":title,"timeZone":zone,"start":start,"cancelled":cancelled,
            "updated":offset_time(&item["updated"])}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UID: &str = "matcha+appointment@example.test";
    const ORGANIZER: &str = "organizer@example.test";

    #[test]
    fn provider_errors_expose_only_bounded_actionable_reasons() {
        let response = br#"{"error":{"details":[{"reason":"SERVICE_DISABLED","metadata":{"consumer":"private-project"}}]}}"#;
        assert_eq!(
            provider_denial(403, response),
            (
                403,
                "Google Calendar API is disabled for this OAuth project.".into()
            )
        );
        let response = br#"{"error":{"errors":[{"reason":"insufficientPermissions","message":"secret detail"}]}}"#;
        assert!(provider_denial(403, response)
            .1
            .contains("Reconnect Google Calendar"));
        assert_eq!(
            provider_denial(
                403,
                br#"{"error":{"errors":[{"reason":"rateLimitExceeded"}]}}"#
            )
            .0,
            429
        );
        let response = br#"{"error":{"message":"unknown private detail"}}"#;
        assert_eq!(
            provider_denial(403, response).1,
            "Google Calendar read access needs attention."
        );
    }

    fn query() -> Value {
        json!({"uid":UID,"organizer":ORGANIZER})
    }

    fn active() -> Value {
        json!({
            "id":"pinned123", "iCalUID":UID, "organizer":{"email":"Organizer@example.test"},
            "sequence":7, "summary":"Planning", "status":"confirmed",
            "start":{"dateTime":"2026-11-27T14:30:00-08:00","timeZone":"America/Vancouver"},
            "updated":"2026-11-27T11:22:00Z", "attendees":[{"email":"private@example.test"}]
        })
    }

    #[test]
    fn exact_identity_search_uses_all_pages_and_only_projects_expected_fields() {
        let request = query();
        let follow = Follow::parse(&request).unwrap();
        let mut other = active();
        other["organizer"]["email"] = json!("someone-else@example.test");
        let mut cursor_seen = false;
        let observation = observe(&follow, |path| {
            let (path, query) = path.split_once('?').unwrap();
            assert_eq!(path, EVENTS);
            let args: std::collections::BTreeMap<_, _> =
                url::form_urlencoded::parse(query.as_bytes()).collect();
            assert_eq!(args["iCalUID"], UID);
            assert_eq!(args["showDeleted"], "true");
            assert!(args.get("timeMin").is_none());
            assert!(args.get("timeMax").is_none());
            Ok(Some(if let Some(page) = args.get("pageToken") {
                cursor_seen = true;
                assert_eq!(page, "opaque&cursor=x");
                json!({"items":[active()]})
            } else {
                json!({"items":[other],"nextPageToken":"opaque&cursor=x"})
            }))
        })
        .unwrap();
        assert!(cursor_seen);
        let Observation::Event { id, event } = observation else {
            panic!("{observation:?}")
        };
        assert_eq!(id, "pinned123");
        assert_eq!(
            event,
            json!({"uid":UID,"organizer":ORGANIZER,"sequence":7,
            "title":"Planning","timeZone":"America/Vancouver","start":"2026-11-27T14:30:00-08:00",
            "cancelled":false,"updated":"2026-11-27T11:22:00Z"})
        );
    }

    #[test]
    fn sparse_cancellations_need_a_previously_bound_matching_provider_id() {
        let request = json!({"uid":UID,"organizer":ORGANIZER,
            "binding":{"authorizationId":"expected-grant","id":"pinned123"}});
        let follow = Follow::parse(&request).unwrap();
        let observation = observe(&follow, |path| {
            assert!(path.starts_with("calendars/primary/events/pinned123?fields="));
            Ok(Some(json!({"id":"pinned123","status":"cancelled"})))
        })
        .unwrap();
        let Observation::Event { id, event } = observation else {
            panic!("{observation:?}")
        };
        assert_eq!(id, "pinned123");
        assert_eq!(
            event,
            json!({"uid":UID,"organizer":ORGANIZER,"sequence":null,"title":null,
            "timeZone":null,"start":null,"cancelled":true,"updated":null})
        );
        assert!(matches!(
            observe(&follow, |_| Ok(None)).unwrap(),
            Observation::Absent
        ));
        for tombstone in [
            json!({"id":"another","status":"cancelled"}),
            json!({"id":"pinned123","status":"cancelled","iCalUID":"another"}),
            json!({"id":"pinned123","status":"cancelled","recurringEventId":"parent"}),
            json!({"id":"pinned123","status":"cancelled","organizer":{"email":"other@example.test"}}),
        ] {
            assert!(matches!(
                observe(&follow, |_| Ok(Some(tombstone.clone()))).unwrap(),
                Observation::Ambiguous
            ));
        }
        let unbound_request = query();
        let unbound = Follow::parse(&unbound_request).unwrap();
        let result = observe(&unbound, |_| {
            Ok(Some(
                json!({"items":[{"id":"pinned123","status":"cancelled"}]}),
            ))
        })
        .unwrap();
        assert!(matches!(result, Observation::Ambiguous));
    }

    #[test]
    fn absence_ambiguity_and_invalid_pagination_remain_distinct() {
        let request = query();
        let follow = Follow::parse(&request).unwrap();
        for response in [json!({"items":[]}), json!({"kind":"calendar#events"})] {
            assert!(matches!(
                observe(&follow, |_| Ok(Some(response.clone()))).unwrap(),
                Observation::Absent
            ));
        }
        let mut duplicate = active();
        duplicate["id"] = json!("duplicate");
        assert!(matches!(
            observe(&follow, |_| Ok(Some(json!({"items":[active(),duplicate]})))).unwrap(),
            Observation::Ambiguous
        ));
        for event in [
            json!({"id":"event","iCalUID":UID,"organizer":{"email":ORGANIZER},"start":{"date":"2026-11-27"}}),
            json!({"id":"event","iCalUID":UID,"organizer":{"email":ORGANIZER},"start":{"dateTime":"2026-11-27T14:30:00"}}),
            json!({"id":"event","iCalUID":UID,"organizer":{"email":ORGANIZER},"start":{"dateTime":"2026-11-27T14:30:00Z"},"recurrence":["RRULE:FREQ=DAILY"]}),
        ] {
            assert!(matches!(
                observe(&follow, |_| Ok(Some(json!({"items":[event]})))).unwrap(),
                Observation::Ambiguous
            ));
        }
        assert_eq!(
            observe(&follow, |_| Ok(Some(
                json!({"items":[active()],"nextPageToken":"loop"})
            )))
            .unwrap_err()
            .0,
            502
        );
        assert_eq!(
            observe(&follow, |_| Ok(Some(json!({"error":"unexpected"}))))
                .unwrap_err()
                .0,
            502
        );
    }

    #[test]
    fn binding_is_proven_and_cannot_survive_an_account_change_or_different_invitation() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        ui_credentials::initialize(&connection).unwrap();
        let grant = |expected| {
            let metadata = ui_credentials::oauth_store(
                &connection,
                CALENDAR,
                &json!({"access_token":"fixture-token"}),
                true,
                expected,
            )
            .unwrap();
            let authority = ui_credentials::oauth_authority(&connection, CALENDAR)
                .unwrap()
                .unwrap();
            store::put(
                &connection,
                "integration",
                CALENDAR,
                json!({"id":CALENDAR,"authorization_id":authority}),
            )
            .unwrap();
            (metadata.revision, authority)
        };
        assert_eq!(current_authority(&connection).unwrap_err().0, 403);
        let (revision, authority) = grant(0);
        let binding = json!({"authorizationId":authority,"id":"pinned123"});
        let request = json!({"uid":UID,"organizer":ORGANIZER,"binding":binding});
        let follow = Follow::parse(&request).unwrap();
        assert_eq!(current_authority(&connection).unwrap(), authority);
        assert_eq!(
            check_binding(&connection, &follow, &authority)
                .unwrap_err()
                .0,
            409
        );
        store::put(
            &connection,
            PROOFS,
            &follow.proof_key(&authority, "pinned123"),
            json!({}),
        )
        .unwrap();
        assert!(check_binding(&connection, &follow, &authority).is_ok());
        let forged = json!({"uid":"unrelated","organizer":ORGANIZER,"binding":binding});
        assert_eq!(
            check_binding(&connection, &Follow::parse(&forged).unwrap(), &authority)
                .unwrap_err()
                .0,
            409
        );
        let (_, replacement) = grant(revision);
        assert_ne!(replacement, authority);
        assert_eq!(
            check_binding(&connection, &follow, &replacement)
                .unwrap_err()
                .0,
            409
        );
        assert_eq!(ensure_current(&connection, &authority).unwrap_err().0, 409);
    }

    #[test]
    fn a_proven_legacy_calendar_binding_can_rebind_only_to_the_same_google_subject() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        ui_credentials::initialize(&connection).unwrap();
        let grant = |expected| {
            let metadata = ui_credentials::oauth_store(
                &connection,
                CALENDAR,
                &json!({"access_token":"fixture-token"}),
                true,
                expected,
            )
            .unwrap();
            let authority = ui_credentials::oauth_authority(&connection, CALENDAR)
                .unwrap()
                .unwrap();
            (metadata.revision, authority)
        };

        let subject = "108741908274109827413";
        let (revision, prior) = grant(0);
        let old_profile = json!({"account_id":subject,"email":"old-name@example.test"});
        let reference =
            ui_credentials::save_account_metadata(&connection, CALENDAR, &old_profile, 1).unwrap();
        store::put(
            &connection,
            "integration",
            CALENDAR,
            json!({"id":CALENDAR,"authorization_id":prior,"account_ref":reference}),
        )
        .unwrap();
        let request = json!({"uid":UID,"organizer":ORGANIZER,
            "binding":{"authorizationId":prior,"id":"pinned123"}});
        let follow = Follow::parse(&request).unwrap();
        store::put(
            &connection,
            PROOFS,
            &follow.proof_key(&prior, "pinned123"),
            json!({}),
        )
        .unwrap();

        let (revision, renewed) = grant(revision);
        super::super::write_profile(
            &connection,
            CALENDAR,
            &json!({"sub":subject,"email":"new-name@example.test"}),
        )
        .unwrap();
        assert_eq!(current_authority(&connection).unwrap(), renewed);
        assert_eq!(
            check_binding(&connection, &follow, &renewed).unwrap(),
            Some(prior.as_str()),
        );
        for invalid in [
            json!({"uid":"other", "organizer":ORGANIZER, "binding":request["binding"]}),
            json!({"uid":UID, "organizer":"other@example.test", "binding":request["binding"]}),
            json!({"uid":UID, "organizer":ORGANIZER, "binding":{"authorizationId":prior,"id":"unproven"}}),
        ] {
            assert_eq!(
                check_binding(&connection, &Follow::parse(&invalid).unwrap(), &renewed)
                    .unwrap_err()
                    .0,
                409,
            );
        }

        let (_, different) = grant(revision);
        super::super::write_profile(
            &connection,
            CALENDAR,
            &json!({"sub":"109641903275109829999","email":"old-name@example.test"}),
        )
        .unwrap();
        assert_eq!(current_authority(&connection).unwrap(), different);
        assert_eq!(
            check_binding(&connection, &follow, &different)
                .unwrap_err()
                .0,
            409,
        );
    }

    #[test]
    fn a_profile_email_or_login_cannot_act_as_a_google_subject() {
        for profile in [
            json!({"account_id":"owner@example.test","email":"owner@example.test"}),
            json!({"account_id":"123456789012345678901","email":"owner@example.test","login":"local-name"}),
            json!({"account_id":"123456789012345678901","google_subject":null,"email":"owner@example.test"}),
            json!({"account_id":"123456789012345678901"}),
            json!({"google_subject":"owner@example.test"}),
        ] {
            assert_eq!(subject_from_profile(&profile), None);
        }
    }

    #[test]
    fn exact_time_lookup_does_not_expand_agent_resource_permissions() {
        for request in [
            json!({"uid":"bad\r\n","organizer":ORGANIZER}),
            json!({"uid":UID,"organizer":"wrong@example.test?access=x"}),
            json!({"uid":UID,"organizer":ORGANIZER,"binding":{"authorizationId":"grant","id":"../send"}}),
        ] {
            assert!(Follow::parse(&request).is_err());
        }
        assert!(!super::super::calendar_resource(
            "calendars/primary/events?iCalUID=bound"
        ));
        assert!(!super::super::calendar_resource(
            "calendars/primary/events/pinned123"
        ));
    }
}
