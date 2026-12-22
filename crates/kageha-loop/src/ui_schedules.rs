//! One scheduler per authenticated backend. Personal is a delivery adapter.
use crate::{
    gmail_send::{self, ScheduledAddress},
    schedule_timing::{Cadence, Timing},
    ui_store::{db_error, ApiResult},
    webui::{self, Database},
};
use kageha_core::agents::model_roles::{self, RoleChains};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use crate::http::{Method, Request};

const RETRY_WINDOW: i64 = 30 * 60;
const POLL_INTERVAL: i64 = 15;
const TIMEZONE_SETTING: &str = "schedule-timezone";

fn timezone_preference(db: &Connection) -> ApiResult<Value> {
    if let Some(saved) = crate::ui_store::get(db, "setting", TIMEZONE_SETTING).map_err(db_error)? {
        return Ok(json!({"timezone":saved["timezone"],"source":"saved"}));
    }
    let prior = crate::ui_channel_handoff::query_rows(&db,
        "SELECT DISTINCT json_extract(definition,'$.timing.timezone') FROM ui_schedules
         WHERE active=1 AND json_extract(definition,'$.timing.cadence')!='once'
           AND (json_extract(binding,'$.owner')=1 OR json_type(binding,'$.gmail_reply')='object')
         LIMIT 2",
        [], |row| row.get::<_, String>(0))?;
    if let [name] = prior.as_slice() {
        if crate::schedule_timing::timezone(name).is_ok() {
            return Ok(json!({"timezone":name,"source":"existing_jobs"}));
        }
    }
    // A cloud server often runs on UTC. Promote a local named zone only when it
    // carries more information than an unconfigured UTC clock.
    let system = jiff::tz::TimeZone::try_system().ok();
    let name = system.as_ref().and_then(jiff::tz::TimeZone::iana_name)
        .filter(|name| name.contains('/') && !name.starts_with("Etc/"))
        .filter(|name| crate::schedule_timing::timezone(name).is_ok());
    Ok(json!({"timezone":name,"source":name.map(|_| "system")}))
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    #[default]
    Chat,
    Imessage,
    Whatsapp,
    Telegram,
    Sms,
    Email,
}

impl Delivery {
    fn channel(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Imessage => "imessage",
            Self::Whatsapp => "whatsapp",
            Self::Telegram => "telegram",
            Self::Sms => "sms",
            Self::Email => "email",
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ScheduleKind {
    #[default]
    Task,
    Reminder,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Job {
    name: String,
    #[serde(default)]
    instruction: String,
    #[serde(default)]
    kind: ScheduleKind,
    timing: Timing,
    #[serde(default)]
    delivery: Delivery,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    inline_report: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    media_followup: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_attachments: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    exact_attachments: bool,
    #[serde(default)]
    knowledge_bases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture: Option<Value>,
    email: Option<ScheduledAddress>,
    team_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    priority: Option<String>,
}

struct Schedule {
    id: String,
    revision: i64,
    active: bool,
    next: Option<i64>,
    definition: String,
    binding: Option<String>,
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_schedules(
           id TEXT PRIMARY KEY, revision INTEGER NOT NULL, active INTEGER NOT NULL,
           next INTEGER, definition TEXT NOT NULL, binding TEXT);
         CREATE INDEX IF NOT EXISTS ui_schedules_due ON ui_schedules(active,next);
         CREATE TABLE IF NOT EXISTS ui_schedule_runs(
           schedule_id TEXT NOT NULL, due INTEGER NOT NULL, due_local TEXT NOT NULL, session TEXT NOT NULL UNIQUE,
           request TEXT NOT NULL, turn TEXT NOT NULL UNIQUE, name TEXT NOT NULL, binding TEXT,
           missed INTEGER NOT NULL DEFAULT 0, reason TEXT, delivery TEXT NOT NULL,
           poll_after INTEGER NOT NULL DEFAULT 0, prepare_after INTEGER NOT NULL DEFAULT 0,
           channel TEXT NOT NULL DEFAULT 'imessage', continued_request TEXT,
           priority TEXT NOT NULL DEFAULT 'normal',
           PRIMARY KEY(schedule_id,due));
         CREATE INDEX IF NOT EXISTS ui_schedule_delivery ON ui_schedule_runs(delivery,poll_after);
         CREATE INDEX IF NOT EXISTS ui_schedule_relay ON ui_schedule_runs(poll_after,due)
           WHERE binding IS NOT NULL AND delivery NOT IN ('sent','delivered','failed','silent');
         CREATE INDEX IF NOT EXISTS ui_schedule_runs_due_sched ON ui_schedule_runs(due,schedule_id);
         CREATE TABLE IF NOT EXISTS ui_schedule_receipts(
           id TEXT PRIMARY KEY, arguments TEXT NOT NULL, result TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS ui_notifications(
           id TEXT PRIMARY KEY, schedule_id TEXT, kind TEXT NOT NULL, title TEXT NOT NULL,
           body TEXT NOT NULL, origin_session_id TEXT NOT NULL, session_id TEXT,
           status TEXT NOT NULL, priority TEXT NOT NULL DEFAULT 'normal',
           created_at INTEGER NOT NULL, read_at INTEGER);
         CREATE INDEX IF NOT EXISTS ui_notifications_unread ON ui_notifications(read_at,created_at DESC);
         CREATE TABLE IF NOT EXISTS ui_responsibilities(
           id TEXT PRIMARY KEY,
           origin_session_id TEXT NOT NULL,
           title TEXT NOT NULL,
           state TEXT NOT NULL DEFAULT 'open',
           revision INTEGER NOT NULL DEFAULT 1,
           wakeup_at INTEGER,
           wakeup_reason TEXT,
           next_schedule_id TEXT,
           monitoring_source TEXT,
           last_event_at INTEGER,
           last_silent_check_at INTEGER,
           checkpoint_json TEXT NOT NULL DEFAULT '{}',
           updated_at INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS ui_responsibilities_wakeup ON ui_responsibilities(state, wakeup_at);
         CREATE TABLE IF NOT EXISTS ui_monitor_cursors(
           source_kind TEXT NOT NULL,
           account_id TEXT NOT NULL,
           enabled INTEGER NOT NULL DEFAULT 0,
           cadence_secs INTEGER NOT NULL DEFAULT 300,
           cursor TEXT,
           revision INTEGER NOT NULL DEFAULT 1,
           revoked_at INTEGER,
           updated_at INTEGER NOT NULL,
           PRIMARY KEY(source_kind, account_id));
         CREATE TABLE IF NOT EXISTS ui_responsibility_events(
           responsibility_id TEXT NOT NULL,
           source_kind TEXT NOT NULL,
           account_id TEXT NOT NULL,
           event_id TEXT NOT NULL,
           seen_at INTEGER NOT NULL,
           PRIMARY KEY(responsibility_id, source_kind, account_id, event_id));",
    )?;
    for (table, col, ddl) in [
        ("ui_schedule_runs", "channel", "TEXT NOT NULL DEFAULT 'imessage'"),
        ("ui_schedule_runs", "continued_request", "TEXT"),
        ("ui_schedule_runs", "priority", "TEXT NOT NULL DEFAULT 'normal'"),
        ("ui_notifications", "snoozed_schedule_id", "TEXT"),
        ("ui_responsibilities", "checkpoint_json", "TEXT NOT NULL DEFAULT '{}'"),
        ("ui_monitor_cursors", "last_checked_at", "INTEGER"),
        ("ui_monitor_cursors", "next_check_at", "INTEGER"),
        ("ui_monitor_cursors", "last_error", "TEXT"),
        ("ui_monitor_cursors", "last_result", "TEXT"),
    ] {
        crate::ui_channel_handoff::ensure_column(db, table, col, ddl)?;
    }
    Ok(())
}

/// The owner resumed the exact failed task in its original workspace. Keep
/// the original occurrence and outbox identity, and use the new result only
/// when the original authorization is current and no delivery was queued.
pub(crate) fn continue_email_result(
    db: &Connection,
    session: &str,
    previous_request: &str,
    next_request: &str,
) -> ApiResult<()> {
    if !session.starts_with("scheduled-") {
        return Ok(());
    }
    let row: Option<(String, String)> = db.query_row(
        "SELECT turn,binding FROM ui_schedule_runs
         WHERE session=? AND COALESCE(continued_request,request)=?
         AND channel='email' AND binding IS NOT NULL AND missed=0
         AND delivery IN ('pending','failed')",
        params![session,previous_request],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(db_error)?;
    let Some((turn, binding)) = row else { return Ok(()) };
    let available = crate::ui_email::scheduled_result_can_continue(db, &turn, &binding)
        .unwrap_or_else(|| gmail_send::scheduled_result_can_continue(db, &turn, &binding));
    if available? {
        // A resumed occurrence can finish with the report files it already wrote.
        // Carry only required references whose pinned bytes still match the upload.
        db.execute(
            "INSERT OR IGNORE INTO ui_turn_artifacts(chat_id,turn_id,path,sha256)
             SELECT a.chat_id,?1,a.path,a.sha256 FROM json_each(?2,'$.required_attachments') required
             JOIN ui_turn_artifacts a ON a.chat_id=?3 AND a.turn_id=?4
                AND a.path='workspace/outputs/' || required.value
             JOIN ui_uploads u ON u.chat_id=a.chat_id AND u.path=a.path
                AND u.filename=required.value AND u.sha256=a.sha256
             WHERE required.type='text'",
            params![webui::turn_id(session, next_request), binding, session,
                webui::turn_id(session, previous_request)],
        ).map_err(db_error)?;
        db.execute(
            "UPDATE ui_schedule_runs SET continued_request=?,delivery='pending',reason=NULL,poll_after=?
             WHERE session=? AND turn=?",
            params![next_request,timestamp(),session,turn],
        ).map_err(db_error)?;
    }
    Ok(())
}

/// Link recovered continuations on reflex occurrences so notifications, inbox, and concurrency fencing track them.
pub(crate) fn continue_reflex_result(db: &Connection, session: &str, previous_request: &str, next_request: &str) -> ApiResult<()> {
    if !session.starts_with("scheduled-") { return Ok(()); }
    let turn: Option<String> = db.query_row(
        "UPDATE ui_schedule_runs SET continued_request=?3, reason=NULL, poll_after=?4,
                delivery=CASE WHEN channel='chat' THEN 'chat' ELSE 'pending' END
         WHERE session=?1 AND COALESCE(continued_request,request)=?2 AND schedule_id LIKE 'reflex-%' AND missed=0
         RETURNING turn",
        params![session, previous_request, next_request, timestamp()], |r| r.get(0),
    ).optional().map_err(db_error)?;
    let Some(turn) = turn else { return Ok(()); };
    let _ = db.execute("DELETE FROM ui_notifications WHERE id=?1 AND status='failed'", [&turn]);
    let _ = db.execute("UPDATE ui_reflex_state SET active_turn_id=?1 WHERE last_session_id=?2", params![turn, session]);
    Ok(())
}

/// Resolved while holding the same database lock used by the mail outbox.
/// The return value is content provenance. It does not identify the send.
pub(crate) fn email_result_source(
    db: &Connection,
    occurrence_turn: &str,
    session: &str,
    original_request: &str,
) -> ApiResult<(String, String)> {
    let continued: Option<String> = db.query_row(
        "SELECT continued_request FROM ui_schedule_runs
         WHERE turn=? AND session=? AND request=? AND channel='email'",
        params![occurrence_turn,session,original_request],
        |row| row.get(0),
    ).optional().map_err(db_error)?.flatten();
    Ok(match continued {
        Some(request) => (webui::turn_id(session, &request), request),
        None => (occurrence_turn.to_owned(), original_request.to_owned()),
    })
}

pub(crate) fn email_delivery_status(db: &Connection, session: &str, turn: &str) -> rusqlite::Result<Option<Value>> {
    let row = db.query_row(
        "SELECT turn,continued_request,delivery,reason FROM ui_schedule_runs WHERE session=? AND channel='email'",
        [session],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?)),
    ).optional()?;
    Ok(row.filter(|(occurrence, continued, _, _)| occurrence == turn
        || continued.as_ref().is_some_and(|request| webui::turn_id(session, request) == turn))
        .map(|(_, _, state, reason)| json!({"state":state,"reason":reason})))
}

pub(crate) fn timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn invalid(message: impl Into<String>) -> (u16, String) {
    (400, message.into())
}

fn schedule_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Schedule> {
    Ok(Schedule {
        id: row.get(0)?,
        revision: row.get(1)?,
        active: row.get(2)?,
        next: row.get(3)?,
        definition: row.get(4)?,
        binding: row.get(5)?,
    })
}

fn schedule(db: &Connection, id: &str) -> ApiResult<Schedule> {
    db.query_row(
        "SELECT id,revision,active,next,definition,binding FROM ui_schedules WHERE id=?",
        [id],
        schedule_row,
    )
    .optional()
    .map_err(db_error)?
    .ok_or((404, "Scheduled job not found".into()))
}

fn definition(current: &Schedule) -> ApiResult<Job> {
    serde_json::from_str(&current.definition).map_err(db_error)
}

fn describe(db: &Connection, current: &Schedule, job: &Job) -> Value {
    let mut entry = json!({
        "id":current.id, "revision":current.revision, "active":current.active,
        "kind":job.kind,
        "next_run":current.next.and_then(|at|job.timing.local_time(at)),
        "name":job.name, "instruction":job.instruction, "timing":job.timing,
        "delivery":job.delivery, "knowledge_bases":job.knowledge_bases, "capture":job.capture,
        "email":job.email, "inline_report":job.inline_report, "media_followup":job.media_followup,
        "required_attachments":job.required_attachments, "exact_attachments":job.exact_attachments, "team_id":job.team_id,
        "model":job.model,
        "origin_session_id":job.origin_session_id,
        "priority":job.priority,
        "email_destination":current.binding.as_deref().filter(|_| job.delivery == Delivery::Email)
            .and_then(|binding| crate::ui_email::scheduled_destination(binding).or_else(|| gmail_send::scheduled_destination(binding))),
    });
    if job.delivery == Delivery::Email {
        if let Some(warning) = current
            .binding
            .as_deref()
            .and_then(|binding| crate::ui_email::scheduled_binding_warning(db, binding))
        {
            entry["delivery_warning"] = json!(warning);
        }
    }
    entry
}

fn last_run_summary(db: &Connection, id: &str) -> ApiResult<Option<Value>> {
    let mut stmt = db.prepare_cached(
        "SELECT r.due_local,r.session,r.missed,r.reason,r.delivery,n.status
         FROM ui_schedule_runs r LEFT JOIN native_chat_turns n
         ON n.chat_id=r.session AND n.request_id=COALESCE(r.continued_request,r.request)
         WHERE r.schedule_id=? ORDER BY r.due DESC LIMIT 1",
    ).map_err(db_error)?;
    let row = stmt.query_row(
        [id],
        |r| {
            let missed = r.get::<_, bool>(2)?;
            let session = r.get::<_, String>(1)?;
            let state = r.get::<_, Option<String>>(5)?;
            let delivery = r.get::<_, String>(4)?;
            let has_session = !missed && state.is_some();
            Ok(json!({
                "scheduled_for": r.get::<_, String>(0)?,
                "session_id": has_session.then_some(session),
                "state": if missed { "missed" } else { state.as_deref().unwrap_or(if delivery == "delivered" || delivery == "sent" { "completed" } else { "waiting" }) },
                "delivery_state": delivery,
                "reason": r.get::<_, Option<String>>(3)?,
            }))
        },
    ).optional().map_err(db_error)?;
    Ok(row)
}

fn list(db: &Connection) -> ApiResult<Value> {
    let mut query = db
        .prepare(
            "SELECT id,revision,active,next,definition,binding FROM ui_schedules
         ORDER BY active DESC,next,id LIMIT 200",
        )
        .map_err(db_error)?;
    let rows = query.query_map([], schedule_row).map_err(db_error)?;
    let mut jobs = Vec::new();
    for row in rows {
        let row = row.map_err(db_error)?;
        let mut entry = describe(db, &row, &definition(&row)?);
        if let Some(last) = last_run_summary(db, &row.id)? {
            entry["last_run"] = last;
        }
        jobs.push(entry);
    }
    let tz = timezone_preference(db)?;
    let total: i64 = db.query_row("SELECT COUNT(*) FROM ui_schedules", [], |row| row.get(0)).map_err(db_error)?;
    Ok(json!({"has_more": total > jobs.len() as i64, "total": total, "jobs": jobs, "timezone_preference": tz}))
}

fn list_with_channels(db: &Database) -> ApiResult<Value> {
    let mut value = list(&*db.lock().map_err(db_error)?)?;
    let email_ready = {
        let c = db.lock().map_err(db_error)?;
        crate::ui_email::scheduled_binding(&c, None, None, None).ok().flatten().is_some()
            || gmail_send::scheduled_binding(&c, None).is_ok()
    };
    let telegram_ready = crate::native_channels::telegram_delivery_ready(db);
    let whatsapp_ready = crate::ui_tools::personal_gateway().is_some();
    value["channels"] = json!({
        "chat": true,
        "email": email_ready,
        "telegram": telegram_ready,
        "whatsapp": whatsapp_ready,
    });
    Ok(value)
}

fn status(db: &Connection, id: &str) -> ApiResult<Value> {
    let current = schedule(db, id)?;
    let job = definition(&current)?;
    let runs = crate::ui_channel_handoff::query_rows(&db,
        "SELECT r.due_local,r.session,r.turn,r.missed,r.reason,r.delivery,n.status,
                    r.channel,r.continued_request
         FROM ui_schedule_runs r LEFT JOIN native_chat_turns n
         ON n.chat_id=r.session AND n.request_id=COALESCE(r.continued_request,r.request)
         WHERE r.schedule_id=? ORDER BY r.due DESC LIMIT 20",
        [id], |r| {
            let missed = r.get::<_, bool>(3)?;
            let session = r.get::<_, String>(1)?;
            let state = r.get::<_, Option<String>>(6)?;
            let waiting = state.as_deref() == Some("running") &&
                crate::ui_approvals::pending(db, &session)?.is_some();
            let delivery = r.get::<_, String>(5)?;
            let review = (delivery == "pending_review" && r.get::<_, String>(7)? == "email")
                .then(|| r.get::<_, String>(2).map(|turn| gmail_send::scheduled_id(&turn)))
                .transpose()?;
            let turn = r.get::<_, String>(2)?;
            let result_turn = r.get::<_, Option<String>>(8)?
                .map(|request| webui::turn_id(&session, &request))
                .unwrap_or_else(|| turn.clone());
            Ok(json!({
                "scheduled_for":r.get::<_,String>(0)?,
                "session_id":(!missed && state.is_some()).then_some(&session),
                "turn_id":(!missed && state.is_some()).then_some(&result_turn),
                "state":if missed {"missed"} else if waiting {"waiting_for_owner"} else { state.as_deref().unwrap_or("waiting") },
                "device":Value::Null,
                "captured_at":Value::Null,
                "reason":r.get::<_,Option<String>>(4)?,
                "delivery_state":delivery,
                "email_review_id":review,
            }))
        })?;
    Ok(json!({"job":describe(db,&current,&job),"runs":runs}))
}

fn personal(data: &Value) -> ApiResult<Value> {
    personal_request("/internal/scheduled-job", data)
}

pub(crate) fn personal_request(path: &str, data: &Value) -> ApiResult<Value> {
    let (endpoint, token) = crate::ui_tools::personal_gateway().ok_or((
        409,
        "Connect Kageha Personal to use iMessage delivery".into(),
    ))?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(db_error)?;
    let response = client
        .post(format!("{endpoint}{path}"))
        .bearer_auth(token)
        .json(data)
        .send()
        .map_err(|_| (503, "The Personal gateway is unavailable".into()))?;
    let status = response.status();
    let mut body = Vec::new();
    let limit = if path == "/internal/scheduled-job" && data["op"] == "receipts" { 32768 } else { 16384 };
    response
        .take(limit + 1)
        .read_to_end(&mut body)
        .map_err(db_error)?;
    if body.len() as u64 > limit {
        return Err((502, "Invalid Personal gateway receipt".into()));
    }
    let result: Value = serde_json::from_slice(&body).map_err(db_error)?;
    if !status.is_success() {
        return Err((
            status.as_u16(),
            result["error"]
                .as_str()
                .unwrap_or("iMessage delivery is unavailable")
                .into(),
        ));
    }
    Ok(result)
}

fn valid_binding(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn personal_binding(delivery: Delivery) -> ApiResult<String> {
    personal(&json!({"op":"binding","channel":delivery.channel(),"capture":false}))?["binding"]
        .as_str()
        .filter(|v| valid_binding(v))
        .map(str::to_owned)
        .ok_or((502, "Invalid iMessage binding receipt".into()))
}

fn scheduled_agent(db: &Database, job: &Job) -> ApiResult<(Value, Option<Value>)> {
    let team = crate::ui_team_dispatch::resolve(db, &json!({"team_id":job.team_id}), "")?;
    let persona = match &team {
        Some(team) => team["agents"][0]
            .as_str()
            .and_then(|id| team["profiles"].get(id))
            .cloned()
            .ok_or((409, "The scheduled team coordinator is unavailable".into()))?,
        None => crate::ui_agents::agent(db, "main")?,
    };
    if let Some(team) = &team {
        crate::ui_team_dispatch::check_dispatch_permission(team, &persona)
            .map_err(|error| (403, error.to_string()))?;
    }
    Ok((persona, team))
}

fn one_off_timing(due: i64, timezone: &str) -> ApiResult<Value> {
    let zone = crate::schedule_timing::timezone(timezone).map_err(invalid)?;
    let offset = zone.to_offset(jiff::Timestamp::from_second(due).map_err(|_| invalid("Invalid due time"))?);
    let local = chrono::DateTime::from_timestamp(due, 0)
        .and_then(|dt| Some(dt.with_timezone(&chrono::FixedOffset::east_opt(offset.seconds())?)))
        .ok_or_else(|| invalid("Invalid due time"))?;
    serde_json::to_value(Timing {
        cadence: Cadence::Once,
        timezone: zone.iana_name().unwrap_or(timezone).to_owned(),
        time: local.format("%H:%M").to_string(),
        start_date: Some(local.date_naive()),
    }).map_err(db_error)
}

/// A transient adapter failure stays pending only within the original retry window.
fn delivery_result<T>(result: ApiResult<T>, now: i64, due: i64,
    success: impl FnOnce(T) -> &'static str) -> (&'static str, Option<String>)
{
    match result {
        Ok(value) => (success(value), None),
        Err((code, error)) if code >= 500 && now.saturating_sub(due) <= RETRY_WINDOW => ("pending", Some(error)),
        Err((_, error)) => ("failed", Some(error)),
    }
}

pub(crate) fn execute(
    db: &Database,
    workspace: &Path,
    arguments: &Value,
    key: Option<&str>,
    origin: Option<(&str, &str)>,
) -> ApiResult<Value> {
    let op = arguments["op"].as_str().unwrap_or("");
    let id = arguments["id"]
        .as_str()
        .filter(|id| crate::server::identifier(id));
    if op == "preferences" {
        let c = db.lock().map_err(db_error)?;
        if let Some(value) = arguments.get("timezone") {
            let name = value.as_str().ok_or_else(|| invalid("Supply an IANA time zone"))?;
            let zone = crate::schedule_timing::timezone(name).map_err(invalid)?;
            let canonical = zone.iana_name().unwrap_or(name);
            crate::ui_store::put(&c, "setting", TIMEZONE_SETTING, json!({"timezone":canonical}))
                .map_err(db_error)?;
        }
        return timezone_preference(&c);
    }
    if op == "devices" {
        return Ok(json!({"devices": []}));
    }
    if op == "teams" {
        return crate::ui_team_dispatch::list(db);
    }
    if op == "models" {
        let models: Vec<_> = crate::ui_settings::models(db)?
            .into_iter()
            .filter(|row| row["ready"] == true)
            .map(|row| json!({
                "id":row["id"], "provider":row["provider"], "model":row["model"],
                "display_name":row["display_name"].as_str().or_else(|| row["label"].as_str()),
                "connection_label":row["connection_label"], "connection_id":row["connection_id"],
            }))
            .collect();
        return Ok(json!({"models":models}));
    }
    if op == "list" {
        return list_with_channels(db);
    }
    if op == "status" {
        return status(
            &*db.lock().map_err(db_error)?,
            id.ok_or_else(|| invalid("Supply the scheduled job ID"))?,
        );
    }
    if op == "delete" {
        let target = id.ok_or_else(|| invalid("Supply the scheduled job ID"))?;
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        let current = schedule(&tx, target)?;
        if let Some(expected) = arguments["expected_revision"].as_i64() {
            if expected != current.revision {
                return Err((409, "The schedule changed. Refresh and try again.".into()));
            }
        }
        tx.execute("DELETE FROM ui_schedules WHERE id=?", [target]).map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        return Ok(json!({"deleted": target}));
    }
    if op == "run_existing" {
        let target = id.ok_or_else(|| invalid("Supply the scheduled job ID"))?;
        let current = schedule(&*db.lock().map_err(db_error)?, target)?;
        let job = definition(&current)?;
        let now = timestamp();
        if let Some(turn) = run_one_off(db, workspace, &current, &job, now)? {
            crate::runtime_host::get(db)?.submit(&turn)?;
        }
        return status(&*db.lock().map_err(db_error)?, target);
    }
    if !matches!(op, "create" | "run_now" | "update" | "cancel" | "pause" | "resume") {
        return Err(invalid(
            "Use create, run_now, run_existing, list, status, update, pause, resume, cancel, delete, devices, teams, models, or preferences",
        ));
    }

    let arguments_json = arguments.to_string();
    let old = {
        let db = db.lock().map_err(db_error)?;
        if let Some(saved) = receipt(&db, key, &arguments_json)? {
            return Ok(saved);
        }
        if matches!(op, "create" | "run_now") {
            None
        } else {
            let current = schedule(
                &db,
                id.ok_or_else(|| invalid("Supply the scheduled job ID"))?,
            )?;
            let rev_mismatch = arguments["expected_revision"].as_i64() != Some(current.revision);
            let inactive_blocked = match op {
                "resume" => current.active,
                _ => !current.active,
            };
            if rev_mismatch || inactive_blocked {
                return Err((
                    409,
                    "The schedule changed or ended. Read the current job and revision.".into(),
                ));
            }
            Some(current)
        }
    };
    let now = timestamp();
    let mut draft = if let Some(current) = &old {
        serde_json::to_value(definition(current)?).map_err(db_error)?
    } else {
        json!({})
    };
    let mut exact_due: Option<i64> = None;
    if !matches!(op, "cancel" | "pause" | "resume") {
        let changes = arguments["job"]
            .as_object()
            .ok_or_else(|| invalid("Supply the job settings"))?;
        let fields = draft.as_object_mut().unwrap();
        for (name, value) in changes {
            if name == "delay_minutes" {
                continue;
            }
            if matches!(name.as_str(), "timing" | "email") {
                if let (Some(current), Some(changes)) = (
                    fields.get_mut(name).and_then(Value::as_object_mut),
                    value.as_object(),
                ) {
                    current.extend(changes.clone());
                    continue;
                }
            }
            fields.insert(name.clone(), value.clone());
        }
        if let Some(delay_minutes) = changes
            .get("delay_minutes")
            .or_else(|| arguments.get("delay_minutes"))
            .and_then(Value::as_i64)
        {
            if !(1..=525_600).contains(&delay_minutes) {
                return Err(invalid("delay_minutes must be between 1 and 525600"));
            }
            let due = now.saturating_add(delay_minutes.saturating_mul(60));
            let tz_name = draft["timing"]["timezone"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| {
                    let c = db.lock().ok()?;
                    timezone_preference(&c).ok()?.get("timezone")?.as_str().map(str::to_owned)
                })
                .unwrap_or_else(|| "UTC".to_owned());
            draft["timing"] = one_off_timing(due, &tz_name)?;
            exact_due = Some(due);
        }
        if draft.get("origin_session_id").is_none() {
            if let Some((chat, _)) = origin {
                draft["origin_session_id"] = json!(chat);
            }
        }
    }
    if op == "run_now" {
        if draft.get("timing").is_some() {
            return Err(invalid("Omit timing when starting a one-off job now"));
        }
        // Preserve the error exposed by the immediate-run path.
        chrono::DateTime::from_timestamp(now, 0).ok_or_else(|| invalid("Invalid current time"))?;
        draft["timing"] = one_off_timing(now, "UTC")?;
    }
    if op == "create" {
        if let Some(timing) = draft.get_mut("timing").and_then(Value::as_object_mut) {
            if !timing.contains_key("timezone") {
                let c = db.lock().map_err(db_error)?;
                let preference = timezone_preference(&c)?;
                let name = preference["timezone"].as_str().unwrap_or("UTC");
                timing.insert("timezone".into(), json!(name));
            }
        }
    }
    let mut job: Job = serde_json::from_value(draft).map_err(|error| invalid(error.to_string()))?;
    job.name = job.name.trim().to_owned();
    job.instruction = job.instruction.trim().to_owned();
    if job.kind == ScheduleKind::Reminder && job.instruction.is_empty() {
        job.instruction = job.name.clone();
    }
    job.capture = None;
    if job.name.is_empty()
        || job.name.len() > 120
        || job.name.chars().any(char::is_control)
        || job.instruction.is_empty()
        || job.instruction.len() > 8192
        || job.knowledge_bases.len() > 16
    {
        return Err(invalid(
            "Use a short name, an instruction of up to 8 KB, and up to 16 selected sources",
        ));
    }
    if !matches!(op, "cancel" | "pause" | "resume") {
        if let Some(model) = &job.model {
            if model_roles::chain(&json!(model))
                .map_err(|error| invalid(error.to_string()))?
                .is_empty()
            {
                return Err(invalid("Choose a model ID or clear it to use the coordinator default"));
            }
            if arguments["job"].get("model").is_some() {
                crate::ui_settings::configured(db, model, "default")?;
            }
        }
        if job.required_attachments.is_empty() {
            job.exact_attachments = false;
        } else {
            if job.delivery != Delivery::Email || job.media_followup {
                return Err(invalid("Required attachments are for scheduled email reports without additional media"));
            }
            gmail_send::validate_required_attachments(&job.required_attachments).map_err(invalid)?;
        }
        if job.delivery != Delivery::Email && job.email.is_some() {
            if arguments["job"].get("email").is_some() {
                return Err(invalid(
                    "Choose email delivery to set an email recipient or account",
                ));
            }
            job.email = None;
        }
        if job.team_id.is_some() || !job.knowledge_bases.is_empty() {
            let (persona, _) = scheduled_agent(db, &job)?;
            let connection = db.lock().map_err(db_error)?;
            crate::ui_knowledge::resolve_scheduled(
                &connection,
                workspace,
                &persona,
                &job.knowledge_bases,
            )
            .map_err(|error| invalid(error.to_string()))?;
        }
    }
    let timing_changed = op == "create" || op == "resume" || arguments["job"].get("timing").is_some() || exact_due.is_some();
    let next = if matches!(op, "cancel" | "pause") {
        None
    } else if let Some(due) = exact_due {
        Some(due)
    } else if op == "run_now" {
        Some(now)
    } else if !timing_changed {
        old.as_ref().and_then(|current| current.next)
    } else {
        Some(
            job.timing
                .next_after(now)
                .map_err(invalid)?
                .ok_or_else(|| invalid("Choose a scheduled time in the future"))?,
        )
    };
    let binding = if job.delivery == Delivery::Chat || matches!(op, "cancel" | "pause") {
        None
    } else if op == "resume" {
        old.as_ref().and_then(|current| current.binding.clone())
    } else {
        let available = match job.delivery {
            Delivery::Email => {
                let c = db.lock().map_err(db_error)?;
                let preserve = arguments["job"].get("email").is_none()
                    && arguments["job"].get("delivery").is_none();
                let existing = old
                    .as_ref()
                    .filter(|_| preserve)
                    .and_then(|job| job.binding.as_deref());
                let new_origin = origin.filter(|_| old.is_none() || !preserve);
                match crate::ui_email::scheduled_binding(&c, job.email.as_ref(), new_origin, existing)?
                {
                    Some(binding) => binding,
                    None => gmail_send::scheduled_binding(&c, job.email.as_ref())?,
                }
            }
            Delivery::Telegram => crate::native_channels::scheduled_telegram_binding(db)?,
            Delivery::Whatsapp | Delivery::Imessage | Delivery::Sms => {
                personal_binding(job.delivery)?
            }
            Delivery::Chat => unreachable!(),
        };
        if let Some(previous) = old.as_ref().and_then(|job| job.binding.as_ref()) {
            if available != *previous
                && arguments["job"].get("delivery").is_none()
                && !(job.delivery == Delivery::Email && arguments["job"].get("email").is_some())
            {
                return Err((409, "The paired delivery account changed. Select the delivery channel again to use the current account.".into()));
            }
        }
        Some(available)
    };
    let schedule_id = old
        .as_ref()
        .map(|value| value.id.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let mut db = db.lock().map_err(db_error)?;
    let tx = db.transaction().map_err(db_error)?;
    if let Some(saved) = receipt(&tx, key, &arguments_json)? {
        return Ok(saved);
    }
    let definition = serde_json::to_string(&job).map_err(db_error)?;
    if let Some(old) = old {
        let changed = tx
            .execute(
                "UPDATE ui_schedules SET revision=revision+1,active=?,next=?,definition=?,binding=?
             WHERE id=? AND revision=?",
                params![
                    !matches!(op, "cancel" | "pause"),
                    next,
                    definition,
                    binding,
                    schedule_id,
                    old.revision
                ],
            )
            .map_err(db_error)?;
        if changed != 1 {
            return Err((
                409,
                "The schedule changed or ended. Read the current job and revision.".into(),
            ));
        }
        // A run already admitted under the previous revision has its own identity.
        // Remove only attempts that have not admitted a runtime turn.
        tx.execute(
            "DELETE FROM ui_schedule_runs WHERE schedule_id=? AND missed=0 AND NOT EXISTS(
              SELECT 1 FROM native_chat_turns WHERE chat_id=ui_schedule_runs.session AND request_id=ui_schedule_runs.request)",
            [&schedule_id],
        ).map_err(db_error)?;
    } else {
        tx.execute(
            "INSERT INTO ui_schedules VALUES (?,1,1,?,?,?)",
            params![schedule_id, next, definition, binding],
        )
        .map_err(db_error)?;
    }
    let result = json!({"job":describe(&tx, &schedule(&tx, &schedule_id)?, &job)});
    if let Some(key) = key {
        tx.execute(
            "INSERT INTO ui_schedule_receipts VALUES (?,?,?)",
            params![key, arguments_json, result.to_string()],
        )
        .map_err(db_error)?;
    }
    tx.commit().map_err(db_error)?;
    Ok(result)
}

fn receipt(db: &Connection, key: Option<&str>, arguments: &str) -> ApiResult<Option<Value>> {
    let Some(key) = key else { return Ok(None) };
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT arguments,result FROM ui_schedule_receipts WHERE id=?",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    match row {
        Some((saved, result)) if saved == arguments => {
            serde_json::from_str(&result).map(Some).map_err(db_error)
        }
        Some(_) => Err((
            409,
            "This request ID already changed a different schedule".into(),
        )),
        None => Ok(None),
    }
}

pub(crate) fn handle(mut request: Request, db: &Database, workspace: &Path) -> io::Result<()> {
    let result = match request.method() {
        Method::Get => list_with_channels(db),
        Method::Post => webui::body(&mut request)
            .map_err(|_| invalid("Invalid JSON request"))
            .and_then(|arguments| {
                let key = arguments["client_request_id"]
                    .as_str()
                    .filter(|key| crate::server::identifier(key))
                    .map(|key| format!("api:{key}"));
                execute(db, workspace, &arguments, key.as_deref(), None)
            }),
        _ => Err((405, "Use GET or POST".into())),
    };
    crate::ui_channel_handoff::respond(request, result)
}

pub(crate) fn unread_notifications(c: &Connection) -> ApiResult<Vec<Value>> {
    let rows = crate::ui_channel_handoff::query_rows(&c,
        "SELECT n.id,n.schedule_id,n.kind,n.title,n.body,n.origin_session_id,n.session_id,n.status,n.priority,n.created_at,r.due,r.due_local
             FROM ui_notifications n
             LEFT JOIN ui_schedule_runs r ON r.turn = n.id
             WHERE n.read_at IS NULL ORDER BY n.created_at DESC LIMIT 50",
        [], |r| {
            let priority: String = r.get(8)?;
            let due_at: Option<i64> = r.get(10)?;
            let due_local: Option<String> = r.get(11)?;
            let mut item = json!({
                "id": r.get::<_, String>(0)?,
                "schedule_id": r.get::<_, Option<String>>(1)?,
                "kind": r.get::<_, String>(2)?,
                "title": r.get::<_, String>(3)?,
                "body": r.get::<_, String>(4)?,
                "origin_session_id": r.get::<_, String>(5)?,
                "session_id": r.get::<_, Option<String>>(6)?,
                "status": r.get::<_, String>(7)?,
                "triage": {"priority": priority},
                "created_at": r.get::<_, i64>(9)?,
            });
            if let Some(due) = due_at {
                item["due_at"] = json!(due);
            }
            if let Some(local) = due_local {
                item["due_local"] = json!(local);
            }
            Ok(item)
        })?;
    Ok(rows)
}

pub(crate) fn handle_notifications(mut request: Request, db: &Database, path: &str) -> io::Result<()> {
    let result = match (request.method(), path) {
        (Method::Get, "/api/notifications") => {
            let c = db.lock().map_err(db_error);
            c.and_then(|c| Ok(json!({"notifications": unread_notifications(&c)?, "available": true})))
        }
        (Method::Post, "/api/notifications/validate") => (|| {
            let body = webui::body(&mut request).map_err(|_| invalid("Invalid JSON"))?;
            let items = body["items"].as_array().ok_or_else(|| invalid("items array is required"))?;
            let c = db.lock().map_err(db_error)?;
            let now = timestamp();
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(id) = item["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if item["expires_at"].as_i64().is_some_and(|exp| exp > 0 && exp <= now) {
                    out.push(json!({"id": id, "disposition": "expired"}));
                    continue;
                }
                if let Some(rid) = item["responsibility_id"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let row = c.query_row(
                        "SELECT state, revision, origin_session_id FROM ui_responsibilities WHERE id=?",
                        [rid],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
                    ).optional().map_err(db_error)?;
                    let Some((state, cur_rev, origin_sid)) = row else {
                        out.push(json!({"id": id, "disposition": "superseded"}));
                        continue;
                    };
                    if state != "open" {
                        out.push(json!({"id": id, "disposition": "superseded", "current_revision": cur_rev}));
                        continue;
                    }
                    let req_rev = item["revision"].as_i64().or_else(|| item["responsibility_revision"].as_i64());
                    if req_rev.is_some_and(|r| r != cur_rev) {
                        let created: Option<i64> = c.query_row("SELECT created_at FROM ui_notifications WHERE id=?", [id], |r| r.get(0))
                            .optional().map_err(db_error)?;
                        let rep = created.and_then(|ts| c.query_row(
                            "SELECT id FROM ui_notifications WHERE origin_session_id=?1 AND created_at>?2 AND id!=?3 ORDER BY created_at DESC LIMIT 1",
                            params![origin_sid, ts, id], |r| r.get::<_, String>(0),
                        ).optional().ok().flatten());
                        let mut entry = json!({"id": id, "disposition": "superseded", "current_revision": cur_rev});
                        if let Some(r) = rep { entry["replacement_id"] = json!(r); }
                        out.push(entry);
                        continue;
                    }
                    out.push(json!({"id": id, "disposition": "valid", "current_revision": cur_rev}));
                } else {
                    let exists: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM ui_notifications WHERE id=?)", [id], |r| r.get(0))
                        .map_err(db_error)?;
                    out.push(json!({"id": id, "disposition": if exists { "valid" } else { "unknown" }}));
                }
            }
            Ok(json!({"ok": true, "items": out}))
        })(),
        (Method::Post, p) if p.starts_with("/api/notifications/")
            && (p.ends_with("/read") || p.ends_with("/snooze")) => (|| {
            let (id, action) = p["/api/notifications/".len()..].rsplit_once('/')
                .ok_or_else(|| invalid("Invalid notification ID"))?;
            if !crate::server::identifier(id) {
                return Err(invalid("Invalid notification ID"));
            }
            if action == "read" {
                let c = db.lock().map_err(db_error)?;
                c.execute("UPDATE ui_notifications SET read_at=COALESCE(read_at,?) WHERE id=?",
                    params![timestamp(), id]).map_err(db_error)?;
                Ok(json!({"ok": true}))
            } else {
                let body = webui::body(&mut request).unwrap_or_else(|_| json!({}));
                let minutes = body["minutes"].as_i64().unwrap_or(15).clamp(1, 1440);
                snooze(&mut *db.lock().map_err(db_error)?, id, minutes, timestamp())
            }
        })(),
        _ => Err((405, "Method not allowed".into())),
    };
    crate::ui_channel_handoff::respond(request, result)
}

fn record_notification(
    tx: &Connection, id: &str, schedule_id: Option<&str>, kind: &str, title: &str, body: &str,
    origin_session_id: &str, session_id: Option<&str>, status: &str, priority: &str, created_at: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO ui_notifications
         (id,schedule_id,kind,title,body,origin_session_id,session_id,status,priority,created_at)
         VALUES (?,?,?,?,?,?,?,?,?,?)",
        params![id, schedule_id, kind, title, body, origin_session_id, session_id, status, priority, created_at],
    ).map(|_| ())
}

pub(crate) fn is_scheduled(db: &Connection, chat: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM ui_schedule_runs WHERE session=?)", [chat], |row| row.get(0))
}

struct Occurrence {
    session: String,
    request: String,
    turn: String,
}

fn occurrence(id: &str, due: i64) -> Occurrence {
    let session = format!("scheduled-{}", webui::turn_id(id, &due.to_string()));
    Occurrence { turn: webui::turn_id(&session, &session), request: session.clone(), session }
}

fn snooze(c: &mut Connection, id: &str, minutes: i64, now: i64) -> ApiResult<Value> {
    let due = now.saturating_add(minutes.saturating_mul(60));
    let tx = c.transaction().map_err(db_error)?;
    let row: Option<(String, String, String, String, Option<String>)> = tx
        .query_row(
            "SELECT title,body,origin_session_id,priority,snoozed_schedule_id FROM ui_notifications WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((title, body_text, origin_session_id, priority, existing)) = row else {
        return Err((404, "Notification not found".into()));
    };
    if let Some(existing) = existing {
        let saved = schedule(&tx, &existing)?;
        let job = definition(&saved)?;
        return Ok(json!({"ok": true, "schedule_id": existing, "snoozed_until": saved.next.and_then(|due| job.timing.local_time(due))}));
    }
    tx.execute(
        "UPDATE ui_notifications SET read_at=COALESCE(read_at,?) WHERE id=?",
        params![now, id],
    )
    .map_err(db_error)?;
    let tz_name = timezone_preference(&tx)?["timezone"]
        .as_str()
        .unwrap_or("UTC")
        .to_owned();
    let zone = crate::schedule_timing::timezone(&tz_name).map_err(invalid)?;
    let offset = zone.to_offset(jiff::Timestamp::from_second(due).map_err(|_| invalid("Invalid snooze time"))?);
    let local = chrono::DateTime::from_timestamp(due, 0)
        .and_then(|dt| Some(dt.with_timezone(&chrono::FixedOffset::east_opt(offset.seconds())?)))
        .ok_or_else(|| invalid("Invalid snooze time"))?;
    let snoozed = Job {
        name: title,
        instruction: body_text,
        kind: ScheduleKind::Reminder,
        timing: Timing {
            cadence: Cadence::Once,
            timezone: zone.iana_name().unwrap_or(&tz_name).to_owned(),
            time: local.format("%H:%M").to_string(),
            start_date: Some(local.date_naive()),
        },
        delivery: Delivery::Chat,
        inline_report: false,
        media_followup: false,
        required_attachments: vec![],
        exact_attachments: false,
        knowledge_bases: vec![],
        capture: None,
        email: None,
        team_id: None,
        model: None,
        origin_session_id: (!origin_session_id.is_empty()).then_some(origin_session_id),
        priority: Some(priority),
    };
    let new_id = uuid::Uuid::new_v4().simple().to_string();
    tx.execute(
        "INSERT INTO ui_schedules VALUES (?,1,1,?,?,NULL)",
        params![new_id, due, serde_json::to_string(&snoozed).map_err(db_error)?],
    )
    .map_err(db_error)?;
    tx.execute("UPDATE ui_notifications SET snoozed_schedule_id=? WHERE id=?", params![new_id, id]).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(json!({"ok": true, "schedule_id": new_id, "snoozed_until": snoozed.timing.local_time(due)}))
}

fn schedule_run_profile(
    tx: &Connection,
    job: &Job,
) -> ApiResult<kageha_core::contracts::policy::PermissionProfile> {
    if let Some(origin) = job.origin_session_id.as_deref().filter(|id| !id.trim().is_empty()) {
        return crate::ui_approvals::effective_profile(tx, origin).map_err(db_error);
    }
    let journal = crate::ui_approvals::owned(tx).map_err(db_error)?;
    let mode = journal.mode().map_err(db_error)?;
    Ok(match mode {
        kageha_core::contracts::policy::PermissionMode::Ask => kageha_core::contracts::policy::PermissionProfile::Ask,
        kageha_core::contracts::policy::PermissionMode::Routine => kageha_core::contracts::policy::PermissionProfile::AutoReview,
        kageha_core::contracts::policy::PermissionMode::Full => kageha_core::contracts::policy::PermissionProfile::Full,
    })
}

fn record_reminder(tx: &Connection, id: &str, turn: &str, job: &Job, now: i64, missed: bool) -> ApiResult<()> {
    let title = if missed { format!("Missed reminder: {}", job.name) } else { job.name.clone() };
    record_notification(tx, turn, Some(id), "reminder", &title, &job.instruction,
        job.origin_session_id.as_deref().unwrap_or(""), None, if missed { "failed" } else { "success" },
        job.priority.as_deref().unwrap_or("important"), now).map_err(db_error)
}

#[allow(clippy::too_many_arguments)]
fn prepare_task(
    tx: &Connection, workspace: &Path, job: &Job, run: &Occurrence, due_local: &str,
    persona: &Value, knowledge: &kageha_workspace::knowledge::scope::Scope,
    team: Option<Value>, chains: RoleChains, one_off: bool,
) -> ApiResult<()> {
    let time = crate::ui_store::now();
    let agent_id = persona["id"].as_str().ok_or_else(|| invalid("Missing scheduled coordinator ID"))?;
    let mut config = json!({
        "agent_id":agent_id, "persona":persona, "knowledge_scope":knowledge,
        "agent_mode":"normal", "depth":0, "scheduled_occurrence":true, "scheduled_local_time":due_local,
        "scheduled_email_report":job.delivery == Delivery::Email, "scheduled_report_media":job.media_followup,
        "model":chains.executor.first().map_or("", String::as_str), "model_chains":chains, "team":team,
    });
    if let Some(model) = &job.model { config["scheduled_model"] = json!(model); }
    config["execution_policy"]=crate::ui_execution_policy::choose(&config,&job.instruction).map_err(db_error)?;
    crate::ui_persistence::admit(tx,&run.turn,&mut config).map_err(db_error)?;
    let insert = if one_off { "INSERT OR IGNORE" } else { "INSERT" };
    tx.execute(&format!("{insert} INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,?,?)"),
        params![run.session, job.name, time, time]).map_err(db_error)?;
    crate::ui_store::put(tx, "session-persona", &run.session, json!({"id":agent_id})).map_err(db_error)?;
    if !one_off {
        if let Some(model) = config["model"].as_str().filter(|m| crate::ui_settings::connection_id(m).is_some()) {
            crate::ui_store::put(tx, "session-model", &run.session, json!({"model":model})).map_err(db_error)?;
        }
    }
    tx.execute(&format!("{insert} INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'running')"),
        params![run.session, run.request, job.instruction]).map_err(db_error)?;
    tx.execute(&format!("{insert} INTO ui_run_specs VALUES (?,?,?)"),
        params![run.session, run.request, config.to_string()]).map_err(db_error)?;
    tx.execute(&format!("{insert} INTO ui_turn_uploads VALUES (?,?,'[]')"),
        params![run.session, run.request]).map_err(db_error)?;
    let run_profile = schedule_run_profile(tx, job)?;
    crate::ui_approvals::owned(tx).map_err(db_error)?.set_profile(&run.session, run_profile).map_err(db_error)?;
    let spec = crate::runtime_host::spec(workspace, &run.session, &run.request, &run.turn, agent_id,
        &job.instruction, 0, None, None, vec![json!({"role":"user","content":job.instruction})], config, 128);
    crate::runtime_host::prepare(tx, &spec).map_err(db_error)
}

fn scheduled_models(db: &Database, job: &Job, persona: &Value, recurring: bool) -> ApiResult<RoleChains> {
    if let Some(model) = &job.model {
        crate::ui_settings::configured(db, model, "default").map_err(|(code, reason)| {
            (code, if recurring { format!("The selected scheduled model is unavailable. {reason}") } else { reason })
        })?;
        return Ok(RoleChains { executor: vec![model.clone()], ..RoleChains::default() });
    }
    let mut chains = RoleChains::resolve(&Value::Null, &persona["model_preferences"])
        .map_err(|_| invalid("The coordinator's model preferences are invalid"))?;
    let unavailable = || invalid("No ready model is configured for the scheduled coordinator");
    if let Some(requested) = chains.executor.first().cloned() {
        crate::model_router::pin_connection(&mut chains, &requested);
        if recurring && !chains.executor.iter().any(|id| crate::ui_settings::configured(db, id, "default").is_ok()) {
            return Err(unavailable());
        }
    } else {
        let selected = {
            let connection = db.lock().map_err(db_error)?;
            crate::ui_settings::selected_id(&connection, "", "default")
        };
        let model = selected.and_then(|id| crate::ui_settings::configured(db, &id, "default").map(|_| id))
            .map_err(|err| if recurring { unavailable() } else { err })?;
        crate::model_router::pin_connection(&mut chains, &model);
    }
    Ok(chains)
}

fn settle_due(db: &Database, workspace: &Path, id: &str, now: i64) -> ApiResult<Option<String>> {
    let current = schedule(&*db.lock().map_err(db_error)?, id)?;
    let Some(due) = current.next.filter(|due| current.active && *due <= now) else {
        return Ok(None);
    };
    let job = definition(&current)?;
    let missed = now.saturating_sub(due) > RETRY_WINDOW;
    // Model readiness may open the credential store. Check it outside the schedule
    // transaction, then fence admission against an edit or cancellation of this job.
    let resolve_agent = || {
        let (persona, team) = scheduled_agent(db, &job)
            .map_err(|(code, reason)| if code == 403 {
                reason
            } else {
                "The saved team or its coordinator is unavailable".to_owned()
            })?;
        let chains = scheduled_models(db, &job, &persona, true).map_err(|(_, reason)| reason)?;
        Ok((persona, team, chains))
    };
    let agent = (!missed && job.kind != ScheduleKind::Reminder).then(resolve_agent);
    let agent = agent.map(|result| result.and_then(|(persona, team, chains)| {
        let path = { db.lock().map_err(|_| "Scheduled state is unavailable".to_owned())?.path().map(str::to_owned) };
        let detached = match path {
            Some(path) => Connection::open(path),
            None => Connection::open_in_memory(),
        }.map_err(|_| "Scheduled state is unavailable".to_owned())?;
        crate::ui_knowledge::resolve_scheduled(&detached, workspace, &persona, &job.knowledge_bases)
            .map(|knowledge| (persona, knowledge, team, chains))
            .map_err(|_| "A selected knowledge source is unavailable to the scheduled coordinator".to_owned())
    }));
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    if crate::ui_pause::paused(&tx) {return Ok(None);}
    let latest = schedule(&tx, id)?;
    if !latest.active || latest.next != Some(due) || latest.revision != current.revision {
        return Ok(None);
    }
    // Atomic responsibility revision & monitoring fence inside the admission transaction so
    // an event or monitoring revocation racing an executing timer never admits stale work!
    if !verify_responsibility_wakeup_active_tx(&tx, id)? {
        let _ = tx.execute("UPDATE ui_schedules SET active=0, next=NULL WHERE id=?", [id]);
        tx.commit().map_err(db_error)?;
        return Ok(None);
    }
    let run = occurrence(id, due);
    let due_local = job
        .timing
        .local_time(due)
        .ok_or_else(|| invalid("Invalid scheduled local time"))?;
    let delivery = if job.kind == ScheduleKind::Reminder && current.binding.is_none() {
        if missed { "failed" } else { "delivered" }
    } else if current.binding.is_some() {
        "pending"
    } else {
        "chat"
    };
    let binding = match current.binding.as_deref() {
        Some(binding) if job.delivery == Delivery::Email && (job.inline_report || job.media_followup || !job.required_attachments.is_empty()) => {
            let mut value: Value = serde_json::from_str(binding).map_err(db_error)?;
            if job.inline_report { value["inline_report"] = json!(true); }
            if job.media_followup { value["media_followup"] = json!(true); }
            if !job.required_attachments.is_empty() {
                let date = due_local.split('T').next().unwrap_or(&due_local);
                value["required_attachments"] = json!(job.required_attachments.iter()
                    .map(|name| name.replace("{date}", date)).collect::<Vec<_>>());
                if job.exact_attachments {
                    value["exact_attachments"] = json!(true);
                }
            }
            Some(value.to_string())
        }
        _ => current.binding.clone(),
    };
    tx.execute(
        "INSERT OR IGNORE INTO ui_schedule_runs
         (schedule_id,due,due_local,session,request,turn,name,binding,delivery,channel) VALUES (?,?,?,?,?,?,?,?,?,?)",
        params![id,due,due_local,run.session,run.request,run.turn,job.name,binding,delivery,job.delivery.channel()],
    ).map_err(db_error)?;
    let mut admission = None;
    if missed {
        tx.execute(
            "UPDATE ui_schedule_runs SET missed=1,reason=COALESCE(reason,'The scheduled time passed while Kageha was unavailable')
             WHERE schedule_id=? AND due=?",
            params![id,due],
        ).map_err(db_error)?;
    }
    if job.kind == ScheduleKind::Reminder {
        record_reminder(&tx, id, &run.turn, &job, now, missed)?;
    } else if let Some(agent) = agent {
        let running: i64 = tx.query_row(COUNT_RUNNING, [], |row| row.get(0)).map_err(db_error)?;
        let ready = agent.and_then(|resolved| {
            if running >= 32 {
                return Err("The backend is busy".to_owned());
            }
            Ok(resolved)
        });
        let (persona, knowledge, team, chains) = match ready {
            Ok(ready) => ready,
            Err(reason) => {
                tx.execute(
                    "UPDATE ui_schedule_runs SET reason=?,prepare_after=? WHERE schedule_id=? AND due=?",
                    params![reason, now + POLL_INTERVAL, id, due],
                ).map_err(db_error)?;
                tx.commit().map_err(db_error)?;
                return Ok(None);
            }
        };
        prepare_task(&tx, workspace, &job, &run, &due_local, &persona, &knowledge, team, chains, false)?;
        tx.execute(
            "UPDATE ui_schedule_runs SET reason=NULL WHERE schedule_id=? AND due=?",
            params![id, due],
        )
        .map_err(db_error)?;
        admission = Some(run.turn);
    }
    // After long downtime record a missed run and look for the next recoverable slot.
    let after = if missed {
        now.saturating_sub(RETRY_WINDOW + 1)
    } else {
        due
    };
    let next = job.timing.next_after(after).map_err(invalid)?;
    tx.execute(
        "UPDATE ui_schedules SET next=?,active=? WHERE id=?",
        params![next, next.is_some(), id],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    if job.kind == ScheduleKind::Reminder {
        crate::ui_global_events::publish("notification", job.origin_session_id.as_deref(), Value::Null);
    }
    Ok(admission)
}

/// Trigger one immediate occurrence of an already-saved schedule without modifying its recurring `next`.
fn run_one_off(
    db: &Database,
    workspace: &Path,
    current: &Schedule,
    job: &Job,
    now: i64,
) -> ApiResult<Option<String>> {
    let run = occurrence(&current.id, now);
    let due_local = job
        .timing
        .local_time(now)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(now, 0).map_or_else(|| now.to_string(), |d| d.to_rfc3339()));
    if job.kind == ScheduleKind::Reminder {
        let delivery = if current.binding.is_some() { "pending" } else { "delivered" };
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        tx.execute(
            "INSERT OR IGNORE INTO ui_schedule_runs
             (schedule_id,due,due_local,session,request,turn,name,binding,delivery,channel) VALUES (?,?,?,?,?,?,?,?,?,?)",
            params![current.id, now, due_local, run.session, run.request, run.turn, job.name, current.binding, delivery, job.delivery.channel()],
        )
        .map_err(db_error)?;
        record_reminder(&tx, &current.id, &run.turn, job, now, false)?;
        tx.commit().map_err(db_error)?;
        crate::ui_global_events::publish("notification", job.origin_session_id.as_deref(), Value::Null);
        return Ok(None);
    }
    let (persona, team) = scheduled_agent(db, job)?;
    let chains = scheduled_models(db, job, &persona, false)?;
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let knowledge = crate::ui_knowledge::resolve_scheduled(&tx, workspace, &persona, &job.knowledge_bases)
        .map_err(|_| (409, "A selected knowledge source is unavailable to the scheduled coordinator".into()))?;
    let delivery = if current.binding.is_some() { "pending" } else { "chat" };
    tx.execute(
        "INSERT OR IGNORE INTO ui_schedule_runs
         (schedule_id,due,due_local,session,request,turn,name,binding,delivery,channel) VALUES (?,?,?,?,?,?,?,?,?,?)",
        params![current.id, now, due_local, run.session, run.request, run.turn, job.name, current.binding, delivery, job.delivery.channel()],
    )
    .map_err(db_error)?;
    prepare_task(&tx, workspace, job, &run, &due_local, &persona, &knowledge, team, chains, true)?;
    tx.commit().map_err(db_error)?;
    Ok(Some(run.turn))
}

// Match the `native_chat_running` partial index while counting only running turns toward the cap.
const COUNT_RUNNING: &str = "SELECT COUNT(*) FILTER (WHERE status='running') FROM native_chat_turns WHERE status IN ('running','waiting_for_unlock')";

pub(crate) struct ReflexAdmission {
    pub trigger_id: String,
    pub name: String,
    pub origin_session: String,
    pub instruction: String,
    pub due: i64,
    pub telegram: bool,
    pub priority: String,
}

/// Atomically admit one Event Reflex occurrence through the native scheduled-task pipeline.
pub(crate) fn admit_reflex_occurrence<F>(db: &Database, workspace: &Path, req: &ReflexAdmission, pre_commit_fence: F) -> ApiResult<Option<String>>
where
    F: FnOnce(&Connection, &str, &str) -> ApiResult<bool>,
{
    let schedule_id = format!("reflex-{}", req.trigger_id);
    let run = occurrence(&schedule_id, req.due);
    let due_local = chrono::DateTime::from_timestamp(req.due, 0).map_or_else(|| req.due.to_string(), |d| d.to_rfc3339());
    let persona_id = db.lock().map_err(db_error)
        .and_then(|c| crate::ui_store::get(&c, "session-persona", &req.origin_session).map_err(db_error))?
        .and_then(|v| v["id"].as_str().map(str::to_owned)).unwrap_or_else(|| "main".into());
    let persona = crate::ui_agents::agent(db, &persona_id).or_else(|_| crate::ui_agents::agent(db, "main"))?;
    let telegram_binding = req.telegram.then(|| crate::native_channels::scheduled_telegram_binding(db).ok()).flatten();
    let delivery_kind = if telegram_binding.is_some() { Delivery::Telegram } else { Delivery::Chat };
    let job = Job {
        name: format!("Reflex: {}", req.name), instruction: req.instruction.clone(), kind: ScheduleKind::Task,
        timing: Timing { cadence: Cadence::Once, timezone: "UTC".into(), time: "00:00".into(), start_date: None },
        delivery: delivery_kind, inline_report: false, media_followup: false, required_attachments: vec![],
        exact_attachments: false, knowledge_bases: vec![], capture: None, email: None, team_id: None, model: None,
        origin_session_id: (!req.origin_session.is_empty()).then(|| req.origin_session.clone()),
        priority: Some(req.priority.clone()),
    };
    let chains = scheduled_models(db, &job, &persona, true)?;
    {
        let mut c = db.lock().map_err(db_error)?;
        let tx = c.transaction().map_err(db_error)?;
        let running: i64 = tx.query_row(COUNT_RUNNING, [], |r| r.get(0)).map_err(db_error)?;
        if crate::ui_pause::paused(&tx) || running >= 32 { return Ok(None); }
        if !pre_commit_fence(&tx, &run.turn, &run.session)? {
            tx.commit().map_err(db_error)?;
            return Ok(None);
        }
        let knowledge = crate::ui_knowledge::resolve_scheduled(&tx, workspace, &persona, &job.knowledge_bases)
            .map_err(|_| (409, "Knowledge source unavailable for reflex coordinator".into()))?;
        let delivery = if telegram_binding.is_some() { "pending" } else { "chat" };
        let priority = if req.priority == "important" { "important" } else { "normal" };
        tx.execute(
            "INSERT OR IGNORE INTO ui_schedule_runs(schedule_id,due,due_local,session,request,turn,name,binding,delivery,channel,priority) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
            params![schedule_id, req.due, due_local, run.session, run.request, run.turn, job.name, telegram_binding, delivery, delivery_kind.channel(), priority],
        ).map_err(db_error)?;
        prepare_task(&tx, workspace, &job, &run, &due_local, &persona, &knowledge, None, chains, true)?;
        tx.commit().map_err(db_error)?;
    }
    let _ = crate::runtime_host::get(db).and_then(|rt| rt.submit(&run.turn));
    crate::ui_session_events::notify();
    Ok(Some(run.turn))
}

fn is_silent_schedule_outcome(trimmed: &str) -> bool {
    trimmed.is_empty()
        || ["SILENT_OK", "NO_UPDATE_NEEDED", "[SILENT]"]
            .iter()
            .any(|marker| trimmed.eq_ignore_ascii_case(marker))
}

#[cfg(test)]
pub(crate) fn notify_completed_runs(db: &Database, now: i64) -> ApiResult<()> {
    notify_changed_runs(db, now, &mut None)
}

fn notify_changed_runs(db: &Database, now: i64, empty: &mut Option<(u64, i64)>) -> ApiResult<()> {
    let mut c = db.lock().map_err(db_error)?;
    // Both local writes and commits from other connections invalidate an empty scan.
    let stamp = c
        .query_row("PRAGMA main.data_version", [], |r| r.get(0))
        .ok()
        .map(|version| (c.total_changes(), version));
    if stamp.is_some() && stamp == *empty {
        return Ok(());
    }
    let rows: Vec<(String, String, String, String, String, String, String, String, String)> =
        crate::ui_channel_handoff::query_rows(&c,
            "SELECT r.turn,r.schedule_id,r.session,r.name,r.channel,r.delivery,n.status,COALESCE(n.answer,''),COALESCE(r.priority,'normal')
                 FROM ui_schedule_runs r
                 JOIN native_chat_turns n ON n.chat_id=r.session AND n.request_id=COALESCE(r.continued_request,r.request)
                 WHERE (n.status IN ('completed','failed') OR (r.schedule_id LIKE 'reflex-%' AND n.status='unverified'))
                   AND r.delivery != 'silent'
                   AND NOT EXISTS (SELECT 1 FROM ui_notifications u WHERE u.id=r.turn)
                 ORDER BY r.due DESC LIMIT 16",
            [],
            |r| r.try_into(),
        )?;
    if rows.is_empty() {
        *empty = stamp;
        return Ok(());
    }
    *empty = None;
    let tx = c.transaction().map_err(db_error)?;
    let mut notifications = Vec::with_capacity(rows.len());
    for (turn, schedule_id, session, name, channel, delivery, turn_status, answer, row_priority) in rows {
        let ok = turn_status == "completed";
        let trimmed = answer.trim();
        let silent = ok && is_silent_schedule_outcome(trimmed);
        let is_reflex = schedule_id.starts_with("reflex-");
        if is_reflex {
            let outcome = if silent { "silent" } else if ok { "completed" } else { turn_status.as_str() };
            let _ = tx.execute(
                "UPDATE ui_reflex_state SET active_turn_id=NULL, last_outcome=?1 WHERE active_turn_id=?2",
                params![outcome, turn],
            );
        }
        // Retain explicit silent outcomes cleanly without manufacturing noisy notifications.
        if silent {
            tx.execute(
                "UPDATE ui_schedule_runs SET delivery='silent' WHERE turn=?",
                [&turn],
            )
            .map_err(db_error)?;
            let _ = tx.execute(
                "UPDATE ui_responsibilities SET last_silent_check_at=?, updated_at=? WHERE next_schedule_id=?",
                params![now, now, schedule_id],
            );
            continue;
        }
        let preview = if trimmed.is_empty() {
            "Scheduled task failed. Open chat to inspect what happened.".to_owned()
        } else {
            let end = trimmed
                .char_indices()
                .take_while(|(offset, _)| *offset < 4000)
                .last()
                .map(|(offset, ch)| offset + ch.len_utf8())
                .unwrap_or(0);
            if end < trimmed.len() { format!("{}…", &trimmed[..end]) } else { trimmed.to_owned() }
        };
        let notif_kind = if is_reflex { "app_reflex" } else { "schedule_run" };
        let notif_priority = if !ok || row_priority == "important" { "important" } else { "normal" };
        record_notification(
            &tx,
            &turn,
            Some(&schedule_id),
            notif_kind,
            &name,
            &preview,
            &session,
            Some(&session),
            if ok { "success" } else { "failed" },
            notif_priority,
            now,
        )
        .map_err(db_error)?;
        if channel == "chat" && delivery == "chat" {
            tx.execute(
                "UPDATE ui_schedule_runs SET delivery=? WHERE turn=?",
                params![if ok { "delivered" } else { "failed" }, turn],
            )
            .map_err(db_error)?;
        }
        notifications.push((turn, session));
    }
    tx.commit().map_err(db_error)?;
    for (turn, session) in notifications {
        crate::ui_global_events::publish("notification", Some(&session), json!({"notification_id":turn}));
    }
    Ok(())
}

/// Surfaces failures that happen after a run completes (delivery) or outside runs
/// (monitors) exactly once, so the owner hears about them without asking.
fn notify_health_failures(db: &Database, now: i64) -> ApiResult<()> {
    let c = db.lock().map_err(db_error)?;
    let day = now / 86_400;
    let failed = crate::ui_channel_handoff::query_rows(&c,
        "SELECT schedule_id,MAX(due),session,name,channel,COALESCE(reason,'') FROM ui_schedule_runs
         WHERE delivery='failed' AND channel!='chat' AND due>?1 GROUP BY schedule_id LIMIT 8", [now - 86_400],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                r.get::<_, String>(4)?, r.get::<_, String>(5)?)))?;
    for (sid, session, name, channel, reason) in failed {
        let body = format!("\"{name}\" was prepared but not delivered by {channel}. {reason}");
        record_notification(&c, &format!("{sid}:delivery:{day}"), Some(&sid), "delivery_failed", "Delivery failed",
            body.trim(), &session, Some(&session), "failed", "important", now).map_err(db_error)?;
    }
    let broken = crate::ui_channel_handoff::query_rows(&c,
        "SELECT source_kind,account_id,last_error FROM ui_monitor_cursors
         WHERE enabled=1 AND last_result='error' AND last_error IS NOT NULL", [],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    for (kind, account, error) in broken {
        record_notification(&c, &format!("monerr:{kind}:{account}:{day}"), None, "monitor_error",
            &format!("{kind} watch stopped"), &error, "owner", None, "failed", "important", now).map_err(db_error)?;
    }
    Ok(())
}

fn verify_responsibility_wakeup_active_tx(c: &Connection, schedule_id: &str) -> ApiResult<bool> {
    if !schedule_id.starts_with("wk_") && !schedule_id.starts_with("ev_") {
        return Ok(true);
    }
    let row: Option<(String, Option<String>)> = c
        .query_row(
            "SELECT state, monitoring_source FROM ui_responsibilities WHERE next_schedule_id=?",
            [schedule_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let valid = match row {
        Some((state, mon_src)) if !matches!(state.as_str(), "resolved" | "cancelled") => {
            if let Some(src) = mon_src {
                if let Some((sk, acc)) = src.split_once(':') {
                    let enabled: Option<i64> = c
                        .query_row(
                            "SELECT enabled FROM ui_monitor_cursors WHERE source_kind=? AND account_id=?",
                            params![sk, acc],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(db_error)?;
                    enabled == Some(1)
                } else {
                    false
                }
            } else {
                true
            }
        }
        _ => false,
    };
    Ok(valid)
}

fn verify_responsibility_wakeup_active(db: &Database, schedule_id: &str) -> ApiResult<bool> {
    if !schedule_id.starts_with("wk_") && !schedule_id.starts_with("ev_") {
        return Ok(true);
    }
    let c = db.lock().map_err(db_error)?;
    let valid = verify_responsibility_wakeup_active_tx(&c, schedule_id)?;
    if !valid {
        let _ = c.execute(
            "UPDATE ui_schedules SET active=0, next=NULL WHERE id=?",
            [schedule_id],
        );
    }
    Ok(valid)
}

fn tick(db: &Database, workspace: &Path, now: i64, empty: &mut Option<(u64, i64)>) -> ApiResult<()> {
    if crate::ui_pause::paused(&*db.lock().map_err(db_error)?) {return Ok(());}
    if let Err((_, error)) = tick_monitors(db, now) {
        eprintln!("Proactive monitors: {error}");
    }
    if let Err((_, error)) = notify_changed_runs(db, now, empty) {
        eprintln!("Scheduled notifications: {error}");
    }
    if let Err((_, error)) = notify_health_failures(db, now) {
        eprintln!("Health notifications: {error}");
    }
    let ids = {
        let c = db.lock().map_err(db_error)?;
        let rows = crate::ui_channel_handoff::query_rows(&c,
            "SELECT s.id FROM ui_schedules s WHERE s.active=1 AND s.next<=?1
                 AND (s.next<?2 OR NOT EXISTS(SELECT 1 FROM ui_schedule_runs r
                     WHERE r.schedule_id=s.id AND r.due=s.next AND r.prepare_after>?1))
                 ORDER BY s.next,s.id LIMIT 32",
            params![now, now.saturating_sub(RETRY_WINDOW)], |r| {
                r.get::<_, String>(0)
            })?;
        rows
    };
    for id in ids {
        if !verify_responsibility_wakeup_active(db, &id).unwrap_or(false) {
            continue;
        }
        if let Err((_, error)) = settle_due(db, workspace, &id, now).and_then(|admission| {
            if let Some(turn) = admission {
                crate::runtime_host::get(db)?.submit(&turn)?;
            }
            Ok(())
        }) {
            eprintln!("Scheduled job {id}: {error}");
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn relay_delivery_for_test(db: &Database, now: i64) -> ApiResult<()> {
    relay_delivery(db, now, false)?;
    relay_delivery(db, now, true)
}

fn relay_delivery(db: &Database, now: i64, email: bool) -> ApiResult<()> {
    type DeliveryRow = (String, String, String, String, String, bool, Option<String>, String, i64, Option<String>, String);
    let rows: Vec<DeliveryRow> = {
        let c = db.lock().map_err(db_error)?;
        if crate::ui_pause::paused(&c) { return Ok(()); }
        crate::ui_channel_handoff::query_rows(&c,
            "SELECT r.turn,r.session,r.request,r.name,r.binding,r.missed,r.reason,r.channel,
                    r.due,r.continued_request,r.delivery
             FROM ui_schedule_runs r WHERE r.binding IS NOT NULL AND r.poll_after<=?
             AND (r.channel='email')=?2
             AND r.delivery NOT IN ('sent','delivered','failed','silent')
             AND (r.delivery!='uncertain' OR (?2 AND r.due>=?3))
             AND (r.missed=1
                  OR EXISTS(SELECT 1 FROM native_chat_turns n
                            WHERE n.chat_id=r.session AND n.request_id=COALESCE(r.continued_request,r.request)
                              AND ((?2 AND n.status NOT IN ('running','waiting_for_unlock'))
                                   OR (NOT ?2 AND n.status IN ('completed','failed','cancelled'))))
                  OR EXISTS(SELECT 1 FROM ui_notifications u WHERE u.id=r.turn AND u.kind='reminder'))
             ORDER BY r.poll_after,r.due LIMIT 8",
            params![now, email, now.saturating_sub(RETRY_WINDOW)],
            |r| r.try_into(),
        )?
    };
    for (turn, session, request, name, binding, missed, reason, channel, due, continued, prior_delivery) in rows {
    if crate::ui_pause::paused(&*db.lock().map_err(db_error)?) {return Ok(());}
        // Guard EVERY delivery channel against silent check outcomes BEFORE any provider dispatch,
        // regardless of whether `relay_delivery` runs before or after `notify_completed_runs`.
        if !missed {
            let is_silent = {
                let c = db.lock().map_err(db_error)?;
                let req = continued.as_deref().unwrap_or(&request);
                let row: Option<(String, Option<String>)> = c.query_row("SELECT status,answer FROM native_chat_turns WHERE chat_id=? AND request_id=?",
                    params![session, req], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(db_error)?;
                let silent = matches!(row, Some((ref st, ref ans)) if st == "completed" && is_silent_schedule_outcome(ans.as_deref().unwrap_or("").trim()));
                if silent {
                    let _ = c.execute("UPDATE ui_schedule_runs SET delivery='silent' WHERE turn=?", [&turn]);
                }
                silent
            };
            if is_silent { continue; }
        }
        if email {
            if prior_delivery == "uncertain" {
                recheck_email_delivery(db, &turn, &binding, now)?;
                continue;
            }
            let delivery = crate::ui_email::scheduled_delivery(db, &turn, &session, &request, &name, &binding, missed, reason.as_deref());
            let result = delivery.unwrap_or_else(|| gmail_send::scheduled_delivery(
                db, &turn, &session, &request, &name, &binding, missed, reason.as_deref(),
            ));
            let (state, failure) = delivery_result(result, now, due, |state| state);
            db.lock().map_err(db_error)?.execute(
                "UPDATE ui_schedule_runs SET delivery=?,poll_after=?,
                     reason=CASE WHEN ?3 IS NOT NULL THEN ?3 WHEN missed=1 THEN reason ELSE NULL END
                 WHERE turn=? AND continued_request IS ? AND delivery NOT IN ('sent','delivered')",
                params![state, now + POLL_INTERVAL, failure, turn, continued],
            ).map_err(db_error)?;
            continue;
        }
        let channel_body = || -> ApiResult<Option<String>> {
            let c = db.lock().map_err(db_error)?;
            if let Some(text) = c
                .query_row("SELECT body FROM ui_notifications WHERE id=? AND kind='reminder'", [&turn], |r| r.get::<_, String>(0))
                .optional()
                .map_err(db_error)?
            {
                return Ok(Some(format!("{name}\n\n{text}")));
            }
            let req = continued.as_deref().unwrap_or(&request);
            let row: Option<(String, Option<String>)> = c.query_row("SELECT status,answer FROM native_chat_turns WHERE chat_id=? AND request_id=?",
                params![session, req], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(db_error)?;
            Ok(match row {
                Some((st, ans)) if st == "completed" => {
                    let body = ans.unwrap_or_default();
                    if is_silent_schedule_outcome(body.trim()) {
                        let _ = c.execute("UPDATE ui_schedule_runs SET delivery='silent' WHERE turn=?", [&turn]);
                        None
                    } else {
                        Some(format!("{name}\n\n{}", body.trim()))
                    }
                }
                Some((st, _)) if st == "failed" => {
                    Some(format!("{name}\n\nThis scheduled run failed. Open Kageha to inspect details."))
                }
                _ if missed => Some(format!("{name}\n\n{}", reason.as_deref().unwrap_or("Missed scheduled run."))),
                _ => None,
            })
        };
        if channel == "telegram" && binding.starts_with("native-telegram:") {
            if let Some(text) = channel_body()? {
                let (state, failure) = delivery_result(
                    crate::native_channels::send_scheduled_telegram(db, &turn, &binding, &text),
                    now, due, |()| "sent",
                );
                db.lock().map_err(db_error)?.execute(
                    "UPDATE ui_schedule_runs SET delivery=?,poll_after=?,reason=COALESCE(?,reason) WHERE turn=?",
                    params![state, now + POLL_INTERVAL, failure, turn],
                ).map_err(db_error)?;
            }
            continue;
        }
        let result = personal(&json!({
            "op":if missed {"missed"} else {"track"}, "turn":turn, "session":session,
            "request":request, "name":name, "binding":binding, "reason":reason,
            "channel":channel,"capture":false,"due_ms":due.saturating_mul(1000),
        }));
        let state = match result.as_ref() {
            Ok(receipt) => match receipt["delivery"].as_str() {
                Some(state @ ("sent" | "delivered" | "failed" | "uncertain" | "pending")) => state,
                _ => "pending",
            },
            Err((409, _)) => "failed",
            Err(_) => "pending",
        };
        db.lock().map_err(db_error)?.execute("UPDATE ui_schedule_runs SET delivery=?,poll_after=? WHERE turn=?",
            params![state, now + POLL_INTERVAL, turn]).map_err(db_error)?;
        if matches!(result, Err((503, _))) { break; }
    }
    Ok(())
}

fn recheck_email_delivery(db: &Database, turn: &str, binding: &str, now: i64) -> ApiResult<()> {
    let paired = crate::ui_email::saved_scheduled_delivery(&*db.lock().map_err(db_error)?, turn, binding);
    let verified = match paired {
        Some(result) => result?,
        None => gmail_send::check_scheduled_delivery(db, binding, turn).ok(),
    };
    let (state, reason) = verified
        .filter(|(state, _)| matches!(*state, "sent" | "failed"))
        .unwrap_or(("uncertain", None));
    db.lock().map_err(db_error)?.execute(
        "UPDATE ui_schedule_runs SET delivery=?,reason=COALESCE(?,reason),poll_after=?
         WHERE turn=? AND channel='email' AND delivery='uncertain'",
        params![state, reason, now + 60, turn],
    ).map_err(db_error)?;
    Ok(())
}

pub(crate) fn start(db: Database, workspace: PathBuf) -> io::Result<()> {
    for (email, name) in [
        (false, "scheduled-personal-delivery"),
        (true, "scheduled-email-delivery"),
    ] {
        let relay = db.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || loop {
                if let Err((_, error)) = relay_delivery(&relay, timestamp(), email) {
                    eprintln!("Scheduled job delivery: {error}");
                }
                std::thread::sleep(Duration::from_secs(2));
            })?;
    }
    let mut empty = None;
    std::thread::Builder::new()
        .name("scheduled-jobs".into())
        .spawn(move || loop {
            if let Err((_, error)) = tick(&db, &workspace, timestamp(), &mut empty) {
                eprintln!("Scheduled jobs: {error}");
            }
            std::thread::sleep(Duration::from_secs(1));
        })?;
    Ok(())
}

fn require_active_monitor_tx(tx: &Connection, mon_src: Option<&str>) -> ApiResult<()> {
    let Some(src) = mon_src else {
        return Ok(());
    };
    let (sk, acc) = src
        .split_once(':')
        .ok_or_else(|| (403, "Invalid monitoring_source format".into()))?;
    let enabled: Option<i64> = tx
        .query_row(
            "SELECT enabled FROM ui_monitor_cursors WHERE source_kind=? AND account_id=?",
            params![sk, acc],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if enabled != Some(1) {
        return Err((
            403,
            "Monitoring source for this responsibility is not enabled or has been revoked".into(),
        ));
    }
    Ok(())
}

fn schedule_responsibility_job(
    tx: &Connection,
    sched_id: &str,
    wakeup_at: i64,
    name: String,
    instruction: String,
    origin_sid: String,
) -> ApiResult<()> {
    let timing: Timing = serde_json::from_value(one_off_timing(wakeup_at, "UTC")?).map_err(db_error)?;
    let job = Job {
        name,
        instruction,
        kind: ScheduleKind::Task,
        timing,
        delivery: Delivery::Chat,
        inline_report: false,
        media_followup: false,
        required_attachments: Vec::new(),
        exact_attachments: false,
        knowledge_bases: Vec::new(),
        capture: None,
        email: None,
        team_id: None,
        model: None,
        origin_session_id: Some(origin_sid),
        priority: Some("normal".into()),
    };
    let definition = serde_json::to_string(&job).map_err(db_error)?;
    tx.execute(
        "INSERT OR REPLACE INTO ui_schedules(id, revision, active, next, definition, binding)
         VALUES (?, 1, 1, ?, ?, NULL)",
        params![sched_id, wakeup_at, definition],
    )
    .map_err(db_error)?;
    Ok(())
}

type RespRow = (i64, String, Option<String>, Option<String>, String, String);

fn load_responsibility_tx(tx: &rusqlite::Transaction<'_>, id: &str) -> ApiResult<RespRow> {
    tx.query_row(
        "SELECT revision, state, monitoring_source, next_schedule_id, origin_session_id, title
         FROM ui_responsibilities WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )
    .optional()
    .map_err(db_error)?
    .ok_or((404, "Responsibility not found".into()))
}

fn deactivate_schedule_tx(tx: &rusqlite::Transaction<'_>, sched_id: Option<&str>) -> ApiResult<()> {
    if let Some(old_id) = sched_id {
        tx.execute("UPDATE ui_schedules SET active=0, next=NULL WHERE id=?", [old_id])
            .map_err(db_error)?;
    }
    Ok(())
}

fn decode_goal_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let cp_raw: String = r.get(11)?;
    let checkpoint: Value = serde_json::from_str(&cp_raw).unwrap_or_else(|_| json!({}));
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "origin_session_id": r.get::<_, String>(1)?,
        "title": r.get::<_, String>(2)?,
        "state": r.get::<_, String>(3)?,
        "revision": r.get::<_, i64>(4)?,
        "wakeup_at": r.get::<_, Option<i64>>(5)?,
        "wakeup_reason": r.get::<_, Option<String>>(6)?,
        "next_schedule_id": r.get::<_, Option<String>>(7)?,
        "monitoring_source": r.get::<_, Option<String>>(8)?,
        "last_event_at": r.get::<_, Option<i64>>(9)?,
        "last_silent_check_at": r.get::<_, Option<i64>>(10)?,
        "checkpoint": checkpoint,
        "updated_at": r.get::<_, i64>(12)?,
    }))
}

const GOAL_SELECT: &str = "SELECT id,origin_session_id,title,state,revision,wakeup_at,wakeup_reason,next_schedule_id,monitoring_source,last_event_at,last_silent_check_at,checkpoint_json,updated_at FROM ui_responsibilities";

pub(crate) fn goal_create(db: &Database, origin_session: &str, title: &str, id: Option<&str>, checkpoint: Option<&Value>) -> ApiResult<Value> {
    let title = title.trim();
    if title.is_empty() {
        return Err(invalid("Goal title is required"));
    }
    let id = match id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(given) if crate::server::identifier(given) => given.to_owned(),
        Some(_) => return Err(invalid("Invalid goal ID")),
        None => format!("goal_{}", uuid::Uuid::new_v4().simple()),
    };
    let cp_json = checkpoint.filter(|v| v.is_object()).map(|v| v.to_string()).unwrap_or_else(|| "{}".into());
    let now = timestamp();
    let c = db.lock().map_err(db_error)?;
    c.execute(
        "INSERT INTO ui_responsibilities(id,origin_session_id,title,state,revision,checkpoint_json,updated_at)
         VALUES (?1,?2,?3,'open',1,?4,?5)",
        params![id, origin_session, title, cp_json, now],
    )
    .map_err(|e| if matches!(e, rusqlite::Error::SqliteFailure(err, _) if err.code == rusqlite::ErrorCode::ConstraintViolation) {
        (409, format!("Goal '{id}' already exists"))
    } else { db_error(e) })?;
    c.query_row(&format!("{GOAL_SELECT} WHERE id=?"), [&id], decode_goal_row).map_err(db_error)
}

pub(crate) fn goal_list(db: &Database) -> ApiResult<Value> {
    let goals = {
        let c = db.lock().map_err(db_error)?;
        crate::ui_channel_handoff::query_rows(&c, &format!("{GOAL_SELECT} ORDER BY updated_at DESC LIMIT 100"), [], decode_goal_row)?
    };
    let schedules = list_with_channels(db)?;
    Ok(json!({"goals": goals, "schedules": schedules["jobs"]}))
}

pub(crate) fn goal_status(db: &Database, id: &str) -> ApiResult<Value> {
    let c = db.lock().map_err(db_error)?;
    if let Some(goal) = c.query_row(&format!("{GOAL_SELECT} WHERE id=?"), [id], decode_goal_row).optional().map_err(db_error)? {
        return Ok(goal);
    }
    status(&c, id)
}

pub(crate) fn goal_update(db: &Database, id: &str, expected_rev: i64, checkpoint: &Value) -> ApiResult<Value> {
    if !checkpoint.is_object() {
        return Err(invalid("checkpoint must be a JSON object"));
    }
    let now = timestamp();
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let (cur_rev, state, _, _, _, _) = load_responsibility_tx(&tx, id)?;
    if state != "open" {
        return Err((409, format!("Goal '{id}' is already {state}")));
    }
    if cur_rev != expected_rev {
        return Err((409, format!("Goal revision conflict: expected {expected_rev}, current {cur_rev}")));
    }
    let next_rev = cur_rev + 1;
    tx.execute(
        "UPDATE ui_responsibilities SET checkpoint_json=?1, revision=?2, updated_at=?3 WHERE id=?4 AND revision=?5 AND state='open'",
        params![checkpoint.to_string(), next_rev, now, id, expected_rev],
    )
    .map_err(db_error)?;
    let updated = tx.query_row(&format!("{GOAL_SELECT} WHERE id=?"), [id], decode_goal_row).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(updated)
}

pub(crate) fn goal_resolve(db: &Database, id: &str, expected_rev: i64, cancel: bool, checkpoint: Option<&Value>) -> ApiResult<Value> {
    let next_state = if cancel { "cancelled" } else { "resolved" };
    let now = timestamp();
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let (cur_rev, state, _, old_sched_id, _, _) = load_responsibility_tx(&tx, id)?;
    if state != "open" {
        return Err((409, format!("Goal '{id}' is already {state}")));
    }
    if cur_rev != expected_rev {
        return Err((409, format!("Goal revision conflict: expected {expected_rev}, current {cur_rev}")));
    }
    deactivate_schedule_tx(&tx, old_sched_id.as_deref())?;
    let next_rev = cur_rev + 1;
    let cp_opt = checkpoint.filter(|v| v.is_object()).map(|v| v.to_string());
    tx.execute(
        "UPDATE ui_responsibilities
         SET state=?1, wakeup_at=NULL, wakeup_reason=NULL, next_schedule_id=NULL,
             checkpoint_json=COALESCE(?2, checkpoint_json), revision=?3, updated_at=?4
         WHERE id=?5 AND revision=?6 AND state='open'",
        params![next_state, cp_opt, next_rev, now, id, expected_rev],
    )
    .map_err(db_error)?;
    let updated = tx.query_row(&format!("{GOAL_SELECT} WHERE id=?"), [id], decode_goal_row).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok(updated)
}

pub(crate) fn handle_responsibilities(
    mut request: Request,
    db: &Database,
    path: &str,
) -> io::Result<()> {
    const MIN_WAKEUP_DELAY_SECS: i64 = 60;
    const MAX_WAKEUP_DELAY_SECS: i64 = 30 * 24 * 3600;
    let now = timestamp();
    let method = request.method().clone();
    let result: ApiResult<Value> = (|| match (method, path) {
        (Method::Get, "/api/responsibilities") => {
            let c = db.lock().map_err(db_error)?;
            let rows = crate::ui_channel_handoff::query_rows(
                &c,
                &format!("{GOAL_SELECT} ORDER BY updated_at DESC LIMIT 100"),
                [],
                decode_goal_row,
            )?;
            Ok(json!({"ok": true, "responsibilities": rows}))
        }
        (Method::Post, "/api/responsibilities") => {
            let body = webui::body(&mut request).map_err(|_| invalid("Invalid JSON"))?;
            let origin = body["origin_session_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("origin_session_id is required"))?;
            let title = body["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("title is required"))?;
            let id = body["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && crate::server::identifier(s))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("resp_{}", uuid::Uuid::new_v4().simple()));
            let monitoring_source = body["monitoring_source"].as_str().map(str::trim).filter(|s| !s.is_empty());
            let mut cp = body.get("checkpoint").and_then(Value::as_object).cloned().unwrap_or_default();
            for key in ["outcome", "verification", "evidence_refs", "depends_on", "option_refs", "expires_at", "option"] {
                if let Some(val) = body.get(key).filter(|v| !v.is_null()) {
                    cp.insert(key.into(), val.clone());
                }
            }
            let cp_json = Value::Object(cp).to_string();
            let c = db.lock().map_err(db_error)?;
            c.execute(
                "INSERT INTO ui_responsibilities(id,origin_session_id,title,state,revision,monitoring_source,checkpoint_json,updated_at)
                 VALUES (?,?,?,'open',1,?,?,?)
                 ON CONFLICT(id) DO UPDATE SET title=excluded.title, monitoring_source=COALESCE(excluded.monitoring_source, ui_responsibilities.monitoring_source),
                     checkpoint_json=CASE WHEN excluded.checkpoint_json!='{}' THEN excluded.checkpoint_json ELSE ui_responsibilities.checkpoint_json END,
                     updated_at=excluded.updated_at",
                params![id, origin, title, monitoring_source, cp_json, now],
            )
            .map_err(db_error)?;
            let rev: i64 = c
                .query_row("SELECT revision FROM ui_responsibilities WHERE id=?", [&id], |r| r.get(0))
                .map_err(db_error)?;
            Ok(json!({"ok": true, "id": id, "revision": rev, "state": "open"}))
        }
        (Method::Post, p) if p.starts_with("/api/responsibilities/") => {
            let rest = &p["/api/responsibilities/".len()..];
            let (id, action) = rest
                .rsplit_once('/')
                .ok_or_else(|| invalid("Expected /api/responsibilities/{id}/{action}"))?;
            if !crate::server::identifier(id) {
                return Err(invalid("Invalid responsibility ID"));
            }
            let body = webui::body(&mut request).unwrap_or_else(|_| json!({}));
            if action == "transition" {
                let expected_rev = body["expected_revision"].as_i64().ok_or_else(|| invalid("expected_revision is required"))?;
                let next_state = body["state"].as_str().map(str::trim).unwrap_or("open");
                if !matches!(next_state, "open" | "resolved" | "cancelled") {
                    return Err(invalid("state must be open, resolved, or cancelled"));
                }
                let mut c = db.lock().map_err(db_error)?;
                let tx = c.transaction().map_err(db_error)?;
                let (cur_rev, _, _, old_sched_id, _, _) = load_responsibility_tx(&tx, id)?;
                if cur_rev != expected_rev {
                    return Err((409, format!("Responsibility revision conflict: expected {expected_rev}, current {cur_rev}")));
                }
                let raw_cp: String = tx.query_row("SELECT checkpoint_json FROM ui_responsibilities WHERE id=?", [id], |r| r.get(0)).map_err(db_error)?;
                let mut cp = serde_json::from_str::<Value>(&raw_cp).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
                if let Some(extra) = body.get("checkpoint").and_then(Value::as_object) {
                    for (k, v) in extra { cp.insert(k.clone(), v.clone()); }
                }
                for key in ["outcome", "verification", "evidence_refs", "depends_on", "option_refs", "expires_at", "option"] {
                    if let Some(val) = body.get(key).filter(|v| !v.is_null()) {
                        cp.insert(key.into(), val.clone());
                    }
                }
                if next_state != "open" {
                    deactivate_schedule_tx(&tx, old_sched_id.as_deref())?;
                }
                let next_rev = cur_rev + 1;
                tx.execute(
                    "UPDATE ui_responsibilities
                     SET state=?1, checkpoint_json=?2, revision=?3, updated_at=?4,
                         wakeup_at=CASE WHEN ?1!='open' THEN NULL ELSE wakeup_at END,
                         wakeup_reason=CASE WHEN ?1!='open' THEN NULL ELSE wakeup_reason END,
                         next_schedule_id=CASE WHEN ?1!='open' THEN NULL ELSE next_schedule_id END
                     WHERE id=?5 AND revision=?6",
                    params![next_state, Value::Object(cp).to_string(), next_rev, now, id, expected_rev],
                ).map_err(db_error)?;
                let updated = tx.query_row(&format!("{GOAL_SELECT} WHERE id=?"), [id], decode_goal_row).map_err(db_error)?;
                tx.commit().map_err(db_error)?;
                return Ok(json!({"ok": true, "id": id, "revision": next_rev, "state": next_state, "responsibility": updated}));
            }
            let mut c = db.lock().map_err(db_error)?;
            let tx = c.transaction().map_err(db_error)?;
            match action {
                "next-check" => {
                    let expected_rev = body["expected_revision"]
                        .as_i64()
                        .ok_or_else(|| invalid("expected_revision is required"))?;
                    let (cur_rev, state, mon_src, old_sched_id, origin_sid, title) = load_responsibility_tx(&tx, id)?;
                    if cur_rev != expected_rev {
                        return Err((
                            409,
                            "Responsibility revision changed before next-check; recheck state before scheduling".into(),
                        ));
                    }
                    if matches!(state.as_str(), "resolved" | "cancelled") {
                        return Err((409, "Cannot schedule wakeup for closed responsibility".into()));
                    }
                    // Fail-closed: if monitoring_source is bound, it MUST exist and be explicitly enabled.
                    require_active_monitor_tx(&tx, mon_src.as_deref())?;
                    let cancel = body["cancel"].as_bool().unwrap_or(false);
                    let next_rev = cur_rev + 1;
                    deactivate_schedule_tx(&tx, old_sched_id.as_deref())?;
                    if cancel {
                        tx.execute(
                            "UPDATE ui_responsibilities
                             SET wakeup_at=NULL, wakeup_reason=NULL, next_schedule_id=NULL, revision=?, updated_at=?
                             WHERE id=? AND revision=?",
                            params![next_rev, now, id, expected_rev],
                        )
                        .map_err(db_error)?;
                        tx.commit().map_err(db_error)?;
                        Ok(json!({"ok": true, "id": id, "revision": next_rev, "wakeup_at": Value::Null}))
                    } else {
                        let delay_secs = body["delay_secs"]
                            .as_i64()
                            .unwrap_or(300)
                            .clamp(MIN_WAKEUP_DELAY_SECS, MAX_WAKEUP_DELAY_SECS);
                        let wakeup_at = body["wakeup_at"]
                            .as_i64()
                            .map(|t| t.clamp(now + MIN_WAKEUP_DELAY_SECS, now + MAX_WAKEUP_DELAY_SECS))
                            .unwrap_or(now + delay_secs);
                        let reason = body["reason"].as_str().unwrap_or("follow_up");
                        let sched_id = format!("wk_{}_{}", id, next_rev);
                        schedule_responsibility_job(
                            &tx,
                            &sched_id,
                            wakeup_at,
                            format!("Follow-up: {title}"),
                            format!(
                                "[responsibility:{id}:rev:{next_rev}] Follow up on \"{title}\" ({reason}). Check whether any change or action is needed. If nothing requires the owner's attention, reply SILENT_OK."
                            ),
                            origin_sid,
                        )?;
                        // Atomically replace any single pending wakeup for this responsibility.
                        tx.execute(
                            "UPDATE ui_responsibilities
                             SET wakeup_at=?, wakeup_reason=?, next_schedule_id=?, revision=?, updated_at=?
                             WHERE id=? AND revision=?",
                            params![wakeup_at, reason, sched_id, next_rev, now, id, expected_rev],
                        )
                        .map_err(db_error)?;
                        tx.commit().map_err(db_error)?;
                        Ok(json!({"ok": true, "id": id, "revision": next_rev, "wakeup_at": wakeup_at, "next_schedule_id": sched_id}))
                    }
                }
                "event" => {
                    let source_kind = body["source_kind"].as_str().unwrap_or("event");
                    let account_id = body["account_id"].as_str().unwrap_or("default");
                    let event_id = body["event_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| invalid("event_id is required"))?;
                    let (cur_rev, state, mon_src, old_sched_id, origin_sid, title) = load_responsibility_tx(&tx, id)?;
                    if matches!(state.as_str(), "resolved" | "cancelled") {
                        return Err((409, "Cannot deliver event to closed responsibility".into()));
                    }
                    // Fail-closed: verify active monitoring opt-in when monitoring_source is bound.
                    require_active_monitor_tx(&tx, mon_src.as_deref())?;
                    // Deduplicate per-responsibility so one source event can independently update
                    // multiple relevant responsibilities without dropping the second one.
                    let inserted = tx
                        .execute(
                            "INSERT OR IGNORE INTO ui_responsibility_events(responsibility_id,source_kind,account_id,event_id,seen_at)
                             VALUES (?,?,?,?,?)",
                            params![id, source_kind, account_id, event_id, now],
                        )
                        .map_err(db_error)?;
                    if inserted == 0 {
                        tx.commit().map_err(db_error)?;
                        return Ok(json!({"ok": true, "duplicate": true, "id": id, "revision": cur_rev}));
                    }
                    deactivate_schedule_tx(&tx, old_sched_id.as_deref())?;
                    let next_rev = cur_rev + 1;
                    let trigger_review = body["trigger_review"].as_bool().unwrap_or(true);
                    let ev_sched_id = if trigger_review {
                        let sid = format!("ev_{}_{}", id, next_rev);
                        schedule_responsibility_job(
                            &tx,
                            &sid,
                            now,
                            format!("Event review: {title}"),
                            format!(
                                "[responsibility:{id}:rev:{next_rev}:event:{event_id}] New {source_kind} event arrived for \"{title}\". Inspect the update and take the appropriate next step or reply SILENT_OK if no owner interruption is needed."
                            ),
                            origin_sid,
                        )?;
                        Some(sid)
                    } else {
                        None
                    };
                    tx.execute(
                        "UPDATE ui_responsibilities
                         SET revision=?, last_event_at=?, wakeup_at=?,
                             wakeup_reason=?, next_schedule_id=?, updated_at=?
                         WHERE id=?",
                        params![
                            next_rev,
                            now,
                            ev_sched_id.as_ref().map(|_| now),
                            if ev_sched_id.is_some() { "event_triggered_review" } else { "superseded_by_event" },
                            ev_sched_id,
                            now,
                            id
                        ],
                    )
                    .map_err(db_error)?;
                    tx.commit().map_err(db_error)?;
                    Ok(json!({
                        "ok": true,
                        "duplicate": false,
                        "id": id,
                        "revision": next_rev,
                        "invalidated_schedule_id": old_sched_id,
                        "review_schedule_id": ev_sched_id,
                    }))
                }
                "silent" => {
                    let expected_rev = body["expected_revision"].as_i64();
                    let changed = tx
                        .execute(
                            "UPDATE ui_responsibilities SET last_silent_check_at=?, updated_at=?
                             WHERE id=? AND (? IS NULL OR revision=?)",
                            params![now, now, id, expected_rev, expected_rev],
                        )
                        .map_err(db_error)?;
                    if changed == 0 {
                        return Err((409, "Responsibility not found or revision mismatch".into()));
                    }
                    tx.commit().map_err(db_error)?;
                    Ok(json!({"ok": true, "id": id, "silent": true, "checked_at": now}))
                }
                _ => Err((404, "Unknown responsibility action".into())),
            }
        }
        _ => Err((405, "Method not allowed".into())),
    })();
    crate::ui_channel_handoff::respond(request, result)
}

fn resolve_monitor_integration_id(db: &Database, source_kind: &str, account_id: &str) -> String {
    match source_kind {
        "email" if matches!(account_id, "primary" | "gmail") => db.lock().ok().and_then(|c| {
            // Prefer the owner's personal Gmail (never the dedicated assistant command mailbox).
            if let Some((owner_acct, _, _)) = crate::ui_email::paired_gmail_accounts(&c) {
                return Some(owner_acct);
            }
            crate::native_auth::account_ids(&c, "gmail").ok().and_then(|ids| ids.into_iter().next())
        }).unwrap_or_else(|| "gmail".into()),
        "calendar" if matches!(account_id, "primary" | "google-calendar") => "google-calendar".into(),
        _ => account_id.to_string(),
    }
}

fn fetch_monitor_item_ids(db: &Database, source_kind: &str, account_id: &str) -> Result<Vec<String>, String> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let iid = resolve_monitor_integration_id(db, source_kind, account_id);
    match source_kind {
        "email" => {
            let val = crate::native_auth::gmail_path_read(db, "main", &iid, "messages?maxResults=25&q=in:inbox", &cancel).map_err(|(_, m)| m)?;
            if val.get("recovery").is_some() { return Err(val["message"].as_str().unwrap_or("Gmail reconnect required").into()); }
            Ok(val["messages"].as_array().map(|a| a.iter().filter_map(|m| m["id"].as_str().map(str::to_string)).collect()).unwrap_or_default())
        }
        "calendar" => {
            let tmin = jiff::Timestamp::from_second(timestamp().saturating_sub(900)).ok().map(|t| format!("&timeMin={t}")).unwrap_or_default();
            let path = format!("calendars/primary/events?singleEvents=true&orderBy=startTime{tmin}&maxResults=25");
            let val = crate::native_auth::read(db, "main", &iid, &path, &cancel).map_err(|(_, m)| m)?;
            Ok(val["items"].as_array().map(|a| a.iter().filter_map(|e| {
                let id = e["id"].as_str()?;
                let upd = e["updated"].as_str().unwrap_or("");
                Some(if upd.is_empty() { id.into() } else { format!("{id}@{upd}") })
            }).collect()).unwrap_or_default())
        }
        _ => Ok(Vec::new()),
    }
}

fn ensure_default_monitor_responsibility(tx: &Connection, source_kind: &str, account_id: &str, now: i64) -> ApiResult<()> {
    let title = match source_kind { "email" => "Proactive Email Monitor", "calendar" => "Proactive Calendar Monitor", _ => return Ok(()) };
    let source_key = format!("{source_kind}:{account_id}");
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM ui_responsibilities WHERE monitoring_source=?1 AND state='open')", [&source_key], |r| r.get::<_, bool>(0)).map_err(db_error)? {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO ui_responsibilities(id,origin_session_id,title,state,revision,monitoring_source,updated_at)
         VALUES (?1,'owner',?2,'open',1,?3,?4)
         ON CONFLICT(id) DO UPDATE SET state='open', title=excluded.title, monitoring_source=excluded.monitoring_source,
           revision=ui_responsibilities.revision+1, updated_at=excluded.updated_at",
        params![format!("mon_{source_kind}_{account_id}"), title, source_key, now],
    ).map_err(db_error)?;
    Ok(())
}

pub(crate) fn apply_monitor_delta(
    db: &Database, source_kind: &str, account_id: &str, cadence_secs: i64,
    prev_cursor: Option<&str>, fetched: Result<Vec<String>, String>, now: i64,
) -> ApiResult<(String, usize)> {
    const EMPTY_CURSOR: &str = "__empty__";
    let resolved_iid = resolve_monitor_integration_id(db, source_kind, account_id);
    let next_check = now + cadence_secs.clamp(60, 86_400);
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let still_enabled: bool = tx.query_row(
        "SELECT enabled != 0 FROM ui_monitor_cursors WHERE source_kind=?1 AND account_id=?2",
        params![source_kind, account_id], |r| r.get(0),
    ).optional().map_err(db_error)?.unwrap_or(false);
    if !still_enabled { return Ok(("disabled".into(), 0)); }
    let (next_cursor, result_label, last_err, surfaced) = match fetched {
        Err(msg) => (None, "error", Some(msg), 0usize),
        Ok(ids) => {
            let (next_cursor, unseen) = match (source_kind == "calendar", prev_cursor.filter(|s| !s.is_empty())) {
                (true, prev) => {
                    let seen: std::collections::HashSet<&str> = prev.filter(|p| *p != EMPTY_CURSOR).map(|p| p.split(',').collect()).unwrap_or_default();
                    let unseen = if prev.is_none() { Vec::new() } else { ids.iter().filter(|id| !seen.contains(id.as_str())).cloned().collect() };
                    (Some(if ids.is_empty() { EMPTY_CURSOR.into() } else { ids.join(",") }), unseen)
                }
                (false, prev) => {
                    let newest = ids.first().cloned().or_else(|| Some(EMPTY_CURSOR.into()));
                    let unseen = match prev {
                        None => Vec::new(),
                        Some(EMPTY_CURSOR) => ids,
                        Some(p) => ids.into_iter().take_while(|id| id != p).collect(),
                    };
                    (newest, unseen)
                }
            };
            let source_key = format!("{source_kind}:{account_id}");
            let mut surfaced = 0usize;
            if unseen.is_empty() {
                tx.execute("UPDATE ui_responsibilities SET last_silent_check_at=?1, updated_at=?1 WHERE monitoring_source=?2 AND state='open'", params![now, source_key]).map_err(db_error)?;
            } else {
                ensure_default_monitor_responsibility(&tx, source_kind, account_id, now)?;
                let open_resps: Vec<(String, i64, Option<String>, String, String)> = crate::ui_channel_handoff::query_rows(
                    &tx, "SELECT id, revision, next_schedule_id, origin_session_id, title FROM ui_responsibilities WHERE monitoring_source=?1 AND state='open'",
                    [&source_key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?;
                for (resp_id, cur_rev, old_sid, origin_sid, title) in &open_resps {
                    let mut fresh = Vec::new();
                    for ev_id in &unseen {
                        if tx.execute(
                            "INSERT OR IGNORE INTO ui_responsibility_events(responsibility_id,source_kind,account_id,event_id,seen_at) VALUES (?1,?2,?3,?4,?5)",
                            params![resp_id, source_kind, account_id, ev_id, now],
                        ).map_err(db_error)? > 0 { fresh.push(ev_id.as_str()); }
                    }
                    if fresh.is_empty() { continue; }
                    if let Some(old_id) = old_sid { tx.execute("UPDATE ui_schedules SET active=0, next=NULL WHERE id=?1", [old_id]).map_err(db_error)?; }
                    let (next_rev, ev_list) = (cur_rev + 1, fresh.join(", "));
                    let sid = format!("ev_{resp_id}_{next_rev}");
                    let instruction = match (resp_id.starts_with("mon_"), source_kind) {
                        (true, "email") => format!("[responsibility:{resp_id}:rev:{next_rev}:events:{ev_list}] New Gmail message(s) on account '{resolved_iid}': {ev_list}. Read them; notify the owner concisely only if urgent, time-sensitive, or actionable, otherwise reply SILENT_OK."),
                        (true, "calendar") => format!("[responsibility:{resp_id}:rev:{next_rev}:events:{ev_list}] Upcoming Calendar update(s) on '{resolved_iid}': {ev_list}. Notify concisely only if prep or conflict attention is needed, otherwise reply SILENT_OK."),
                        _ => format!("[responsibility:{resp_id}:rev:{next_rev}:event:{ev_list}] New {source_kind} event on '{resolved_iid}' for \"{title}\". Inspect and act or reply SILENT_OK."),
                    };
                    schedule_responsibility_job(&tx, &sid, now, format!("Event review: {title}"), instruction, origin_sid.clone())?;
                    tx.execute(
                        "UPDATE ui_responsibilities SET revision=?1, last_event_at=?2, wakeup_at=?2, wakeup_reason='event_triggered_review', next_schedule_id=?3, updated_at=?2 WHERE id=?4",
                        params![next_rev, now, sid, resp_id],
                    ).map_err(db_error)?;
                    surfaced += 1;
                }
            }
            (next_cursor, if surfaced > 0 { "surfaced" } else { "silent" }, None, surfaced)
        }
    };
    tx.execute(
        "UPDATE ui_monitor_cursors SET cursor=COALESCE(?1, cursor), last_checked_at=?2, next_check_at=?3, last_error=?4, last_result=?5, updated_at=?2 WHERE source_kind=?6 AND account_id=?7",
        params![next_cursor, now, next_check, last_err, result_label, source_kind, account_id],
    ).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok((result_label.into(), surfaced))
}

fn tick_monitors(db: &Database, now: i64) -> ApiResult<()> {
    let due: Vec<(String, String, i64, Option<String>)> = {
        let c = db.lock().map_err(db_error)?;
        crate::ui_channel_handoff::query_rows(
            &c, "SELECT source_kind, account_id, cadence_secs, cursor FROM ui_monitor_cursors WHERE enabled=1 AND source_kind IN ('email','calendar') AND COALESCE(next_check_at,0) <= ?1 ORDER BY COALESCE(next_check_at,0) ASC LIMIT 8",
            [now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?
    };
    for (sk, acct, cad, prev) in due {
        let _ = apply_monitor_delta(db, &sk, &acct, cad, prev.as_deref(), fetch_monitor_item_ids(db, &sk, &acct), now);
    }
    Ok(())
}

pub(crate) fn handle_monitoring(
    mut request: Request,
    db: &Database,
) -> io::Result<()> {
    let now = timestamp();
    let method = request.method().clone();
    let result: ApiResult<Value> = (|| match method {
        Method::Get => {
            let c = db.lock().map_err(db_error)?;
            let rows = crate::ui_channel_handoff::query_rows(
                &c,
                "SELECT source_kind,account_id,enabled,cadence_secs,cursor,revision,revoked_at,updated_at,
                        last_checked_at,next_check_at,last_error,last_result
                 FROM ui_monitor_cursors ORDER BY source_kind, account_id",
                [],
                |r| {
                    let sk: String = r.get(0)?;
                    let acct: String = r.get(1)?;
                    let resolved = match sk.as_str() {
                        "email" if matches!(acct.as_str(), "primary" | "gmail") => crate::ui_email::paired_gmail_accounts(&c).map(|(a, e, _)| (a, Some(e))).unwrap_or_else(|| (acct.clone(), None)),
                        _ => (acct.clone(), None),
                    };
                    Ok(json!({
                        "source_kind": sk,
                        "account_id": acct,
                        "resolved_account": resolved.0,
                        "resolved_email": resolved.1,
                        "enabled": r.get::<_, i64>(2)? != 0,
                        "cadence_secs": r.get::<_, i64>(3)?,
                        "cursor": r.get::<_, Option<String>>(4)?,
                        "revision": r.get::<_, i64>(5)?,
                        "revoked_at": r.get::<_, Option<i64>>(6)?,
                        "updated_at": r.get::<_, i64>(7)?,
                        "last_checked_at": r.get::<_, Option<i64>>(8)?,
                        "next_check_at": r.get::<_, Option<i64>>(9)?,
                        "last_error": r.get::<_, Option<String>>(10)?,
                        "last_result": r.get::<_, Option<String>>(11)?,
                    }))
                },
            )?;
            Ok(json!({"ok": true, "monitors": rows}))
        }
        Method::Post => {
            let body = webui::body(&mut request).map_err(|_| invalid("Invalid JSON"))?;
            let source_kind = body["source_kind"]
                .as_str()
                .map(str::trim)
                .filter(|s| matches!(*s, "email" | "calendar" | "browser" | "files" | "github" | "messages" | "device"))
                .ok_or_else(|| invalid("Valid source_kind is required"))?;
            let account_id = body["account_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("account_id is required"))?;
            let enabled = body["enabled"]
                .as_bool()
                .ok_or_else(|| invalid("enabled boolean is required"))?;
            let cadence_secs = body["cadence_secs"].as_i64().unwrap_or(300).clamp(60, 86_400);
            let cursor = body["cursor"].as_str();
            let run_now = body["run_now"].as_bool().unwrap_or(false);
            let next_check_at = if enabled { Some(if run_now { now } else { now + cadence_secs }) } else { None };
            let mut c = db.lock().map_err(db_error)?;
            let tx = c.transaction().map_err(db_error)?;
            let revoked_at = if enabled { None } else { Some(now) };
            tx.execute(
                "INSERT INTO ui_monitor_cursors(source_kind,account_id,enabled,cadence_secs,cursor,revision,revoked_at,next_check_at,updated_at)
                 VALUES (?,?,?,?,?,1,?,?,?)
                 ON CONFLICT(source_kind,account_id) DO UPDATE SET
                   enabled=excluded.enabled,
                   cadence_secs=excluded.cadence_secs,
                   cursor=COALESCE(excluded.cursor, ui_monitor_cursors.cursor),
                   revision=ui_monitor_cursors.revision+1,
                   revoked_at=excluded.revoked_at,
                   next_check_at=excluded.next_check_at,
                   last_error=CASE WHEN excluded.enabled=0 THEN NULL ELSE ui_monitor_cursors.last_error END,
                   updated_at=excluded.updated_at",
                params![source_kind, account_id, if enabled { 1i64 } else { 0i64 }, cadence_secs, cursor, revoked_at, next_check_at, now],
            )
            .map_err(db_error)?;
            let mut cancelled_wakeups = 0usize;
            if enabled {
                ensure_default_monitor_responsibility(&tx, source_kind, account_id, now)?;
            } else {
                let source_key = format!("{source_kind}:{account_id}");
                tx.execute(
                    "UPDATE ui_schedules
                     SET active=0, next=NULL
                     WHERE id IN (
                         SELECT next_schedule_id FROM ui_responsibilities
                         WHERE monitoring_source=? AND next_schedule_id IS NOT NULL
                     )",
                    [&source_key],
                )
                .map_err(db_error)?;
                cancelled_wakeups = tx
                    .execute(
                        "UPDATE ui_responsibilities
                         SET wakeup_at=NULL, wakeup_reason='monitoring_revoked', next_schedule_id=NULL,
                             state=CASE WHEN id LIKE 'mon_%' AND state='open' THEN 'paused' ELSE state END,
                             revision=revision+1, updated_at=?
                         WHERE monitoring_source=? AND (wakeup_at IS NOT NULL OR next_schedule_id IS NOT NULL OR (id LIKE 'mon_%' AND state='open'))",
                        params![now, source_key],
                    )
                    .map_err(db_error)?;
            }
            let (rev, prev_cursor): (i64, Option<String>) = tx
                .query_row(
                    "SELECT revision, cursor FROM ui_monitor_cursors WHERE source_kind=? AND account_id=?",
                    params![source_kind, account_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(db_error)?;
            tx.commit().map_err(db_error)?;
            drop(c);
            let immediate_result = (enabled && run_now && matches!(source_kind, "email" | "calendar"))
                .then(|| apply_monitor_delta(db, source_kind, account_id, cadence_secs, prev_cursor.as_deref(), fetch_monitor_item_ids(db, source_kind, account_id), now).ok().map(|(r, _)| r))
                .flatten();
            Ok(json!({
                "ok": true,
                "source_kind": source_kind,
                "account_id": account_id,
                "enabled": enabled,
                "cadence_secs": cadence_secs,
                "revision": rev,
                "cancelled_wakeups": cancelled_wakeups,
                "checked_result": immediate_result,
            }))
        }
        _ => Err((405, "Use GET or POST".into())),
    })();
    crate::ui_channel_handoff::respond(request, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule_connection(directory: Option<&Path>) -> Connection {
        let c = match directory {
            Some(directory) => Connection::open(directory.join("native-chats.sqlite")),
            None => Connection::open_in_memory(),
        }.unwrap();
        c.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY AUTOINCREMENT,
            chat_id TEXT NOT NULL, request_id TEXT NOT NULL, message TEXT NOT NULL, answer TEXT,
            status TEXT NOT NULL, UNIQUE(chat_id,request_id));").unwrap();
        webui::initialize(&c).unwrap();
        c
    }

    #[test]
    fn transient_delivery_failures_stop_retrying_after_the_original_window() {
        for (code, elapsed, expected) in [
            (503, RETRY_WINDOW, "pending"), (503, RETRY_WINDOW + 1, "failed"),
            (409, 0, "failed"),
        ] {
            assert_eq!(delivery_result(Err::<(), _>((code, "failure".into())), 10 + elapsed, 10,
                |()| "sent"), (expected, Some("failure".into())));
        }
    }

    #[test]
    fn snooze_retries_return_the_original_schedule() {
        let mut c = schedule_connection(None);
        record_notification(&c, "notice", None, "reminder", "Title", "Body", "origin", None, "success", "normal", 1700000000).unwrap();
        let first = snooze(&mut c, "notice", 15, 1700000000).unwrap();
        let second = snooze(&mut c, "notice", 60, 1700000100).unwrap();
        assert_eq!(first, second);
        assert_eq!(c.query_row("SELECT COUNT(*) FROM ui_schedules", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(c.query_row("SELECT read_at FROM ui_notifications WHERE id='notice'", [], |r| r.get::<_, i64>(0)).unwrap(), 1700000000);
    }

    const CHAT: &str = "scheduled-resume-fixture";
    const ORIGINAL: &str = "scheduled";
    const RESUME: &str = "resume-report";

    #[test]
    fn admission_pins_a_named_default_in_the_run_and_chat() {
        let directory = tempfile::tempdir().unwrap();
        let connection = schedule_connection(Some(directory.path()));
        crate::ui_credentials::use_disposable_key(&connection).unwrap();
        let account = "9219f915b1b84bc7a42418bdddf6d238";
        let named = format!("connection/{account}/scheduled-fixture");
        crate::ui_store::put(&connection, "model-connection", account, json!({
            "id":account,"provider":"commandcode","custom_label":"Schedule test",
        })).unwrap();
        crate::ui_settings::save_secret(&connection, &format!("model-connection:{account}"), "disposable-test-key").unwrap();
        crate::ui_store::put(&connection, "model", "scheduled-fixture", json!({
            "id":"scheduled-fixture","provider":"commandcode","protocol":"openai_compat",
            "model":"scheduled-fixture","base_url":"https://api.commandcode.ai/provider/v1",
            "api_key_env":"CMD_API_KEY",
        })).unwrap();
        crate::ui_store::put(&connection, "setting", "roles", json!({"default":named})).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let result = execute(&db, directory.path(), &json!({"op":"run_now","job":{
            "name":"Nightly report","instruction":"Prepare a report.",
        }}), None, None).unwrap();
        assert!(result["job"]["model"].is_null());
        let id = result["job"]["id"].as_str().unwrap();
        assert!(settle_due(&db, directory.path(), id, timestamp()).unwrap().is_some());
        let connection = db.lock().unwrap();
        let (session, spec): (String, String) = connection.query_row(
            "SELECT chat_id,spec FROM ui_run_specs", [], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        let spec: Value = serde_json::from_str(&spec).unwrap();
        assert_eq!(spec["model"], named);
        assert_eq!(spec["model_chains"]["executor"], json!([named]));
        assert_eq!(crate::ui_store::get(&connection, "session-model", &session).unwrap().unwrap()["model"], named);
    }

    fn gmail_account(db: &Connection, revision: u64) {
        crate::ui_credentials::use_disposable_key(db).unwrap();
        crate::ui_credentials::oauth_store(db, "gmail", &json!({"access_token":"fixture-token"}), true, revision).unwrap();
        let authority = crate::ui_credentials::oauth_authority(db, "gmail").unwrap().unwrap();
        let account = crate::ui_credentials::save_account_metadata(
            db, "gmail", &json!({"email":"sender@example.test"}), revision,
        ).unwrap();
        crate::ui_store::put(db, "integration", "gmail", json!({
            "id":"gmail","account_ref":account,"agents":["main"],"write_agents":["main"],
            "authorization_id":authority,"send_authority":authority
        })).unwrap();
    }

    fn occurrence(db: &Connection, turn: &str, binding: &str) {
        db.execute(
            "INSERT INTO ui_schedule_runs(schedule_id,due,due_local,session,request,turn,name,binding,delivery,channel,reason)
             VALUES ('report',10,'2026-12-03T20:00:00-07:00',?1,?2,?3,'Report',?4,'failed','email','interrupted')",
            params![CHAT,ORIGINAL,turn,binding],
        ).unwrap();
    }

    fn binding(db: &Connection) -> String {
        let mut binding: Value = serde_json::from_str(&gmail_send::scheduled_binding(
            db, Some(&ScheduledAddress { account: None, to: Some("recipient@example.test".into()) }),
        ).unwrap()).unwrap();
        binding["required_attachments"] = json!(["brief.html"]);
        binding.to_string()
    }

    #[test]
    fn uncertain_email_without_a_saved_send_remains_uncertain() {
        let fixture = crate::audited_session_tests::Fixture::for_chat(CHAT);
        let turn = webui::turn_id(CHAT, ORIGINAL);
        let binding = {
            let db = fixture.db.lock().unwrap();
            gmail_account(&db, 0);
            let binding = binding(&db);
            occurrence(&db, &turn, &binding);
            db.execute("UPDATE ui_schedule_runs SET delivery='uncertain' WHERE turn=?", [&turn]).unwrap();
            db.execute("INSERT INTO native_chat_turns VALUES (1,?1,?2,'Report','Ready','completed')",
                params![CHAT,ORIGINAL]).unwrap();
            binding
        };
        recheck_email_delivery(&fixture.db, &turn, &binding, 42).unwrap();
        let db = fixture.db.lock().unwrap();
        assert_eq!(email_delivery_status(&db, CHAT, &turn).unwrap().unwrap()["state"], "uncertain");
        assert!(crate::ui_store::get(&db, gmail_send::KIND, &gmail_send::scheduled_id(&turn)).unwrap().is_none());
    }

    #[test]
    fn scheduled_email_resume_uses_completed_successor_and_one_original_review() {
        let fixture = crate::audited_session_tests::Fixture::for_chat(CHAT);
        let original_turn = webui::turn_id(CHAT, ORIGINAL);
        let result_turn = webui::turn_id(CHAT, RESUME);
        let workspace = crate::ui_workspace::open_for_chat(&fixture.db, CHAT).unwrap();
        let summary = workspace.write("outputs/brief.html", b"<h1>Saved report</h1>").unwrap();
        let original_pdf = workspace.write("outputs/brief.pdf", b"%PDF-1.7 original").unwrap();
        let extra = workspace.write("outputs/extra.html", b"<h1>Local draft</h1>").unwrap();
        let summary_hash = summary.sha256.clone();
        crate::ui_workspace::register_changes(&fixture.db, CHAT, &original_turn, &[summary, original_pdf, extra]).unwrap();
        let replaced_pdf = workspace.write("outputs/brief.pdf", b"%PDF-1.7 unrelated revision").unwrap();
        crate::ui_workspace::register_changes(&fixture.db, CHAT, &webui::turn_id(CHAT, "unrelated"), &[replaced_pdf]).unwrap();
        let binding = {
            let db = fixture.db.lock().unwrap();
            gmail_account(&db, 0);
            let mut binding: Value = serde_json::from_str(&binding(&db)).unwrap();
            binding["required_attachments"] = json!(["brief.html", "brief.pdf"]);
            binding["exact_attachments"] = json!(true);
            let binding = binding.to_string();
            occurrence(&db, &original_turn, &binding);
            db.execute_batch(
                "INSERT INTO native_chat_turns VALUES
                 (1,'scheduled-resume-fixture','scheduled','Report',NULL,'failed'),
                 (2,'scheduled-resume-fixture','resume-report','Resume task',NULL,'running')",
            ).unwrap();
            continue_email_result(&db, CHAT, "unrelated", RESUME).unwrap();
            assert_eq!(email_result_source(&db, &original_turn, CHAT, ORIGINAL).unwrap().1, ORIGINAL);
            assert_eq!(crate::native_media::turn_artifacts(&db, CHAT, &result_turn).unwrap(), json!([]));
            continue_email_result(&db, CHAT, ORIGINAL, RESUME).unwrap();
            assert_eq!(email_result_source(&db, &original_turn, CHAT, ORIGINAL).unwrap(),
                (result_turn.clone(), RESUME.to_owned()));
            assert_eq!(crate::native_media::turn_artifacts(&db, CHAT, &result_turn).unwrap(),
                json!(["workspace/outputs/brief.html"]));
            binding
        };

        let deliver = || gmail_send::scheduled_delivery(
            &fixture.db, &original_turn, CHAT, ORIGINAL, "Report", &binding, false, None,
        ).unwrap();
        assert_eq!(deliver(), "pending");
        let file = workspace.write("outputs/brief.pdf", b"%PDF-1.7 recovered report").unwrap();
        let pdf_hash = file.sha256.clone();
        crate::ui_workspace::register_changes(&fixture.db, CHAT, &result_turn, &[file]).unwrap();
        {
            let db = fixture.db.lock().unwrap();
            db.execute("UPDATE native_chat_turns SET status='completed',answer='Recovered result' WHERE request_id=?", [RESUME]).unwrap();
        }
        assert_eq!(deliver(), "pending_review");
        assert_eq!(deliver(), "pending_review");
        relay_delivery(&fixture.db, timestamp() + POLL_INTERVAL, true).unwrap();

        let db = fixture.db.lock().unwrap();
        assert_eq!(email_delivery_status(&db, CHAT, &result_turn).unwrap().unwrap()["state"], "pending_review");
        assert_eq!(email_delivery_status(&db, CHAT, "unrelated").unwrap(), None);
        let id = gmail_send::scheduled_id(&original_turn);
        let output: Value = serde_json::from_str(&crate::ui_settings::secret(&db, &id).unwrap()).unwrap();
        assert_eq!(output["body"], "Recovered result");
        assert_eq!(output["attachments"].as_array().unwrap().len(), 2);
        assert_eq!(output["attachments"][0]["path"], "workspace/outputs/brief.html");
        assert_eq!(output["attachments"][0]["sha256"], summary_hash);
        assert_eq!(output["attachments"][1]["path"], "workspace/outputs/brief.pdf");
        assert_eq!(output["attachments"][1]["sha256"], pdf_hash);
        assert_eq!(output["attachments"][1]["require_pdf"], true);
        assert!(crate::ui_store::get(&db, gmail_send::KIND, &gmail_send::scheduled_id(&result_turn)).unwrap().is_none());
        continue_email_result(&db, CHAT, RESUME, "retry-after-queue").unwrap();
        assert_eq!(email_result_source(&db, &original_turn, CHAT, ORIGINAL).unwrap().1, RESUME);
    }

    #[test]
    fn scheduled_email_resume_does_not_inherit_a_reconnected_sender() {
        let fixture = crate::audited_session_tests::Fixture::for_chat(CHAT);
        let db = fixture.db.lock().unwrap();
        gmail_account(&db, 0);
        let turn = webui::turn_id(CHAT, ORIGINAL);
        occurrence(&db, &turn, &binding(&db));
        gmail_account(&db, 1);

        continue_email_result(&db, CHAT, ORIGINAL, RESUME).unwrap();
        assert_eq!(email_result_source(&db, &turn, CHAT, ORIGINAL).unwrap().1, ORIGINAL);
        assert_eq!(db.query_row("SELECT delivery FROM ui_schedule_runs WHERE turn=?", [&turn],
            |row| row.get::<_, String>(0)).unwrap(), "failed");
    }

    #[test]
    fn relative_reminder_fires_without_llm_and_supports_pause_resume() {
        let directory = tempfile::tempdir().unwrap();
        let connection = schedule_connection(Some(directory.path()));
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let created = execute(
            &db,
            directory.path(),
            &json!({
                "op": "create",
                "job": {
                    "name": "Submit expense report",
                    "instruction": "Upload receipts before 5pm",
                    "kind": "reminder",
                    "delay_minutes": 10,
                    "delivery": "chat",
                }
            }),
            None,
            Some(("origin-chat-1", "turn-1")),
        )
        .unwrap();
        let id = created["job"]["id"].as_str().unwrap().to_owned();
        assert_eq!(created["job"]["kind"], "reminder");
        assert_eq!(created["job"]["origin_session_id"], "origin-chat-1");

        // Pause and resume round-trip
        let paused = execute(
            &db,
            directory.path(),
            &json!({"op": "pause", "id": id, "expected_revision": 1}),
            None,
            None,
        )
        .unwrap();
        assert_eq!(paused["job"]["active"], false);

        let resumed = execute(
            &db,
            directory.path(),
            &json!({"op": "resume", "id": id, "expected_revision": 2}),
            None,
            None,
        )
        .unwrap();
        assert_eq!(resumed["job"]["active"], true);

        // Fire the due reminder directly via settle_due (no LLM turn should be admitted).
        let due = {
            let c = db.lock().unwrap();
            c.query_row("SELECT next FROM ui_schedules WHERE id=?", [&id], |r| r.get::<_, i64>(0)).unwrap()
        };
        let mut stream = crate::ui_global_events::reader_at_head();
        let admitted = settle_due(&db, directory.path(), &id, due + 1).unwrap();
        assert!(admitted.is_none(), "reminders must fire without an LLM turn");

        let mut bytes = vec![0; 64 * 1024];
        let len = std::io::Read::read(&mut stream, &mut bytes).unwrap();
        let events = std::str::from_utf8(&bytes[..len]).unwrap();
        assert!(events.contains("event: notification\ndata: {"));
        assert!(events.contains("\"session_id\":\"origin-chat-1\""));

        let c = db.lock().unwrap();
        let (title, body, origin, kind): (String, String, String, String) = c
            .query_row(
                "SELECT title,body,origin_session_id,kind FROM ui_notifications WHERE schedule_id=?",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(title, "Submit expense report");
        assert_eq!(body, "Upload receipts before 5pm");
        assert_eq!(origin, "origin-chat-1");
        assert_eq!(kind, "reminder");
    }

    #[test]
    fn completed_chat_morning_brief_emits_notification_and_marks_delivered() {
        let directory = tempfile::tempdir().unwrap();
        let connection = schedule_connection(Some(directory.path()));
        connection.execute(
            "INSERT INTO ui_schedule_runs(schedule_id,due,due_local,session,request,turn,name,delivery,channel)
             VALUES ('brief-1',1700000000,'2026-12-07T08:00:00-07:00','scheduled-brief','scheduled-brief','turn-brief','Morning Brief','chat','chat')",
            [],
        ).unwrap();
        connection.execute(
            "INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status)
             VALUES ('scheduled-brief','scheduled-brief','Compile brief','Top 3 priorities for today.','completed')",
            [],
        ).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        notify_completed_runs(&db, 1700000100).unwrap();

        let c = db.lock().unwrap();
        let (title, body, session_id, status): (String, String, Option<String>, String) = c
            .query_row(
                "SELECT title,body,session_id,status FROM ui_notifications WHERE id='turn-brief'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(title, "Morning Brief");
        assert_eq!(body, "Top 3 priorities for today.");
        assert_eq!(session_id.as_deref(), Some("scheduled-brief"));
        assert_eq!(status, "success");
        let delivery: String = c
            .query_row("SELECT delivery FROM ui_schedule_runs WHERE turn='turn-brief'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(delivery, "delivered");
    }

    #[test]
    fn relay_preserves_retryable_delivery_error_and_describe_surfaces_binding_warning() {
        let fixture = crate::audited_session_tests::Fixture::for_chat("scheduled-retry-diag");
        let binding = json!({
            "pair": "pair-1",
            "account": "gmail-bot",
            "to": "owner@example.com",
            "gmail_reply": {"id": "t1", "parent": "<m1@example.com>", "subject": "Daily Brief", "references": []},
        })
        .to_string();
        let now = timestamp();
        {
            let c = fixture.db.lock().unwrap();
            crate::ui_store::put(
                &c,
                "gmail-command-channel",
                "home",
                json!({
                    "id": "pair-1",
                    "owner": {"account": "gmail", "address": "owner@example.com", "authority": "auth-o"},
                    "mailbox": {"account": "gmail-bot", "address": "bot@example.com", "authority": "auth-b"},
                    "enabled": false,
                    "started": now * 1000,
                }),
            )
            .unwrap();
            c.execute(
                "INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status)
                 VALUES ('scheduled-retry-diag','scheduled-retry-diag','Run','Completed report','completed')",
                [],
            )
            .unwrap();
            let turn = webui::turn_id("scheduled-retry-diag", "scheduled-retry-diag");
            c.execute(
                "INSERT INTO ui_schedule_runs(schedule_id,due,due_local,session,request,turn,name,binding,delivery,channel,poll_after)
                 VALUES ('sched-diag',?,'2026-12-08T08:00:00-07:00','scheduled-retry-diag','scheduled-retry-diag',?,'Daily Brief',?,'pending','email',0)",
                params![now, turn, binding],
            )
            .unwrap();
            let warning = crate::ui_email::scheduled_binding_warning(&c, &binding);
            assert_eq!(warning.as_deref(), Some("Email commands are paused."));
        }
        relay_delivery(&fixture.db, now + 10, true).unwrap();
        let c = fixture.db.lock().unwrap();
        let turn = webui::turn_id("scheduled-retry-diag", "scheduled-retry-diag");
        let (delivery, reason): (String, Option<String>) = c
            .query_row(
                "SELECT delivery, reason FROM ui_schedule_runs WHERE turn=?",
                [&turn],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(delivery, "pending");
        assert_eq!(reason.as_deref(), Some("Email commands are paused."));
        let stale_binding = binding.replace("pair-1", "pair-old");
        assert_eq!(
            crate::ui_email::scheduled_binding_warning(&c, &stale_binding).as_deref(),
            Some("This schedule’s Gmail pairing changed.")
        );
    }

    #[test]
    fn health_sweep_reports_failed_delivery_and_broken_monitor_once() {
        let c = schedule_connection(None);
        c.execute_batch("INSERT INTO ui_schedule_runs(schedule_id,due,due_local,session,request,turn,name,delivery,channel,reason)
             VALUES ('vocab',1700000000,'08:00','scheduled-v','scheduled-v','turn-v','Daily Vocab','failed','email','Connect and verify the selected Gmail account first.');
             INSERT INTO ui_monitor_cursors(source_kind,account_id,enabled,cadence_secs,revision,updated_at,last_result,last_error)
             VALUES ('email','primary',1,300,1,0,'error','OAuth grant needs reconnection');").unwrap();
        let db = crate::agent_host::DatabaseState::open(c).unwrap();
        for _ in 0..2 { notify_health_failures(&db, 1700000100).unwrap(); }
        let rows = crate::ui_channel_handoff::query_rows(&db.lock().unwrap(), "SELECT id,body,priority FROM ui_notifications ORDER BY id", [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).unwrap();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows[0].0.starts_with("monerr:email:primary:") && rows[1].0.starts_with("vocab:delivery:"));
        assert!(rows[1].1.contains("Connect and verify") && rows.iter().all(|r| r.2 == "important"));
    }

    #[test]
    fn p1_monitor_delta_records_errors_silent_checks_and_supersedes_open_responsibility_timer() {
        let fixture = crate::audited_session_tests::Fixture::for_chat("sess_1");
        let now = 1_760_000_000i64;
        {
            let c = fixture.db.lock().unwrap();
            c.execute("INSERT INTO ui_monitor_cursors(source_kind,account_id,enabled,cadence_secs,cursor,revision,updated_at) VALUES ('email','primary',1,300,NULL,1,?1)", [now]).unwrap();
            c.execute("INSERT INTO ui_responsibilities(id,origin_session_id,title,state,revision,wakeup_at,wakeup_reason,next_schedule_id,monitoring_source,updated_at) VALUES ('resp_sup_1','sess_1','Supplier quote follow-up','open',1,?1,'timer','wk_old_1','email:primary',?2)", params![now + 3600, now]).unwrap();
            schedule_responsibility_job(&c, "wk_old_1", now + 3600, "Timer".into(), "Check".into(), "sess_1".into()).unwrap();
        }
        assert_eq!(apply_monitor_delta(&fixture.db, "email", "primary", 300, None, Err("OAuth token expired".into()), now).unwrap(), ("error".into(), 0));
        assert_eq!(apply_monitor_delta(&fixture.db, "email", "primary", 300, None, Ok(vec!["msg_100".into(), "msg_99".into()]), now + 300).unwrap(), ("silent".into(), 0));
        assert_eq!(apply_monitor_delta(&fixture.db, "email", "primary", 300, Some("msg_100"), Ok(vec!["msg_101".into(), "msg_100".into()]), now + 600).unwrap(), ("surfaced".into(), 1));
        let c = fixture.db.lock().unwrap();
        assert_eq!(c.query_row("SELECT active FROM ui_schedules WHERE id='wk_old_1'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(c.query_row("SELECT revision, next_schedule_id FROM ui_responsibilities WHERE id='resp_sup_1'", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))).unwrap(), (2, Some("ev_resp_sup_1_2".into())));
        assert_eq!(c.query_row("SELECT cursor, last_result, last_error FROM ui_monitor_cursors WHERE source_kind='email' AND account_id='primary'", [], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))).unwrap(), (Some("msg_101".into()), Some("surfaced".into()), None));
    }

    #[test]
    fn monitor_auto_responsibility_empty_bootstrap_calendar_reschedule_and_disable_race() {
        let fixture = crate::audited_session_tests::Fixture::for_chat("sess_mon");
        let now = 1_760_000_000i64;
        fixture.db.lock().unwrap().execute(
            "INSERT INTO ui_monitor_cursors(source_kind,account_id,enabled,cadence_secs,cursor,revision,updated_at) VALUES ('email','primary',1,300,NULL,1,?1),('calendar','primary',1,300,NULL,1,?1)",
            [now],
        ).unwrap();
        // Empty inbox baseline -> 2 unseen emails auto-create mon_email_primary & batch into 1 review turn.
        assert_eq!(apply_monitor_delta(&fixture.db, "email", "primary", 300, None, Ok(vec![]), now).unwrap(), ("silent".into(), 0));
        let cur: String = fixture.db.lock().unwrap().query_row("SELECT cursor FROM ui_monitor_cursors WHERE source_kind='email'", [], |r| r.get(0)).unwrap();
        assert_eq!(apply_monitor_delta(&fixture.db, "email", "primary", 300, Some(&cur), Ok(vec!["m2".into(), "m1".into()]), now + 300).unwrap(), ("surfaced".into(), 1));
        assert_eq!(fixture.db.lock().unwrap().query_row("SELECT COUNT(*) FROM ui_responsibility_events WHERE responsibility_id='mon_email_primary'", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        // Calendar reschedule of 2nd event surfaces while 1st unchanged; disabled monitor ignores fetch.
        assert_eq!(apply_monitor_delta(&fixture.db, "calendar", "primary", 300, None, Ok(vec!["ev1@t1".into(), "ev2@t1".into()]), now).unwrap(), ("silent".into(), 0));
        let cal_cur: String = fixture.db.lock().unwrap().query_row("SELECT cursor FROM ui_monitor_cursors WHERE source_kind='calendar'", [], |r| r.get(0)).unwrap();
        assert_eq!(apply_monitor_delta(&fixture.db, "calendar", "primary", 300, Some(&cal_cur), Ok(vec!["ev1@t1".into(), "ev2@t2".into()]), now + 300).unwrap(), ("surfaced".into(), 1));
        fixture.db.lock().unwrap().execute("UPDATE ui_monitor_cursors SET enabled=0 WHERE source_kind='email'", []).unwrap();
        assert_eq!(apply_monitor_delta(&fixture.db, "email", "primary", 300, Some("m2"), Ok(vec!["m3".into(), "m2".into()]), now + 600).unwrap(), ("disabled".into(), 0));
    }
}
