//! Run collection reads across the accounts the current agent can read.
use super::{calendar_disabled_outcome, gmail_reconnect_read, gmail_rejected_read, gmail_resource, read, read_account_status, ApiResult, Database, CALENDAR_API_DISABLED};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};

fn path_and_query(path: &str) -> (&str, &str) {
    let path = path.trim_start_matches('/');
    path.split_once('?').unwrap_or((path, ""))
}

pub(crate) fn unscoped(args: &Value) -> bool {
    if args.get("account").is_some() || args["operation"] == "status" {
        return false;
    }
    if args["integration"] == "gmail" && args["operation"] == "search" {
        return true;
    }
    let (path, query) = path_and_query(args["path"].as_str().unwrap_or(""));
    if url::form_urlencoded::parse(query.as_bytes()).any(|(key, _)| key == "pageToken") {
        return false;
    }
    match args["integration"].as_str() {
        Some("gmail") => args["operation"].is_null() && path == "messages",
        Some("google-calendar") => {
            matches!(path, "users/me/calendarList" | "calendars/primary/events")
        }
        Some("google-drive") => path == "files",
        Some("github") => github_repository(path).is_some(),
        _ => false,
    }
}

fn github_repository(path: &str) -> Option<String> {
    let mut parts = path.split('/');
    if parts.next()? != "repos" {
        return None;
    }
    let owner = parts.next()?;
    let repo = parts.next()?;
    let collection = parts.next()?;
    if !matches!(
        collection,
        "issues" | "pulls" | "commits" | "branches" | "tags" | "releases" | "contents"
    ) || parts.next().is_some()
        || owner.is_empty()
        || repo.is_empty()
    {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

pub(crate) fn search(
    db: &Database,
    agent: &str,
    args: &Value,
    cancel: &AtomicBool,
) -> ApiResult<Option<Value>> {
    if !unscoped(args) {
        return Ok(None);
    }
    let service = args["integration"].as_str().unwrap_or("");
    let gmail_path;
    let path = if service == "gmail" && args["operation"] == "search" {
        gmail_path = gmail_resource(args)?;
        gmail_path.as_deref().unwrap_or("")
    } else {
        args["path"].as_str().unwrap_or("")
    };
    let status = read_account_status(db, agent, service, args)?;
    let repository = (service == "github")
        .then(|| github_repository(path_and_query(path).0))
        .flatten();
    let mut accounts: Vec<_> = status["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|account| {
            repository.as_ref().is_none_or(|repo| {
                account["repositories"]
                    .as_array()
                    .is_some_and(|grants| grants.iter().any(|grant| grant == repo))
            })
        })
        .cloned()
        .collect();
    // Preserve the established response for callers using the primary account alone.
    if accounts.is_empty() || (accounts.len() == 1 && accounts[0]["id"] == service) {
        return Ok(None);
    }
    let mut successes = 0;
    let mut calendar_disabled = false;
    let mut calendar_primary_disabled = false;
    let mut account_rejections = Vec::new();
    for account in &mut accounts {
        if cancel.load(Ordering::Relaxed) {
            return Err((409, "Account search cancelled".into()));
        }
        let id = account["id"].as_str().unwrap_or_default();
        match read(db, agent, id, path, cancel) {
            Ok(data) if service == "google-calendar" && data["connector_outcome"]["state"] == "provider_disabled" => {
                calendar_disabled = true;
                calendar_primary_disabled |= id == service;
                account["status"] = json!("error");
                account["error"] = json!(CALENDAR_API_DISABLED);
                account["error_code"] = json!("provider_disabled");
            }
            Ok(data) if matches!(service,"google-calendar" | "google-drive") &&
                matches!(data["connector_outcome"]["state"].as_str(), Some("disconnected" | "needs_verification")) => {
                let outcome = &data["connector_outcome"];
                account["status"] = json!("error");
                account["error"] = outcome["message"].clone();
                account["error_code"] = outcome["state"].clone();
                account["connector_outcome"] = outcome.clone();
                account_rejections.push(outcome.clone());
            }
            Ok(data) => {
                successes += 1;
                account["status"] = json!("ok");
                account["data"] = data;
            }
            Err(error) if service == "gmail" && gmail_rejected_read(&error) => {
                let blocked = gmail_reconnect_read(id, "search");
                let outcome = &blocked["connector_outcome"];
                account["status"] = json!("error");
                account["error"] = outcome["message"].clone();
                account["error_code"] = outcome["state"].clone();
                account["connector_outcome"] = outcome.clone();
                account_rejections.push(outcome.clone());
            }
            Err((_, error)) => {
                account["status"] = json!("error");
                account["error"] = json!(error);
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err((409, "Account search cancelled".into()));
    }
    let status = if successes == accounts.len() {
        "ok"
    } else if successes > 0 {
        "partial"
    } else {
        "error"
    };
    let mut result = json!({"status":status,"accounts":accounts});
    if let Some(outcome) = collection_outcome(service,status,successes,calendar_disabled,calendar_primary_disabled,account_rejections) {
        result["connector_outcome"] = outcome;
    }
    Ok(Some(result))
}

fn collection_outcome(service: &str,status: &str,successes: usize,calendar_disabled: bool,
    calendar_primary_disabled: bool,mut account_rejections: Vec<Value>) -> Option<Value> {
    if calendar_disabled {
        let mut outcome = calendar_disabled_outcome(successes > 0);
        if calendar_primary_disabled {
            outcome["account"] = json!(service);
        }
        Some(outcome)
    } else if service == "google-calendar" && (account_rejections.len() > 1 || account_rejections.len() == 1 && successes > 0) {
        Some(json!({"connector":"google-calendar","operation":"read","state":"needs_verification",
            "aggregate":true,"partial":successes > 0,"message":"One or more Google Calendar accounts need verification to finish this read."}))
    } else if account_rejections.len() == 1 {
        let mut outcome = account_rejections.remove(0);
        if successes > 0 {
            outcome["partial"] = json!(true);
        }
        Some(outcome)
    } else if service == "gmail" {
        Some(json!({"connector":"gmail","state":status,"operation":"search"}))
    } else {
        None
    }
}

#[cfg(test)]
#[test]
fn calendar_collection_does_not_claim_success_or_pick_one_account_from_unfinished_work() {
    let rejection = |account| json!({"connector":"google-calendar","operation":"read","account":account,
        "state":"needs_verification","recovery":"manage_access"});
    let primary = rejection("google-calendar");
    let secondary = rejection("google-calendar-22222222222222222222222222222222");
    for (rejections,successful) in [(vec![primary.clone(),secondary.clone()],0),
        (vec![secondary.clone()],1),(vec![primary.clone(),secondary.clone()],1)] {
        let outcome = collection_outcome("google-calendar","partial",successful,false,false,rejections).unwrap();
        assert_eq!(outcome,json!({"connector":"google-calendar","operation":"read","state":"needs_verification",
            "aggregate":true,"partial":successful>0,"message":"One or more Google Calendar accounts need verification to finish this read."}));
    }
    assert_eq!(collection_outcome("google-calendar","error",0,false,false,vec![secondary.clone()]),Some(secondary.clone()));
    assert_eq!(collection_outcome("google-calendar","ok",2,false,false,vec![]),None);
    let disabled = collection_outcome("google-calendar","partial",1,true,true,vec![secondary]).unwrap();
    assert_eq!(disabled["state"],"provider_disabled");
    assert_eq!(disabled["account"],"google-calendar");
    assert_eq!(disabled["partial"],true);
    assert!(disabled.get("aggregate").is_none());
}
