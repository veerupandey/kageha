//! One scheduler per authenticated backend. Personal is a delivery adapter.
use crate::{
    gmail_send::{self, ScheduledAddress},
    schedule_timing::{Cadence, Timing},
    ui_capture_devices::{self, Capture},
    ui_store::{db_error, ApiResult},
    webui::{self, Database},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tiny_http::{Method, Request};

const RETRY_WINDOW: i64 = 30 * 60;
const POLL_INTERVAL: i64 = 15;
const TIMEZONE_SETTING: &str = "schedule-timezone";

fn timezone_preference(db: &Connection) -> ApiResult<Value> {
    if let Some(saved) = crate::ui_store::get(db, "setting", TIMEZONE_SETTING).map_err(db_error)? {
        return Ok(json!({"timezone":saved["timezone"],"source":"saved"}));
    }
    let mut query = db.prepare(
        "SELECT DISTINCT json_extract(definition,'$.timing.timezone') FROM ui_schedules
         WHERE active=1 AND json_extract(definition,'$.timing.cadence')!='once'
           AND (json_extract(binding,'$.owner')=1 OR json_type(binding,'$.gmail_reply')='object')
         LIMIT 2",
    ).map_err(db_error)?;
    let prior = query.query_map([], |row| row.get::<_, String>(0)).map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)?;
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
    Sms,
    Email,
}

impl Delivery {
    fn channel(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Imessage => "imessage",
            Self::Whatsapp => "whatsapp",
            Self::Sms => "sms",
            Self::Email => "email",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Job {
    name: String,
    #[serde(default)]
    instruction: String,
    timing: Timing,
    #[serde(default)]
    delivery: Delivery,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    inline_report: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    media_followup: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_pdfs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_attachments: Vec<String>,
    #[serde(default)]
    knowledge_bases: Vec<String>,
    capture: Option<Capture>,
    email: Option<ScheduledAddress>,
    team_id: Option<String>,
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
           PRIMARY KEY(schedule_id,due));
         CREATE INDEX IF NOT EXISTS ui_schedule_delivery ON ui_schedule_runs(delivery,poll_after);
         CREATE TABLE IF NOT EXISTS ui_schedule_receipts(
           id TEXT PRIMARY KEY, arguments TEXT NOT NULL, result TEXT NOT NULL);",
    )?;
    let has_channel: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ui_schedule_runs') WHERE name='channel')",
        [],
        |row| row.get(0),
    )?;
    if !has_channel {
        db.execute(
            "ALTER TABLE ui_schedule_runs ADD COLUMN channel TEXT NOT NULL DEFAULT 'imessage'",
            [],
        )?;
    }
    let has_continuation: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ui_schedule_runs') WHERE name='continued_request')",
        [],
        |row| row.get(0),
    )?;
    if !has_continuation {
        db.execute("ALTER TABLE ui_schedule_runs ADD COLUMN continued_request TEXT", [])?;
    }
    crate::ui_media_queue::initialize(db)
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
         AND delivery IN ('pending','failed')
         AND NOT EXISTS(SELECT 1 FROM ui_scheduled_captures c WHERE c.turn=ui_schedule_runs.turn)",
        params![session,previous_request],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(db_error)?;
    let Some((turn, binding)) = row else { return Ok(()) };
    let available = crate::ui_email::scheduled_result_can_continue(db, &turn, &binding)
        .unwrap_or_else(|| gmail_send::scheduled_result_can_continue(db, &turn, &binding));
    if available? {
        db.execute(
            "UPDATE ui_schedule_runs SET continued_request=?,delivery='pending',reason=NULL,poll_after=?
             WHERE session=? AND turn=?",
            params![next_request,timestamp(),session,turn],
        ).map_err(db_error)?;
    }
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

fn describe(current: &Schedule, job: &Job) -> Value {
    json!({
        "id":current.id, "revision":current.revision, "active":current.active,
        "next_run":current.next.and_then(|at|job.timing.local_time(at)),
        "name":job.name, "instruction":job.instruction, "timing":job.timing,
        "delivery":job.delivery, "knowledge_bases":job.knowledge_bases, "capture":job.capture,
        "email":job.email, "inline_report":job.inline_report, "media_followup":job.media_followup,
        "required_pdfs":job.required_pdfs, "required_attachments":job.required_attachments, "team_id":job.team_id,
        "email_destination":current.binding.as_deref().filter(|_| job.delivery == Delivery::Email)
            .and_then(|binding| crate::ui_email::scheduled_destination(binding).or_else(|| gmail_send::scheduled_destination(binding))),
    })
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
        jobs.push(describe(&row, &definition(&row)?));
    }
    Ok(json!({"jobs":jobs}))
}

fn status(db: &Connection, id: &str) -> ApiResult<Value> {
    let current = schedule(db, id)?;
    let mut query = db
        .prepare(
            "SELECT r.due_local,r.session,r.turn,r.missed,r.reason,r.delivery,n.status,
                    c.turn,d.label,c.captured_at,r.channel,r.continued_request
         FROM ui_schedule_runs r LEFT JOIN native_chat_turns n
         ON n.chat_id=r.session AND n.request_id=COALESCE(r.continued_request,r.request)
         LEFT JOIN ui_scheduled_captures c ON c.turn=r.turn
         LEFT JOIN ui_capture_devices d ON d.id=c.device
         WHERE r.schedule_id=? ORDER BY r.due DESC LIMIT 20",
        )
        .map_err(db_error)?;
    let job = definition(&current)?;
    let runs = query
        .query_map([id], |r| {
            let missed = r.get::<_, bool>(3)?;
            let session = r.get::<_, String>(1)?;
            let state = r.get::<_, Option<String>>(6)?;
            let awaiting_capture = state.is_none() && r.get::<_,Option<String>>(7)?.is_some();
            let waiting = state.as_deref() == Some("running") &&
                crate::ui_approvals::pending(db, &session)?.is_some();
            let delivery = r.get::<_, String>(5)?;
            let review = (delivery == "pending_review" && r.get::<_, String>(10)? == "email")
                .then(|| r.get::<_, String>(2).map(|turn| gmail_send::scheduled_id(&turn)))
                .transpose()?;
            let turn = r.get::<_, String>(2)?;
            let result_turn = r.get::<_, Option<String>>(11)?
                .map(|request| webui::turn_id(&session, &request))
                .unwrap_or_else(|| turn.clone());
            Ok(json!({
                "scheduled_for":r.get::<_,String>(0)?,
                "session_id":(!missed && state.is_some()).then_some(&session),
                "turn_id":(!missed && state.is_some()).then_some(&result_turn),
                "state":if missed {"missed"} else if waiting {"waiting_for_owner"} else if awaiting_capture {"waiting_for_device"} else { state.as_deref().unwrap_or("waiting") },
                "device":r.get::<_,Option<String>>(8)?,
                "captured_at":r.get::<_,Option<i64>>(9)?.and_then(|value| chrono::DateTime::from_timestamp(value,0)).map(|value|value.to_rfc3339()),
                "reason":r.get::<_,Option<String>>(4)?,
                "delivery_state":delivery,
                "email_review_id":review,
                "media":crate::ui_media_queue::status(db, &turn)?,
            }))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok(json!({"job":describe(&current,&job),"runs":runs}))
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

fn personal_binding(delivery: Delivery, capture: bool) -> ApiResult<String> {
    personal(&json!({"op":"binding","channel":delivery.channel(),"capture":capture}))?["binding"]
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
        return ui_capture_devices::devices(&*db.lock().map_err(db_error)?);
    }
    if op == "teams" {
        return crate::ui_team_dispatch::list(db);
    }
    if op == "list" {
        return list(&*db.lock().map_err(db_error)?);
    }
    if op == "status" {
        return status(
            &*db.lock().map_err(db_error)?,
            id.ok_or_else(|| invalid("Supply the scheduled job ID"))?,
        );
    }
    if !matches!(op, "create" | "run_now" | "update" | "cancel") {
        return Err(invalid(
            "Use create, run_now, list, status, update, cancel, devices, teams, or preferences",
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
            let capture_pending = op == "cancel" && !current.active && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM ui_schedule_runs r JOIN ui_scheduled_captures c ON c.turn=r.turn
                  WHERE r.schedule_id=? AND r.missed=0 AND c.captured_at IS NULL)",
                [&current.id], |row|row.get::<_,bool>(0),
            ).map_err(db_error)?;
            if arguments["expected_revision"].as_i64() != Some(current.revision)
                || (!current.active && !capture_pending)
            {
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
    if op != "cancel" {
        let changes = arguments["job"]
            .as_object()
            .ok_or_else(|| invalid("Supply the job settings"))?;
        let fields = draft.as_object_mut().unwrap();
        for (name, value) in changes {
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
    }
    if op == "run_now" {
        if draft.get("timing").is_some() {
            return Err(invalid("Omit timing when starting a one-off job now"));
        }
        let current = chrono::DateTime::from_timestamp(now, 0)
            .ok_or_else(|| invalid("Invalid current time"))?;
        draft["timing"] = serde_json::to_value(Timing {
            cadence: Cadence::Once,
            timezone: "UTC".into(),
            time: current.format("%H:%M").to_string(),
            start_date: Some(current.date_naive()),
        })
        .map_err(db_error)?;
    }
    if op == "create" {
        if let Some(timing) = draft.get_mut("timing").and_then(Value::as_object_mut) {
            if !timing.contains_key("timezone") {
                let c = db.lock().map_err(db_error)?;
                let preference = timezone_preference(&c)?;
                let name = preference["timezone"].as_str().ok_or_else(|| {
                    invalid("No default time zone is known. Ask which time zone to use.")
                })?;
                timing.insert("timezone".into(), json!(name));
            }
        }
    }
    let mut job: Job = serde_json::from_value(draft).map_err(|error| invalid(error.to_string()))?;
    job.name = job.name.trim().to_owned();
    job.instruction = job.instruction.trim().to_owned();
    if let Some(capture) = &job.capture {
        if job.team_id.is_some() {
            return Err(invalid(
                "App capture jobs run on an enrolled device. Choose a team for a report job.",
            ));
        }
        if job.instruction.is_empty() {
            job.instruction = format!("Capture {}", capture.app_id);
        }
    }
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
    if op != "cancel" {
        if !job.required_pdfs.is_empty() || !job.required_attachments.is_empty() {
            if job.delivery != Delivery::Email || job.capture.is_some() || job.media_followup {
                return Err(invalid("Required attachments are for scheduled email reports without additional media"));
            }
            if !job.required_pdfs.is_empty() && !job.required_attachments.is_empty() {
                return Err(invalid("Use either required_attachments or required_pdfs"));
            }
            gmail_send::validate_required_pdfs(&job.required_pdfs).map_err(invalid)?;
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
    let timing_changed = op == "create" || arguments["job"].get("timing").is_some();
    let next = if op == "cancel" {
        None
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
    let binding = if job.delivery == Delivery::Chat || op == "cancel" {
        None
    } else {
        let available = if job.delivery == Delivery::Email {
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
        } else {
            personal_binding(job.delivery, job.capture.is_some())?
        };
        if let Some(previous) = old.as_ref().and_then(|job| job.binding.as_ref()) {
            if available != *previous
                && arguments["job"].get("delivery").is_none()
                && !(job.delivery == Delivery::Email && arguments["job"].get("email").is_some())
            {
                return Err((409, "The paired delivery account changed. Select the delivery channel again to use the current account.".into()));
            }
        }
        if job.media_followup && (job.delivery != Delivery::Email || job.capture.is_some()
            || !crate::ui_media_queue::owner_email(&available)) {
            return Err(invalid("Video follow-ups require a report scheduled to the verified owner's Gmail."));
        }
        Some(available)
    };
    if op != "cancel" && job.media_followup && binding.is_none() {
        return Err(invalid("Video follow-ups require a report scheduled to the verified owner's Gmail."));
    }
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
    if op != "cancel" {
        if let Some(capture) = &job.capture {
            ui_capture_devices::validate(&tx, capture)?;
        }
    }
    if let Some(old) = old {
        let changed = tx
            .execute(
                "UPDATE ui_schedules SET revision=revision+1,active=?,next=?,definition=?,binding=?
             WHERE id=? AND revision=?",
                params![
                    op != "cancel",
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
        tx.execute(
            "DELETE FROM ui_scheduled_captures WHERE NOT EXISTS(
          SELECT 1 FROM ui_schedule_runs WHERE turn=ui_scheduled_captures.turn)",
            [],
        )
        .map_err(db_error)?;
        tx.execute(
            "DELETE FROM ui_capture_attempts WHERE NOT EXISTS(
          SELECT 1 FROM ui_scheduled_captures WHERE turn=ui_capture_attempts.turn)",
            [],
        )
        .map_err(db_error)?;
    } else {
        tx.execute(
            "INSERT INTO ui_schedules VALUES (?,1,1,?,?,?)",
            params![schedule_id, next, definition, binding],
        )
        .map_err(db_error)?;
    }
    let result = json!({"job":describe(&schedule(&tx, &schedule_id)?, &job)});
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
        Method::Get => db.lock().map_err(db_error).and_then(|db| list(&db)),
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
    match result {
        Ok(value) => crate::server::response(request, 200, value),
        Err((code, error)) => crate::server::response(request, code, json!({"error":error})),
    }
    Ok(())
}

pub(crate) fn is_scheduled(db: &Connection, chat: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_schedule_runs WHERE session=?)",
        [chat],
        |row| row.get(0),
    )
}

struct Occurrence {
    session: String,
    request: String,
    turn: String,
}

fn occurrence(id: &str, due: i64) -> Occurrence {
    let hash = webui::turn_id(id, &due.to_string());
    let session = format!("scheduled-{hash}");
    let request = session.clone();
    let turn = webui::turn_id(&session, &request);
    Occurrence {
        session,
        request,
        turn,
    }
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
        let chains = kageha_agents::model_roles::RoleChains::resolve(
            &Value::Null,
            &persona["model_preferences"],
        )
        .map_err(|_| "The coordinator's model preferences are invalid".to_owned())?;
        let ready = if chains.executor.is_empty() {
            crate::ui_settings::configured(db, "", "default").is_ok()
        } else {
            chains
                .executor
                .iter()
                .any(|model| crate::ui_settings::configured(db, model, "default").is_ok())
        };
        if !ready {
            return Err("No ready model is configured for the scheduled coordinator".to_owned());
        }
        Ok((persona, team, chains))
    };
    let agent = (!missed && job.capture.is_none()).then(resolve_agent);
    let mut connection = db.lock().map_err(db_error)?;
    let tx = connection.transaction().map_err(db_error)?;
    let latest = schedule(&tx, id)?;
    if !latest.active || latest.next != Some(due) || latest.revision != current.revision {
        return Ok(None);
    }
    let run = occurrence(id, due);
    let due_local = job
        .timing
        .local_time(due)
        .ok_or_else(|| invalid("Invalid scheduled local time"))?;
    let delivery = if current.binding.is_some() {
        "pending"
    } else {
        "chat"
    };
    let binding = match current.binding.as_deref() {
        Some(binding) if job.delivery == Delivery::Email && (job.inline_report || job.media_followup || !job.required_pdfs.is_empty() || !job.required_attachments.is_empty()) => {
            let mut value: Value = serde_json::from_str(binding).map_err(db_error)?;
            if job.inline_report { value["inline_report"] = json!(true); }
            if job.media_followup { value["media_followup"] = json!(true); }
            if !job.required_pdfs.is_empty() { value["required_pdfs"] = json!(job.required_pdfs); }
            if !job.required_attachments.is_empty() {
                let date = due_local.split('T').next().unwrap_or(&due_local);
                value["required_attachments"] = json!(job.required_attachments.iter()
                    .map(|name| name.replace("{date}", date)).collect::<Vec<_>>());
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
    } else if let Some(capture) = &job.capture {
        tx.execute(
            "INSERT OR IGNORE INTO ui_scheduled_captures(turn,target,expires) VALUES (?,?,?)",
            params![
                run.turn,
                serde_json::to_string(capture).map_err(db_error)?,
                due.saturating_add(RETRY_WINDOW)
            ],
        )
        .map_err(db_error)?;
    } else if let Some(agent) = agent {
        let running: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM native_chat_turns WHERE status='running'",
                [],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        let ready = agent.and_then(|(persona, team, chains)| {
            if running >= 32 {
                return Err("The backend is busy".to_owned());
            }
            crate::ui_knowledge::resolve_scheduled(&tx, workspace, &persona, &job.knowledge_bases)
                .map(|knowledge| (persona, knowledge, team, chains))
                .map_err(|_| {
                    "A selected knowledge source is unavailable to the scheduled coordinator".to_owned()
                })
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
        let time = crate::ui_store::now();
        let agent_id = persona["id"]
            .as_str()
            .ok_or_else(|| invalid("Missing scheduled coordinator ID"))?;
        let config = json!({
            "agent_id": agent_id, "persona": persona, "knowledge_scope": knowledge,
            "agent_mode": "normal", "depth": 0,
            "scheduled_occurrence": true, "scheduled_local_time": due_local,
            "scheduled_email_report": job.delivery == Delivery::Email,
            "scheduled_report_media": job.media_followup,
            "model": chains.executor.first().map_or("", String::as_str),
            "model_chains": chains, "team": team,
        });
        tx.execute(
            "INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,?,?)",
            params![run.session, job.name, time, time],
        )
        .map_err(db_error)?;
        crate::ui_store::put(&tx, "session-persona", &run.session, json!({"id":agent_id}))
            .map_err(db_error)?;
        tx.execute(
            "INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'running')",
            params![run.session,run.request,job.instruction],
        ).map_err(db_error)?;
        tx.execute(
            "INSERT INTO ui_run_specs VALUES (?,?,?)",
            params![run.session, run.request, config.to_string()],
        )
        .map_err(db_error)?;
        tx.execute(
            "INSERT INTO ui_turn_uploads VALUES (?,?,'[]')",
            params![run.session, run.request],
        )
        .map_err(db_error)?;
        crate::ui_approvals::owned(&tx)
            .map_err(db_error)?
            .set_profile(
                &run.session,
                kageha_contracts::policy::PermissionProfile::Ask,
            )
            .map_err(db_error)?;
        let spec = crate::runtime_host::spec(
            workspace,
            &run.session,
            &run.request,
            &run.turn,
            agent_id,
            &job.instruction,
            0,
            None,
            None,
            vec![json!({"role":"user","content":job.instruction})],
            config,
            128,
        );
        crate::runtime_host::prepare(&tx, &spec).map_err(db_error)?;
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
    Ok(admission)
}

fn tick(db: &Database, workspace: &Path, now: i64) -> ApiResult<()> {
    let ids = {
        let c = db.lock().map_err(db_error)?;
        ui_capture_devices::expire(&c, now).map_err(db_error)?;
        let mut q = c
            .prepare(
                "SELECT s.id FROM ui_schedules s WHERE s.active=1 AND s.next<=?1
                 AND (s.next<?2 OR NOT EXISTS(SELECT 1 FROM ui_schedule_runs r
                     WHERE r.schedule_id=s.id AND r.due=s.next AND r.prepare_after>?1))
                 ORDER BY s.next,s.id LIMIT 32",
            )
            .map_err(db_error)?;
        let rows = q
            .query_map(params![now, now.saturating_sub(RETRY_WINDOW)], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    for id in ids {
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

fn relay_delivery(db: &Database, now: i64, email: bool) -> ApiResult<()> {
    let rows = {
        let c = db.lock().map_err(db_error)?;
        let mut q = c
            .prepare(
                "SELECT r.turn,r.session,r.request,r.name,r.binding,r.missed,r.reason,r.channel,
                    EXISTS(SELECT 1 FROM ui_scheduled_captures c WHERE c.turn=r.turn),r.due,r.continued_request
             FROM ui_schedule_runs r WHERE r.binding IS NOT NULL AND r.poll_after<=?
             AND (r.channel='email')=?2
             AND r.delivery NOT IN ('sent','delivered','failed','uncertain')
             AND (r.missed=1 OR EXISTS(SELECT 1 FROM native_chat_turns n
                               WHERE n.chat_id=r.session AND n.request_id=COALESCE(r.continued_request,r.request)))
             ORDER BY r.poll_after,r.due LIMIT 8",
            )
            .map_err(db_error)?;
        let rows = q
            .query_map(params![now, email], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, bool>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, bool>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, Option<String>>(10)?,
                ))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        rows
    };
    for (turn, session, request, name, binding, missed, reason, channel, capture, due, continued) in rows {
        if email {
            let delivery = crate::ui_email::scheduled_delivery(
                db,
                &turn,
                &session,
                &request,
                &name,
                &binding,
                missed,
                reason.as_deref(),
            );
            let (state, failure) = match delivery.unwrap_or_else(|| {
                gmail_send::scheduled_delivery(
                    db,
                    &turn,
                    &session,
                    &request,
                    &name,
                    &binding,
                    missed,
                    reason.as_deref(),
                )
            }) {
                Ok(state) => (state, None),
                Err((code, _)) if code >= 500 && now.saturating_sub(due) <= RETRY_WINDOW => {
                    ("pending", None)
                }
                Err((_, error)) => ("failed", Some(error)),
            };
            db.lock().map_err(db_error)?.execute(
                "UPDATE ui_schedule_runs SET delivery=?,poll_after=?,reason=COALESCE(?,reason)
                 WHERE turn=? AND continued_request IS ?",
                params![state, now + POLL_INTERVAL, failure, turn, continued],
            ).map_err(db_error)?;
            continue;
        }
        let result = personal(&json!({
            "op":if missed {"missed"} else {"track"}, "turn":turn, "session":session,
            "request":request, "name":name, "binding":binding, "reason":reason,
            "channel":channel,"capture":capture,
        }));
        let state = match result.as_ref() {
            Ok(receipt) => match receipt["delivery"].as_str() {
                Some(state @ ("sent" | "delivered" | "failed" | "uncertain" | "pending")) => state,
                _ => "pending",
            },
            Err((409, _)) => "failed",
            Err(_) => "pending",
        };
        db.lock()
            .map_err(db_error)?
            .execute(
                "UPDATE ui_schedule_runs SET delivery=?,poll_after=? WHERE turn=?",
                params![state, now + POLL_INTERVAL, turn],
            )
            .map_err(db_error)?;
        if matches!(result, Err((503, _))) {
            break;
        }
    }
    Ok(())
}

pub(crate) fn start(db: Database, workspace: PathBuf) -> io::Result<()> {
    crate::ui_media_queue::start(db.clone())?;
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
    std::thread::Builder::new()
        .name("scheduled-jobs".into())
        .spawn(move || loop {
            if let Err((_, error)) = tick(&db, &workspace, timestamp()) {
                eprintln!("Scheduled jobs: {error}");
            }
            std::thread::sleep(Duration::from_secs(1));
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "scheduled-resume-fixture";
    const ORIGINAL: &str = "scheduled";
    const RESUME: &str = "resume-report";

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
    fn scheduled_email_resume_uses_completed_successor_and_one_original_review() {
        let fixture = crate::audited_session_tests::Fixture::for_chat(CHAT);
        let original_turn = webui::turn_id(CHAT, ORIGINAL);
        let result_turn = webui::turn_id(CHAT, RESUME);
        let binding = {
            let db = fixture.db.lock().unwrap();
            gmail_account(&db, 0);
            let binding = binding(&db);
            occurrence(&db, &original_turn, &binding);
            db.execute_batch(
                "INSERT INTO native_chat_turns VALUES
                 (1,'scheduled-resume-fixture','scheduled','Report',NULL,'failed'),
                 (2,'scheduled-resume-fixture','resume-report','Resume task',NULL,'running')",
            ).unwrap();
            continue_email_result(&db, CHAT, "unrelated", RESUME).unwrap();
            assert_eq!(email_result_source(&db, &original_turn, CHAT, ORIGINAL).unwrap().1, ORIGINAL);
            continue_email_result(&db, CHAT, ORIGINAL, RESUME).unwrap();
            assert_eq!(email_result_source(&db, &original_turn, CHAT, ORIGINAL).unwrap(),
                (result_turn.clone(), RESUME.to_owned()));
            binding
        };

        let deliver = || gmail_send::scheduled_delivery(
            &fixture.db, &original_turn, CHAT, ORIGINAL, "Report", &binding, false, None,
        ).unwrap();
        assert_eq!(deliver(), "pending");
        let workspace = crate::ui_workspace::open_for_chat(&fixture.db, CHAT).unwrap();
        let file = workspace.write("outputs/brief.html", b"<h1>Recovered report</h1>").unwrap();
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
        assert_eq!(output["attachments"][0]["path"], "workspace/outputs/brief.html");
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
}
