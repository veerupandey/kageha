use super::handoff;
use super::{configured, hash, message, receipts, require_pair, InboxItem, Pair, ScheduledReply, Thread};
use crate::{gmail_send, native_auth, ui_settings, ui_store as store, webui::Database};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use store::{db_error, ApiResult};

const APPROVAL_LIFETIME: f64 = 90.0 * 60.0;
const RECEIPT_RETRY_SECONDS: f64 = 15.0;

pub(crate) struct Approval {
    pair: String,
    code: String,
    thread: String,
    parent: String,
}

fn fingerprint(row: &Value, message: &Value) -> String {
    hash(
        json!({"account":row["account"],"authority":row["authority"],"message":message})
            .to_string(),
    )
}

pub(crate) fn claim_approval(
    tx: &Connection,
    proof: &Approval,
    draft: &str,
    row: &Value,
    message: &Value,
) -> ApiResult<()> {
    let pair = configured(tx)?
        .filter(|pair| pair.id == proof.pair)
        .ok_or((409, "The email approval connection changed.".into()))?;
    require_pair(tx, &pair)?;
    if row["email_binding"] != proof.pair {
        return Err((403, "This draft has another approval channel.".into()));
    }
    let changed = tx
        .execute(
            "UPDATE ui_email_approvals SET state='used' WHERE draft=? AND pair=? AND fingerprint=?
         AND code=? AND thread=? AND parent=? AND state='waiting' AND expires>?",
            params![
                draft,
                pair.id,
                fingerprint(row, message),
                proof.code,
                proof.thread,
                proof.parent,
                store::now()
            ],
        )
        .map_err(db_error)?;
    if changed != 1 {
        return Err((
            409,
            "That approval expired, changed, or was already used.".into(),
        ));
    }
    Ok(())
}

pub(super) fn queue(
    db: &Connection,
    pair: &Pair,
    id: &str,
    subject: &str,
    body: &str,
    thread: Option<&Thread>,
    files: &Value,
) -> ApiResult<()> {
    require_pair(db, pair)?;
    let subject = thread.map_or_else(|| subject.to_owned(), Thread::reply_subject);
    let payload = json!({"from":pair.mailbox.address,"to":pair.owner.address,"subject":subject,"body":body,
        "formatted":files["formatted"],"session_id":files["session_id"],"attachments":files["attachments"],
        "media_turn":files["media_turn"],"schedule_failure":files["schedule_failure"]});
    db.execute(
        "INSERT OR IGNORE INTO ui_email_output(id,pair,message,thread) VALUES (?,?,?,?)",
        params![
            id,
            pair.id,
            payload.to_string(),
            thread
                .map(serde_json::to_string)
                .transpose()
                .map_err(db_error)?
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

fn scheduled_result_id(target: &ScheduledReply, turn: &str) -> String {
    format!("mail-{}", hash(format!("schedule-result\0{}\0{turn}", target.pair)))
}

pub(super) fn scheduled_receipt(
    db: &Connection, target: &ScheduledReply, turn: &str,
) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT CASE
          WHEN state='sent' AND NULLIF(provider,'') IS NOT NULL THEN 'sent'
          WHEN state='failed' THEN 'failed'
          WHEN state IN ('uncertain','sent') THEN 'uncertain'
          WHEN state='dispatching' AND started<?1 THEN 'uncertain'
          ELSE 'pending' END
         FROM ui_email_output WHERE id=?2 AND pair=?3",
        params![store::now() - gmail_send::SEND_GRACE_SECONDS, scheduled_result_id(target, turn), target.pair],
        |row| row.get(0),
    ).optional()
}

pub(super) fn scheduled_pair(db: &Connection, target: &ScheduledReply) -> ApiResult<Pair> {
    configured(db)?
        .filter(|pair| pair.id == target.pair && pair.mailbox.account == target.account
            && pair.owner.address == target.to)
        .ok_or((409, "This schedule’s Gmail pairing changed.".into()))
}

pub(super) fn scheduled_result_can_continue(db: &Connection, target: &ScheduledReply, turn: &str) -> ApiResult<bool> {
    if target.media_followup || db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_email_output WHERE id=?)",
        [scheduled_result_id(target, turn)],
        |row| row.get::<_, bool>(0),
    ).map_err(db_error)? {
        return Ok(false);
    }
    match scheduled_pair(db, target).and_then(|pair| super::same_pair(db, &pair)) {
        Ok(enabled) => Ok(enabled),
        Err((400..=499, _)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn saved_scheduled_result(
    c: &Connection, target: &ScheduledReply, turn: &str,
) -> ApiResult<Option<(&'static str, Option<String>)>> {
    let current: Option<(String, Option<String>)> = c.query_row(
        "SELECT state,json_extract(message,'$.schedule_failure') FROM ui_email_output WHERE id=? AND pair=?",
        params![scheduled_result_id(target, turn), target.pair], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .map_err(db_error)?;
    Ok(current.map(|(state, failure)| {
        match state.as_str() {
            "sent" if failure.is_none() => ("sent", None),
            "sent" | "failed" => ("failed", failure),
            "uncertain" => ("uncertain", None),
            _ => ("pending", None),
        }
    }))
}

pub(super) fn scheduled_result(
    db: &Database,
    target: &ScheduledReply,
    turn: &str,
    session: &str,
    request: &str,
    name: &str,
    missed: bool,
    reason: Option<&str>,
) -> ApiResult<&'static str> {
    let c = db.lock().map_err(db_error)?;
    if let Some((state, failure)) = saved_scheduled_result(&c, target, turn)? {
        return match failure {
            Some(reason) => Err((409, reason)),
            None => Ok(state),
        };
    }
    let id = scheduled_result_id(target, turn);
    let pair = scheduled_pair(&c, target)?;
    if !pair.enabled {
        return Err((503, "Email commands are paused.".into()));
    }
    let opts = gmail_send::ScheduledReportOpts {
        owner: true,
        reply_thread: true,
        inline_report: target.inline_report,
        required_attachments: &target.required_attachments,
        exact_attachments: target.exact_attachments,
    };
    let payload = gmail_send::build_scheduled_payload(&c, turn, session, request, name, missed, reason, &opts)?;
    let gmail_send::ScheduledPayload::Ready { completed, body, attachments, schedule_failure, .. } = payload else {
        return Ok("pending");
    };
    let media_turn = (completed && target.media_followup).then_some(turn);
    queue(
        &c,
        &pair,
        &id,
        name,
        &body,
        Some(&target.gmail_reply),
        &json!({"formatted":true,"session_id":session,"attachments":attachments,"media_turn":media_turn,
            "schedule_failure":schedule_failure}),
    )
    .map_err(|(status, reason)| {
        // This is still the original pair. If it is being reauthorized,
        // leave this occurrence in the scheduler's delivery retry window.
        (if matches!(status, 403 | 409) { 503 } else { status }, reason)
    })?;
    Ok("pending")
}

fn delivery_note(status: &str) -> &'static str {
    match status {
        "sent" => "Gmail accepted the approved email.",
        "dispatching" | "unverified" => {
            "Gmail delivery is unverified. Check Sent before requesting a replacement."
        }
        _ => "This email is still pending.",
    }
}

fn finish_approval(
    db: &Database,
    pair: &Pair,
    item: &InboxItem,
    thread: &Thread,
    body: &str,
) -> ApiResult<()> {
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let id = format!(
        "mail-{}",
        hash(format!("approval-result\0{}\0{}", pair.id, item.id))
    );
    queue(
        &tx,
        pair,
        &id,
        "Kageha approval",
        body,
        Some(thread),
        &Value::Null,
    )?;
    tx.execute(
        "UPDATE ui_email_commands SET state='done',reason=NULL WHERE pair=? AND message=?",
        params![pair.id, item.id],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)
}

fn parse_workspace_approval_reply(text: &str) -> Option<(bool, &'static str, Option<String>)> {
    let mut parts = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('>'))?
        .split_whitespace().map(|t| t.trim_matches(|c: char| ".,!:;".contains(c))).filter(|t| !t.is_empty());
    let approved = match parts.next()?.to_ascii_lowercase().as_str() {
        "approve" | "approved" | "allow" | "yes" => true,
        "deny" | "denied" | "decline" | "declined" | "reject" | "no" => false,
        _ => return None,
    };
    let (mut scope, mut code) = ("once", None);
    for tok in parts {
        match (approved, tok.to_ascii_lowercase().as_str()) {
            (true, "full" | "always") => scope = "full",
            (true, "session") => scope = "session",
            (true, "once") => scope = "once",
            _ if code.is_none() && (6..=64).contains(&tok.len()) && tok.bytes().all(|b| b.is_ascii_alphanumeric()) => code = Some(tok.to_ascii_uppercase()),
            _ => return None,
        }
    }
    Some((approved, scope, code))
}

fn workspace_approval_reply(db: &Database, pair: &Pair, item: &InboxItem, incoming: &message::Incoming) -> ApiResult<bool> {
    let Some((approved, scope, supplied_code)) = parse_workspace_approval_reply(&incoming.text) else { return Ok(false); };
    let pending: Option<(String, String, String, f64)> = {
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        c.query_row(
            "SELECT approval_id,chat,code,expires FROM ui_email_workspace_approvals WHERE pair=? AND thread=? AND state='waiting' ORDER BY rowid DESC LIMIT 1",
            params![pair.id, incoming.thread.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).optional().map_err(db_error)?
    };
    let Some((approval_id, chat, saved_code, expires)) = pending else { return Ok(false); };
    let mark = |st: &str| { if let Ok(c) = db.lock() { let _ = c.execute("UPDATE ui_email_workspace_approvals SET state=? WHERE approval_id=?", params![st, approval_id]); } };
    let note = if incoming.to.len() != 1 || !incoming.files.is_empty() {
        "Reply only to Kageha with no attachments (e.g. APPROVE or DENY)."
    } else if supplied_code.as_deref().is_some_and(|code| hash(code) != saved_code) {
        "That approval code did not match the latest pending request in this thread."
    } else if store::now() > expires {
        mark("expired"); "This permission request expired. Send your request again if needed."
    } else {
        match crate::ui_approvals::decide(db, &json!({"approval_id": approval_id, "session_id": chat, "approved": approved, "scope": scope})) {
            Ok(_) => { mark("used"); if approved { "Approved — continuing now. I'll reply here once done." } else { "Declined — stopped that action." } }
            Err((404 | 409, _)) => { mark("used"); "This permission request was already resolved." }
            Err(error) => return Err(error),
        }
    };
    finish_approval(db, pair, item, &incoming.thread, note)?;
    Ok(true)
}

pub(super) fn approval_reply(
    db: &Database,
    pair: &Pair,
    item: &InboxItem,
    incoming: &message::Incoming,
) -> ApiResult<bool> {
    if workspace_approval_reply(db, pair, item, incoming)? {
        return Ok(true);
    }
    let code = message::approval_code(&incoming.text).map(hash);
    let looks_like_code = incoming
        .text
        .split_ascii_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("approve"));
    let candidate = {
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        let parent = incoming.in_reply_to.as_deref().unwrap_or("");
        let by_parent: Option<(String,String,String)> = c.query_row(
            "SELECT draft,code,state FROM ui_email_approvals WHERE pair=? AND thread=? AND parent=?",
            params![pair.id,incoming.thread.id,parent],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).optional().map_err(db_error)?;
        if by_parent.is_none() {
            if let Some(code) = &code {
                let pending: bool=c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM ui_email_approvals WHERE pair=? AND code=? AND state='notifying')",
                    params![pair.id,code],|r|r.get(0)).map_err(db_error)?;
                if pending && store::now() - item.queued < 90.0 {
                    return Err((425, "Waiting for the Gmail approval notice receipt.".into()));
                }
            }
        }
        by_parent
    };
    let Some((draft, saved_code, phase)) = candidate else {
        if !looks_like_code {
            return Ok(false);
        }
        finish_approval(db,pair,item,&incoming.thread,"Reply directly to the Gmail message that displays the exact draft and current approval code.")?;
        return Ok(true);
    };
    if incoming.to.len() != 1 || !incoming.files.is_empty() || code.as_deref() != Some(&saved_code) {
        finish_approval(
            db,
            pair,
            item,
            &incoming.thread,
            "To approve this draft, reply only to Kageha with just the approval line shown in the review message.",
        )?;
        return Ok(true);
    }
    let view = {
        let c = db.lock().map_err(db_error)?;
        store::get(&c, gmail_send::KIND, &draft)
            .map_err(db_error)?
            .unwrap_or_default()
    };
    let status = view["status"].as_str().unwrap_or("");
    let note = if phase == "used" && matches!(status, "sent" | "dispatching" | "unverified") {
        delivery_note(status)
    } else if phase != "waiting" {
        "This approval is no longer active. Ask Kageha for a fresh draft if you still want to send it."
    } else {
        let proof = Approval {
            pair: pair.id.clone(),
            code: saved_code,
            thread: incoming.thread.id.clone(),
            parent: incoming.in_reply_to.clone().unwrap_or_default(),
        };
        let account = view["account"].as_str().unwrap_or("gmail");
        match gmail_send::approve_from_email(db,account,&draft,&proof) {
            Ok(receipt)=>delivery_note(receipt["status"].as_str().unwrap_or("")),
            Err((409,_))=>"This approval expired, changed, or was used. Check the draft before requesting a new one.",
            Err(error)=>return Err(error),
        }
    };
    finish_approval(db, pair, item, &incoming.thread, note)?;
    Ok(true)
}

fn completed_commands(db: &Database, pair: &Pair) -> ApiResult<()> {
    let origin = handoff::configured_origin();
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let rows = {
        let mut q=tx.prepare("SELECT e.message,e.chat,e.turn,e.thread,n.status,n.answer,
            EXISTS(SELECT 1 FROM ui_email_personal_delivery d WHERE d.turn=e.turn)
            FROM ui_email_commands e JOIN native_chat_turns n ON n.chat_id=e.chat AND n.request_id=e.request
            WHERE e.pair=? AND e.state='submitted' ORDER BY e.rowid LIMIT 20").map_err(db_error)?;
        let rows = q
            .query_map([&pair.id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, bool>(6)?,
                ))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    for (message_id, chat, turn, thread, status, answer, personal_delivery) in rows {
        let thread: Thread = serde_json::from_str(&thread).map_err(db_error)?;
        if !personal_delivery && status == "cancelled" && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_schedule_runs WHERE channel='email' AND delivery='sent'
             AND json_extract(binding,'$.pair')=? AND json_extract(binding,'$.gmail_reply.id')=?
             AND json_extract(binding,'$.gmail_reply.parent')=?)",
            params![pair.id, thread.id, thread.parent], |row| row.get::<_, bool>(0),
        ).map_err(db_error)? {
            tx.execute(
                "UPDATE ui_email_commands SET state='done',reason=NULL WHERE pair=? AND message=?",
                params![pair.id, message_id],
            ).map_err(db_error)?;
            continue;
        }
        if matches!(status.as_str(), "running" | "waiting_for_unlock") {
            if let Some(approval) = crate::ui_approvals::pending(&tx, &chat).map_err(db_error)? {
                let approval_id = approval["approval_id"].as_str().unwrap_or("");
                let seen: bool = !approval_id.is_empty() && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM ui_email_workspace_approvals WHERE approval_id=?)",
                    [approval_id], |r| r.get(0),
                ).map_err(db_error)?;
                if !approval_id.is_empty() && !seen {
                    let code = uuid::Uuid::new_v4().simple().to_string()[..8].to_ascii_uppercase();
                    let id = format!("mail-{}", hash(format!("workspace-approval\0{}\0{}\0{}", pair.id, message_id, approval_id)));
                    let action = approval["action"].as_str().unwrap_or("action");
                    let detail = approval["detail"].as_str().unwrap_or("(no detail provided)");
                    let body = format!(
                        "Approval needed to continue your email request:\n\nAction: {action}\nDetail: {detail}\n\nReply in this Gmail thread with APPROVE {code}, APPROVE FULL {code}, or DENY {code} (or simply APPROVE / DENY). Expires in 90 min."
                    );
                    queue(&tx, pair, &id, "Kageha permission needed", &body, Some(&thread), &Value::Null)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO ui_email_workspace_approvals(approval_id,pair,chat,thread,code,notice,state,expires) VALUES (?,?,?,?,?,?,'waiting',?)",
                        params![approval_id, pair.id, chat, thread.id, hash(&code), id, store::now() + APPROVAL_LIFETIME],
                    ).map_err(db_error)?;
                }
            }
            continue;
        }
        if personal_delivery {
            super::personal_delivery::ready(&tx, pair, &message_id, &chat, &turn, &thread, &status)?;
            continue;
        }
        let report = if status == "completed" {
            crate::ui_workspace::inline_report_source(&tx, &chat, &turn).map_err(db_error)?
        } else {
            None
        };
        let mut body=report.or(answer).filter(|v|!v.trim().is_empty())
            .unwrap_or_else(|| "Kageha could not complete this request. See the matching chat in the home workspace.".into());
        let target_kind = match status.as_str() {
            "completed" => Some(handoff::TargetKind::Result),
            "unverified" => {
                body = format!("Kageha couldn’t verify completion.\n\n{body}");
                body.push_str("\n\nReply in this Gmail thread to continue the task.");
                Some(handoff::TargetKind::Task)
            }
            _ => None,
        };
        let attachments = match gmail_send::turn_attachments(&tx, &chat, &turn) {
            Ok(files) => files,
            Err((409, reason)) => {
                body.push_str("\n\nSome files could not be attached. ");
                body.push_str(&reason);
                Vec::new()
            }
            Err((413, _)) => {
                body.push_str("\n\nThe files exceed the email limit. You can open them in this chat in Kageha.");
                Vec::new()
            }
            Err(error) => return Err(error),
        };
        let id = format!(
            "mail-{}",
            hash(format!("command-result\0{}\0{}", pair.id, message_id))
        );
        if let (Some(base), Some(kind)) = (origin.as_ref(), target_kind) {
            let target = handoff::Target {turn:turn.clone(),kind,item:String::new()};
            if handoff::target_exists(&tx,&chat,&target)? {
                let link = handoff::public_link(base,&chat,&target);
                body.push_str(&format!("\n\n{}\n{link}",handoff::PRIVATE_LINK));
                if target.kind == handoff::TargetKind::Result {
                    handoff::record_origin_output(&tx,&id,&chat,&target,&super::handoff_destination(pair),&link)?;
                }
            }
        }
        queue(
            &tx,
            pair,
            &id,
            "Kageha reply",
            &body,
            Some(&thread),
            &json!({"formatted":true,"session_id":chat,"attachments":attachments}),
        )?;
        tx.execute(
            "UPDATE ui_email_commands SET state='done',reason=NULL WHERE pair=? AND message=?",
            params![pair.id, message_id],
        )
        .map_err(db_error)?;
    }
    tx.commit().map_err(db_error)
}

fn prepare_notices(db: &Database, pair: &Pair) -> ApiResult<()> {
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let drafts = {
        let mut q=tx.prepare("SELECT d.id,d.body FROM ui_documents d LEFT JOIN ui_email_approvals a ON a.draft=d.id
            WHERE kind=? AND json_extract(d.body,'$.status')='pending_review'
              AND json_extract(d.body,'$.email_binding')=? AND a.draft IS NULL ORDER BY d.updated LIMIT 8").map_err(db_error)?;
        let rows = q
            .query_map(params![gmail_send::KIND, pair.id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    for (draft, row) in drafts {
        let row: Value = serde_json::from_str(&row).map_err(db_error)?;
        let text = ui_settings::secret(&tx, &draft)?;
        let message: Value = serde_json::from_str(&text).map_err(db_error)?;
        let code = uuid::Uuid::new_v4().simple().to_string();
        let notice = format!(
            "mail-{}",
            hash(format!("approval-notice\0{}\0{draft}", pair.id))
        );
        let thread: Option<String> = if let (Some(chat), Some(turn)) =
            (row["origin_chat"].as_str(), row["origin_turn"].as_str())
        {
            tx.query_row(
                "SELECT thread FROM ui_email_commands WHERE pair=? AND chat=? AND turn=?",
                params![pair.id, chat, turn],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?
        } else {
            None
        };
        let thread = thread
            .map(|text| serde_json::from_str::<Thread>(&text).map_err(db_error))
            .transpose()?;
        let thread = thread.or_else(|| {
            (row["origin_pair"] == pair.id)
                .then(|| serde_json::from_value::<Thread>(row["origin_thread"].clone()).ok())
                .flatten()
        });
        let body=format!("Review this email before it is sent. Reply directly with this exact line to approve one send:\n\nAPPROVE {code}\n\nThe code expires in 90 minutes.\n\nFrom: {}\nTo: {}\nSubject: {}\n\n{}",
            message["from"].as_str().unwrap_or(""),message["to"].as_str().unwrap_or(""),
            message["subject"].as_str().unwrap_or(""),message["body"].as_str().unwrap_or(""));
        let subject = format!("Kageha email approval · {}", &notice[5..17]);
        queue(
            &tx,
            pair,
            &notice,
            &subject,
            &body,
            thread.as_ref(),
            &message,
        )?;
        tx.execute(
            "INSERT INTO ui_email_approvals(draft,pair,fingerprint,code,notice) VALUES (?,?,?,?,?)",
            params![
                draft,
                pair.id,
                fingerprint(&row, &message),
                hash(code),
                notice
            ],
        )
        .map_err(db_error)?;
    }
    tx.commit().map_err(db_error)
}

fn send_outputs(db: &Database, pair: &Pair) -> ApiResult<()> {
    let queued = {
        let c = db.lock().map_err(db_error)?;
        let mut q=c.prepare("SELECT id,message,thread FROM ui_email_output WHERE pair=? AND state='ready' ORDER BY rowid LIMIT 4")
            .map_err(db_error)?;
        let rows = q
            .query_map([&pair.id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    for (id, body, thread) in queued {
        let thread: Option<Thread> = thread
            .map(|v| serde_json::from_str(&v).map_err(db_error))
            .transpose()?;
        let message: Value = serde_json::from_str(&body).map_err(db_error)?;
        if message["from"] != pair.mailbox.address || message["to"] != pair.owner.address {
            return Err((
                403,
                "The owner reply no longer matches the verified Gmail pairing.".into(),
            ));
        }
        let attachments = match gmail_send::attachment_content(db, &message) {
            Ok(files) => files,
            Err((409, _)) => {
                let c = db.lock().map_err(db_error)?;
                c.execute(
                    "UPDATE ui_email_output SET state='failed' WHERE id=? AND state='ready'",
                    [&id],
                )
                .map_err(db_error)?;
                continue;
            }
            Err(error) => return Err(error),
        };
        let raw = gmail_send::raw_message(&message, &id, &attachments, thread.as_ref())?;
        let token = zeroize::Zeroizing::new(native_auth::bearer_with_authorization(
            db,
            &pair.mailbox.account,
            Some(&pair.mailbox.authority),
        )?);
        {
            let mut c = db.lock().map_err(db_error)?;
            let tx = c.transaction().map_err(db_error)?;
            require_pair(&tx, pair)?;
            if tx.execute("UPDATE ui_email_output SET state='dispatching',started=? WHERE id=? AND state='ready'",
                params![store::now(),id]).map_err(db_error)?!=1 {continue;}
            tx.commit().map_err(db_error)?;
        }
        let result = gmail_send::post_raw(raw, &token, thread.as_ref());
        let c = db.lock().map_err(db_error)?;
        c.execute("UPDATE ui_email_output SET state=?,provider=?,provider_thread=?,receipt_check_after=0
                   WHERE id=? AND pair=? AND state IN ('dispatching','uncertain')",
            params![if result.receipt.is_some() {"sent"} else {"uncertain"},
                result.provider_id, result.receipt.map(|receipt| receipt.thread_id),id,pair.id]).map_err(db_error)?;
    }
    Ok(())
}

fn claim_receipt_check(db: &Database, pair: &Pair, id: &str, state: &str) -> ApiResult<bool> {
    let c = db.lock().map_err(db_error)?;
    let now = store::now();
    let state_after_claim = if state == "dispatching" { "uncertain" } else { state };
    let changed = c.execute("UPDATE ui_email_output SET receipt_check_after=?,state=?
        WHERE id=? AND pair=? AND state=? AND receipt_check_after<=?",
        params![now + RECEIPT_RETRY_SECONDS,state_after_claim,id,pair.id,state,now]).map_err(db_error)?;
    Ok(changed == 1)
}

fn resolve_notices(db: &Database, pair: &Pair) -> ApiResult<()> {
    let notices = {
        let c = db.lock().map_err(db_error)?;
        let mut q=c.prepare("SELECT a.draft,o.id,o.provider,o.provider_thread FROM ui_email_approvals a
            JOIN ui_email_output o ON a.notice=o.id AND a.pair=o.pair
            WHERE a.pair=? AND a.state='notifying' AND o.state='sent' AND o.receipt_check_after<=?
              AND o.provider IS NOT NULL AND o.provider_thread IS NOT NULL
            ORDER BY o.receipt_check_after,o.rowid LIMIT 4").map_err(db_error)?;
        let rows = q
            .query_map(params![pair.id,store::now()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        if !rows.is_empty() { require_pair(&c, pair)?; }
        rows
    };
    let mut deferred_error = None;
    for (draft, id, provider, thread) in notices {
        if !claim_receipt_check(db, pair, &id, "sent")? { continue; }
        let notice = match receipts::metadata(db, &pair.mailbox.account, &pair.mailbox.authority, &provider, Some(&thread)) {
            Ok(notice) => notice,
            Err((404, _)) => continue,
            Err(error @ (429 | 500..=599, _)) => {
                deferred_error.get_or_insert(error);
                continue;
            }
            Err(error) => return Err(error),
        };
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        if let Some(notice) = notice {
            c.execute(
                "UPDATE ui_email_approvals SET thread=?,parent=?,expires=?,state='waiting'
                WHERE draft=? AND pair=? AND notice=? AND state='notifying'",
                params![thread, notice.header, store::now() + APPROVAL_LIFETIME, draft,pair.id,id],
            )
            .map_err(db_error)?;
        } else {
            c.execute(
                "UPDATE ui_email_approvals SET state='failed'
                 WHERE draft=? AND pair=? AND notice=? AND state='notifying'",
                params![draft,pair.id,id],
            )
            .map_err(db_error)?;
        }
    }
    deferred_error.map_or(Ok(()), Err)
}

fn reconcile(db: &Database, pair: &Pair) -> ApiResult<()> {
    let pending = {
        let c = db.lock().map_err(db_error)?;
        let mut q = c
            .prepare(
                "SELECT id,thread,provider,state FROM ui_email_output
                 WHERE pair=? AND receipt_check_after<=? AND state IN ('uncertain','dispatching')
                   AND (state='uncertain' OR COALESCE(started,0)<=?)
                 ORDER BY receipt_check_after,rowid LIMIT 4",
            )
            .map_err(db_error)?;
        let now = store::now();
        let rows = q
            .query_map(params![pair.id,now,now - gmail_send::SEND_GRACE_SECONDS], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        if !rows.is_empty() { require_pair(&c, pair)?; }
        rows
    };
    let mut deferred_error = None;
    for (id, original, provider, state) in pending {
        if !claim_receipt_check(db, pair, &id, &state)? { continue; }
        let original: Option<Thread> = original
            .map(|v| serde_json::from_str(&v).map_err(db_error))
            .transpose()?;
        let receipt = match super::sent_receipt(db, &pair.mailbox.account, &pair.mailbox.authority,
            &id, provider.as_deref(), original.as_ref().map(|thread| thread.id.as_str())) {
            Ok(Some(receipt)) => receipt,
            Ok(None) => continue,
            Err(error @ (429 | 500..=599, _)) => {
                deferred_error.get_or_insert(error);
                continue;
            }
            Err(error) => return Err(error),
        };
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        c.execute("UPDATE ui_email_output SET state='sent',provider=?,provider_thread=?,receipt_check_after=0
                   WHERE id=? AND pair=? AND state='uncertain'",
            params![receipt.message_id,receipt.thread_id,id,pair.id]).map_err(db_error)?;
    }
    deferred_error.map_or(Ok(()), Err)
}

pub(super) fn tick(db: &Database, pair: &Pair) -> ApiResult<()> {
    completed_commands(db, pair)?;
    prepare_notices(db, pair)?;
    super::personal_delivery::poll(db, pair)?;
    send_outputs(db, pair)?;
    let deliveries = reconcile(db, pair);
    let approvals = resolve_notices(db, pair);
    deliveries.and(approvals)
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_workspace_approval_and_denial_email_replies() {
        use super::parse_workspace_approval_reply as parse;
        assert_eq!(parse("APPROVE"), Some((true, "once", None)));
        assert_eq!(parse("APPROVE FULL ab12cd34\n\n> quoted"), Some((true, "full", Some("AB12CD34".into()))));
        assert_eq!(parse("DENY ab12cd34"), Some((false, "once", Some("AB12CD34".into()))));
        assert_eq!(parse("Please check my calendar"), None);
    }
}
