//! Exact-file text reads for an explicitly authorized Drive account.
use super::{assigned_to, bearer_with_authorization, endpoints, google_authorization_changed, google_read_access, native_io, read_grant, store, verify_google_authorization, verify_rejected_google_read, ApiResult, Database};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const DOWNLOAD_LIMIT: usize = 10 * 1024 * 1024;
const TEXT_PAGE_BYTES: usize = 12 * 1024;
const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

pub(crate) fn requested(args: &Value) -> bool {
    args["integration"] == "google-drive" && args["operation"] == "read_content"
}

pub(crate) fn valid_account(id: &str) -> bool {
    super::service(id) == "google-drive"
}

pub(super) fn valid_file_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn matches_authority(info: &Value, authority: Option<&str>) -> bool {
    authority.is_some_and(|authority| {
        info["authorization_id"] == authority && info["drive_content_authority"] == authority
    })
}

pub(super) fn connection_recovery(account: &str, operation: &str, state: &str) -> Value {
    let message = if state == "disconnected" {
        "Connect this Google Drive account to finish the read."
    } else {
        "Verify or reconnect this Google Drive account to finish the read."
    };
    json!({"status":state,"account":account,"summary":message,"connector_outcome":{
        "connector":"google-drive","account":account,"state":state,"operation":operation,
        "recovery":"manage_access","message":message
    },"guidance":"This read did not verify the requested Drive data. Continue independent work using its own sources."})
}

pub(super) fn connection_block(
    connection: &rusqlite::Connection, agent: &str, account: &str, operation: &str,
) -> ApiResult<Option<Value>> {
    let info = store::get(connection, "integration", account).map_err(store::db_error)?;
    if info.is_none() && account != "google-drive" {
        // A syntactically valid but unknown secondary ID must never start another account's OAuth flow.
        return Ok(None);
    }
    let info = info.unwrap_or_default();
    if !assigned_to(agent, &info) || read_grant(connection, agent, account, &info)? {
        return Ok(None);
    }
    let state = if info["authorization_id"].is_string()
        || crate::ui_credentials::oauth_authority(connection, account)?.is_some() {
        "needs_verification"
    } else {
        "disconnected"
    };
    Ok(Some(connection_recovery(account, operation, state)))
}

fn account_access(db: &Database, agent: &str, account: &str) -> ApiResult<(Value, Option<String>)> {
    let connection = db.lock().map_err(store::db_error)?;
    let info = store::get(&connection, "integration", account)
        .map_err(store::db_error)?
        .unwrap_or_default();
    let readable = read_grant(&connection, agent, account, &info)?;
    let authority = info["authorization_id"]
        .as_str()
        .filter(|authority| readable && matches_authority(&info, Some(authority)))
        .map(str::to_owned);
    let access = if !readable {
        connection_block(&connection, agent, account, "read_content")?.unwrap_or_default()
    } else if authority.is_none() {
        json!({"status":"content_access_required", "connector_outcome":{
            "connector":"google-drive","account":account,"state":"content_access_required","operation":"read_content","recovery":"manage_access",
            "summary":"This Drive account can read file metadata. The owner can grant read-only file content access in Google Drive connection settings."
        }})
    } else {
        Value::Null
    };
    Ok((access, authority))
}

fn ensure_current(db: &Database, agent: &str, account: &str, expected: &str, pinned: Option<&str>) -> ApiResult<()> {
    verify_google_authorization(db,account,pinned)?;
    if account_access(db, agent, account)?.1.as_deref() != Some(expected) {
        verify_google_authorization(db,account,pinned)?;
        return Err((
            403,
            "Drive file content access changed during this read.".into(),
        ));
    }
    Ok(())
}

fn format(mime: &str) -> Option<(&'static str, Option<&'static str>)> {
    match mime {
        "application/vnd.google-apps.document" => Some(("txt", Some("text/plain"))),
        "application/vnd.google-apps.spreadsheet" => Some(("xlsx", Some(XLSX))),
        "application/vnd.google-apps.presentation" => Some(("pptx", Some(PPTX))),
        DOCX => Some(("docx", None)),
        XLSX => Some(("xlsx", None)),
        PPTX => Some(("pptx", None)),
        "application/pdf" => Some(("pdf", None)),
        "text/plain" | "text/csv" | "text/tab-separated-values" | "text/markdown" => {
            Some(("txt", None))
        }
        _ => None,
    }
}

fn cursor(args: &Value) -> ApiResult<Option<(&str, usize)>> {
    if args.get("cursor").is_none() {
        return Ok(None);
    }
    args["cursor"]
        .as_str()
        .and_then(|cursor| cursor.split_once(':'))
        .and_then(|(digest, offset)| {
            let offset = offset.parse::<usize>().ok()?;
            (digest.len() == 64
                && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                && (1..=1024 * 1024).contains(&offset))
            .then_some(Some((digest, offset)))
        })
        .ok_or((
            400,
            "Use the next_cursor returned by the same Drive content read.".into(),
        ))
}

fn text_page(text: &str, cursor: Option<(&str, usize)>) -> ApiResult<Value> {
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    let start = if let Some((expected, offset)) = cursor {
        if expected != digest {
            return Err((409, "Drive file content changed since the previous page. Read this file again from the beginning.".into()));
        }
        if offset >= text.len() || !text.is_char_boundary(offset) {
            return Err((
                400,
                "Use the next_cursor returned by the same Drive content read.".into(),
            ));
        }
        offset
    } else {
        0
    };
    let mut end = (start + TEXT_PAGE_BYTES).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let next = (end < text.len()).then(|| format!("{digest}:{end}"));
    Ok(json!({"text":&text[start..end],"next_cursor":next}))
}

pub(crate) fn read_file(
    db: &Database,
    agent: &str,
    account: &str,
    args: &Value,
    pinned: Option<&str>,
    cancel: &AtomicBool,
) -> ApiResult<Value> {
    let id = args["id"].as_str().filter(|id| valid_file_id(id)).ok_or((
        400,
        "Use the exact file ID returned by a Drive metadata lookup.".into(),
    ))?;
    let cursor = cursor(args)?;
    verify_google_authorization(db,account,pinned)?;
    let (access, authority) = account_access(db, agent, account)?;
    verify_google_authorization(db,account,pinned)?;
    let Some(authority) = authority else {
        return if access.is_null() {
            Err((
                403,
                "This agent has no verified access to the selected Drive account.".into(),
            ))
        } else {
            Ok(access)
        };
    };
    let endpoint = endpoints(account);
    let base = endpoint["api"]
        .as_str()
        .unwrap_or_default()
        .trim_end_matches('/');
    if !url::Url::parse(base).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    }) {
        return Err((409, "Configure an HTTPS Google Drive API endpoint.".into()));
    }
    let token = match bearer_with_authorization(db, account, pinned) {
        Ok(token) => token,
        Err(error) if google_authorization_changed(&error) => return Err(error),
        Err(error) => {
            verify_google_authorization(db,account,pinned)?;
            let connection = db.lock().map_err(store::db_error)?;
            if let Some(outcome) = connection_block(&connection, agent, account, "read_content")? {
                return Ok(outcome);
            }
            return Err(error);
        }
    };
    let file = format!("{base}/files/{id}");
    let headers = [
        ("Authorization".into(), format!("Bearer {token}")),
        ("User-Agent".into(), "Kageha-Rust".into()),
    ];
    let request = |url: &str, limit| -> ApiResult<Option<Vec<u8>>> {
        ensure_current(db,agent,account,&authority,pinned)?;
        let started = google_read_access::now_ms();
        let response = native_io::http(
            url,
            "GET",
            &headers,
            vec![],
            cancel,
            Duration::from_secs(30),
            limit,
        )
        .map_err(|error| (502, format!("Drive file read failed: {error}")))?;
        verify_google_authorization(db,account,pinned)?;
        if response.status == 401 {
            ensure_current(db, agent, account, &authority, pinned)?;
            verify_rejected_google_read(db, account, &authority, started, "Google Drive")?;
            return Ok(None);
        }
        if !(200..300).contains(&response.status) {
            return Err((
                response.status,
                format!(
                    "Google Drive returned HTTP {} for this file.",
                    response.status
                ),
            ));
        }
        Ok(Some(response.bytes))
    };
    let fields = super::encode("id,name,mimeType,trashed,size,capabilities(canDownload)");
    let Some(metadata) = request(
        &format!("{file}?supportsAllDrives=true&fields={fields}"),
        64 * 1024,
    )? else {
        return Ok(connection_recovery(account, "read_content", "needs_verification"));
    };
    let metadata: Value = serde_json::from_slice(&metadata)
        .map_err(|_| (502, "Google Drive returned invalid file metadata.".into()))?;
    if metadata["id"] != id || metadata["trashed"] != false {
        return Err((
            409,
            "Google Drive did not verify this active file ID.".into(),
        ));
    }
    if metadata["capabilities"]["canDownload"] != true {
        return Err((
            403,
            "Google Drive does not allow this account to download or export the file.".into(),
        ));
    }
    let mime = metadata["mimeType"].as_str().unwrap_or_default();
    let (suffix, export) = format(mime).ok_or((422, "This Drive file type has no supported native text extraction. Choose a document, sheet, presentation, PDF, Office file, or plain text file.".into()))?;
    let target = if let Some(mime) = export {
        format!("{file}/export?mimeType={}", super::encode(mime))
    } else {
        if metadata["size"]
            .as_str()
            .and_then(|size| size.parse::<u64>().ok())
            .is_some_and(|size| size > DOWNLOAD_LIMIT as u64)
        {
            return Err((
                422,
                "This Drive file exceeds the 10 MiB content read limit.".into(),
            ));
        }
        format!("{file}?alt=media&supportsAllDrives=true")
    };
    let Some(bytes) = request(&target, DOWNLOAD_LIMIT)? else {
        return Ok(connection_recovery(account, "read_content", "needs_verification"));
    };
    if cancel.load(Ordering::Relaxed) {
        return Err((409, "Drive file read cancelled.".into()));
    }
    ensure_current(db, agent, account, &authority, pinned)?;
    let text = crate::documents::extract_verified_bytes(bytes, suffix, cancel)
        .map_err(|_| (422, "Drive file has no readable text in the supported format. An image-only PDF may need OCR.".into()))?;
    ensure_current(db, agent, account, &authority, pinned)?;
    let page = text_page(&text, cursor)?;
    Ok(json!({"status":"ok","account":account,"data":{
        "id":id,"name":metadata["name"],"mime_type":mime,"url":format!("https://drive.google.com/open?id={id}"),
        "text":page["text"],"next_cursor":page["next_cursor"]
    }}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_secondary_drive_grant_preserves_the_exact_account_and_read_kind() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        crate::ui_credentials::use_disposable_key(&connection).unwrap();
        let account = format!("google-drive-{}", "a".repeat(32));
        crate::ui_credentials::oauth_store(&connection, &account,
            &json!({"access_token":"expired-fixture","expires_in":0}), true, 0).unwrap();
        store::put(&connection, "integration", &account, json!({"authorization_id":"prior-authority"})).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();

        let metadata = super::super::read(&db, "main", &account, "files", &AtomicBool::new(false)).unwrap();
        let content = read_file(&db, "main", &account, &json!({"id":"file-1"}),None,&AtomicBool::new(false)).unwrap();
        for (outcome, operation) in [(metadata, "read"), (content, "read_content")] {
            assert_eq!(outcome["connector_outcome"]["account"], account);
            assert_eq!(outcome["connector_outcome"]["operation"], operation);
            assert_eq!(outcome["connector_outcome"]["state"], "needs_verification");
        }
    }

    #[test]
    fn pages_keep_utf8_and_cannot_mix_file_versions() {
        let first = format!("{}éZ", "x".repeat(TEXT_PAGE_BYTES - 1));
        let a = text_page(&first, None).unwrap();
        assert_eq!(a["text"].as_str().unwrap().len(), TEXT_PAGE_BYTES - 1);
        let args = json!({"cursor":a["next_cursor"]});
        let next = cursor(&args).unwrap();
        assert_eq!(text_page(&first, next).unwrap()["text"], "éZ");
        assert_eq!(text_page(&format!("{first}!"), next).unwrap_err().0, 409);
        assert!(cursor(&json!({"cursor":"unsafe"})).is_err());
    }
}
