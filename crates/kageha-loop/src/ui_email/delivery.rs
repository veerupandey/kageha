use super::handoff;
use super::{configured, hash, message, require_pair, InboxItem, Pair, ScheduledReply, Thread};
use crate::{gmail_send, native_auth, ui_settings, ui_store as store, webui::Database};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use store::{db_error, ApiResult};

const APPROVAL_LIFETIME: f64 = 90.0 * 60.0;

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
        params![store::now() - 60.0, scheduled_result_id(target, turn), target.pair],
        |row| row.get(0),
    ).optional()
}

fn scheduled_pair(db: &Connection, target: &ScheduledReply) -> ApiResult<Pair> {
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
    let id = scheduled_result_id(target, turn);
    let current: Option<(String, Option<String>)> = c
        .query_row("SELECT state,json_extract(message,'$.schedule_failure') FROM ui_email_output WHERE id=?", [&id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .map_err(db_error)?;
    if let Some((state, failure)) = current {
        if let Some(reason) = failure.filter(|_| matches!(state.as_str(), "sent" | "failed")) {
            return Err((409, reason));
        }
        return Ok(match state.as_str() {
            "sent" => "sent",
            "failed" => "failed",
            "uncertain" => "uncertain",
            _ => "pending",
        });
    }
    let pair = scheduled_pair(&c, target)?;
    if !pair.enabled {
        return Err((503, "Email commands are paused.".into()));
    }
    let (result_turn, result_request) = crate::ui_schedules::email_result_source(&c, turn, session, request)?;
    let reason = reason.filter(|_| result_request == request);
    let run: Option<(String, Option<String>)> = c
        .query_row(
            "SELECT status,answer FROM native_chat_turns WHERE chat_id=? AND request_id=?",
            params![session, result_request],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    if !missed
        && run
            .as_ref()
            .is_none_or(|(status, _)| matches!(status.as_str(), "running" | "waiting_for_unlock"))
    {
        return Ok("pending");
    }
    let mut media_turn = None;
    let mut schedule_failure = None;
    let (body, attachments) = match run {
        Some((status, answer)) if !missed && status == "completed" => {
            media_turn = target.media_followup.then_some(turn);
            let report = if target.inline_report {
                crate::ui_workspace::inline_report_source(&c, session, &result_turn).map_err(db_error)?
            } else {
                None
            };
            let result = report.or(answer);
            let missing_summary = result.as_deref().is_none_or(|body| body.trim().is_empty());
            let mut body = result.unwrap_or_else(|| name.to_owned());
            let files = gmail_send::scheduled_attachments(&c, session, &result_turn, &target.required_pdfs, &target.required_attachments);
            let files = match files {
                Ok(_) if target.inline_report && !target.required_attachments.is_empty() && missing_summary => {
                    let error = "The scheduled report is missing its email summary";
                    body = gmail_send::incomplete_report_notice(name, error);
                    schedule_failure = Some(error.to_owned());
                    Vec::new()
                }
                Err((409 | 413, error)) if !target.required_attachments.is_empty() => {
                    body = gmail_send::incomplete_report_notice(name, &error);
                    schedule_failure = Some(error);
                    Vec::new()
                }
                Ok(_) if target.inline_report && !target.required_pdfs.is_empty() && missing_summary => {
                    body = format!("{name} is incomplete. The run did not produce an email summary. Open the run in Kageha for the available files.");
                    Vec::new()
                }
                Ok(files) => files,
                Err((409 | 413, error)) if !target.required_pdfs.is_empty() => {
                    body = format!("{name} is incomplete. {error} Open the run in Kageha for the available files.");
                    Vec::new()
                }
                Err((413, _)) => {
                    body.push_str("\n\nThe files exceed the email limit. You can open them in the scheduled run in Kageha.");
                    Vec::new()
                }
                Err(error) => return Err(error),
            };
            (gmail_send::report_email_body(name, body, &files, target.inline_report), files)
        }
        _ => {
            let reason = reason.unwrap_or("See the scheduled run status in Kageha.");
            if !target.required_attachments.is_empty() {
                schedule_failure = Some(reason.to_owned());
            }
            (format!("{name} did not complete. {reason}"), Vec::new())
        }
    };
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

pub(super) fn scheduled_media_parent(db: &Connection, target: &ScheduledReply, turn: &str)
    -> ApiResult<Option<crate::ui_media_queue::Parent>> {
    if !target.media_followup { return Ok(None); }
    let pair = configured(db)?.filter(|pair| pair.enabled && pair.id==target.pair
        && pair.mailbox.account==target.account && pair.owner.address==target.to)
        .ok_or((409,"The original report's Gmail pairing changed.".into()))?;
    require_pair(db, &pair)?;
    let row: Option<(String, String, String)> = db.query_row(
        "SELECT provider,provider_thread,message FROM ui_email_output WHERE id=? AND pair=?
         AND state='sent' AND provider IS NOT NULL AND provider_thread IS NOT NULL",
        params![scheduled_result_id(target, turn),pair.id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).optional().map_err(db_error)?;
    let Some((provider, thread, message)) = row else { return Ok(None); };
    let payload: Value = serde_json::from_str(&message).map_err(db_error)?;
    if payload["media_turn"] != turn || payload["from"] != pair.mailbox.address
        || payload["to"] != pair.owner.address || thread != target.gmail_reply.id {
        return Err((409,"The original report no longer matches the scheduled Gmail thread.".into()));
    }
    Ok(Some(crate::ui_media_queue::Parent { account:pair.mailbox.account,
        authority:pair.mailbox.authority, from:pair.mailbox.address, to:pair.owner.address,
        subject:target.gmail_reply.reply_subject(), message_id:provider, thread_id:Some(thread) }))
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

pub(super) fn approval_reply(
    db: &Database,
    pair: &Pair,
    item: &InboxItem,
    incoming: &message::Incoming,
) -> ApiResult<bool> {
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
    let origin = {
        let c = db.lock().map_err(db_error)?;
        let active: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_email_commands WHERE pair=? AND state='submitted')",
            [&pair.id],|r|r.get(0)
        ).map_err(db_error)?;
        active
    }.then(handoff::origin).flatten();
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
            if let Some(question) = crate::ui_questions::pending(&tx,&chat).map_err(db_error)? {
                if let (Some(base),Some(item)) = (origin.as_ref(),question["approval_id"].as_str()) {
                    if question["turn_id"] == turn {
                        let target = handoff::Target {turn:turn.clone(),kind:handoff::TargetKind::Question,item:item.into()};
                        let link = handoff::public_link(base,&chat,&target);
                        handoff::origin_delivery(&tx,&chat,&target,&super::handoff_destination(pair),&link)?;
                    }
                }
            }
            if let Some(approval) = crate::ui_approvals::pending(&tx, &chat).map_err(db_error)? {
                let id = format!(
                    "mail-{}",
                    hash(format!(
                        "workspace-approval\0{}\0{}\0{}",
                        pair.id, message_id, approval["approval_id"]
                    ))
                );
                queue(&tx,pair,&id,"Kageha workspace approval",
                    "This request is waiting for a workspace approval. Open the corresponding chat in Kageha to review it.",
                    Some(&thread),&Value::Null)?;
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
        let mut attachments = match gmail_send::attachment_content(db, &message) {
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
        let bundle = message["media_turn"].as_str().and_then(|turn|
            crate::ui_media_queue::append_ready(db, turn, &message, &mut attachments).map(|file| (turn,file)));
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
            if let Some((turn,file)) = &bundle {
                crate::ui_media_queue::reserve_bundle(&tx, turn, file).map_err(db_error)?;
            }
            tx.commit().map_err(db_error)?;
        }
        let result = gmail_send::post_raw(raw, &token, thread.as_ref()).unwrap_or_default();
        let provider = result["id"].as_str().filter(|v| message::provider_id(v));
        let provider_thread = result["threadId"]
            .as_str()
            .filter(|v| message::provider_id(v));
        let confirmed = provider.is_some()
            && provider_thread.is_some()
            && thread
                .as_ref()
                .is_none_or(|v| provider_thread == Some(v.id.as_str()));
        let c = db.lock().map_err(db_error)?;
        c.execute("UPDATE ui_email_output SET state=?,provider=?,provider_thread=? WHERE id=? AND state='dispatching'",
            params![if confirmed {"sent"} else {"uncertain"},provider,provider_thread,id]).map_err(db_error)?;
    }
    Ok(())
}

fn resolve_notices(db: &Database, pair: &Pair) -> ApiResult<()> {
    let notices = {
        let c = db.lock().map_err(db_error)?;
        let mut q=c.prepare("SELECT a.draft,o.provider,o.provider_thread FROM ui_email_approvals a
            JOIN ui_email_output o ON a.notice=o.id WHERE a.pair=? AND a.state='notifying' AND o.state='sent'
            ORDER BY o.rowid LIMIT 4").map_err(db_error)?;
        let rows = q
            .query_map([&pair.id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    for (draft, id, thread) in notices {
        let message = pair.mailbox.get(
            db,
            &format!("messages/{id}"),
            &[("format", "metadata"), ("metadataHeaders", "Message-ID")],
        )?;
        let parent = message::header(&message["payload"], "Message-ID")
            .ok()
            .flatten()
            .filter(|value| message::message_id(value));
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        if let Some(parent) = parent.filter(|_| message["threadId"] == thread) {
            c.execute(
                "UPDATE ui_email_approvals SET thread=?,parent=?,expires=?,state='waiting'
                WHERE draft=? AND state='notifying'",
                params![thread, parent, store::now() + APPROVAL_LIFETIME, draft],
            )
            .map_err(db_error)?;
        } else {
            c.execute(
                "UPDATE ui_email_approvals SET state='failed' WHERE draft=? AND state='notifying'",
                [draft],
            )
            .map_err(db_error)?;
        }
    }
    Ok(())
}

fn reconcile(db: &Database, pair: &Pair) -> ApiResult<()> {
    let pending = {
        let c = db.lock().map_err(db_error)?;
        let mut q = c
            .prepare(
                "SELECT id,thread FROM ui_email_output WHERE pair=? AND (state='uncertain'
            OR state='dispatching' AND started<?) ORDER BY rowid LIMIT 4",
            )
            .map_err(db_error)?;
        let rows = q
            .query_map(params![pair.id, store::now() - 60.0], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    for (id, original) in pending {
        let original: Option<Thread> = original
            .map(|v| serde_json::from_str(&v).map_err(db_error))
            .transpose()?;
        let Some((provider,thread)) = super::sent_receipt(db, &pair.mailbox.account, &pair.mailbox.authority,
            &id, original.as_ref().map(|thread| thread.id.as_str()))? else { continue };
        let c = db.lock().map_err(db_error)?;
        require_pair(&c, pair)?;
        c.execute("UPDATE ui_email_output SET state='sent',provider=?,provider_thread=? WHERE id=? AND state IN ('uncertain','dispatching')",
            params![provider,thread,id]).map_err(db_error)?;
    }
    Ok(())
}

pub(super) fn tick(db: &Database, pair: &Pair) -> ApiResult<()> {
    completed_commands(db, pair)?;
    prepare_notices(db, pair)?;
    super::personal_delivery::poll(db, pair)?;
    send_outputs(db, pair)?;
    reconcile(db, pair)?;
    resolve_notices(db, pair)
}
