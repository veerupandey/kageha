use super::{
    gmail_filename, gmail_id, gmail_parts, historical_gmail_subject, read_grant,
    read_with_gmail_attachment, store, ApiResult, AtomicBool, Database, Value,
};
use serde_json::json;

const GMAIL: &str = "gmail";
const FOLLOWED_SEARCH_WINDOW: u64 = 8 * 24 * 60 * 60;

fn calendar_parts<'a>(part: &'a Value, output: &mut Vec<&'a Value>) {
    let name = part["filename"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".ics") || part["mimeType"] == "text/calendar" {
        output.push(part);
    }
    if let Some(parts) = part["parts"].as_array() {
        for child in parts {
            calendar_parts(child, output);
        }
    }
}

fn header<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload["headers"].as_array()?.iter().find(|h| {
        h["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(key))
    })?["value"]
        .as_str()
}

fn preparation_attachment(payload: &Value) -> bool {
    gmail_parts(payload).any(|part| {
        let filename = gmail_filename(part).trim().to_ascii_lowercase();
        let extension = filename.rsplit_once('.').map_or("", |(_, suffix)| suffix);
        let mime = part["mimeType"]
            .as_str()
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if matches!(extension, "ics" | "ical" | "icalendar" | "ifb" | "vcs")
            || matches!(
                mime.as_str(),
                "text/calendar"
                    | "text/x-vcalendar"
                    | "application/ics"
                    | "application/ical"
                    | "application/icalendar"
                    | "application/calendar+json"
                    | "application/calendar+xml"
            )
        {
            return false;
        }
        // Name and MIME identify an attached source even when Gmail cannot supply its bytes.
        matches!(
            extension,
            "pdf"
                | "doc"
                | "docx"
                | "odt"
                | "rtf"
                | "txt"
                | "md"
                | "csv"
                | "tsv"
                | "xls"
                | "xlsx"
                | "ods"
                | "ppt"
                | "pptx"
                | "odp"
                | "html"
                | "htm"
        ) || matches!(
            mime.as_str(),
            "application/pdf"
                | "application/x-pdf"
                | "application/msword"
                | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                | "application/vnd.ms-excel"
                | "application/vnd.ms-powerpoint"
                | "application/vnd.oasis.opendocument.text"
                | "application/vnd.oasis.opendocument.spreadsheet"
                | "application/vnd.oasis.opendocument.presentation"
                | "application/rtf"
                | "text/rtf"
                | "text/plain"
                | "text/markdown"
                | "text/csv"
                | "text/tab-separated-values"
                | "text/html"
        )
    })
}

fn current_authority(db: &Database) -> ApiResult<String> {
    let connection = db.lock().map_err(store::db_error)?;
    let grant = store::get(&connection, "integration", GMAIL)
        .map_err(store::db_error)?
        .unwrap_or_default();
    if read_grant(&connection, "main", GMAIL, &grant)? {
        if let Some(authority) = grant["authorization_id"].as_str() {
            return Ok(authority.to_owned());
        }
    }
    Err((403, "Gmail access needs attention.".into()))
}

fn changed_authority() -> (u16, String) {
    (
        409,
        "Gmail authorization changed during the invitation lookup.".into(),
    )
}

fn prior_message_ids(request: &Value) -> ApiResult<Vec<&str>> {
    let Some(ids) = request.get("includeMessageIds") else {
        return Ok(Vec::new());
    };
    ids.as_array()
        .filter(|ids| ids.len() <= 2)
        .and_then(|ids| ids.iter().map(invitation_id).collect())
        .ok_or((400, "Invalid previous invitation message IDs.".into()))
}

fn invitation_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| id.len() <= 128 && gmail_id(id))
}

fn valid_page_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 512 && !token.chars().any(char::is_control)
}

fn valid_followed_list(search: &Value) -> bool {
    let messages = match search.get("messages") {
        Some(Value::Array(messages)) => {
            messages.len() <= 10
                && messages
                    .iter()
                    .all(|hit| invitation_id(&hit["id"]).is_some())
        }
        None => search["resultSizeEstimate"].as_u64() == Some(0),
        _ => false,
    };
    messages
        && search
            .get("resultSizeEstimate")
            .is_none_or(|size| size.as_u64().is_some())
        && search
            .get("nextPageToken")
            .is_none_or(|token| token.as_str().is_some_and(valid_page_token))
}

fn can_rebind(db: &Database, earlier: &str, current: &str) -> ApiResult<bool> {
    let connection = db.lock().map_err(store::db_error)?;
    let Some(earlier_subject) = historical_gmail_subject(&connection, earlier)? else {
        return Ok(false);
    };
    Ok(
        historical_gmail_subject(&connection, current)?.as_deref()
            == Some(earlier_subject.as_str()),
    )
}

/// Owner-authenticated invitation reads pin a single main-agent grant for the full request.
pub(super) fn fetch(db: &Database, request: &Value) -> ApiResult<Value> {
    let sender = request["sender"].as_str().unwrap_or_default();
    let subject = request["subject"].as_str().unwrap_or_default();
    let followed = request["mode"] == "followed_invitation";
    let changes = followed || request["mode"] == "calendar_changes";
    let valid_sender = |s: &str| {
        s.contains('@')
            && s.len() <= 254
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".@_+-".contains(&b))
    };
    let page = request["page"].as_str();
    let previous_ids = if followed {
        request["uid"]
            .as_str()
            .filter(|uid| {
                !uid.trim().is_empty() && uid.len() <= 512 && !uid.chars().any(char::is_control)
            })
            .ok_or((400, "Invalid followed invitation identity.".into()))?;
        if !valid_sender(sender) || (!request["page"].is_null() && page.is_none()) {
            return Err((400, "Invalid followed invitation organizer or page.".into()));
        }
        prior_message_ids(request)?
    } else {
        Vec::new()
    };
    let expected = request
        .get("authorizationId")
        .map(|expected| -> ApiResult<&str> {
            expected
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                .ok_or((400, "Invalid Gmail authorization binding.".into()))
        })
        .transpose()?;
    if followed && expected.is_none() {
        return Err((400, "Missing followed invitation authorization.".into()));
    }
    let resource = if changes {
        let after = request["after"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or((400, "Missing invitation cursor".into()))?;
        let before = request["before"]
            .as_u64()
            .filter(|n| *n > after)
            .ok_or((400, "Invalid invitation range".into()))?;
        if followed && before - after > FOLLOWED_SEARCH_WINDOW {
            return Err((400, "Followed invitation search range is too large.".into()));
        }
        let mut query = format!("after:{after} before:{before} {{filename:ics filename:ical}}");
        if !sender.is_empty() {
            if !valid_sender(sender) {
                return Err((400, "Invalid organizer address".into()));
            }
            query.push_str(&format!(" from:{sender}"));
        } else if request["discovery"] != true {
            return Err((400, "Select an organizer or enable discovery".into()));
        }
        let mut resource = format!("messages?q={}&maxResults=10", super::encode(&query));
        if let Some(token) = page {
            if !valid_page_token(token) {
                return Err((400, "Invalid invitation page".into()));
            }
            resource.push_str(&format!("&pageToken={}", super::encode(token)));
        }
        resource
    } else {
        if !valid_sender(sender)
            || subject.trim().is_empty()
            || subject.len() > 150
            || !subject
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" -_".contains(&b))
        {
            return Err((400, "Invalid invitation sender or subject".into()));
        }
        let query = format!("in:inbox newer_than:7d from:{sender} subject:\"{subject}\"");
        format!("messages?q={}&maxResults=10", super::encode(&query))
    };
    let authority = current_authority(db)?;
    let rebound_from =
        if let Some(expected) = expected.filter(|expected| *expected != authority.as_str()) {
            if !followed || page.is_some() || !can_rebind(db, expected, &authority)? {
                return Err(changed_authority());
            }
            Some(expected)
        } else {
            None
        };
    let cancel = AtomicBool::new(false);
    let read =
        |path: &str| read_with_gmail_attachment(db, "main", GMAIL, path, Some(&authority), &cancel);
    let search = read(&resource)?;
    if followed && !valid_followed_list(&search) {
        return Err((
            502,
            "Gmail returned an invalid followed invitation list.".into(),
        ));
    }
    let mut mail = Vec::new();
    let skip = request["seen"].as_array();
    let mut seen = std::collections::HashSet::new();
    let hits = search["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .take(10)
        .filter_map(|hit| invitation_id(&hit["id"]).map(|id| (id, false)));
    let prior = previous_ids
        .into_iter()
        .filter(|_| rebound_from.is_some())
        .map(|id| (id, true));
    for (id, from_prior) in hits.chain(prior) {
        if (!from_prior && skip.is_some_and(|s| s.iter().any(|v| v.as_str() == Some(id))))
            || !seen.insert(id)
        {
            continue;
        }
        let resource = format!("messages/{id}");
        let message = match read(&resource) {
            Err((404, _)) if from_prior => continue,
            result => result?,
        };
        let payload = &message["payload"];
        let from = header(payload, "From").unwrap_or_default().trim();
        let mailbox = from
            .rsplit_once('<')
            .and_then(|(_, a)| a.strip_suffix('>'))
            .unwrap_or(from);
        if (!changes && header(payload, "Subject") != Some(subject))
            || !valid_sender(mailbox)
            || (!sender.is_empty() && !sender.eq_ignore_ascii_case(mailbox))
        {
            continue;
        }
        let mut parts = Vec::new();
        calendar_parts(payload, &mut parts);
        if parts.len() != 1 {
            continue;
        }
        let body = &parts[0]["body"];
        let Some(size) = body["size"].as_u64().filter(|s| (1..=262_144).contains(s)) else {
            continue;
        };
        let attachment;
        let source = if let Some(id_ref) = body["attachmentId"].as_str().filter(|a| !a.is_empty()) {
            if id_ref.len() > 2048 || !gmail_id(id_ref) {
                continue;
            }
            let resource = format!("messages/{id}/attachments/{id_ref}");
            attachment = match read(&resource) {
                Err((404, _)) if from_prior => continue,
                result => result?,
            };
            if attachment["size"].as_u64() != Some(size) {
                continue;
            }
            &attachment
        } else {
            body
        };
        let Some(data) = source["data"]
            .as_str()
            .filter(|data| !data.is_empty() && data.len() <= (size as usize).div_ceil(3) * 4)
        else {
            continue;
        };
        let mut entry =
            json!({"id":id,"calendar":data,"sender":mailbox,"subject":header(payload,"Subject")});
        if changes {
            entry["preparationAttachment"] = json!(preparation_attachment(payload));
        }
        mail.push(entry);
    }
    if current_authority(db)? != authority {
        return Err(changed_authority());
    }
    let mut response = json!({"messages":mail,"nextPage":search["nextPageToken"]});
    if changes {
        response["authorizationId"] = json!(authority);
    }
    if let Some(previous) = rebound_from {
        response["reboundFromAuthorizationId"] = json!(previous);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn followed_request() -> Value {
        json!({
            "mode": "followed_invitation", "sender": "organizer@example.test",
            "uid": "saved appointment+opaque@example.test", "authorizationId": "old-grant",
            "after": 100, "before": 200
        })
    }

    #[test]
    fn followed_invitation_requires_an_exact_valid_identity_before_a_grant() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        crate::ui_credentials::initialize(&connection).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        for (field, invalid) in [
            ("sender", json!(null)),
            ("uid", json!("short\nUID")),
            ("uid", json!("q".repeat(513))),
            ("authorizationId", json!(null)),
            ("authorizationId", json!("")),
            ("before", json!(99)),
            ("before", json!(100 + FOLLOWED_SEARCH_WINDOW + 1)),
            ("page", json!(17)),
            ("includeMessageIds", json!(["ok", "../different"])),
            ("includeMessageIds", json!(["one", "two", "three"])),
        ] {
            let mut request = followed_request();
            request[field] = invalid;
            assert_eq!(fetch(&db, &request).unwrap_err().0, 400, "{field}");
        }
        assert_eq!(fetch(&db, &followed_request()).unwrap_err().0, 403);
    }

    #[test]
    fn followed_invitation_list_requires_complete_search_evidence() {
        for empty in [json!({"messages": []}), json!({"resultSizeEstimate": 0})] {
            assert!(valid_followed_list(&empty));
        }
        assert!(valid_followed_list(&json!({
            "messages": [{"id":"one_message"}], "nextPageToken":"cursor"
        })));
        for malformed in [
            json!({}),
            json!({"resultSizeEstimate":2}),
            json!({"messages":null, "resultSizeEstimate":0}),
            json!({"messages":[{"id":65}]}),
            json!({"messages":[], "nextPageToken":false}),
            json!({"messages":[], "nextPageToken":""}),
        ] {
            assert!(!valid_followed_list(&malformed), "{malformed}");
        }
    }

    #[test]
    fn followed_invitation_rejects_unknown_historical_identity_and_changed_page() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        crate::ui_credentials::initialize(&connection).unwrap();
        crate::ui_credentials::oauth_store(
            &connection,
            GMAIL,
            &json!({"access_token":"fixture"}),
            true,
            0,
        )
        .unwrap();
        let current = crate::ui_credentials::oauth_authority(&connection, GMAIL)
            .unwrap()
            .unwrap();
        store::put(
            &connection,
            "integration",
            GMAIL,
            json!({
                "id": GMAIL, "agents": ["main"], "authorization_id": current
            }),
        )
        .unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let mut request = followed_request();
        request["includeMessageIds"] = json!(["earlier_mail"]);
        assert_eq!(fetch(&db, &request).unwrap_err().0, 409);
        request["page"] = json!("later-page-from-different-authorization");
        assert_eq!(fetch(&db, &request).unwrap_err().0, 409);
    }

    #[test]
    fn followed_invitation_rebinding_uses_google_subject_instead_of_email() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        crate::ui_credentials::initialize(&connection).unwrap();
        let verify = |revision, email: &str, subject: &str| {
            crate::ui_credentials::oauth_store(
                &connection,
                GMAIL,
                &json!({"access_token":"test-fixture-token"}),
                true,
                revision,
            )
            .unwrap();
            super::super::write_profile(
                &connection,
                GMAIL,
                &json!({"emailAddress": email, "sub": subject}),
            )
            .unwrap();
            crate::ui_credentials::oauth_authority(&connection, GMAIL)
                .unwrap()
                .unwrap()
        };
        let original = verify(0, "first-alias@example.test", "same-google-subject");
        let renamed = verify(1, "new-alias@example.test", "same-google-subject");
        let different = verify(2, "first-alias@example.test", "different-google-subject");
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        assert!(can_rebind(&db, &original, &renamed).unwrap());
        assert!(!can_rebind(&db, &original, &different).unwrap());
        let mut request = followed_request();
        request["authorizationId"] = json!(original);
        assert_eq!(fetch(&db, &request).unwrap_err().0, 409);
    }

    #[test]
    fn preparation_metadata_detects_nested_and_unreadable_documents() {
        let payload = json!({"mimeType":"multipart/mixed","parts":[
            {"mimeType":"text/plain","body":{"data":"body","size":4}},
            {"mimeType":"multipart/related","parts":[
                {"mimeType":"application/octet-stream","filename":"Preparation.PDF","body":{"size":0}}
            ]}
        ]});
        assert!(preparation_attachment(&payload));
        assert!(preparation_attachment(&json!({
            "mimeType":"Application/PDF; version=1.7",
            "headers":[{"name":"content-disposition","value":"ATTACHMENT"}],
            "body":{"attachmentId":"invalid attachment reference"}
        })));
        assert!(preparation_attachment(&json!({
            "mimeType":"application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "filename":"Instructions",
            "body":{"size":1}
        })));
        assert!(preparation_attachment(&json!({
            "mimeType":"application/octet-stream",
            "filename":"Checklist.xlsx"
        })));
    }

    #[test]
    fn preparation_metadata_excludes_time_only_mail_and_inline_decorations() {
        let payload = json!({"mimeType":"multipart/mixed","parts":[
            {"mimeType":"text/calendar; method=REQUEST","filename":"update.txt","body":{"size":1}},
            {"mimeType":"application/octet-stream","filename":"Update.ICAL","body":{"size":1}},
            {"mimeType":"multipart/alternative","parts":[
                {"mimeType":"text/plain","filename":"","body":{"data":"time","size":4}},
                {"mimeType":"text/html","filename":"","body":{"data":"body","size":4}}
            ]},
            {"mimeType":"image/png","filename":"logo.png","headers":[
                {"name":"Content-Disposition","value":"inline; filename=logo.png"},
                {"name":"Content-ID","value":"<signature-logo>"}],"body":{"size":1}},
            {"mimeType":"application/octet-stream","filename":"winmail.dat","body":{"size":1}}
        ]});
        assert!(!preparation_attachment(&payload));
        assert!(!preparation_attachment(
            &json!({"mimeType":"application/pdf","body":{"size":1}})
        ));
    }
}
