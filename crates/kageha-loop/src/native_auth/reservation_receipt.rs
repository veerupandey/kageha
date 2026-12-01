//! Private Gmail evidence for an already scoped merchant reservation reference.
use super::{
    db_error, encode, gmail_access_on, gmail_body, gmail_id, google_read_access,
    read_with_authority, store, ApiResult, AtomicBool, Database, Value,
};
use crate::ui_verification::address;
use chrono::NaiveDate;
use regex::Regex;
use serde_json::json;
use std::{borrow::Cow, collections::HashSet, sync::LazyLock};

const GMAIL: &str = "gmail";
const SENDER: &str = "noreply@tbdine.com";
const DOMAIN: &str = "tbdine.com";
const MAX_RESULTS: usize = 10;
const WEEKDAYS: &[&str] = &["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: &[&str] = &[
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

static SUBJECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^Your reservation at (.{1,120}) (is confirmed|has been modified|(?:has been|is) cancel(?:l)?ed)$").unwrap()
});
static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bConfirmation(?:\s*#\s*|\s+(?:number|code)(?:\s*[:#]\s*|\s+))([a-z0-9_-]+)")
        .unwrap()
});
static DETAILS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bDate\s*:?\s*(Mon|Tue|Wed|Thu|Fri|Sat|Sun),\s+(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)\s+([0-9]{1,2})\s+Time\s*:?\s*([0-9]{1,2}):([0-9]{2})\s*([AP]M)\s+Party Size\s*:?\s*([0-9]{1,3})\s+Guests?\b").unwrap()
});

#[derive(PartialEq)]
struct Grant {
    authorization: String,
    recipient: String,
}

fn primary_grant(db: &Database) -> ApiResult<Grant> {
    let connection = db.lock().map_err(db_error)?;
    let blocked = || {
        (
            403,
            "The verified primary Gmail account is unavailable.".into(),
        )
    };
    if gmail_access_on(&connection, "main", GMAIL)?["status"] != "ready" {
        return Err(blocked());
    }
    let saved = store::get(&connection, "integration", GMAIL)
        .map_err(db_error)?
        .unwrap_or_default();
    let account = crate::ui_credentials::account_metadata(&connection, GMAIL)?;
    let recipient = account["email"]
        .as_str()
        .filter(|email| address(email) == Some(*email))
        .ok_or_else(blocked)?;
    let authorization = saved["authorization_id"]
        .as_str()
        .filter(|value| valid_authority(value))
        .ok_or_else(blocked)?;
    Ok(Grant {
        authorization: authorization.to_owned(),
        recipient: recipient.to_owned(),
    })
}

fn valid_reference(value: &str) -> bool {
    (3..=128).contains(&value.len()) && gmail_id(value)
}

fn valid_authority(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_:".contains(&byte))
}

fn changed_grant() -> (u16, String) {
    (
        409,
        "The verified Gmail account changed during this reservation lookup.".into(),
    )
}

fn lookup(db: &Database, grant: &Grant, path: &str) -> ApiResult<Value> {
    if primary_grant(db).ok().as_ref() != Some(grant) {
        return Err(changed_grant());
    }
    let response = read_with_authority(
        db,
        "main",
        GMAIL,
        path,
        Some(&grant.authorization),
        false,
        &AtomicBool::new(false),
    );
    if primary_grant(db).ok().as_ref() != Some(grant) {
        return Err(changed_grant());
    }
    // Do not echo a provider error body, private query, or recipient address.
    response.map_err(|(status, _)| match status {
        401 | 403 => (403, "Gmail access needs attention.".into()),
        _ => (
            502,
            "Gmail did not complete the reservation receipt lookup.".into(),
        ),
    })
}

fn header<'a>(message: &'a Value, name: &str) -> Option<Cow<'a, str>> {
    let mut values = message["payload"]["headers"]
        .as_array()?
        .iter()
        .filter(|header| {
            header["name"]
                .as_str()
                .is_some_and(|key| key.eq_ignore_ascii_case(name))
        });
    let value = values.next()?["value"].as_str()?;
    if values.next().is_some() || value.len() > 8192 {
        return None;
    }
    if !value.contains(['\r', '\n']) {
        return Some(Cow::Borrowed(value));
    }
    // Gmail may retain MIME folding. Only a whitespace continuation belongs
    // to this header; a new header line would be ambiguous.
    let mut lines = value
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    let first = lines.next().filter(|line| !line.contains('\r'))?;
    let mut unfolded = first.to_owned();
    for line in lines {
        if !line.starts_with([' ', '\t']) || line.contains('\r') {
            return None;
        }
        unfolded.push(' ');
        unfolded.push_str(line.trim_start());
    }
    Some(Cow::Owned(unfolded))
}

fn aligned_property(rule: &str, name: &str, domain: &str) -> bool {
    let mut properties = rule
        .split_ascii_whitespace()
        .skip(1)
        .filter_map(|token| token.split_once('='))
        .filter_map(|(key, value)| (key == name).then_some(value));
    properties.next() == Some(domain) && properties.next().is_none()
}

fn single_mailbox(value: &str) -> Option<&str> {
    if value.matches('@').count() != 1
        || value.matches('<').count() > 1
        || value.matches('>').count() > 1
    {
        return None;
    }
    address(value)
}

fn merchant_authenticated(message: &Value, recipient: &str) -> bool {
    let sender = header(message, "From");
    let destination = header(message, "To");
    if !sender
        .as_deref()
        .and_then(single_mailbox)
        .is_some_and(|value| value.eq_ignore_ascii_case(SENDER))
        || !destination
            .as_deref()
            .and_then(single_mailbox)
            .is_some_and(|value| value.eq_ignore_ascii_case(recipient))
    {
        return false;
    }
    let Some(authentication) =
        header(message, "Authentication-Results").map(|value| value.to_ascii_lowercase())
    else {
        return false;
    };
    let mut rules = authentication.split(';').map(str::trim);
    if rules.next() != Some("mx.google.com") {
        return false;
    }
    let mut aligned_dkim = Vec::new();
    let mut dmarc = Vec::new();
    for rule in rules {
        let Some(method) = rule.split_ascii_whitespace().next() else {
            continue;
        };
        if method.starts_with("dkim=") {
            let by_domain = aligned_property(rule, "header.d", DOMAIN);
            let by_identity = aligned_property(rule, "header.i", "@tbdine.com");
            if by_domain || by_identity {
                // If both properties are present they must identify the same sender domain.
                let consistent = (by_domain
                    || !rule
                        .split_ascii_whitespace()
                        .any(|word| word.starts_with("header.d=")))
                    && (by_identity
                        || !rule
                            .split_ascii_whitespace()
                            .any(|word| word.starts_with("header.i=")));
                aligned_dkim.push(method == "dkim=pass" && consistent);
            }
        } else if method.starts_with("dmarc=") {
            dmarc.push(method == "dmarc=pass" && aligned_property(rule, "header.from", DOMAIN));
        }
    }
    aligned_dkim == [true] && dmarc == [true]
}

fn single_slot(text: &str) -> Option<(String, String, u16)> {
    let slots: HashSet<_> = DETAILS
        .captures_iter(text)
        .map(|parts| {
            let weekday = WEEKDAYS
                .iter()
                .find(|item| parts[1].eq_ignore_ascii_case(item))?;
            let month = MONTHS
                .iter()
                .position(|item| parts[2].eq_ignore_ascii_case(item))?;
            let day: u32 = parts[3].parse().ok()?;
            NaiveDate::from_ymd_opt(2000, month as u32 + 1, day)?;
            let hour: u16 = parts[4].parse().ok()?;
            let minute: u16 = parts[5].parse().ok()?;
            let guests: u16 = parts[7].parse().ok()?;
            if !(1..=12).contains(&hour) || minute >= 60 || !(1..=100).contains(&guests) {
                return None;
            }
            Some((
                format!("{weekday}, {} {day}", MONTHS[month]),
                format!("{hour}:{minute:02} {}", parts[6].to_ascii_uppercase()),
                guests,
            ))
        })
        .collect::<Option<_>>()?;
    (slots.len() == 1)
        .then(|| slots.into_iter().next())
        .flatten()
}

enum Candidate {
    Unrelated,
    Incomplete,
    Verified(Value),
}

fn candidate(
    mut message: Value,
    id: &str,
    reference: &str,
    recipient: &str,
    after: u64,
    now: u64,
) -> Candidate {
    if message["id"] != id {
        return Candidate::Incomplete;
    }
    if let Some(labels) = message.get("labelIds") {
        let Some(labels) = labels.as_array() else {
            return Candidate::Incomplete;
        };
        if labels.iter().any(|label| label.as_str().is_none()) {
            return Candidate::Incomplete;
        }
        if labels
            .iter()
            .any(|label| matches!(label.as_str(), Some("SPAM" | "TRASH" | "DRAFT" | "SENT")))
        {
            return Candidate::Unrelated;
        }
    }
    if !merchant_authenticated(&message, recipient) {
        return Candidate::Unrelated;
    }
    let Some(received) = message["internalDate"]
        .as_str()
        .and_then(|value| value.parse::<u64>().ok())
    else {
        return Candidate::Incomplete;
    };
    if received < after {
        return Candidate::Unrelated;
    }
    if received > now {
        return Candidate::Incomplete;
    }
    gmail_body::add_message_text(&mut message);
    let Some(text) = message["body_text"]
        .as_str()
        .filter(|_| message["body_text_truncated"] == false)
    else {
        return Candidate::Incomplete;
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let references: HashSet<_> = REFERENCE
        .captures_iter(&text)
        .filter_map(|part| part.get(1))
        .map(|part| part.as_str())
        .collect();
    if !references.contains(reference) {
        // A merchant reference is opaque. A letter-case variant might be
        // the same booking, but neither the URL nor the mail can prove that.
        if references.is_empty()
            || references
                .iter()
                .any(|value| value.eq_ignore_ascii_case(reference))
        {
            return Candidate::Incomplete;
        }
        return Candidate::Unrelated;
    }
    if references.len() != 1 {
        return Candidate::Incomplete;
    }
    let raw_subject = header(&message, "Subject");
    let Some(subject) = raw_subject
        .as_deref()
        .and_then(|value| SUBJECT.captures(value.trim()))
    else {
        return Candidate::Incomplete;
    };
    let vendor = subject[1].split_whitespace().collect::<Vec<_>>().join(" ");
    if vendor.is_empty()
        || !vendor
            .chars()
            .all(|c| c.is_alphanumeric() || c.is_whitespace() || "&.'’(),-–/!?".contains(c))
    {
        return Candidate::Incomplete;
    }
    let status = match subject[2].to_ascii_lowercase().as_str() {
        "is confirmed" => "confirmed",
        "has been modified" => "modified",
        _ => "cancelled",
    };
    let slot = single_slot(&text);
    if status != "cancelled" && slot.is_none() {
        return Candidate::Incomplete;
    }
    Candidate::Verified(json!({
        "id":id,"received":received,"vendor":vendor,"reference":reference,"status":status,
        "date":slot.as_ref().map(|value| &value.0),"clock":slot.as_ref().map(|value| &value.1),
        "guests":slot.as_ref().map(|value| value.2),
    }))
}

fn search_path(reference: &str, recipient: &str, after: u64) -> String {
    let query = format!(
        r#"from:{SENDER} to:{recipient} subject:reservation after:{after} "{reference}" -in:trash -in:spam"#
    );
    format!("messages?maxResults={MAX_RESULTS}&q={}&fields=messages(id)%2CnextPageToken%2CresultSizeEstimate", encode(&query))
}

pub(super) fn fetch(db: &Database, request: &Value) -> ApiResult<Value> {
    let now = google_read_access::now_ms();
    let invalid = || (400, "Invalid reservation receipt lookup.".into());
    let fields = request
        .as_object()
        .filter(|fields| {
            fields
                .keys()
                .all(|field| matches!(field.as_str(), "reference" | "after" | "authorizationId"))
        })
        .ok_or_else(invalid)?;
    let reference = request["reference"]
        .as_str()
        .filter(|value| valid_reference(value))
        .ok_or_else(invalid)?;
    let after = request["after"]
        .as_u64()
        .filter(|after| (1..=now / 1000).contains(after))
        .ok_or_else(invalid)?;
    let expected = fields
        .get("authorizationId")
        .map(|value| {
            value
                .as_str()
                .filter(|value| valid_authority(value))
                .ok_or_else(invalid)
        })
        .transpose()?;
    let grant = primary_grant(db)?;
    if expected.is_some_and(|value| value != grant.authorization) {
        return Err(changed_grant());
    }
    let found = lookup(db, &grant, &search_path(reference, &grant.recipient, after))?;
    let mut messages = Vec::new();
    if found.get("nextPageToken").is_some() {
        return Ok(
            json!({"authorizationId":grant.authorization,"messages":messages,"complete":false}),
        );
    }
    let mut complete = true;
    match found.get("messages") {
        Some(Value::Array(rows)) if rows.len() <= MAX_RESULTS => {
            let mut seen = HashSet::new();
            for row in rows {
                let Some(id) = row["id"]
                    .as_str()
                    .filter(|id| id.len() <= 128 && gmail_id(id))
                else {
                    complete = false;
                    continue;
                };
                if !seen.insert(id) {
                    complete = false;
                    continue;
                }
                let raw = lookup(
                    db,
                    &grant,
                    &format!(
                        "messages/{id}?format=full&fields=id%2CinternalDate%2ClabelIds%2Cpayload"
                    ),
                )?;
                match candidate(
                    raw,
                    id,
                    reference,
                    &grant.recipient,
                    after * 1000,
                    google_read_access::now_ms(),
                ) {
                    Candidate::Unrelated => {}
                    Candidate::Incomplete => complete = false,
                    Candidate::Verified(message) => messages.push(message),
                }
            }
        }
        None if found["resultSizeEstimate"] == 0 => {}
        _ => complete = false,
    }
    Ok(json!({"authorizationId":grant.authorization,"messages":messages,"complete":complete}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use data_encoding::BASE64URL_NOPAD;

    const ID: &str = "fixture-message";
    const REF: &str = "FIXTURE-123";
    const OWNER: &str = "fixture@example.test";
    const AUTH: &str = "mx.google.com;\r\n dkim=pass header.i=@tbdine.com;\r\n dmarc=pass (p=NONE) header.from=tbdine.com";
    const SLOT: &str = "Date Thu, Dec 10 Time 7:30 PM Party Size 4 Guests";

    fn message(subject: &str, body: &str) -> Value {
        json!({"id":ID,"internalDate":"5000","labelIds":["INBOX"],"payload":{
            "mimeType":"text/html",
            "headers":[
                {"name":"From","value":"Vendor <noreply@tbdine.com>"},
                {"name":"To","value":"Owner <fixture@example.test>"},
                {"name":"Subject","value":format!("Your reservation at Fixture Kitchen {subject}")},
                {"name":"Authentication-Results","value":AUTH}
            ],
            "body":{"data":BASE64URL_NOPAD.encode(body.as_bytes())}
        }})
    }

    fn inspect(message: Value) -> Candidate {
        candidate(message, ID, REF, OWNER, 4000, 6000)
    }

    #[test]
    fn normalizes_only_exact_reservation_facts_and_explicit_cancellation() {
        let body = format!("<p>Confirmation #{REF} for Private Guest</p><p>{SLOT}</p><a href='https://www.tbdine.com/reply?data=private'>Chat</a>");
        let Candidate::Verified(confirmed) = inspect(message("is confirmed", &body)) else {
            panic!("authenticated exact fixture was not accepted");
        };
        assert_eq!(
            confirmed,
            json!({"id":ID,"received":5000,"vendor":"Fixture Kitchen","reference":REF,
            "status":"confirmed","date":"Thu, Dec 10","clock":"7:30 PM","guests":4})
        );
        let Candidate::Verified(cancelled) = inspect(message(
            "has been cancelled",
            &format!("Confirmation code:{REF} was cancelled."),
        )) else {
            panic!("exact cancellation was not recognized");
        };
        assert_eq!(cancelled["status"], "cancelled");
        assert!(cancelled["date"].is_null());
    }

    #[test]
    fn excludes_stale_unrelated_unaligned_and_duplicate_header_candidates() {
        let body = format!("Confirmation #{REF} {SLOT}");
        let original = message("is confirmed", &body);
        assert!(matches!(
            candidate(original.clone(), ID, REF, OWNER, 5001, 6000),
            Candidate::Unrelated
        ));
        assert!(matches!(
            candidate(original.clone(), ID, REF, "other@example.test", 4000, 6000),
            Candidate::Unrelated
        ));
        assert!(matches!(
            candidate(original.clone(), ID, "FIXTURE-1234", OWNER, 4000, 6000),
            Candidate::Unrelated
        ));

        let mut duplicate = original.clone();
        duplicate["payload"]["headers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"Authentication-Results","value":AUTH}));
        assert!(matches!(inspect(duplicate), Candidate::Unrelated));

        for value in [
            "mx.google.com; dkim=pass header.i=@tbdine.com; dmarc=fail header.from=tbdine.com",
            "mx.google.com; dkim=pass header.i=@tbdine.com; dkim=fail header.d=tbdine.com; dmarc=pass header.from=tbdine.com",
            "mx.google.com; dkim=pass header.i=@tbdine.com header.d=elsewhere.test; dmarc=pass header.from=tbdine.com",
            "mail.example.test; dkim=pass header.d=tbdine.com; dmarc=pass header.from=tbdine.com",
        ] {
            let mut unaligned = original.clone();
            unaligned["payload"]["headers"][3]["value"] = json!(value);
            assert!(matches!(inspect(unaligned), Candidate::Unrelated));
        }
    }

    #[test]
    fn exact_but_contradictory_or_incomplete_mail_never_affirms() {
        for (subject, body) in [
            ("is confirmed", format!("Confirmation #{REF}")),
            (
                "is confirmed",
                format!("Confirmation #{REF} and Confirmation #DIFFERENT {SLOT}"),
            ),
            (
                "has been modified",
                format!(
                    "Confirmation #{REF} {SLOT} Date Thu, Dec 10 Time 8:30 PM Party Size 4 Guests"
                ),
            ),
            ("is pending", format!("Confirmation #{REF} {SLOT}")),
            (
                "has been cancelled",
                format!("Confirmation #{}", REF.to_ascii_lowercase()),
            ),
        ] {
            assert!(matches!(
                inspect(message(subject, &body)),
                Candidate::Incomplete
            ));
        }
    }
}
