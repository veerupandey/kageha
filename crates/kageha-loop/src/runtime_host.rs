//! Application composition and compatibility projections for the independent runtime.
use crate::{
    ui_pause,
    ui_store::{db_error, ApiResult},
    webui::{self, Controls, Database},
};
use kageha_core::contracts::{ErrorCode, ServiceError};
use kageha_runtime::lifecycle::*;
use kageha_runtime::store::SqliteRunStore;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex, OnceLock},
};
// Turn liveness and startup cleanup, also exported under the compatibility module path.
pub(crate) const WAITING_FOR_UNLOCK: &str = "waiting_for_unlock";
pub(crate) const LIVE_STATUSES: &str = "('running','waiting_for_unlock')";
/// Managed turns keep their session reservation until journal recovery inspects
/// receipts. In particular, staged and queued work may still be paused.
pub(crate) fn startup(db: &Connection) -> rusqlite::Result<usize> {
    initialize_runs(db)?;
    db.execute(
        &format!("UPDATE native_chat_turns SET status='interrupted'
                  WHERE status IN {LIVE_STATUSES} AND NOT EXISTS (
                      SELECT 1 FROM ui_runtime_runs r
                      WHERE json_extract(r.spec,'$.session')=native_chat_turns.chat_id
                        AND json_extract(r.spec,'$.request')=native_chat_turns.request_id
                  )"),
        [],
    )
}

pub(crate) struct Host {
    pub supervisor: Arc<Supervisor>,
    pub controls: Controls,
    db: Database,
}
struct Executor {
    store: Arc<dyn RunStore>,
    db: Database,
    controls: Controls,
}
static STORES: OnceLock<Mutex<HashMap<PathBuf, (Arc<SqliteRunStore>, Database)>>> = OnceLock::new();
static HOSTS: OnceLock<Mutex<HashMap<PathBuf, Arc<Host>>>> = OnceLock::new();
fn runtime_error(e: impl std::fmt::Display) -> ServiceError {
    ServiceError::new(ErrorCode::Unavailable, e.to_string())
}
fn api(e: ServiceError) -> (u16, String) {
    (
        if matches!(e.code, ErrorCode::Invalid) {
            400
        } else if matches!(e.code, ErrorCode::Conflict | ErrorCode::StaleGeneration) {
            409
        } else {
            500
        },
        e.message,
    )
}

fn runtime_receipt(db: &Connection, turn: &str) -> kageha_core::contracts::Result<Option<(String, Value)>> {
    let receipt: Option<(String, String)> = db.query_row(
        "SELECT status,result FROM ui_runtime_results WHERE turn=?",
        [turn],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(runtime_error)?;
    receipt.map(|(status, result)| {
        Ok((status, serde_json::from_str(&result).map_err(runtime_error)?))
    }).transpose()
}

fn native_receipt(db: &Connection, spec: &RunSpec) -> kageha_core::contracts::Result<Option<(String, Value)>> {
    let receipt: Option<(String, Option<String>)> = db.query_row(
        "SELECT status,answer FROM native_chat_turns WHERE chat_id=? AND request_id=?",
        params![spec.session, spec.request],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(runtime_error)?;
    let Some((status, answer)) = receipt else {
        return Ok(None);
    };
    let configuration: Option<String> = db.query_row(
        "SELECT spec FROM ui_run_specs WHERE chat_id=? AND request_id=?",
        params![spec.session, spec.request],
        |row| row.get(0),
    ).optional().map_err(runtime_error)?;
    let configuration: Value = configuration
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or(Value::Null);
    let persona = &configuration["persona"];
    Ok(Some((status, json!({
        "message":answer.unwrap_or_default(),
        "speaker":{"id":persona["id"],"name":persona["name"],"avatar":persona["avatar"]},
        "artifacts":[],"turn_artifacts":[],
    }))))
}

/// One terminal event projection for managed and direct chat turns. Tool cards
/// retain their own errors and receipt certainty; they never judge the answer.
pub(crate) fn publish_done(
    db: &Connection, chat: &str, turn: &str, native: &str, detail: &Value,
) -> rusqlite::Result<()> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_events WHERE chat_id=? AND turn_id=? AND event='done')",
        params![chat, turn], |row| row.get(0),
    )?;
    if exists { return Ok(()) }
    let waiting = native == "unverified" && detail["task_completion_status"] == "waiting_input";
    let status = if waiting { "waiting_input" } else {
        match native {
            "completed" => "success",
            "cancelled" => "cancelled",
            "unverified" => "unverified",
            _ => "error",
        }
    };
    let message = detail["message"].as_str().unwrap_or("");
    let failure_code = detail["failure_code"].as_str().or(match native {
        "interrupted" => Some("runtime_disconnected"),
        "cancelled" => Some("cancelled"),
        _ => None,
    });
    let failure_cause = if native == "completed" || waiting { "" } else {
        detail["failure_cause"].as_str().unwrap_or(message)
    };
    let turn_paths = crate::native_media::turn_artifact_paths(db, chat, turn)?;
    let artifacts = crate::native_media::curate_chat_artifacts(chat, &turn_paths, message, native == "completed");
    webui::insert_event(db, chat, turn, "done", json!({
        "run_id":chat,"status":status,"message":message,"speaker":detail["speaker"],
        "failure_cause":failure_cause,"failure_code":failure_code,
        "failure_id":detail["failure_id"],"failure_detail":detail["failure_detail"],
        "storefront_limit":detail["storefront_limit"],"task_completion_status":detail["task_completion_status"],
        "artifacts":artifacts,"turn_artifacts":turn_paths,"sources":[],
    }))?;
    Ok(())
}

fn saved_completion(spec: &RunSpec, status: &str, result: Value) -> Option<Completion> {
    let state = match status {
        "completed" => RunState::Succeeded,
        "failed" | "unverified" => RunState::Failed,
        "cancelled" => RunState::Cancelled,
        "interrupted" if result["interrupted"] == true => RunState::Interrupted,
        _ => return None,
    };
    let mut result = result_document(result);
    result["job_reply_id"] = json!(format!("job:{}:result", spec.id));
    if result["chat_reply"].is_null() {
        result["chat_reply"] = json!({"attachments":[]});
    }
    if status == "unverified" && !result["uncertain"].is_boolean() {
        result["uncertain"] = json!(true);
    }
    result["native_status"] = json!(status);
    Some(Completion { state, result })
}

fn result_document(result: Value) -> Value {
    match result {
        Value::Object(_) => result,
        Value::String(message) => json!({"message":message}),
        Value::Null => json!({}),
        result => json!({"saved_result":result}),
    }
}

// Startup needs the run journal before WebUI backfills terminal events.
fn initialize_runs(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_runtime_runs(
             id TEXT PRIMARY KEY,spec TEXT NOT NULL,state TEXT NOT NULL,
             projected_revision INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS ui_runtime_runs_state ON ui_runtime_runs(state);
         CREATE INDEX IF NOT EXISTS ui_runtime_runs_turn ON ui_runtime_runs(json_extract(spec,'$.turn'));
         CREATE INDEX IF NOT EXISTS ui_runtime_runs_session ON ui_runtime_runs(json_extract(spec,'$.session'));",
    )
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    ui_pause::initialize(db)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_turn_restarts(turn_id TEXT PRIMARY KEY,run_id TEXT NOT NULL,
             state TEXT NOT NULL,created REAL NOT NULL);",
    )?;
    initialize_runs(db)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS ui_runtime_results(turn TEXT PRIMARY KEY,status TEXT NOT NULL,result TEXT NOT NULL); CREATE TABLE IF NOT EXISTS ui_runtime_steering(run TEXT,id TEXT,turn TEXT,body TEXT,attachments TEXT NOT NULL DEFAULT '[]',PRIMARY KEY(run,id));")?;
    for (table, column, definition) in [
        ("ui_runtime_runs", "bridge_id", "TEXT"),
        ("ui_runtime_runs", "bridge_fencing", "INTEGER NOT NULL DEFAULT 0"),
        ("ui_runtime_steering", "attachments", "TEXT NOT NULL DEFAULT '[]'"),
    ] {
        let exists: bool = db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?)"),
            [column], |row| row.get(0),
        )?;
        if !exists {
            db.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"), [])?;
        }
    }
    Ok(())
}
pub(crate) fn spec(
    workspace: &Path,
    session: &str,
    request: &str,
    id: &str,
    agent: &str,
    objective: &str,
    depth: u32,
    parent: Option<&str>,
    parent_run: Option<String>,
    messages: Vec<Value>,
    configuration: Value,
    max_model_calls: u32,
) -> RunSpec {
    RunSpec {
        id: id.into(),
        session: session.into(),
        turn: webui::turn_id(session, request),
        request: request.into(),
        parent: parent.map(str::to_owned),
        parent_run,
        agent: agent.into(),
        objective: objective.into(),
        depth,
        input: json!({"workspace":workspace,"messages":messages,"configuration":configuration,"max_model_calls":max_model_calls}),
    }
}
pub(crate) fn prepare(db: &Connection, spec: &RunSpec) -> rusqlite::Result<()> {
    let body = serde_json::to_string(spec)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    db.execute(
        "INSERT INTO ui_runtime_runs(id,spec,state) VALUES (?,?,'prepared')",
        params![spec.id, body],
    )?;
    Ok(())
}
fn path(db: &Database) -> ApiResult<PathBuf> {
    let connection = db.lock().map_err(db_error)?;
    Ok(connection
        .path()
        .filter(|file| !file.is_empty() && *file != ":memory:")
        .map(|p| {
            Path::new(p)
                .parent()
                .unwrap_or(Path::new("."))
                .join("components/runtime.sqlite")
        })
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!(
                "kageha-runtime-{}-{:p}/journal.sqlite",
                std::process::id(),
                Arc::as_ptr(db)
            ))
        }))
}
pub(crate) fn store(db: &Database) -> ApiResult<Arc<SqliteRunStore>> {
    let path = path(db)?;
    let mut stores = STORES
        .get_or_init(Default::default)
        .lock()
        .map_err(db_error)?;
    if let Some((store, _)) = stores.get(&path) {
        return Ok(store.clone());
    }
    let store = Arc::new(SqliteRunStore::open(&path).map_err(api)?);
    stores.insert(path, (store.clone(), db.clone()));
    Ok(store)
}
pub(crate) fn get(db: &Database) -> ApiResult<Arc<Host>> {
    let path = path(db)?;
    let mut hosts = HOSTS
        .get_or_init(Default::default)
        .lock()
        .map_err(db_error)?;
    if let Some(host) = hosts.get(&path) {
        return Ok(host.clone());
    }
    let store = store(db)?;
    let controls: Controls = Arc::new(Mutex::new(HashMap::new()));
    let executor = Arc::new(Executor {
        store: store.clone(),
        db: db.clone(),
        controls: controls.clone(),
    });
    let supervisor = Supervisor::new(store.clone(), executor, Limits::default()).map_err(api)?;
    let host = Arc::new(Host {
        supervisor,
        controls,
        db: db.clone(),
    });
    host.reconcile()?;
    host.supervisor.recover().map_err(api)?;
    let goal_host = Arc::downgrade(&host);
    std::thread::Builder::new().name("goal-dispatch".into()).spawn(move || {
        while let Some(host) = goal_host.upgrade() {
            let _ = host.dispatch_continuations();
            drop(host);
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }).map_err(db_error)?;
    hosts.insert(path, host.clone());
    Ok(host)
}
impl Host {
    pub fn start(&self) -> ApiResult<()> {
        self.supervisor.start().map_err(api)
    }
    pub fn submit(&self, id: &str) -> ApiResult<RunRecord> {
        let (spec, state, revision) = {
            let db = self.db.lock().map_err(db_error)?;
            db.query_row(
                "SELECT spec,state,projected_revision FROM ui_runtime_runs WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(db_error)?
            .ok_or((404, "Runtime preparation missing".into()))?
        };
        let spec: RunSpec = serde_json::from_str(&spec).map_err(db_error)?;
        if state == "prepared" && spec.input["configuration"]["auto_recovery_continuation"] == true {
            #[cfg(target_os = "macos")]
            if spec.input["configuration"]["execution_policy"]["mode"] == "persistent"
                && !spec.input["configuration"]["stop_at_ms"].as_i64()
                    .is_some_and(|stop| stop <= crate::ui_persistence::now_ms())
                && crate::ui_execution_policy::defer_recovery()
            {
                return Err((409, "Recovery is waiting for a full system wake".into()));
            }
            let db = self.db.lock().map_err(db_error)?;
            if ui_pause::paused(&db) || spec.input["configuration"]["resume_not_before"]
                .as_f64().is_some_and(|due| due > crate::ui_store::now()) {
                return Err((409, "Recovery is paused or waiting for its retry time".into()));
            }
        }
        if state == "rejected" || state == "cancelled" {
            if let Some(record) = self.supervisor.store.get(id).map_err(api)? {
                if !record.state.terminal() {
                    return self.supervisor.cancel(id).map_err(api);
                }
                return Ok(record);
            }
            let record = RunRecord {
                spec,
                state: if state == "cancelled" {
                    RunState::Cancelled
                } else {
                    RunState::Failed
                },
                revision: revision + 1,
                lease: None,
                completion: Some(Completion {
                    state: if state == "cancelled" {
                        RunState::Cancelled
                    } else {
                        RunState::Failed
                    },
                    result: json!({"message":"Runtime admission was stopped","not_dispatched":true}),
                }),
                cancel_requested: state == "cancelled",
            };
            self.supervisor.store.import_run(&record).map_err(api)?;
            self.supervisor.flush().map_err(api)?;
            return Ok(record);
        }
        let previous = self.supervisor.store.get(id).map_err(api)?;
        if previous.is_none() && state == "submitted" {
            let mut record = RunRecord {
                spec,
                state: RunState::Staged,
                revision: revision + 1,
                lease: None,
                completion: None,
                cancel_requested: false,
            };
            let executor = Executor {
                store: self.supervisor.store.clone(),
                db: self.db.clone(),
                controls: self.controls.clone(),
            };
            let completion=executor.inspect(&record).map_err(api)?.unwrap_or(Completion{state:RunState::Interrupted,result:json!({"interrupted":true,"message":"Kageha restarted while working on this request, so it stopped before finishing. Reply again to retry."})});
            record.state = completion.state;
            record.completion = Some(completion);
            self.supervisor.store.import_run(&record).map_err(api)?;
            self.supervisor.flush().map_err(api)?;
            return Ok(record);
        }
        let record = match self.supervisor.stage(&spec) {
            Ok(record) => record,
            Err(e) => {
                if matches!(e.code, ErrorCode::Invalid | ErrorCode::Conflict) {
                    let record = RunRecord {
                        spec: spec.clone(),
                        state: RunState::Failed,
                        revision: revision + 1,
                        lease: None,
                        completion: Some(Completion {
                            state: RunState::Failed,
                            result: json!({"message":e.message,"not_dispatched":true}),
                        }),
                        cancel_requested: false,
                    };
                    self.supervisor.store.import_run(&record).map_err(api)?;
                    self.db.lock().map_err(db_error)?.execute("UPDATE ui_runtime_runs SET state='rejected' WHERE id=? AND state='prepared'",[id]).map_err(db_error)?;
                    self.supervisor.flush().map_err(api)?;
                }
                return Err(api(e));
            }
        };
        if record.state.terminal() {
            self.supervisor.flush().map_err(api)?;
            return Ok(record);
        }
        let cancelled = {
            let db = self.db.lock().map_err(db_error)?;
            let state: String = db
                .query_row("SELECT state FROM ui_runtime_runs WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .map_err(db_error)?;
            if matches!(state.as_str(), "cancelled" | "rejected") {
                true
            } else {
                db.execute(
                    "UPDATE ui_runtime_runs SET state='submitted' WHERE id=?",
                    [id],
                )
                .map_err(db_error)?;
                false
            }
        };
        if cancelled {
            return self.supervisor.cancel(id).map_err(api);
        }
        self.supervisor.activate(id).map_err(api)
    }
    fn dispatch_continuations(&self) -> ApiResult<()> {
        let ids = {
            let db = self.db.lock().map_err(db_error)?;
            if ui_pause::paused(&db) {
                return Ok(());
            }
            let mut query = db.prepare(
                "SELECT r.id FROM ui_runtime_runs r
                 WHERE r.state='prepared'
                 AND COALESCE(json_extract(r.spec,'$.input.configuration.resume_not_before'),0)<=?1 AND
                 ((json_extract(r.spec,'$.input.configuration.input_continuation')=1
                         AND json_extract(r.spec,'$.request') LIKE 'input-%')
                     OR json_extract(r.spec,'$.input.configuration.scheduled_occurrence')=1
                     OR (json_extract(r.spec,'$.input.configuration.throttle_continuation')=1
                             OR json_extract(r.spec,'$.input.configuration.auto_recovery_continuation')=1))
                 ORDER BY r.rowid LIMIT 16",
            ).map_err(db_error)?;
            let rows = query.query_map([crate::ui_store::now()], |row| row.get::<_, String>(0)).map_err(db_error)?
                .collect::<Result<Vec<_>, _>>().map_err(db_error)?;
            rows
        };
        if !ids.is_empty() {
            for id in ids {
                if let Err((code, error)) = self.submit(&id) {
                    if code != 409 {
                        eprintln!("runtime_host: continuation {id} deferred: {error}");
                    }
                }
            }
            let _ = self.start();
        }
        Ok(())
    }

    fn reconcile(&self) -> ApiResult<()> {
        let ids = {
            let db = self.db.lock().map_err(db_error)?;
            let mut q = db
                .prepare("SELECT id FROM ui_runtime_runs
                          WHERE state!='prepared' OR COALESCE(
                              json_extract(spec,'$.input.configuration.resume_not_before'),0
                          )<=? ORDER BY rowid")
                .map_err(db_error)?;
            let rows = q
                .query_map([crate::ui_store::now()], |r| r.get::<_, String>(0))
                .map_err(db_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(db_error)?;
            rows
        };
        for id in ids {
            match self.submit(&id) {
                Ok(_) => {}
                Err((409, _)) => {}
                Err(e) => {
                    eprintln!("runtime_host: reconcile skipping run {id}: {e:?}");
                }
            }
        }
        Ok(())
    }
    pub fn cancel_turn(&self, session: &str, turn: &str) -> ApiResult<bool> {
        if let Some(record) = self.supervisor.store.find_turn(turn).map_err(api)? {
            if record.spec.session != session || record.state.terminal() {
                return Ok(false);
            }
            self.supervisor.cancel(&record.spec.id).map_err(api)?;
            return Ok(true);
        }
        let id: Option<String> = {
            let db = self.db.lock().map_err(db_error)?;
            db.query_row("SELECT id FROM ui_runtime_runs WHERE json_extract(spec,'$.session')=? AND json_extract(spec,'$.turn')=?",params![session,turn],|r|r.get(0)).optional().map_err(db_error)?
        };
        if let Some(id) = id {
            self.db
                .lock()
                .map_err(db_error)?
                .execute(
                    "UPDATE ui_runtime_runs SET state='cancelled' WHERE id=? AND state='prepared'",
                    [&id],
                )
                .map_err(db_error)?;
            self.submit(&id)?;
            return Ok(true);
        }
        Ok(false)
    }
}
impl RunExecutor for Executor {
    fn with_admission(&self, admit: &mut dyn FnMut()) {
        // Serialize the pause write with activation and claim in the separate
        // runtime journal. Never hold this lock while a worker sleeps or runs.
        if let Ok(db) = self.db.lock() {
            if !ui_pause::paused(&db) {
                admit();
            }
        }
    }

    fn restart(&self, _run: &RunRecord) -> kageha_core::contracts::Result<Restart> {
        Ok(Restart::Inspect)
    }
    fn execute(
        &self,
        run: &RunRecord,
        cancel: Arc<AtomicBool>,
    ) -> kageha_core::contracts::Result<Completion> {
        let configuration = run
            .spec
            .input
            .get("configuration")
            .ok_or_else(|| runtime_error("Pinned run configuration missing"))?;
        {
            let db = self.db.lock().map_err(runtime_error)?;
            let saved: Option<String> = db
                .query_row(
                    "SELECT spec FROM ui_run_specs WHERE chat_id=? AND request_id=?",
                    params![run.spec.session, run.spec.request],
                    |r| r.get(0),
                )
                .optional()
                .map_err(runtime_error)?;
            let mut saved: Value = saved
                .and_then(|s| serde_json::from_str(&s).ok())
                .ok_or_else(|| runtime_error("Pinned execution configuration unavailable"))?;
            // Older runs journaled acknowledgment usage after pinning the spec.
            // Ignore the historical accounting field when validating a resumed run.
            let mut pinned = configuration.clone();
            for value in [&mut saved, &mut pinned] {
                if let Some(object) = value.as_object_mut() {
                    object.remove("acknowledgment");
                }
            }
            if saved != pinned {
                return Err(runtime_error(
                    "Pinned execution configuration changed before dispatch",
                ));
            }
        }
        let workspace = PathBuf::from(
            run.spec.input["workspace"]
                .as_str()
                .ok_or_else(|| runtime_error("Pinned workspace missing"))?,
        );
        ui_pause::wait(&self.db, &cancel).map_err(runtime_error)?;
        if configuration["auto_recovery_continuation"] == true {
            let db = self.db.lock().map_err(runtime_error)?;
            if let Some(message) = crate::ui_job_controls::recovery_blocker(&db, &run.spec).map_err(runtime_error)? {
                return Ok(Completion {
                    state: RunState::Failed,
                    result: json!({"native_status":"unverified","not_dispatched":true,"message":message}),
                });
            }
        }
        crate::ui_job_worktrees::prepare(&self.db,run,&cancel).map_err(runtime_error)?;
        ui_pause::wait(&self.db, &cancel).map_err(runtime_error)?;
        let (budget,activity)=crate::ui_persistence::begin(&self.db,configuration,&run.spec.id,run.lease.as_deref().unwrap_or("local")).map_err(runtime_error)?;
        self.controls
            .lock()
            .map_err(runtime_error)?
            .insert(run.spec.turn.clone(), cancel.clone());
        kageha_core::contracts::request_budget::inherited(budget, || webui::execute(
            self.db.clone(),
            self.controls.clone(),
            workspace,
            run.spec.session.clone(),
            run.spec.request.clone(),
            run.spec.input["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            cancel.clone(),
            run.spec.input["max_model_calls"].as_u64().unwrap_or(128) as u32,
        ));
        drop(activity);
        crate::ui_persistence::publish(&self.db,configuration,&run.spec.session,&run.spec.turn).map_err(runtime_error)?;
        let receipt = || self.inspect(run)?
            .ok_or_else(|| runtime_error("Run finished without a committed result"));
        let saved = receipt()?;
        // Only a completed, unsent reply needs a dispatch. Cancellation during
        // the hold still returns the committed result to the journal.
        if run.spec.input["delivery"].is_null() || saved.result["delivery_status"] != "not_dispatched" {
            return Ok(saved);
        }
        match ui_pause::wait(&self.db, &cancel) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Ok(saved),
            result => result.map_err(runtime_error)?,
        }
        crate::native_channels::deliver_run(&self.db, &run.spec, &cancel)
            .map_err(|(_, e)| runtime_error(e))?;
        receipt()
    }

    fn inspect(&self, run: &RunRecord) -> kageha_core::contracts::Result<Option<Completion>> {
        let receipt = {
            let db = self.db.lock().map_err(runtime_error)?;
            runtime_receipt(&db, &run.spec.turn)?
        };
        let receipt = if receipt.is_some() {
            receipt
        } else {
            let db = self.db.lock().map_err(runtime_error)?;
            native_receipt(&db, &run.spec)?
        };
        let Some(mut completion) = receipt.and_then(|(status, result)| saved_completion(&run.spec, &status, result)) else {
            return Ok(None);
        };
        if completion.state == RunState::Succeeded && !run.spec.input["delivery"].is_null() {
            let effect = self.store.effect_get(&run.spec.turn, "channel-reply")?;
            let delivery = match effect {
                Some(e) if e.receipt.is_some() => "confirmed",
                Some(_) => "uncertain",
                None => "not_dispatched",
            };
            completion.result["delivery_status"] = json!(delivery);
            if delivery != "confirmed" {
                completion.state = RunState::Interrupted;
                completion.result["interrupted"] = json!(true);
            }
        }
        Ok(Some(completion))
    }
    fn publish(&self, run: &RunRecord) -> kageha_core::contracts::Result<()> {
        let telegram_reply = if run.state == RunState::Succeeded && run.spec.input["delivery"]["id"] == "telegram" {
            self.store.effect_get(&run.spec.turn, "channel-reply")?.and_then(|effect|effect.receipt)
        } else { None };
        let workspace_result=crate::ui_job_worktrees::settle(&self.db,run).unwrap_or_else(|e|Some(json!({"mode":"worktree","retained":true,"error":e.to_string()})));
        let steering = self.store.steering_history(&run.spec.id)?;
        let mut db = self.db.lock().map_err(runtime_error)?;
        let tx = db.transaction().map_err(runtime_error)?;
        for message in steering {
            let attachments = serde_json::to_string(&message.attachments).map_err(runtime_error)?;
            tx.execute(
                "INSERT OR IGNORE INTO ui_runtime_steering(run,id,turn,body,attachments) VALUES (?,?,?,?,?)",
                params![run.spec.id, message.id, run.spec.turn, message.body, attachments],
            )
            .map_err(runtime_error)?;
        }
        let previous: Option<u64> = tx
            .query_row(
                "SELECT projected_revision FROM ui_runtime_runs WHERE id=?",
                [&run.spec.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(runtime_error)?;
        if previous.is_some_and(|r| r >= run.revision) {
            return Ok(());
        }
        let state = match run.state {
            RunState::Staged | RunState::Queued => "queued",
            RunState::Running => "running",
            RunState::Cancelling => "cancelling",
            RunState::Interrupted => "interrupted",
            RunState::Succeeded => "succeeded",
            RunState::Cancelled => "cancelled",
            _ => "failed",
        };
        let result = run.completion.as_ref().map(|c| {
            let mut result = result_document(c.result.clone());
            if let Some(workspace)=&workspace_result {result["workspace"]=workspace.clone();}
            if run.state == RunState::Interrupted {
                result["interrupted"] = json!(true);
            }
            result
        });
        let job_id = run.spec.input["configuration"]["job_id"]
            .as_str()
            .unwrap_or(&run.spec.id);
        let current: Option<String> = tx
            .query_row(
                "SELECT run_id FROM ui_job_current WHERE job_id=?",
                [job_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(runtime_error)?;
        if current.as_deref().unwrap_or(job_id) == run.spec.id {
            tx.execute("UPDATE ui_jobs SET state=?,revision=revision+1,result=COALESCE(?,result) WHERE id=?",params![state,result.as_ref().map(Value::to_string),job_id]).map_err(runtime_error)?;
            if run.state == RunState::Running {
                tx.execute("INSERT INTO ui_job_times(job_id,started,ended) VALUES (?,?,NULL) ON CONFLICT(job_id) DO UPDATE SET started=COALESCE(started,excluded.started),ended=NULL",params![job_id,crate::ui_store::now()]).map_err(runtime_error)?;
            }
            if run.state.terminal() {
                tx.execute("INSERT INTO ui_job_times(job_id,started,ended) VALUES (?,?,?) ON CONFLICT(job_id) DO UPDATE SET ended=COALESCE(ended,excluded.ended)",params![job_id,crate::ui_store::now(),crate::ui_store::now()]).map_err(runtime_error)?;
            }
            crate::ui_session_events::publish_worker(&tx, job_id, &run.spec.turn)
                .map_err(runtime_error)?;
        }

        let exists_session: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM ui_sessions WHERE id=?)",
                [&run.spec.session],
                |r| r.get(0),
            )
            .map_err(runtime_error)?;
        let native = if run.state.terminal() && exists_session {
            let detail = result.clone().unwrap_or(json!({}));
            let native = match run.state {
                RunState::Succeeded => "completed",
                RunState::Cancelled => "cancelled",
                RunState::Interrupted => "interrupted",
                _ if detail["native_status"] == "unverified" => "unverified",
                _ => "failed",
            };
            tx.execute(
                "UPDATE native_chat_turns SET status=?,answer=COALESCE(answer,?) WHERE chat_id=? AND request_id=?",
                params![native,detail["message"].as_str().unwrap_or(""),run.spec.session,run.spec.request],
            )
            .map_err(runtime_error)?;
            if let Some(receipt) = &telegram_reply {
                crate::native_channels::publish_telegram_reply(&tx,&run.spec,receipt)
                    .map_err(|(_,e)|runtime_error(e))?;
            }
            crate::ui_approvals::cancel_turn(&tx, &run.spec.session, &run.spec.turn)
                .map_err(runtime_error)?;
            let deferred_handoffs = if matches!(run.state, RunState::Cancelled) {
                crate::web_browser::defer_open_handoffs(&tx, &run.spec.session, Some(&run.spec.turn))
                    .map_err(runtime_error)?
            } else {
                Vec::new()
            };
            publish_done(&tx, &run.spec.session, &run.spec.turn, native, &detail)
                .map_err(runtime_error)?;
            Some((native, deferred_handoffs))
        } else { None };
        if let Some((native_status, _)) = &native {
            if !run.cancel_requested {
                let detail = result.as_ref().unwrap_or(&Value::Null);
                if detail["task_completion_status"] == "waiting_input" {
                    crate::ui_job_controls::prepare_input_resume(&tx, &run.spec.session).map_err(runtime_error)?;
                } else {
                    // The recovery gate owns receipt checks, including interrupted delivery.
                    crate::ui_job_controls::prepare_failure_resume(
                        &tx, &run.spec.session, &run.spec.turn, native_status, detail,
                    ).map_err(runtime_error)?;
                }
            }
        }
        tx.execute(
            "UPDATE ui_runtime_runs SET projected_revision=? WHERE id=?",
            params![run.revision, run.spec.id],
        )
        .map_err(runtime_error)?;
        tx.commit().map_err(runtime_error)?;
        drop(db);
        if let Some((native, deferred_handoffs)) = native {
            crate::web_browser::wake_deferred_handoffs(&deferred_handoffs);
            webui::publish_global_event(&run.spec.session, &run.spec.turn, "done");
            crate::ui_storage_hygiene::prune_finished_turn(
                &self.db,
                &run.spec.session,
                &run.spec.turn,
                native == "completed",
            );
        }
        crate::ui_session_events::notify();
        Ok(())
    }
}

pub(crate) fn format_attachments(body: &str, attachments: &[String]) -> String {
    let mut out = body.to_owned();
    if !attachments.is_empty() {
        out.push_str("\n\nAttached files:\n");
        for path in attachments { out.push_str(&format!("- `{path}`\n")); }
    }
    out
}

pub(crate) fn enqueue_steering(db: &Database, run: &RunRecord, id: String, body: &str, attachments: Vec<String>) -> ApiResult<Value> {
    let runtime = get(db)?;
    let encoded = serde_json::to_string(&attachments).map_err(|e| (500, e.to_string()))?;
    runtime.supervisor.store
        .steer(&run.spec.id, &kageha_runtime::lifecycle::Steering { id: id.clone(), body: body.into(), attachments })
        .map_err(|e| (409, e.message))?;
    // The runtime has durably accepted this ID. Its next publication reconciles UI history if projection fails.
    let projected = db.lock().map_err(db_error).and_then(|db| {
        db.execute(
            "INSERT OR IGNORE INTO ui_runtime_steering(run,id,turn,body,attachments) VALUES (?,?,?,?,?)",
            params![run.spec.id, id, run.spec.turn, body, encoded],
        ).map_err(db_error)
    });
    if let Err((_, error)) = projected { eprintln!("Unable to project accepted steering into chat history: {error}"); }
    Ok(json!({"ok":true,"queued":true,"message_id":id,"turn_id":run.spec.turn}))
}

/// Prepare and acknowledge the current turn's pending steering at an execution checkpoint.
pub(crate) fn steering(
    db: &Database,
    session: &str,
    turn: &str,
    prepare: impl FnOnce(&[kageha_runtime::lifecycle::Steering]) -> std::io::Result<Vec<Value>>,
) -> std::io::Result<Vec<Value>> {
    let store = store(db).map_err(|(_, e)| std::io::Error::other(e))?;
    let Some(run) = store.find_turn(turn).map_err(std::io::Error::other)? else { return Ok(Vec::new()); };
    if run.spec.session != session { return Err(std::io::Error::other("Steering session mismatch")); }
    let pending = store.pending_steering(&run.spec.id).map_err(std::io::Error::other)?;
    if pending.is_empty() { return Ok(Vec::new()); }
    let prepared = prepare(&pending)?;
    let ids: Vec<String> = pending.iter().map(|m| m.id.clone()).collect();
    store.acknowledge_steering(&run.spec.id, &ids).map_err(std::io::Error::other)?;
    for m in &pending {
        let mut payload = json!({"source_kind":"user_inject","message":m.body,"message_id":m.id});
        if !m.attachments.is_empty() { payload["attachments"] = json!(m.attachments); }
        webui::emit(db, session, turn, "event", json!({"kind":"user_inject","payload":payload})).map_err(std::io::Error::other)?;
    }
    Ok(prepared)
}

pub(crate) fn steering_projection(db: &Connection, turn: &str) -> rusqlite::Result<Vec<String>> {
    let mut q = db.prepare("SELECT body,attachments FROM ui_runtime_steering WHERE turn=? ORDER BY rowid")?;
    let rows = q.query_map([turn], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().map(|(body, raw)| {
        let paths: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
        format_attachments(&body, &paths)
    }).collect())
}

#[cfg(test)]
mod reliability_tests {
    use super::*;
    #[test]
    fn an_incomplete_saved_result_keeps_its_receipt_certainty() {
        let run = spec(
            Path::new("."), "chat", "request", "run", "main", "Test outcome",
            0, None, None, Vec::new(), json!({}), 1,
        );
        for (receipt, uncertain) in [
            (json!({"task_completion_status":"goal_progress","uncertain":false}), false),
            (json!({"uncertain":true}), true),
            (json!({"message":"An older result with no certainty recorded"}), true),
        ] {
            let completion = saved_completion(&run, "unverified", receipt).unwrap();
            assert_eq!(completion.state, RunState::Failed);
            assert_eq!(completion.result["uncertain"], uncertain);
        }
    }
}

#[cfg(test)]
mod global_event_tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn idle_stream_receives_approval_question_terminal_and_notification_invalidations() {
        let chat = "idle-global-client";
        let fixture = crate::audited_session_tests::Fixture::for_chat(chat);
        let request = crate::audited_session_tests::REQUEST;
        let turn = &fixture.turn;
        let spec: RunSpec = {
            let connection = fixture.db.lock().unwrap();
            connection.execute(
                "INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,?,?,'running')",
                params![chat, request, "Scheduled report"],
            ).unwrap();
            connection.execute(
                "INSERT INTO ui_schedule_runs(schedule_id,due,due_local,session,request,turn,name,delivery,channel)
                 VALUES ('idle-schedule',1700000000,'2026-12-07T08:00:00-07:00',?,?,?,'Report','chat','chat')",
                params![chat, request, turn],
            ).unwrap();
            let raw: String = connection.query_row("SELECT spec FROM ui_runtime_runs WHERE id=?", [turn], |row| row.get(0)).unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        let mut reader = crate::ui_global_events::reader_at_head();

        webui::emit(&fixture.db, chat, turn, "event", json!({"kind":"approval_required",
            "payload":{"approval_id":"browser-action"}})).unwrap();
        let question = crate::ui_questions::ask(
            &fixture.db, chat, turn, Some("question-call"), &json!({"question":"Which report?"}), &AtomicBool::new(false),
        ).unwrap();
        let question: Value = serde_json::from_str(&question).unwrap();
        crate::ui_questions::answer(&fixture.db, chat, question["question_id"].as_str().unwrap(), &json!({"answer":"Current"})).unwrap();
        Executor { store: store(&fixture.db).unwrap(), db: fixture.db.clone(), controls: Controls::default() }
            .publish(&RunRecord {
                spec, state: RunState::Succeeded, revision: 10, lease: None, cancel_requested: false,
                completion: Some(Completion { state: RunState::Succeeded, result: json!({"message":"Report ready"}) }),
            }).unwrap();
        crate::ui_schedules::notify_completed_runs(&fixture.db, 1700000100).unwrap();

        let mut bytes = vec![0; 64 * 1024];
        let len = reader.read(&mut bytes).unwrap();
        let events: Vec<_> = std::str::from_utf8(&bytes[..len]).unwrap().lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event["session_id"] == chat)
            .map(|event| (event["kind"].as_str().unwrap().to_owned(), event["data"]["event"].as_str().map(str::to_owned)))
            .collect();
        assert_eq!(events, [
            ("approval_changed".into(), Some("approval_required".into())),
            ("approval_changed".into(), Some("approval_required".into())),
            ("approval_changed".into(), Some("approval_resolved".into())),
            ("session_updated".into(), Some("done".into())),
            ("notification".into(), None),
        ]);
    }
}

#[cfg(test)]
mod pause_tests {
    use super::*;
    use crate::audited_session_tests::{Fixture, REQUEST};

    #[test]
    fn paused_startup_preserves_managed_turn_and_allows_cancellation() {
        let fixture = Fixture::for_chat("pause-startup");
        {
            let db = fixture.db.lock().unwrap();
            ui_pause::set(&db, true).unwrap();
            db.execute(
                "INSERT INTO native_chat_turns(chat_id,request_id,message,status)
                 VALUES (?,?,'managed','running'),('orphan','old','direct','running')",
                params![fixture.chat, REQUEST],
            ).unwrap();
            assert_eq!(startup(&db).unwrap(), 1);
        }
        let host = get(&fixture.db).unwrap();
        let record = || host.supervisor.store.get(&fixture.turn).unwrap().unwrap();
        assert_eq!(record().state, RunState::Staged);
        assert!(host.cancel_turn(&fixture.chat, &fixture.turn).unwrap());
        assert_eq!(record().state, RunState::Cancelled);
        let status: String = fixture.db.lock().unwrap().query_row(
            "SELECT status FROM native_chat_turns WHERE chat_id=?", [&fixture.chat], |row| row.get(0),
        ).unwrap();
        assert_eq!(status, "cancelled");
    }

    #[test]
    fn paused_recovery_inspects_receipts_and_never_requeues_an_unknown_effect() {
        for confirmed in [false, true] {
            let fixture = Fixture::for_chat("pause-recovery");
            let journal = store(&fixture.db).unwrap();
            journal.activate(&fixture.turn).unwrap();
            journal.claim(0).unwrap().unwrap();
            journal.effect_begin(&fixture.turn, "send", "digest").unwrap();
            {
                let db = fixture.db.lock().unwrap();
                ui_pause::set(&db, true).unwrap();
                db.execute(
                    "INSERT INTO native_chat_turns(chat_id,request_id,message,status)
                     VALUES (?,?,'request','running')",
                    params![fixture.chat, REQUEST],
                ).unwrap();
                if confirmed {
                    journal.effect_finish(&fixture.turn, "send", "digest", json!("receipt")).unwrap();
                    db.execute("INSERT INTO ui_runtime_results VALUES (?,'completed','{}')", [&fixture.turn]).unwrap();
                } else {
                    db.execute(
                        "INSERT INTO ui_turn_checkpoints(turn_id,messages,calls,phase,updated)
                         VALUES (?,'[]','[]','dispatching',0)",
                        [&fixture.turn],
                    ).unwrap();
                }
                assert_eq!(startup(&db).unwrap(), 0);
            }
            let host = get(&fixture.db).unwrap();
            let run = journal.get(&fixture.turn).unwrap().unwrap();
            assert_eq!(run.state, if confirmed { RunState::Succeeded } else { RunState::Interrupted });
            ui_pause::set(&fixture.db.lock().unwrap(), false).unwrap();
            host.dispatch_continuations().unwrap();
            assert!(journal.active().unwrap().is_empty());
            let prepared: i64 = fixture.db.lock().unwrap().query_row(
                "SELECT count(*) FROM ui_runtime_runs WHERE state='prepared'", [], |row| row.get(0),
            ).unwrap();
            assert_eq!(prepared, 0);
            assert_eq!(journal.effect_get(&fixture.turn, "send").unwrap().unwrap().receipt.is_some(), confirmed);
        }
    }
}
