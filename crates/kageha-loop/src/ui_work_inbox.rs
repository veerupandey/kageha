//! A read-only view of work in the authenticated Personal workspace.
use crate::{
    gmail_send, ui_approvals, ui_email, ui_schedules,
    ui_store::{self, db_error, ApiResult},
    web_browser,
    webui::{self, Database},
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{sync::{Arc, Mutex, OnceLock}, time::{Duration, Instant}};

const PHONE_RECEIPTS_TTL: Duration = Duration::from_secs(15);
struct PhoneReceipts {
    runs: Vec<Value>,
    checked: Option<Instant>,
    refreshing: bool,
    value: Option<Value>,
}
type PhoneReceiptsCache = Arc<Mutex<Option<PhoneReceipts>>>;
static PHONE_RECEIPTS: OnceLock<PhoneReceiptsCache> = OnceLock::new();

fn cached_phone_receipts(
    cache: &PhoneReceiptsCache,
    runs: Vec<Value>,
    fetch: impl FnOnce(&[Value]) -> ApiResult<Value> + Send + 'static,
) -> Option<Value> {
    let mut guard = cache.lock().ok()?;
    if guard.as_ref().is_none_or(|cached| cached.runs != runs) {
        *guard = Some(PhoneReceipts { runs: runs.clone(), checked: None, refreshing: false, value: None });
    }
    let cached = guard.as_mut()?;
    let value = cached.value.clone();
    if cached.refreshing || cached.checked.is_some_and(|checked| checked.elapsed() < PHONE_RECEIPTS_TTL) {
        return value;
    }
    cached.refreshing = true;
    drop(guard);
    // No DB/cache lock is held across the gateway request. Only one refresh
    // runs for this set of receipts; even a cold read returns immediately.
    let worker_cache = cache.clone();
    let worker_runs = runs.clone();
    if std::thread::Builder::new().name("phone-receipts".into()).spawn(move || {
        let result = fetch(&worker_runs);
        if let Ok(mut guard) = worker_cache.lock() {
            if let Some(cached) = guard.as_mut().filter(|cached| cached.runs == worker_runs) {
                if let Ok(value) = result {
                    if value["deliveries"].is_object() {
                        cached.value = Some(value);
                    }
                }
                cached.checked = Some(Instant::now());
                cached.refreshing = false;
            }
        }
    }).is_err() {
        if let Ok(mut guard) = cache.lock() {
            if let Some(cached) = guard.as_mut().filter(|cached| cached.runs == runs) {
                cached.refreshing = false;
            }
        }
    }
    value
}

fn attention(db: &Database, erased: &str) -> ApiResult<Vec<Value>> {
    // Pending questions and browser handoffs can outlive the active turn.
    let sessions = {
        let c = db.lock().map_err(db_error)?;
        let mut q = c
            .prepare(
                "SELECT s.id,COALESCE(s.title,r.name,'Untitled task')
             FROM ui_sessions s LEFT JOIN ui_schedule_runs r ON r.session=s.id
             WHERE s.id NOT IN (SELECT value FROM json_each(?))
             AND NOT EXISTS (SELECT 1 FROM ui_internal_sessions i WHERE i.id=s.id)
             AND (EXISTS (SELECT 1 FROM native_chat_turns t
                WHERE t.chat_id=s.id AND t.status IN ('running','waiting_for_unlock'))
                OR EXISTS (SELECT 1 FROM ui_browser_handoffs h
                WHERE h.chat=s.id AND h.state IN ('waiting','taken'))
                OR EXISTS (SELECT 1 FROM ui_questions q WHERE q.chat=s.id AND q.response IS NULL))
             ORDER BY s.updated_at DESC LIMIT 50",
            )
            .map_err(db_error)?;
        let rows = q
            .query_map([erased], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    let mut entries = Vec::new();
    let connection = db.lock().map_err(db_error)?;
    for (session, title) in sessions {
        if let Some(handoff) = web_browser::pending_handoff_in(&connection, &session, None, None).map_err(db_error)? {
            let detail = match handoff["kind"].as_str() {
                Some("session") => "Sign in again",
                Some("verification") => "Complete email verification in the browser",
                Some("form") => "Enter a value in the browser",
                _ => "Continue in the browser",
            };
            entries.push(
                json!({"id":handoff["id"],"session":session,"turn":handoff["turn_id"],
                "title":title,"kind":"browser","detail":detail}),
            );
        }
        if let Some(pending) = ui_approvals::pending(&connection, &session).map_err(db_error)? {
            let (kind, detail) = if pending["action"] == "ask_human" {
                ("question", "Answer a question")
            } else {
                ("approval", "Review an approval")
            };
            entries.push(
                json!({"id":pending["approval_id"],"session":session,"turn":pending["turn_id"],
                "title":title,"kind":kind,"detail":detail}),
            );
        }
    }
    Ok(entries)
}

fn email_status(c: &Connection, turn: &str, binding: &str) -> rusqlite::Result<Option<String>> {
    if let Some(receipt) = ui_email::scheduled_receipt(c, turn, binding) {
        return receipt;
    }
    let row = ui_store::get(c, gmail_send::KIND, &gmail_send::scheduled_id(turn))?;
    Ok(row.map(|row| {
        match row["status"].as_str() {
            Some("sent") if row["message_id"].as_str().is_some_and(|id| !id.is_empty()) => "sent",
            Some("pending_review") => "pending_review",
            Some("ready") => "pending",
            Some("dispatching")
                if ui_store::now() - row["dispatch_started"].as_f64().unwrap_or(0.0) < 60.0 =>
            {
                "pending"
            }
            Some("failed" | "denied" | "cancelled") => "failed",
            _ => "uncertain",
        }
        .to_owned()
    }))
}

pub(crate) fn result_files(c: &Connection, session: &str, turn: &str) -> rusqlite::Result<Vec<Value>> {
    let mut query = c.prepare_cached(
        "SELECT a.path, CASE WHEN length(a.sha256)=64 AND a.sha256=u.sha256 THEN a.sha256 END
         FROM ui_turn_artifacts a LEFT JOIN ui_uploads u USING(chat_id,path)
         WHERE a.chat_id=?1 AND a.turn_id=?2
           AND (a.path LIKE 'workspace/outputs/%' OR a.path LIKE 'artifacts/%')
         ORDER BY a.path",
    )?;
    let rows = query.query_map(params![session, turn], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let mut files = Vec::new();
    for row in rows {
        let (path, sha256) = row?;
        if (path.starts_with("workspace/outputs/") || path.starts_with("artifacts/"))
            && !path.contains('\\')
            && path
                .split('/')
                .all(|seg| !seg.is_empty() && !seg.starts_with('.'))
        {
            files.push(json!({"path":path,"sha256":sha256}));
            if files.len() == 12 {
                break;
            }
        }
    }
    Ok(files)
}

fn results(c: &Connection, erased: &str) -> ApiResult<(Vec<Value>, Vec<Value>)> {
    let mut q = c.prepare(
        "SELECT t.chat_id,t.request_id,COALESCE(r.name,s.title,'Untitled task'),
                r.turn,r.channel,r.delivery,r.binding
         FROM native_chat_turns t JOIN ui_sessions s ON s.id=t.chat_id
         LEFT JOIN ui_schedule_runs r ON r.session=t.chat_id
         WHERE t.status='completed'
         AND s.id NOT IN (SELECT value FROM json_each(?))
         AND NOT EXISTS (SELECT 1 FROM ui_internal_sessions i WHERE i.id=s.id)
         AND (r.session IS NULL OR t.request_id=COALESCE(r.continued_request,r.request))
         AND (r.session IS NOT NULL OR EXISTS (SELECT 1 FROM ui_turn_artifacts a WHERE a.chat_id=t.chat_id))
         AND NOT EXISTS (SELECT 1 FROM ui_jobs j WHERE j.child_chat=t.chat_id)
         ORDER BY t.sequence DESC LIMIT 50",
    ).map_err(db_error)?;
    let rows = q
        .query_map([erased], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(db_error)?;
    let mut entries = Vec::new();
    let mut phone = Vec::new();
    for row in rows {
        let (session, request, title, occurrence, channel, mut delivery, binding) =
            row.map_err(db_error)?;
        let turn = webui::turn_id(&session, &request);
        let files = result_files(c, &session, &turn).map_err(db_error)?;
        if files.is_empty() && occurrence.is_none() {
            continue;
        }
        if let (Some(binding), Some(occurrence)) = (&binding, &occurrence) {
            match channel.as_deref() {
                Some("email") => {
                    if let Some(receipt) = email_status(c, occurrence, binding).map_err(db_error)? {
                        delivery = Some(receipt);
                    }
                }
                Some("imessage") => {
                    phone.push(json!({"session":session,"turn":occurrence,"binding":binding}))
                }
                _ => {}
            }
        }
        entries.push(
            json!({"id":occurrence.as_ref().unwrap_or(&turn),"session":session,"turn":turn,
            "title":title,"files":files,"channel":channel,"delivery":delivery}),
        );
    }
    Ok((entries, phone))
}

pub(crate) fn snapshot(db: &Database) -> ApiResult<Value> {
    let erased = {
        let c = db.lock().map_err(db_error)?;
        let erased = ui_approvals::owned(&c)
            .map_err(db_error)?
            .erased_sessions()
            .map_err(db_error)?;
        serde_json::to_string(&erased).map_err(db_error)?
    };
    let attention = attention(db, &erased)?;
    let (mut results, phone, surfaces) = {
        let c = db.lock().map_err(db_error)?;
        let (results, phone) = results(&c, &erased)?;
        let surfaces = crate::ui_surfaces::desk_summaries(&c, 6).unwrap_or_default();
        (results, phone, surfaces)
    };
    let mut phone_available = true;
    if !phone.is_empty() {
        // The schedule can have stored "sent" before the carrier's later receipt.
        // Read the outbox without using the track operation, which can admit work.
        match cached_phone_receipts(PHONE_RECEIPTS.get_or_init(Default::default), phone, |runs| {
            ui_schedules::personal_request("/internal/scheduled-job", &json!({"op":"receipts","runs":runs}))
        }) {
            Some(receipts) => {
                for entry in &mut results {
                    if entry["channel"] != "imessage" {
                        continue;
                    }
                    let id = entry["id"].as_str().unwrap_or_default();
                    let report = &receipts["reports"][id];
                    if let Some(
                        state @ ("sent" | "delivered" | "failed" | "uncertain" | "pending"),
                    ) = receipts["deliveries"][id].as_str()
                    {
                        entry["delivery"] = json!(state);
                        if let (Some(path), Some(files)) =
                            (report["path"].as_str(), entry["files"].as_array_mut())
                        {
                            files.retain(|file| file["path"] != path);
                            files.insert(0, report.clone());
                        }
                    } else {
                        phone_available = false;
                    }
                }
            }
            _ => phone_available = false,
        }
    }
    Ok(json!({"attention":attention,"results":results,"surfaces":surfaces,"phone_available":phone_available}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_refresh(cache: &PhoneReceiptsCache) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while cache.lock().unwrap().as_ref().unwrap().refreshing {
            assert!(Instant::now() < deadline, "receipt refresh did not complete");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn phone_receipts_return_immediately_and_refresh_stale_data_once() {
        let cache = PhoneReceiptsCache::default();
        let runs = vec![json!({"session":"chat","turn":"run","binding":"phone"})];
        let sent = json!({"deliveries":{"run":"sent"}});
        let delivered = json!({"deliveries":{"run":"delivered"}});
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let receipt = sent.clone();
        assert!(cached_phone_receipts(&cache, runs.clone(), move |_| {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            Ok(receipt)
        }).is_none());
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(cached_phone_receipts(&cache, runs.clone(), |_| panic!("duplicate cold refresh")).is_none());
        release_tx.send(()).unwrap();
        wait_for_refresh(&cache);
        assert_eq!(cached_phone_receipts(&cache, runs.clone(), |_| panic!("fresh cache fetched")), Some(sent.clone()));
        cache.lock().unwrap().as_mut().unwrap().checked = Some(Instant::now() - PHONE_RECEIPTS_TTL);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let receipt = delivered.clone();
        assert_eq!(cached_phone_receipts(&cache, runs.clone(), move |_| {
            release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            Ok(receipt)
        }), Some(sent.clone()));
        assert_eq!(cached_phone_receipts(&cache, runs.clone(), |_| panic!("duplicate stale refresh")), Some(sent));
        release_tx.send(()).unwrap();
        wait_for_refresh(&cache);
        assert_eq!(cached_phone_receipts(&cache, runs.clone(), |_| panic!("fresh cache fetched")), Some(delivered.clone()));

        // A gateway failure retains the last good receipt and backs off for the TTL.
        cache.lock().unwrap().as_mut().unwrap().checked = Some(Instant::now() - PHONE_RECEIPTS_TTL);
        assert_eq!(cached_phone_receipts(&cache, runs.clone(), |_| Err((503, "offline".into()))), Some(delivered.clone()));
        wait_for_refresh(&cache);
        assert_eq!(cached_phone_receipts(&cache, runs, |_| panic!("failure retried before TTL")), Some(delivered));

        // Different bindings must never inherit another request's receipt.
        assert!(cached_phone_receipts(&cache, vec![json!({"turn":"other"})], |_| Err((503, "offline".into()))).is_none());
        wait_for_refresh(&cache);
    }

    #[test]
    fn result_files_require_a_recorded_version_even_for_a_path_in_only_one_turn() {
        let db = Connection::open_in_memory().unwrap();
        let path = "workspace/outputs/report.pdf";
        let hash = "a".repeat(64);
        db.execute_batch(
            "CREATE TABLE ui_turn_artifacts(chat_id TEXT NOT NULL,turn_id TEXT NOT NULL,
             path TEXT NOT NULL,PRIMARY KEY(chat_id,turn_id,path));",
        )
        .unwrap();
        db.execute(
            "INSERT INTO ui_turn_artifacts VALUES ('chat','old',?)",
            [path],
        )
        .unwrap();
        crate::native_media::initialize(&db).unwrap();
        crate::ui_uploads::initialize(&db).unwrap();
        db.execute(
            "INSERT INTO ui_uploads VALUES ('chat',?,'report.pdf','application/pdf',?,20)",
            params![path, hash],
        )
        .unwrap();
        assert_eq!(result_files(&db, "chat", "old").unwrap(), [json!({"path":path,"sha256":null})]);
        assert_eq!(crate::native_media::turn_artifact_hashes(&db, "chat", "old").unwrap(), json!({}));
        crate::ui_workspace::initialize(&db).unwrap();
        db.execute("INSERT INTO ui_inline_reports VALUES ('chat','old',?,?, 'Saved report')", params![path, hash]).unwrap();
        crate::ui_workspace::initialize(&db).unwrap();
        crate::ui_workspace::initialize(&db).unwrap();
        assert_eq!(result_files(&db, "chat", "old").unwrap(), [json!({"path":path,"sha256":hash})]);
        assert_eq!(crate::native_media::turn_artifact_hashes(&db, "chat", "old").unwrap(), json!({(path):hash}));

        let newer = "b".repeat(64);
        db.execute("UPDATE ui_uploads SET sha256=? WHERE chat_id='chat' AND path=?", params![newer, path]).unwrap();
        db.execute(
            "INSERT INTO ui_turn_artifacts VALUES ('chat','new',?,?)",
            params![path, newer],
        )
        .unwrap();
        assert_eq!(
            result_files(&db, "chat", "old").unwrap(),
            [json!({"path":path,"sha256":null})]
        );
        assert_eq!(
            result_files(&db, "chat", "new").unwrap(),
            [json!({"path":path,"sha256":newer})]
        );
        assert_eq!(crate::native_media::turn_artifact_hashes(&db, "chat", "old").unwrap(), json!({(path):hash}));
    }
}
