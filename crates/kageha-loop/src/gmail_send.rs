//! Once-only Gmail sends. Automatic scheduled delivery stays within the sending mailbox.
use crate::{
    native_auth, native_io, server, ui_credentials, ui_settings, ui_store as store, ui_uploads,
    webui::Database,
};
use data_encoding::{BASE64, BASE64URL_NOPAD};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::atomic::AtomicBool};
use crate::http::Method;

pub(crate) use kageha_channels::email_format::{self as format, report as render_report};

pub(crate) const SCOPE: &str = "https://www.googleapis.com/auth/gmail.send";
pub(crate) const KIND: &str = "gmail-reviewed-send";
pub(crate) const MAX_ATTACHMENTS: usize = 8;
pub(crate) const MAX_ATTACHMENT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_DRAFT_BYTES: usize = 65536;
pub(crate) const SEND_GRACE_SECONDS: f64 = 60.0;

pub(crate) fn incomplete_report_notice(name: &str, reason: &str) -> String {
    format!("{name} is incomplete. {reason} Open the run in Kageha for details.")
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScheduledAddress {
    pub account: Option<String>,
    pub to: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct ScheduledBinding {
    account: String,
    to: String,
    fingerprint: String,
    owner: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    inline_report: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    media_followup: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_attachments: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    exact_attachments: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin_pair: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin_thread: Option<crate::ui_email::Thread>,
}

fn sender(db: &Connection, account: &str) -> store::ApiResult<(String, String)> {
    let grant = permitted(db, account, Some("main"))?.ok_or((
        403,
        "Enable Gmail sending for Kageha in Settings → Integrations → Gmail".into(),
    ))?;
    Ok((grant, sender_address(db, account)?))
}

fn sender_address(db: &Connection, account: &str) -> store::ApiResult<String> {
    ui_credentials::account_metadata(db, account)?["email"].as_str()
        .filter(|value| address(value)).map(str::to_owned)
        .ok_or((409, "Verify the Gmail sender account first".into()))
}

fn fingerprint(account: &str, grant: &str, from: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("{account}\0{grant}\0{from}"))
    )
}

pub(crate) fn scheduled_binding(
    db: &Connection,
    options: Option<&ScheduledAddress>,
) -> store::ApiResult<String> {
    let args = options
        .and_then(|value| value.account.as_ref())
        .map_or_else(|| json!({}), |account| json!({"account":account}));
    let account = native_auth::gmail_account(&args)?;
    let (grant, from) = sender(db, account)?;
    let to = options
        .and_then(|value| value.to.as_deref())
        .unwrap_or(&from);
    if !address(to) {
        return Err((400, "Enter one recipient email address".into()));
    }
    serde_json::to_string(&ScheduledBinding {
        account: account.into(),
        to: to.into(),
        fingerprint: fingerprint(account, &grant, &from),
        owner: from == to,
        inline_report: false,
        media_followup: false,
        required_attachments: Vec::new(),
        exact_attachments: false,
        origin_pair: None,
        origin_thread: None,
    })
    .map_err(store::db_error)
}

pub(crate) fn scheduled_id(turn: &str) -> String {
    format!(
        "mail-{:x}",
        Sha256::digest(format!("scheduled-email\0{turn}"))
    )
}

pub(crate) fn scheduled_destination(binding: &str) -> Option<Value> {
    let target: ScheduledBinding = serde_json::from_str(binding).ok()?;
    Some(json!({"account":target.account,"to":target.to,"approval_required":!target.owner}))
}

pub(crate) fn permitted(
    connection: &rusqlite::Connection,
    account: &str,
    agent: Option<&str>,
) -> store::ApiResult<Option<String>> {
    let row = store::get(connection, "integration", account)
        .map_err(store::db_error)?
        .unwrap_or_default();
    let grant = ui_credentials::oauth_authority(connection, account)?;
    Ok(grant.filter(|grant| permitted_with_authority(&row, grant, agent)))
}

pub(crate) fn permitted_with_authority(row: &Value, grant: &str, agent: Option<&str>) -> bool {
    row["send_authority"].as_str() == Some(grant)
        && row["authorization_id"].as_str() == Some(grant)
        && agent.is_none_or(|agent| {
            ["agents", "write_agents"].into_iter().all(|key| {
                row[key].as_array().is_some_and(|list| list.iter().any(|entry| entry == agent))
            })
        })
}

pub(crate) fn address(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    value.len() <= 254
        && !local.is_empty()
        && domain.contains('.')
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&b))
        && domain.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
pub(crate) fn prepare(db: &Database, agent: &str, args: &Value) -> store::ApiResult<Value> {
    prepare_for_chat(db, agent, args, None)
}

fn resolve_send_account(db: &Connection, requested: Option<&str>, agent: &str) -> store::ApiResult<(String, String)> {
    if let Some(id) = requested {
        let authority = permitted(db, id, Some(agent))?.ok_or((
            403, "Connect Gmail with send permission and grant this agent send preparation in Settings".into(),
        ))?;
        return Ok((id.to_owned(), authority));
    }
    if let Some(authority) = permitted(db, "gmail", Some(agent))? {
        return Ok(("gmail".into(), authority));
    }
    for row in store::list(db, "integration").map_err(store::db_error)? {
        let Some(id) = row["id"].as_str().filter(|id| *id == "gmail" || id.starts_with("gmail-")) else { continue };
        if let Some(authority) = permitted(db, id, Some(agent))? {
            return Ok((id.to_owned(), authority));
        }
    }
    Err((403, "Connect Gmail with send permission and grant this agent send preparation in Settings".into()))
}

fn resolve_chat_attachments(db: &Database, origin: Option<(&str, &str)>, args: &Value) -> store::ApiResult<Vec<Value>> {
    let Some(items) = args.get("attachments").filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let paths = items.as_array().ok_or((400, "attachments must be an array of file paths".into()))?;
    if paths.is_empty() { return Ok(Vec::new()); }
    let Some((chat, _)) = origin else { return Err((400, "Attachments require an active chat session".into())); };
    if paths.len() > MAX_ATTACHMENTS {
        return Err((413, "Email supports up to 8 attachments totaling 8 MiB.".into()));
    }
    let (mut resolved, mut total) = (Vec::with_capacity(paths.len()), 0u64);
    for item in paths {
        let raw = item.as_str().map(str::trim).filter(|s| !s.is_empty())
            .ok_or((400, "Each attachment must be a workspace or chat file path".into()))?;
        let (_, meta) = ui_uploads::pinned(db, chat, raw)
            .map_err(|_| (404, format!("Attachment not found in this chat workspace: {raw}")))?;
        let size = meta["bytes"].as_u64().unwrap_or(0);
        total = total.saturating_add(size);
        if total > MAX_ATTACHMENT_BYTES {
            return Err((413, "Email supports up to 8 attachments totaling 8 MiB.".into()));
        }
        resolved.push(json!({"path": meta["path"], "filename": ui_uploads::safe_filename(meta["filename"].as_str().unwrap_or(raw)), "sha256": meta["sha256"], "bytes": size}));
    }
    Ok(resolved)
}

fn draft_row(
    id: &str, account: &str, agent: &str, authority: &str,
    email_binding: Value, origin: Option<(&str, &str)>,
) -> Value {
    json!({"id": id, "account": account, "agent": agent, "authority": authority, "status": "pending_review",
        "created": store::now(), "email_binding": email_binding,
        "origin_chat": origin.map(|(c, _)| c), "origin_turn": origin.map(|(_, t)| t)})
}

pub(crate) fn prepare_for_chat(
    db: &Database, agent: &str, args: &Value, origin: Option<(&str, &str)>,
) -> store::ApiResult<Value> {
    let to = store::text(args, "to", 254)?;
    let subject = store::text(args, "subject", 180)?;
    let body = store::text(args, "body", 12000)?;
    let key = store::text(args, "request_key", 120)?;
    if !address(to) || subject.chars().any(char::is_control) || body.contains('\0') {
        return Err((400, "Enter one recipient email address, a single-line subject and a plain-text body".into()));
    }
    let attachments = resolve_chat_attachments(db, origin, args)?;
    let mut connection = db.lock().map_err(store::db_error)?;
    let tx = connection.transaction().map_err(store::db_error)?;
    let origin_account = origin.map(|(c, t)| crate::ui_email::origin_account(&tx, c, t)).transpose()?.flatten();
    if let Some((chat, turn)) = origin {
        if crate::ui_email::automatic_recipient_matches(&tx, chat, turn, to, args["account"].as_str(), origin_account.as_deref())? {
            return Ok(json!({"status":"handled_by_backend","instruction":"Finish the result and save requested attachments in outputs/. The backend handles this recipient's delivery and any required approval when the run finishes."}));
        }
    }
    let requested_account = match args.get("account").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        Some(_) => Some(native_auth::gmail_account(args)?),
        None => origin_account.as_deref(),
    };
    let (account_id, authority) = resolve_send_account(&tx, requested_account, agent)?;
    let account_id = account_id.as_str();
    let request_key = origin.filter(|_| origin_account.is_some()).map(|(_, t)| format!("email:{}", crate::webui::turn_id(t, key)));
    let id = format!("mail-{:x}", Sha256::digest(format!("{agent}\0{}", request_key.as_deref().unwrap_or(key)).as_bytes()));
    let from = sender_address(&tx, account_id)?;
    let mut message = json!({"to": to, "subject": subject, "body": body, "from": from});
    if !attachments.is_empty() {
        message["session_id"] = json!(origin.map(|(c, _)| c));
        message["attachments"] = json!(attachments);
    }
    if let Some(previous) = store::get(&tx, KIND, &id).map_err(store::db_error)? {
        let saved = ui_settings::secret(&tx, &id)?;
        if serde_json::from_str::<Value>(&saved).ok().as_ref() != Some(&message) || previous["authority"] != authority || review_account(&previous) != account_id {
            return Err((409, "This request key belongs to a different email or Gmail authorization".into()));
        }
        return Ok(json!({"id": id, "status": previous["status"]}));
    }
    let stage_only = args["stage_only"] == true;
    let send_now = !stage_only && args["send_now"] == true;
    let full_autonomy_send = send_now && origin.is_some_and(|(chat, _)| {
        crate::ui_approvals::effective_profile(&tx, chat)
            .is_ok_and(|p| p == kageha_core::contracts::policy::PermissionProfile::Full)
    });
    if full_autonomy_send {
        let private_facts = crate::ui_approvals::owner_profile_private_facts(&tx);
        if !private_facts.is_empty() {
            let draft = format!("Subject: {subject}\n\n{body}");
            crate::ui_approvals::compose_scoped_disclosure(&[], &[], &private_facts, &draft, &[]).map_err(|r| (403, r))?;
        }
        ui_settings::save_secret(&tx, &id, &message.to_string())?;
        store::put(&tx, KIND, &id, draft_row(&id, account_id, agent, &authority, Value::Null, origin)).map_err(store::db_error)?;
        tx.commit().map_err(store::db_error)?;
        drop(connection);
        let sent = dispatch(db, account_id, &id, false)?;
        return Ok(json!({"id": id, "status": sent["status"], "message_id": sent["message_id"], "full_autonomy_sent": true, "attachments": attachments.len()}));
    }

    let grant_match = if stage_only {
        None
    } else {
        crate::ui_approvals::authorize_gmail_standing_grant(&tx, account_id, &from, to, subject, body, &id).map_err(|r| (403, r))?
    };
    ui_settings::save_secret(&tx, &id, &message.to_string())?;
    if let Some(matched) = grant_match {
        let mut row = draft_row(&id, account_id, agent, &authority, Value::Null, origin);
        row["grant_id"] = json!(matched.grant_id);
        row["reservation_id"] = json!(matched.reservation_id);
        store::put(&tx, KIND, &id, row).map_err(store::db_error)?;
        tx.commit().map_err(store::db_error)?;
        drop(connection);
        let now = crate::ui_schedules::timestamp();
        let dispatch_res = dispatch(db, account_id, &id, false);
        if let Some(res_id) = matched.reservation_id.as_deref() {
            if let Ok(conn) = db.lock() {
                if let Ok(journal) = crate::ui_approvals::owned(&conn) {
                    let (state, msg_id) = match &dispatch_res {
                        Ok(v) if v["status"] == "sent" => ("settled", v["message_id"].as_str()),
                        Ok(_) => ("uncertain", None),
                        Err(_) => {
                            let cur = store::get(&conn, KIND, &id).ok().flatten();
                            let pre = cur.as_ref().and_then(|v| v["status"].as_str()) == Some("pending_review");
                            (if pre { "released" } else { "uncertain" }, None)
                        }
                    };
                    let _ = journal.settle_spending_reservation(res_id, state, msg_id, now);
                }
            }
        }
        let sent = dispatch_res?;
        return Ok(json!({"id": id, "status": sent["status"], "message_id": sent["message_id"],
            "standing_grant_applied": true, "grant_id": matched.grant_id, "reservation_id": matched.reservation_id, "attachments": attachments.len()}));
    }

    let binding = crate::ui_email::outside_review_binding(&tx, to)?;
    store::put(&tx, KIND, &id, draft_row(&id, account_id, agent, &authority, json!(binding), origin)).map_err(store::db_error)?;
    let _ = crate::ui_surfaces::sync_gmail_review(&tx, account_id, &id, "pending_review", &message, None, origin.map_or("", |(c, _)| c), origin.map(|(_, t)| t));
    tx.commit().map_err(store::db_error)?;
    crate::ui_session_events::notify();
    Ok(json!({"id": id, "status": "pending_review", "stage_only": stage_only, "attachments": attachments.len(),
        "surface_id": crate::ui_surfaces::gmail_surface_id(&id),
        "instruction": if binding.is_some() { "Review the exact draft and reply with the approval code in Gmail." }
            else { "Review and send the exact email from the Living Desk or Settings → Integrations → Gmail." }}))
}

fn encoded_lines(encoded: &str) -> String {
    encoded
        .as_bytes()
        .chunks(76)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn text_part(subtype: &str, content: &str) -> String {
    let encoded = encoded_lines(&BASE64.encode(content.as_bytes()));
    format!("Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n")
}

fn message_body(message: &Value, id: &str) -> String {
    let body = message["body"].as_str().unwrap_or("");
    if message["formatted"] != true || body.trim().is_empty() {
        return text_part("plain", body);
    }
    let plain = text_part("plain", &format::plain(body));
    let html = text_part("html", &format::email(body));
    let boundary = format!("kageha-alternative-{id}");
    format!("Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n{plain}--{boundary}\r\n{html}--{boundary}--\r\n")
}

fn mime(
    message: &Value,
    id: &str,
    attachments: &[(String, String)],
    thread: Option<&crate::ui_email::Thread>,
) -> String {
    let line = message["subject"].as_str().unwrap_or("");
    let mut chunks = Vec::new();
    let mut start = 0;
    for (index, _) in line.char_indices() {
        if index - start >= 40 {
            chunks.push(&line[start..index]);
            start = index;
        }
    }
    chunks.push(&line[start..]);
    let subject = chunks
        .into_iter()
        .filter(|chunk| !chunk.is_empty())
        .map(|chunk| format!("=?UTF-8?B?{}?=", BASE64.encode(chunk.as_bytes())))
        .collect::<Vec<_>>()
        .join("\r\n ");
    // Use a stable Message-ID so a user can look for the original on an ambiguous response.
    let mut headers = format!("From: {}\r\nTo: {}\r\nSubject: {subject}\r\nMessage-ID: <{id}@kageha.local>\r\nMIME-Version: 1.0\r\n",
        message["from"].as_str().unwrap_or(""), message["to"].as_str().unwrap_or(""));
    if let Some(thread) = thread {
        let references = thread
            .references
            .iter()
            .filter(|value| *value != &thread.parent)
            .chain(std::iter::once(&thread.parent))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\r\n ");
        headers.push_str(&format!(
            "In-Reply-To: {}\r\nReferences: {references}\r\n",
            thread.parent
        ));
    }
    let text = message_body(message, id);
    if attachments.is_empty() {
        return headers + &text;
    }
    let boundary = format!("kageha-{id}");
    let mut result = format!("{headers}Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n{text}");
    for (filename, data) in attachments {
        let media_type = ui_uploads::mime(filename);
        let disposition = if filename.is_ascii() {
            format!("filename=\"{filename}\"")
        } else {
            filename
                .as_bytes()
                .chunks(16)
                .enumerate()
                .map(|(index, bytes)| {
                    let encoded = bytes
                        .iter()
                        .map(|byte| format!("%{byte:02X}"))
                        .collect::<String>();
                    let charset = if index == 0 { "UTF-8''" } else { "" };
                    format!("filename*{index}*={charset}{encoded}")
                })
                .collect::<Vec<_>>()
                .join(";\r\n ")
        };
        result.push_str(&format!("--{boundary}\r\nContent-Type: {media_type}\r\nContent-Disposition: attachment;\r\n {disposition}\r\nContent-Transfer-Encoding: base64\r\n\r\n{data}\r\n"));
    }
    result + &format!("--{boundary}--\r\n")
}

fn review_account(row: &Value) -> &str {
    row["account"].as_str().unwrap_or("gmail")
}

fn scheduled_sender(db: &Connection, binding: &ScheduledBinding) -> store::ApiResult<(String, String)> {
    let (authority, from) = sender(db, &binding.account)?;
    if binding.fingerprint != fingerprint(&binding.account, &authority, &from)
        || binding.owner != (from == binding.to)
    {
        return Err((409, "The Gmail account changed. Select email delivery again in the schedule.".into()));
    }
    Ok((authority, from))
}

pub(crate) fn scheduled_result_can_continue(db: &Connection, turn: &str, binding: &str) -> store::ApiResult<bool> {
    let binding: ScheduledBinding = serde_json::from_str(binding).map_err(store::db_error)?;
    if binding.media_followup || store::get(db, KIND, &scheduled_id(turn)).map_err(store::db_error)?.is_some() {
        return Ok(false);
    }
    match scheduled_sender(db, &binding) {
        Ok(_) => Ok(true),
        Err((400..=499, _)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) struct ScheduledReportOpts<'a> {
    pub owner: bool,
    pub reply_thread: bool,
    pub inline_report: bool,
    pub required_attachments: &'a [String],
    pub exact_attachments: bool,
}

pub(crate) enum ScheduledPayload {
    Pending,
    Ready {
        completed: bool,
        subject: String,
        body: String,
        attachments: Vec<Value>,
        schedule_failure: Option<String>,
    },
}

/// Shared scheduled email payload assembly used by both paired replies (`ui_email`)
/// and direct/reviewed sends (`gmail_send`).
pub(crate) fn build_scheduled_payload(
    db: &Connection,
    turn: &str,
    session: &str,
    request: &str,
    name: &str,
    missed: bool,
    reason: Option<&str>,
    opts: &ScheduledReportOpts<'_>,
) -> store::ApiResult<ScheduledPayload> {
    let (result_turn, result_request) =
        crate::ui_schedules::email_result_source(db, turn, session, request)?;
    let reason = reason.filter(|_| result_request == request);
    let result: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT status,answer FROM native_chat_turns WHERE chat_id=? AND request_id=?",
            params![session, result_request],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(store::db_error)?;
    let status = result.as_ref().map(|(status, _)| status.as_str());
    if !missed && matches!(status, None | Some("running" | "waiting_for_unlock")) {
        return Ok(ScheduledPayload::Pending);
    }
    let completed = !missed && status == Some("completed");
    if !completed && !opts.owner {
        return Err((
            409,
            reason
                .unwrap_or("The scheduled run did not produce a completed report")
                .into(),
        ));
    }
    let mut schedule_failure = None;
    let (subject, body, attachments) = if completed {
        let report = if opts.owner && opts.inline_report {
            crate::ui_workspace::inline_report_source(db, session, &result_turn)
                .map_err(store::db_error)?
        } else {
            None
        };
        let raw_answer = report.or_else(|| result.and_then(|(_, body)| body));
        let missing_summary = raw_answer.as_deref().is_none_or(|b| b.trim().is_empty());
        let mut body = if opts.reply_thread {
            raw_answer.unwrap_or_else(|| name.to_owned())
        } else {
            raw_answer.unwrap_or_default()
        };
        let files = scheduled_attachments(
            db,
            session,
            &result_turn,
            opts.required_attachments,
            opts.exact_attachments,
        )
        .and_then(|files| {
            if opts.inline_report && !opts.required_attachments.is_empty() && missing_summary {
                return Err((409, "The scheduled report is missing its email summary".into()));
            }
            if !opts.reply_thread && body.trim().is_empty() && files.is_empty() {
                return Err((409, "The scheduled run produced an empty report".into()));
            }
            Ok(files)
        });
        match files {
            Ok(attachments) => {
                let body = if opts.owner {
                    report_email_body(name, body, &attachments, opts.inline_report)
                } else {
                    body
                };
                (name.to_owned(), body, attachments)
            }
            Err((409 | 413, error))
                if opts.owner
                    && !opts.required_attachments.is_empty()
                    && (opts.reply_thread || !opts.exact_attachments) =>
            {
                let notice = incomplete_report_notice(name, &error);
                if !opts.exact_attachments {
                    schedule_failure = Some(error);
                }
                let body = if opts.reply_thread {
                    report_email_body(name, notice, &[], opts.inline_report)
                } else {
                    notice
                };
                (format!("{name} is incomplete"), body, Vec::new())
            }
            Err((413, _)) if opts.reply_thread => {
                body.push_str("\n\nThe files exceed the email limit. You can open them in the scheduled run in Kageha.");
                (
                    name.to_owned(),
                    report_email_body(name, body, &[], opts.inline_report),
                    Vec::new(),
                )
            }
            Err(error) => return Err(error),
        }
    } else if opts.reply_thread {
        let reason = reason.unwrap_or("See the scheduled run status in Kageha.");
        if !opts.exact_attachments && !opts.required_attachments.is_empty() {
            schedule_failure = Some(reason.to_owned());
        }
        (name.to_owned(), format!("{name} did not complete. {reason}"), Vec::new())
    } else {
        let reason = reason.unwrap_or("Kageha could not complete the scheduled run. See the job status in Kageha.");
        let subject = if opts.required_attachments.is_empty() || opts.exact_attachments {
            format!("{name} did not run")
        } else {
            schedule_failure = Some(reason.to_owned());
            format!("{name} did not complete")
        };
        (subject, reason.into(), Vec::new())
    };
    Ok(ScheduledPayload::Ready {
        completed,
        subject,
        body,
        attachments,
        schedule_failure,
    })
}

pub(crate) fn scheduled_delivery(
    db: &Database,
    turn: &str,
    session: &str,
    request: &str,
    name: &str,
    binding: &str,
    missed: bool,
    reason: Option<&str>,
) -> store::ApiResult<&'static str> {
    let id = scheduled_id(turn);
    let binding: ScheduledBinding = serde_json::from_str(binding).map_err(store::db_error)?;
    let current = {
        let mut connection = db.lock().map_err(store::db_error)?;
        let tx = connection.transaction().map_err(store::db_error)?;
        if let Some(row) = store::get(&tx, KIND, &id).map_err(store::db_error)? {
            row
        } else {
            let opts = ScheduledReportOpts {
                owner: binding.owner,
                reply_thread: false,
                inline_report: binding.inline_report,
                required_attachments: &binding.required_attachments,
                exact_attachments: binding.exact_attachments,
            };
            let payload = build_scheduled_payload(&tx, turn, session, request, name, missed, reason, &opts)?;
            let ScheduledPayload::Ready { completed, subject, body, attachments, schedule_failure } = payload else {
                return Ok("pending");
            };
            let (authority, from) = scheduled_sender(&tx, &binding)?;
            let message = json!({"to":binding.to,"subject":subject,"body":body,"from":from,
                "formatted":binding.owner,"session_id":session,"attachments":attachments})
            .to_string();
            if message.len() > MAX_DRAFT_BYTES {
                return Err((
                    413,
                    "The scheduled report exceeds the email body limit. Open the run in Kageha."
                        .into(),
                ));
            }
            let initial = if binding.owner {
                "ready"
            } else {
                "pending_review"
            };
            let email_binding = if binding.owner {
                None
            } else {
                crate::ui_email::outside_review_binding(&tx, &binding.to)?
            };
            let row = json!({"id":id,"account":binding.account,"agent":"main","authority":authority,
                "status":initial,"scheduled":true,"created":store::now(),"email_binding":email_binding,
                "media_turn":(completed && binding.owner && binding.media_followup).then_some(turn),
                "origin_pair":binding.origin_pair,"origin_thread":binding.origin_thread,
                "schedule_failure":schedule_failure});
            ui_settings::save_secret(&tx, &id, &message)?;
            store::put(&tx, KIND, &id, row.clone()).map_err(store::db_error)?;
            tx.commit().map_err(store::db_error)?;
            row
        }
    };
    let state = match current["status"].as_str() {
        Some("pending_review") => "pending_review",
        Some("sent") => "sent",
        Some("ready") if binding.owner => {
            let receipt = dispatch(db, &binding.account, &id, true)?;
            if receipt["status"] == "sent" {
                "sent"
            } else {
                "uncertain"
            }
        }
        Some("dispatching")
            if store::now() - current["dispatch_started"].as_f64().unwrap_or(0.0) < SEND_GRACE_SECONDS =>
        {
            "pending"
        }
        _ => "uncertain",
    };
    if state == "sent" {
        if let Some(reason) = current["schedule_failure"].as_str() {
            return Err((409, reason.to_owned()));
        }
    }
    Ok(state)
}

pub(crate) fn report_email_body(name: &str, answer: String, attachments: &[Value], inline: bool) -> String {
    if inline && !answer.trim().is_empty() {
        return answer;
    }
    let has_format = |format| attachments.iter().any(|file| {
        file["filename"].as_str()
            .and_then(|name| Path::new(name).extension())
            .is_some_and(|extension| extension.eq_ignore_ascii_case(format))
    });
    let formats = match (has_format("html"), has_format("pdf")) {
        (true, true) => "HTML and PDF",
        (true, false) => "HTML",
        (false, true) => "PDF",
        (false, false) => return answer,
    };
    format!("## {name}\n\nYour report is ready. Open the attached {formats} for the full edition.")
}

pub(crate) fn inline_report_fits(source: &str) -> bool {
    // Leave room for the draft's recipient, subject and attachment metadata.
    serde_json::to_string(source).is_ok_and(|content| content.len() <= MAX_DRAFT_BYTES - 8192)
}

pub(crate) fn validate_required_attachments(names: &[String]) -> Result<(), &'static str> {
    if names.len() > MAX_ATTACHMENTS {
        return Err("Choose at most eight required attachments");
    }
    for (index, name) in names.iter().enumerate() {
        let expanded = name.replace("{date}", "2000-01-01");
        let valid = expanded.rsplit_once('.').is_some_and(|(stem, extension)| {
            matches!(extension, "html" | "pdf")
                && stem.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && stem.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        });
        if !valid || expanded.len() > 100 || name.matches("{date}").count() > 1 || names[..index].contains(name) {
            return Err("Use distinct HTML or PDF filenames, optionally with {date}");
        }
    }
    Ok(())
}

pub(crate) fn scheduled_attachments(
    db: &Connection,
    session: &str,
    turn: &str,
    required: &[String],
    exact: bool,
) -> store::ApiResult<Vec<Value>> {
    if required.is_empty() {
        return collect_attachments(db, session, turn, None);
    }
    validate_required_attachments(required).map_err(|error| (409, error.into()))?;
    let paths = if exact {
        None
    } else {
        Some(json!(required.iter().map(|name| format!("workspace/outputs/{name}")).collect::<Vec<_>>()).to_string())
    };
    let files = collect_attachments(db, session, turn, paths.as_deref())?;
    let mut ordered = Vec::with_capacity(required.len());
    let mut missing = Vec::new();
    for name in required {
        let expected = format!("workspace/outputs/{name}");
        if let Some(file) = files.iter().find(|file| file["path"] == expected && file["filename"] == *name) {
            let mut file = file.clone();
            if name.ends_with(".pdf") {
                file["require_pdf"] = json!(true);
            }
            ordered.push(file);
        } else {
            missing.push(name.as_str());
        }
    }
    if !missing.is_empty() {
        return Err((409, format!("Missing required attachments: {}.", missing.join(", "))));
    }
    if exact && files.len() != ordered.len() {
        return Err((409, "The run produced extra files beyond the required attachments.".into()));
    }
    Ok(ordered)
}

pub(crate) fn turn_attachments(
    db: &Connection,
    session: &str,
    turn: &str,
) -> store::ApiResult<Vec<Value>> {
    collect_attachments(db, session, turn, None)
}

fn collect_attachments(
    db: &Connection,
    session: &str,
    turn: &str,
    selected_paths: Option<&str>,
) -> store::ApiResult<Vec<Value>> {
    let mut query = db.prepare(
        "SELECT a.path,u.filename,a.sha256,u.size FROM ui_turn_artifacts a
         JOIN ui_uploads u ON u.chat_id=a.chat_id AND u.path=a.path
         WHERE a.chat_id=? AND a.turn_id=? AND (a.path LIKE 'workspace/outputs/%' OR a.path LIKE 'artifacts/%')
         AND (?3 IS NULL OR a.path IN (SELECT value FROM json_each(?3)))
         ORDER BY a.path LIMIT ?4",
    ).map_err(store::db_error)?;
    let rows = query
        .query_map(params![session, turn, selected_paths, MAX_ATTACHMENTS + 1], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, u64>(3)?,
            ))
        })
        .map_err(store::db_error)?;
    let mut attachments = Vec::new();
    let mut total = 0u64;
    for row in rows {
        let (path, filename, sha256, size) = row.map_err(store::db_error)?;
        let filename = ui_uploads::safe_filename(&filename);
        let sha256 = sha256.ok_or_else(|| (409, format!("{filename} has no verified saved version.")))?;
        total = total.saturating_add(size);
        if attachments.len() >= MAX_ATTACHMENTS || total > MAX_ATTACHMENT_BYTES {
            return Err((413, "Scheduled email supports up to 8 attachments totaling 8 MiB. Open the files in Kageha.".into()));
        }
        attachments.push(
            json!({"path":path,"filename":filename,
            "sha256":sha256,"bytes":size}),
        );
    }
    Ok(attachments)
}

pub(crate) fn attachment_content(
    db: &Database,
    message: &Value,
) -> store::ApiResult<Vec<(String, String)>> {
    let mut attachments = Vec::new();
    for attachment in message["attachments"].as_array().into_iter().flatten() {
        let session = message["session_id"].as_str().ok_or_else(invalid_attachment)?;
        let (name, bytes) = verified_attachment_bytes(db, session, attachment)?;
        if attachment["require_pdf"] == true && !bytes.starts_with(b"%PDF-") {
            return Err((409, format!("{name} is not a valid PDF.")));
        }
        attachments.push((name, encoded_lines(&BASE64.encode(&bytes))));
    }
    Ok(attachments)
}

fn invalid_attachment() -> (u16, String) {
    (409, "An attachment changed or is unavailable. Open the scheduled run in Kageha.".into())
}

pub(crate) fn verified_attachment_bytes(
    db: &Database,
    session: &str,
    attachment: &Value,
) -> store::ApiResult<(String, Vec<u8>)> {
    let path = attachment["path"].as_str().ok_or_else(invalid_attachment)?;
    let name = attachment["filename"].as_str().ok_or_else(invalid_attachment)?;
    let hash = attachment["sha256"].as_str().ok_or_else(invalid_attachment)?;
    let (file, current) = ui_uploads::pinned(db, session, path).map_err(|_| invalid_attachment())?;
    if current["sha256"] != hash || current["bytes"] != attachment["bytes"] {
        return Err(invalid_attachment());
    }
    let cancel = AtomicBool::new(false);
    let bytes = kageha_workspace::file_snapshot(
        &file,
        Some(hash),
        &kageha_core::contracts::execution::Control { cancelled: &cancel, deadline: None },
    ).map_err(|_| invalid_attachment())?.bytes;
    Ok((ui_uploads::safe_filename(name), bytes))
}

pub(crate) fn pending_review_entries(db: &Connection) -> store::ApiResult<Vec<Value>> {
    let mut stmt = db.prepare_cached(
        "SELECT body FROM ui_documents WHERE kind='gmail-reviewed-send' AND CASE WHEN json_valid(body)
         THEN json_extract(body,'$.status') IN ('pending_review','unverified','dispatching') ELSE 1 END ORDER BY id",
    ).map_err(store::db_error)?;
    let mut rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(store::db_error)?
        .map(|body| serde_json::from_str::<Value>(&body.map_err(store::db_error)?).map_err(store::db_error))
        .collect::<store::ApiResult<Vec<_>>>()?;
    rows.sort_by(|a, b| b["created"].as_f64().unwrap_or(0.0).total_cmp(&a["created"].as_f64().unwrap_or(0.0)));
    let mut out = Vec::new();
    for row in rows.into_iter().filter(|r| matches!(r["status"].as_str(), Some("pending_review" | "unverified" | "dispatching"))).take(12) {
        let Some(id) = row["id"].as_str() else { continue };
        let message: Value = serde_json::from_str(&ui_settings::secret(db, id)?).unwrap_or_default();
        out.push(json!({
            "id": id, "account": review_account(&row), "status": row["status"],
            "message": message, "message_id": row["message_id"],
            "origin_chat": row["origin_chat"], "origin_turn": row["origin_turn"],
        }));
    }
    Ok(out)
}

pub(crate) fn review_snapshot(db: &Connection, id: &str) -> store::ApiResult<Option<Value>> {
    let Some(row) = store::get(db, KIND, id).map_err(store::db_error)? else { return Ok(None) };
    let message: Value = serde_json::from_str(&ui_settings::secret(db, id)?).unwrap_or_default();
    Ok(Some(json!({
        "id": id, "account": review_account(&row), "status": row["status"],
        "message": message, "message_id": row["message_id"],
        "origin_chat": row["origin_chat"], "origin_turn": row["origin_turn"],
    })))
}

pub(crate) fn update_pending_draft(
    db: &Database, account: &str, id: &str, subject: Option<&str>, body: Option<&str>,
) -> store::ApiResult<Value> {
    let mut conn = db.lock().map_err(store::db_error)?;
    let tx = conn.transaction().map_err(store::db_error)?;
    let row = review_for_account(&tx, account, id)?;
    if row["status"] != "pending_review" {
        return Err((409, "Only drafts awaiting review can be edited.".into()));
    }
    let mut message: Value = serde_json::from_str(&ui_settings::secret(&tx, id)?).map_err(store::db_error)?;
    if let Some(s) = subject {
        let s = s.trim();
        if s.is_empty() || s.chars().count() > 180 || s.chars().any(char::is_control) {
            return Err((400, "Enter a single-line subject up to 180 characters.".into()));
        }
        message["subject"] = json!(s);
    }
    if let Some(b) = body {
        if b.trim().is_empty() || b.chars().count() > 12000 || b.contains('\0') {
            return Err((400, "Enter a plain-text message body up to 12,000 characters.".into()));
        }
        message["body"] = json!(b);
    }
    ui_settings::save_secret(&tx, id, &message.to_string())?;
    store::put(&tx, KIND, id, row).map_err(store::db_error)?;
    tx.commit().map_err(store::db_error)?;
    Ok(json!({"id": id, "status": "pending_review", "message": message}))
}

pub(crate) fn cancel_pending(db: &Database, account: &str, id: &str) -> store::ApiResult<Value> {
    let mut conn = db.lock().map_err(store::db_error)?;
    let tx = conn.transaction().map_err(store::db_error)?;
    let mut row = review_for_account(&tx, account, id)?;
    if row["status"] != "pending_review" {
        return Err((409, "Only drafts awaiting review can be discarded.".into()));
    }
    let message: Value = serde_json::from_str(&ui_settings::secret(&tx, id)?).unwrap_or_default();
    row["status"] = json!("cancelled");
    store::put(&tx, KIND, id, row).map_err(store::db_error)?;
    tx.commit().map_err(store::db_error)?;
    Ok(json!({"id": id, "status": "cancelled", "message": message}))
}

pub(crate) fn dispatch_reviewed(db: &Database, account: &str, id: &str) -> store::ApiResult<Value> {
    dispatch(db, account, id, false)
}

pub(crate) fn check_reviewed_delivery(db: &Database, account: &str, id: &str) -> store::ApiResult<Value> {
    let row = check_delivery(db, account, id)?;
    Ok(review_delivery_view(&row))
}

pub(crate) fn route(
    db: &Database,
    account: &str,
    action: &str,
    method: &Method,
) -> store::ApiResult<Value> {
    if action == "outbox" && method == &Method::Get {
        let connection = db.lock().map_err(store::db_error)?;
        let mut rows = store::list(&connection, KIND).map_err(store::db_error)?;
        rows.sort_by(|a, b| {
            b["created"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&a["created"].as_f64().unwrap_or(0.0))
        });
        let mut results = Vec::new();
        rows.sort_by_key(|row| match row["status"].as_str() {
            Some("pending_review") => 0,
            Some("dispatching" | "unverified") => 1,
            _ => 2,
        });
        for row in rows
            .into_iter()
            .filter(|row| review_account(row) == account && row["status"] != "ready")
            .take(25)
        {
            let id = row["id"].as_str().unwrap_or("");
            let message: Value =
                serde_json::from_str(&ui_settings::secret(&connection, id)?).unwrap_or_default();
            results.push(
                json!({"id":id,"status":row["status"],"agent":row["agent"],"message":message,
                "message_id":row["message_id"],"approval_by_email":row["email_binding"].is_string(),
                "can_check_delivery":checkable(&row)}),
            );
        }
        return Ok(json!({"messages":results}));
    }
    let item = action.strip_prefix("outbox/").ok_or((404, "Gmail outbox item not found".into()))?;
    let check = item.strip_suffix("/check-delivery");
    let id = check.unwrap_or(item);
    if !(server::identifier(id)
        || (id.len() == 69 && id.starts_with("mail-") && id[5..].bytes().all(|v| v.is_ascii_hexdigit())))
    {
        return Err((404, "Gmail outbox item not found".into()));
    }
    if method != &Method::Post {
        return Err((405, "Use POST for this Gmail outbox action.".into()));
    }
    if check.is_some() {
        let row = check_delivery(db, account, id)?;
        return Ok(review_delivery_view(&row));
    }
    dispatch(db, account, id, false)
}

fn checkable(row: &Value) -> bool {
    row["status"] == "unverified" || (row["status"] == "dispatching"
        && store::now() - row["dispatch_started"].as_f64().unwrap_or(0.0) >= SEND_GRACE_SECONDS)
}

fn review_delivery_view(row: &Value) -> Value {
    json!({"id":row["id"],"status":row["status"],"message_id":row["message_id"],
        "can_check_delivery":checkable(row)})
}

fn check_delivery(db: &Database, account: &str, id: &str) -> store::ApiResult<Value> {
    let saved = review_for_account(&*db.lock().map_err(store::db_error)?, account, id)?;
    if saved["status"] == "sent" {
        return Ok(saved);
    }
    if !checkable(&saved) {
        return Err((409, "This email is not awaiting delivery confirmation.".into()));
    }
    let authority = saved["authority"].as_str().unwrap_or_default();
    let receipt = crate::ui_email::sent_receipt(db, account, authority, id,
        saved["receipt_candidate"].as_str(), None)?;
    let mut connection = db.lock().map_err(store::db_error)?;
    let tx = connection.transaction().map_err(store::db_error)?;
    let mut current = review_for_account(&tx, account, id)?;
    if current["status"] == "sent" {
        return Ok(current);
    }
    if current["revision"] != saved["revision"] {
        return Err((409, "The saved email changed during verification. Review it again.".into()));
    }
    native_auth::require_google_authorization(&tx, account, Some(authority))?;
    if current["status"] == "dispatching" || receipt.is_some() {
        apply_delivery(&mut current, SendOutcome {
            receipt,
            provider_id: saved["receipt_candidate"].as_str().map(str::to_owned),
        });
        current = store::put(&tx, KIND, id, current).map_err(store::db_error)?;
    }
    if current["status"] == "sent" && current["scheduled"] == true {
        project_schedule_confirmation(&tx, id, &current)?;
    }
    tx.commit().map_err(store::db_error)?;
    Ok(current)
}

fn project_schedule_confirmation(db: &Connection, id: &str, row: &Value) -> store::ApiResult<()> {
    let message: Value = serde_json::from_str(&ui_settings::secret(db, id)?).map_err(store::db_error)?;
    let session = message["session_id"].as_str().unwrap_or_default();
    let turn: Option<String> = db.query_row(
        "SELECT turn FROM ui_schedule_runs WHERE session=? AND channel='email'",
        [session], |r| r.get(0),
    ).optional().map_err(store::db_error)?;
    if let Some(turn) = turn.filter(|turn| scheduled_id(turn) == id) {
        let failure = row["schedule_failure"].as_str();
        db.execute("UPDATE ui_schedule_runs SET delivery=?,reason=COALESCE(?,reason)
                    WHERE turn=? AND delivery IN ('pending','pending_review','uncertain')",
            params![if failure.is_some() {"failed"} else {"sent"},failure,turn]).map_err(store::db_error)?;
    }
    Ok(())
}

pub(crate) fn check_scheduled_delivery(
    db: &Database, binding: &str, turn: &str,
) -> store::ApiResult<(&'static str, Option<String>)> {
    let binding: ScheduledBinding = serde_json::from_str(binding).map_err(store::db_error)?;
    let row = check_delivery(db, &binding.account, &scheduled_id(turn))?;
    if row["status"] == "sent" {
        if let Some(reason) = row["schedule_failure"].as_str() {
            return Ok(("failed", Some(reason.to_owned())));
        }
        return Ok(("sent", None));
    }
    Ok(("uncertain", None))
}

fn dispatch(db: &Database, account: &str, id: &str, automatic: bool) -> store::ApiResult<Value> {
    dispatch_review(db, account, id, automatic, None)
}

pub(crate) fn approve_from_email(
    db: &Database,
    account: &str,
    id: &str,
    approval: &crate::ui_email::Approval,
) -> store::ApiResult<Value> {
    dispatch_review(db, account, id, false, Some(approval))
}

fn dispatch_review(
    db: &Database,
    account: &str,
    id: &str,
    automatic: bool,
    approval: Option<&crate::ui_email::Approval>,
) -> store::ApiResult<Value> {
    let (expected_grant, message) = {
        let connection = db.lock().map_err(store::db_error)?;
        let row = dispatchable(&connection, account, id, automatic)?;
        if row["email_binding"].is_string() && approval.is_none() {
            return Err((
                409,
                "Approve this exact draft by replying to Kageha in Gmail.".into(),
            ));
        }
        let authority = row["authority"].as_str().unwrap_or("").to_owned();
        let message: Value = serde_json::from_str(&ui_settings::secret(&connection, id)?)
            .map_err(store::db_error)?;
        if automatic {
            let (_, from) = sender(&connection, account)?;
            if message["from"] != from || message["to"] != from {
                return Err((
                    403,
                    "Automatic scheduled email must go to the verified Gmail mailbox".into(),
                ));
            }
        }
        (authority, message)
    };
    let attachments = attachment_content(db, &message)?;
    let raw = raw_message(&message, id, &attachments, None)?;
    let token = zeroize::Zeroizing::new(native_auth::bearer_with_authorization(
        db,
        account,
        Some(&expected_grant),
    )?);
    {
        let mut connection = db.lock().map_err(store::db_error)?;
        let tx = connection.transaction().map_err(store::db_error)?;
        let mut row = dispatchable(&tx, account, id, automatic)?;
        if let Some(approval) = approval {
            crate::ui_email::claim_approval(&tx, approval, id, &row, &message)?;
        } else if row["email_binding"].is_string() {
            return Err((
                409,
                "Approve this exact draft by replying to Kageha in Gmail.".into(),
            ));
        }
        if row["authority"] != expected_grant {
            return Err((
                403,
                "The original Gmail sending grant is no longer active".into(),
            ));
        }
        // Final standing-grant recheck AFTER token acquisition and BEFORE transitioning to `dispatching`,
        // so revoking a standing grant during dispatch setup stops the external send cleanly!
        if let Some(grant_id) = row["grant_id"].as_str().filter(|s| !s.is_empty()) {
            let still_active = crate::ui_approvals::owned(&tx)
                .map_err(store::db_error)?
                .is_standing_grant_active(grant_id, crate::ui_schedules::timestamp())
                .map_err(|e| (500, e.message))?;
            if !still_active {
                return Err((
                    403,
                    "The standing grant authorizing this email was revoked or expired before dispatch".into(),
                ));
            }
        }
        row["status"] = json!("dispatching");
        row["dispatch_started"] = json!(store::now());
        store::put(&tx, KIND, id, row).map_err(store::db_error)?;
        tx.commit().map_err(store::db_error)?;
    }
    let result = post_raw(raw, &token, None);
    let connection = db.lock().map_err(store::db_error)?;
    let mut row = store::get(&connection, KIND, id)
        .map_err(store::db_error)?
        .ok_or((404, "Email review not found".into()))?;
    if row["authority"] == expected_grant
        && matches!(row["status"].as_str(), Some("dispatching" | "unverified"))
    {
        apply_delivery(&mut row, result);
        store::put(&connection, KIND, id, row.clone()).map_err(store::db_error)?;
    }
    Ok(review_delivery_view(&row))
}

fn apply_delivery(row: &mut Value, result: SendOutcome) {
    if let Some(receipt) = result.receipt {
        row["status"] = json!("sent");
        row["message_id"] = json!(receipt.message_id);
        row["provider_thread"] = json!(receipt.thread_id);
        row["receipt_candidate"] = Value::Null;
    } else {
        row["status"] = json!("unverified");
        row["receipt_candidate"] = json!(result.provider_id);
    }
}

pub(crate) fn raw_message(
    message: &Value,
    id: &str,
    attachments: &[(String, String)],
    thread: Option<&crate::ui_email::Thread>,
) -> store::ApiResult<String> {
    if thread.is_some_and(|thread| !thread.valid()) {
        return Err((409, "The Gmail reply thread is invalid.".into()));
    }
    Ok(BASE64URL_NOPAD.encode(mime(message, id, attachments, thread).as_bytes()))
}

pub(crate) struct SendReceipt {
    pub message_id: String,
    pub thread_id: String,
}

pub(crate) struct SendOutcome {
    pub(crate) provider_id: Option<String>,
    pub(crate) receipt: Option<SendReceipt>,
}

impl SendReceipt {
    pub(crate) fn confirmed(result: &Value, expected_thread: Option<&str>) -> Option<Self> {
        let message_id = result["id"].as_str().filter(|id| server::identifier(id))?;
        let thread_id = result["threadId"].as_str().filter(|id| server::identifier(id))?;
        if expected_thread.is_some_and(|expected| expected != thread_id) {
            return None;
        }
        Some(Self { message_id: message_id.to_owned(), thread_id: thread_id.to_owned() })
    }
}

pub(crate) fn post_raw(
    raw: String,
    token: &str,
    thread: Option<&crate::ui_email::Thread>,
) -> SendOutcome {
    let mut payload = json!({"raw":raw});
    if let Some(thread) = thread {
        payload["threadId"] = json!(thread.id);
    }
    let result = native_io::json(
        &native_auth::gmail_send_endpoint(),
        "POST",
        &[("Authorization".into(), format!("Bearer {token}"))],
        &payload,
        &AtomicBool::new(false),
    ).unwrap_or_default();
    SendOutcome {
        provider_id: result["id"].as_str().filter(|id| server::identifier(id)).map(str::to_owned),
        receipt: SendReceipt::confirmed(&result, thread.map(|thread| thread.id.as_str())),
    }
}

fn review_for_account(db: &Connection, account: &str, id: &str) -> store::ApiResult<Value> {
    store::get(db, KIND, id).map_err(store::db_error)?
        .filter(|row| review_account(row) == account)
        .ok_or((404, "Email review not found".into()))
}

fn dispatchable(
    db: &Connection,
    account: &str,
    id: &str,
    automatic: bool,
) -> store::ApiResult<Value> {
    let row = review_for_account(db, account, id)?;
    if row["status"] != if automatic { "ready" } else { "pending_review" } {
        return Err((
            409,
            "This email is not awaiting this send. Check Gmail Sent if delivery is uncertain."
                .into(),
        ));
    }
    let agent = row["agent"].as_str().unwrap_or("");
    if !permitted(db, account, Some(agent))?.is_some_and(|grant| row["authority"] == grant) {
        return Err((
            403,
            "The original Gmail sending grant is no longer active".into(),
        ));
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_attachments_require_both_formats_and_exclude_recovery_files() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE ui_turn_artifacts(chat_id TEXT, turn_id TEXT, path TEXT, sha256 TEXT);
             CREATE TABLE ui_uploads(chat_id TEXT, path TEXT, filename TEXT, sha256 TEXT, size INTEGER);
             INSERT INTO ui_turn_artifacts VALUES ('chat', 'turn', 'workspace/outputs/brief.html', 'original'),
              ('chat', 'turn', 'artifacts/old.pdf', NULL), ('chat', 'old', 'workspace/outputs/brief.pdf', NULL);
             INSERT INTO ui_uploads VALUES ('chat', 'workspace/outputs/brief.html', 'brief.html', 'a', 20),
              ('chat', 'workspace/outputs/brief.pdf', 'brief.pdf', 'b', 30),
              ('chat', 'artifacts/old.pdf', 'old.pdf', 'c', 10000000);",
        ).unwrap();
        let required = ["brief.html".to_owned(), "brief.pdf".to_owned()];
        let error = scheduled_attachments(&db, "chat", "turn", &required, false).unwrap_err();
        assert_eq!(error, (409, "Missing required attachments: brief.pdf.".into()));
        db.execute("INSERT INTO ui_turn_artifacts(chat_id,turn_id,path) VALUES ('chat', 'turn', 'workspace/outputs/brief.pdf')", []).unwrap();
        assert_eq!(scheduled_attachments(&db, "chat", "turn", &required, false).unwrap_err(),
            (409, "brief.pdf has no verified saved version.".into()));
        db.execute("UPDATE ui_turn_artifacts SET sha256='b' WHERE chat_id='chat' AND turn_id='turn' AND path='workspace/outputs/brief.pdf'", []).unwrap();
        let files = scheduled_attachments(&db, "chat", "turn", &required, false).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["filename"], "brief.html");
        assert_eq!(files[0]["sha256"], "original");
        assert_eq!(files[1]["filename"], "brief.pdf");
        assert_eq!(files[1]["sha256"], "b");
        assert_eq!(files[1]["require_pdf"], true);
    }

    #[test]
    fn scheduled_attachment_templates_accept_dated_reports_and_reject_paths() {
        assert!(validate_required_attachments(&["brief-{date}.html".into(), "brief-{date}.pdf".into()]).is_ok());
        for name in ["../brief.pdf", "brief.zip", "brief-{day}.html", "brief-{date}-{date}.pdf"] {
            assert!(validate_required_attachments(&[name.into()]).is_err(), "{name}");
        }
    }

    #[test]
    fn rejects_recipient_header_injection_and_multiple_addresses() {
        assert!(address("person+project@example.test"));
        for candidate in [
            "one@example.test,two@example.test",
            "a@example.test\r\nBcc:b@example.test",
            "Display Name <a@example.test>",
            "a@-example.test",
        ] {
            assert!(!address(candidate), "{candidate:?}");
        }
    }

    #[test]
    fn constructs_plain_text_mime_with_independently_decodable_subject_words() {
        let subject = "é🍵".repeat(22);
        let body = "Plain text\nSecond line";
        let rendered = mime(
            &json!({"from":"a@example.test","to":"b@example.test","subject":subject,"body":body}),
            "example",
            &[],
            None,
        );
        let (headers, encoded) = rendered.split_once("\r\n\r\n").unwrap();
        let actual = headers
            .split_whitespace()
            .filter_map(|word| {
                let data = word.strip_prefix("=?UTF-8?B?")?.strip_suffix("?=")?;
                Some(String::from_utf8(BASE64.decode(data.as_bytes()).unwrap()).unwrap())
            })
            .collect::<String>();
        assert_eq!(actual, subject);
        assert_eq!(
            BASE64.decode(encoded.trim().as_bytes()).unwrap(),
            body.as_bytes()
        );
        assert!(headers.contains("Message-ID: <example@kageha.local>"));
    }

    #[test]
    fn chat_attachments_reject_non_array_and_missing_session() {
        let fixture = crate::audited_session_tests::Fixture::new();
        assert_eq!(resolve_chat_attachments(&fixture.db, Some(("chat", "turn")), &json!({})).unwrap().len(), 0);
        assert_eq!(resolve_chat_attachments(&fixture.db, Some(("chat", "turn")), &json!({"attachments":"a.pdf"})).unwrap_err().0, 400);
        assert_eq!(resolve_chat_attachments(&fixture.db, None, &json!({"attachments":["outputs/a.pdf"]})).unwrap_err().0, 400);
        assert_eq!(resolve_chat_attachments(&fixture.db, Some(("chat", "turn")), &json!({"attachments":["outputs/missing.pdf"]})).unwrap_err().0, 404);
    }

    #[test]
    fn confirms_a_gmail_receipt_only_with_a_valid_message_and_expected_thread() {
        let sent = json!({"id":"sent-message","threadId":"original-thread"});
        let receipt = SendReceipt::confirmed(&sent, Some("original-thread")).unwrap();
        assert_eq!(receipt.message_id, "sent-message");
        assert_eq!(receipt.thread_id, "original-thread");
        assert!(SendReceipt::confirmed(&sent, None).is_some());
        assert!(SendReceipt::confirmed(&sent, Some("another-thread")).is_none());
        assert!(SendReceipt::confirmed(&json!({"id":"message-without-thread"}), None).is_none());
        assert!(SendReceipt::confirmed(&json!({"id":"bad/id","threadId":"valid-thread"}), None).is_none());
    }
}
