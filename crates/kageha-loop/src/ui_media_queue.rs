//! Durable local renders and owner-only replies to scheduled Gmail reports.
mod render;

use crate::{gmail_send, native_auth, ui_email, ui_schedules, ui_store as store, webui::Database};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, time::Duration};
use store::{db_error, ApiResult};

pub(crate) const TOOL: &str = "queue_report_video";
const WAIT: Duration = Duration::from_secs(2);
const LEASE: i64 = 150;
const MAX_AGE: i64 = 60 * 60;
const RETRY: i64 = 15;

#[derive(PartialEq, Eq)]
pub(crate) struct Parent {
    pub account: String,
    pub authority: String,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub message_id: String,
    pub thread_id: Option<String>,
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_media_jobs (
            turn TEXT PRIMARY KEY, chat_id TEXT NOT NULL, storyboard TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'queued', attempts INTEGER NOT NULL DEFAULT 0,
            created INTEGER NOT NULL, retry_at INTEGER NOT NULL DEFAULT 0,
            lease TEXT, lease_until INTEGER NOT NULL DEFAULT 0,
            artifact TEXT, reason TEXT, provider TEXT, reply_thread TEXT);
         CREATE INDEX IF NOT EXISTS ui_media_jobs_ready ON ui_media_jobs(state,retry_at,created);",
    )
}

pub(crate) fn owner_email(binding: &str) -> bool {
    ui_email::scheduled_destination(binding)
        .or_else(|| gmail_send::scheduled_destination(binding))
        .is_some_and(|destination| destination["approval_required"] == false)
}

const ENABLED: &str =
    "SELECT binding FROM ui_schedule_runs WHERE session=? AND turn=? AND channel='email' AND missed=0";

fn enabled(db: &Connection, chat: &str, turn: &str) -> rusqlite::Result<bool> {
    let binding: Option<String> = db
        .query_row(ENABLED, params![chat, turn], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(binding.is_some_and(|binding| {
        owner_email(&binding)
            && serde_json::from_str::<Value>(&binding)
                .is_ok_and(|value| value["media_followup"] == true)
    }))
}

pub(crate) fn offered(db: &Database, chat: &str, turn: &str) -> bool {
    db.lock()
        .ok()
        .is_some_and(|c| enabled(&c, chat, turn).unwrap_or(false))
}

pub(crate) fn enqueue(db: &Database, chat: &str, turn: &str, args: &Value) -> io::Result<Value> {
    let storyboard = render::Storyboard::parse(args)?;
    let source = serde_json::to_string(&storyboard)?;
    let c = db
        .lock()
        .map_err(|_| io::Error::other("Database unavailable"))?;
    if !enabled(&c, chat, turn).map_err(io::Error::other)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "This report does not have owner-approved video follow-ups enabled.",
        ));
    }
    c.execute(
        "INSERT OR IGNORE INTO ui_media_jobs(turn,chat_id,storyboard,created) VALUES (?,?,?,?)",
        params![turn, chat, source, ui_schedules::timestamp()],
    )
    .map_err(io::Error::other)?;
    let previous: String = c
        .query_row(
            "SELECT storyboard FROM ui_media_jobs WHERE turn=? AND chat_id=?",
            params![turn, chat],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    if previous != source {
        return Err(io::Error::other("This report already has a video queued."));
    }
    Ok(
        json!({"status":"queued","delivery":"attached to the report if ready and it fits, otherwise a reply in the same Gmail thread",
        "next":"Finish the written report without waiting for the video."}),
    )
}

pub(crate) fn status(db: &Connection, turn: &str) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        "SELECT state,reason,artifact FROM ui_media_jobs WHERE turn=?",
        [turn],
        |row| {
            let artifact: Option<String> = row.get(2)?;
            Ok(
                json!({"state":row.get::<_,String>(0)?, "reason":row.get::<_,Option<String>>(1)?,
            "artifact":artifact.and_then(|value| serde_json::from_str::<Value>(&value).ok())}),
            )
        },
    )
    .optional()
}

struct Claim {
    turn: String,
    chat: String,
    storyboard: String,
    lease: String,
    attempts: i64,
}

fn claim(db: &Database, now: i64) -> ApiResult<Option<Claim>> {
    let mut c = db.lock().map_err(db_error)?;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(db_error)?;
    tx.execute(
        "UPDATE ui_media_jobs SET state='failed',reason='Video rendering did not finish in its retry window.'
         WHERE (state='queued' OR (state='rendering' AND lease_until<=?1))
             AND (created<?2 OR attempts>=3)",
        params![now, now - MAX_AGE],
    ).map_err(db_error)?;
    let lease = uuid::Uuid::new_v4().simple().to_string();
    let claim = tx.query_row(
        "UPDATE ui_media_jobs SET state='rendering', attempts=attempts+1, lease=?1, lease_until=?2
            WHERE turn=(SELECT m.turn FROM ui_media_jobs m JOIN ui_schedule_runs r ON r.turn=m.turn
                JOIN native_chat_turns n ON n.chat_id=r.session AND n.request_id=r.request
                WHERE m.retry_at<=?3 AND (m.state='queued' OR (m.state='rendering' AND m.lease_until<=?3))
                  AND n.status IN ('running','completed') AND r.missed=0 ORDER BY m.created,m.turn LIMIT 1)
            RETURNING turn,chat_id,storyboard,attempts",
        params![lease, now + LEASE, now],
        |row| Ok(Claim { turn:row.get(0)?, chat:row.get(1)?, storyboard:row.get(2)?,
            lease:lease.clone(), attempts:row.get(3)? }),
    ).optional().map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(claim)
}

fn render_next(db: &Database) -> ApiResult<()> {
    let Some(claim) = claim(db, ui_schedules::timestamp())? else {
        return Ok(());
    };
    let result = render::encode(&claim.storyboard).and_then(|bytes| {
        let workspace = crate::ui_workspace::open_for_chat(db, &claim.chat)?;
        // Each attempt writes to a different path. An expired worker cannot overwrite an active clip.
        let relative = format!("outputs/media/{}/brief-explainer.mp4", claim.lease);
        let change = workspace.write(&relative, &bytes).map_err(io::Error::other)?;
        let media_turn = format!("media-{}", claim.turn);
        let path = crate::ui_workspace::register_changes(db, &claim.chat, &media_turn, &[change.clone()])?
            .into_iter().next().ok_or_else(|| io::Error::other("Video attachment was not registered"))?;
        Ok(json!({"path":path,"filename":"brief-explainer.mp4","sha256":change.sha256,"bytes":change.size}))
    });
    let c = db.lock().map_err(db_error)?;
    match result {
        Ok(artifact) => c.execute(
            "UPDATE ui_media_jobs SET state='ready',artifact=?,reason=NULL
             WHERE turn=? AND state='rendering' AND lease=?",
            params![artifact.to_string(),claim.turn,claim.lease],
        ),
        Err(error) => {
            let terminal = claim.attempts >= 3 || matches!(error.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::NotFound);
            c.execute(
                "UPDATE ui_media_jobs SET state=?,reason=?,retry_at=? WHERE turn=? AND state='rendering' AND lease=?",
                params![if terminal {"failed"} else {"queued"},error.to_string(),ui_schedules::timestamp()+RETRY,claim.turn,claim.lease],
            )
        }
    }.map_err(db_error)?;
    Ok(())
}

/// The clip is an optional attachment and never participates in the primary report's artifact limit checks.
pub(crate) fn append_ready(
    db: &Database,
    turn: &str,
    message: &Value,
    attachments: &mut Vec<(String, String)>,
) -> Option<Value> {
    let c = db.lock().ok()?;
    let id = message["session_id"].as_str()?;
    let artifact: String = c
        .query_row(
            "SELECT artifact FROM ui_media_jobs WHERE turn=? AND chat_id=? AND state='ready'",
            params![turn, id],
            |r| r.get(0),
        )
        .ok()?;
    drop(c);
    let artifact: Value = serde_json::from_str(&artifact).ok()?;
    let total = message["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["bytes"].as_u64())
        .fold(0, u64::saturating_add);
    if attachments.len() >= gmail_send::MAX_ATTACHMENTS
        || total.saturating_add(artifact["bytes"].as_u64()?) > gmail_send::MAX_ATTACHMENT_BYTES
    {
        return None;
    }
    let files = json!({"session_id":id,"attachments":[artifact]});
    let attachment = gmail_send::attachment_content(db, &files).ok()?.pop()?;
    attachments.push(attachment);
    Some(artifact)
}

pub(crate) fn reserve_bundle(c: &Connection, turn: &str, artifact: &Value) -> rusqlite::Result<()> {
    c.execute("UPDATE ui_media_jobs SET state='with_report' WHERE turn=? AND state='ready' AND artifact=?",
        params![turn, artifact.to_string()])?;
    Ok(())
}

struct Ready {
    turn: String,
    chat: String,
    binding: String,
    artifact: String,
    reply_thread: Option<String>,
}

fn parent(db: &Connection, binding: &str, turn: &str) -> ApiResult<Option<Parent>> {
    if let Some(parent) = ui_email::scheduled_media_parent(db, binding, turn) {
        return parent;
    }
    gmail_send::scheduled_media_parent(db, binding, turn)
}

fn message_key(turn: &str) -> String {
    format!("media-{:x}", Sha256::digest(turn.as_bytes()))
}

fn deliver(db: &Database, job: &Ready, now: i64) -> ApiResult<()> {
    let Some(target) = parent(&*db.lock().map_err(db_error)?, &job.binding, &job.turn)? else {
        return Err((
            404,
            "Waiting for the original report's Gmail receipt.".into(),
        ));
    };
    if let Some(expected_thread) = job.reply_thread.as_deref() {
        // Once a send was attempted, only read Gmail Sent. Never submit the message again.
        let receipt = ui_email::sent_receipt(
            db,
            &target.account,
            &target.authority,
            &message_key(&job.turn),
            Some(expected_thread),
        )?;
        let c = db.lock().map_err(db_error)?;
        if parent(&c, &job.binding, &job.turn)?.as_ref() == Some(&target) {
            if let Some((provider, _)) = receipt {
                c.execute("UPDATE ui_media_jobs SET state='sent',provider=?,reason=NULL WHERE turn=? AND state='uncertain'",
                    params![provider,job.turn]).map_err(db_error)?;
            }
        }
        return Ok(());
    }
    let thread = ui_email::report_reply_thread(db, &target)?;
    let artifact: Value = serde_json::from_str(&job.artifact).map_err(db_error)?;
    let message = json!({"from":target.from,"to":target.to,"subject":thread.reply_subject(),
        "body":"The short video explainer for this briefing is attached.",
        "session_id":job.chat,"attachments":[artifact]});
    let files = gmail_send::attachment_content(db, &message)?;
    if files.len() != 1 {
        return Err((409, "The rendered clip is unavailable.".into()));
    }
    let id = message_key(&job.turn);
    let raw = gmail_send::raw_message(&message, &id, &files, Some(&thread))?;
    let token = zeroize::Zeroizing::new(native_auth::bearer_with_authorization(
        db,
        &target.account,
        Some(&target.authority),
    )?);
    {
        let c = db.lock().map_err(db_error)?;
        if parent(&c, &job.binding, &job.turn)?.as_ref() != Some(&target) {
            return Err((
                409,
                "The original report or its Gmail authorization changed.".into(),
            ));
        }
        if c.execute("UPDATE ui_media_jobs SET state='dispatching',lease_until=?,reply_thread=? WHERE turn=? AND state='ready'",
            params![now+LEASE,thread.id,job.turn]).map_err(db_error)? != 1 {
            return Ok(());
        }
    }
    let result = gmail_send::post_raw(raw, &token, Some(&thread)).unwrap_or_default();
    let receipt = result["id"]
        .as_str()
        .filter(|id| result["threadId"] == thread.id && crate::server::identifier(id));
    let c = db.lock().map_err(db_error)?;
    c.execute(
        "UPDATE ui_media_jobs SET state=?,provider=?,reason=?,retry_at=? WHERE turn=? AND state='dispatching'",
        params![
            if receipt.is_some() {
                "sent"
            } else {
                "uncertain"
            },
            receipt,
            receipt
                .is_none()
                .then_some("Gmail did not confirm the clip in the original thread."),
            now+RETRY,
            job.turn
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

fn deliver_ready(db: &Database, now: i64) -> ApiResult<()> {
    let rows = {
        let c = db.lock().map_err(db_error)?;
        c.execute("UPDATE ui_media_jobs SET state='uncertain',reason='The prior Gmail send could not be confirmed.'
            WHERE state='dispatching' AND lease_until<=?", [now]).map_err(db_error)?;
        c.execute("UPDATE ui_media_jobs SET state='sent' WHERE state='with_report'
            AND EXISTS(SELECT 1 FROM ui_schedule_runs r WHERE r.turn=ui_media_jobs.turn AND r.delivery='sent')", []).map_err(db_error)?;
        c.execute("UPDATE ui_media_jobs SET state='failed',reason='The original report could not be confirmed.'
            WHERE state IN ('ready','with_report','queued') AND created<?", [now-MAX_AGE]).map_err(db_error)?;
        let mut query = c
            .prepare(
                "SELECT m.turn,m.chat_id,r.binding,m.artifact,m.reply_thread FROM ui_media_jobs m
            JOIN ui_schedule_runs r ON r.turn=m.turn
            JOIN native_chat_turns n ON n.chat_id=r.session AND n.request_id=r.request
            WHERE (m.state='ready' OR m.state='uncertain' AND m.reply_thread IS NOT NULL AND m.created>?2)
              AND m.retry_at<=?1 AND r.delivery='sent' AND n.status='completed'
            ORDER BY m.created,m.turn LIMIT 4",
            )
            .map_err(db_error)?;
        let results = query
            .query_map(params![now, now - MAX_AGE], |row| {
                Ok(Ready {
                    turn: row.get(0)?,
                    chat: row.get(1)?,
                    binding: row.get(2)?,
                    artifact: row.get(3)?,
                    reply_thread: row.get(4)?,
                })
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        results
    };
    for job in rows {
        let outcome = deliver(db, &job, now);
        if job.reply_thread.is_some() {
            let c = db.lock().map_err(db_error)?;
            c.execute(
                "UPDATE ui_media_jobs SET retry_at=? WHERE turn=? AND state='uncertain'",
                params![now + RETRY, job.turn],
            )
            .map_err(db_error)?;
        } else if let Err((code, reason)) = outcome {
            let c = db.lock().map_err(db_error)?;
            c.execute("UPDATE ui_media_jobs SET state=?,retry_at=?,reason=? WHERE turn=? AND state='ready'",
                params![if code >= 500 || code == 404 {"ready"} else {"failed"},now+RETRY,reason,job.turn]).map_err(db_error)?;
        }
    }
    Ok(())
}

pub(crate) fn start(db: Database) -> io::Result<()> {
    let renderer = db.clone();
    std::thread::Builder::new()
        .name("scheduled-media-renderer".into())
        .spawn(move || loop {
            if let Err((_, error)) = render_next(&renderer) {
                eprintln!("Scheduled media render: {error}");
            }
            std::thread::sleep(WAIT);
        })?;
    std::thread::Builder::new()
        .name("scheduled-media-delivery".into())
        .spawn(move || loop {
            if let Err((_, error)) = deliver_ready(&db, ui_schedules::timestamp()) {
                eprintln!("Scheduled media delivery: {error}");
            }
            std::thread::sleep(WAIT);
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_expired_render_lease_can_be_claimed_again() {
        let c = Connection::open_in_memory().unwrap();
        ui_schedules::initialize(&c).unwrap();
        c.execute_batch("CREATE TABLE native_chat_turns(chat_id TEXT, request_id TEXT, status TEXT);
            INSERT INTO native_chat_turns VALUES ('chat','request','completed');
            INSERT INTO ui_schedule_runs(schedule_id,due,due_local,session,request,turn,name,delivery,channel)
              VALUES ('schedule',100,'08:00','chat','request','turn','Brief','sent','email');
            INSERT INTO ui_media_jobs(turn,chat_id,storyboard,created) VALUES ('turn','chat','{}',100);").unwrap();
        let db = crate::agent_host::DatabaseState::open(c).unwrap();
        let first = claim(&db, 100).unwrap().unwrap();
        assert_eq!(first.attempts, 1);
        assert!(claim(&db, 100 + LEASE - 1).unwrap().is_none());
        let next = claim(&db, 100 + LEASE).unwrap().unwrap();
        assert_eq!(next.attempts, 2);
        assert_ne!(first.lease, next.lease);
        let c = db.lock().unwrap();
        assert_eq!(
            c.execute(
                "UPDATE ui_media_jobs SET state='ready' WHERE turn=? AND lease=?",
                params![first.turn, first.lease]
            )
            .unwrap(),
            0
        );
    }
}
