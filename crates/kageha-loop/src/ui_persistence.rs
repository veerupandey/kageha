//! Pinned request-wide limits. Reservations are committed before provider dispatch.
use crate::{ui_store, webui::Database};
use kageha_core::contracts::execution::{ModelUsage, PersistencePolicy};
use kageha_core::contracts::request_budget::{BudgetExceeded, BudgetHandle, BudgetPort, ProviderRoute};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

// Provider activity and usage are reported on the execution thread. Consume the
// price once so concurrent workers and subsequent non-model calls cannot reuse it.
thread_local! { static CALL_PRICES: RefCell<Option<(Weak<crate::agent_host::DatabaseState>, String, Value)>> = const { RefCell::new(None) }; }

pub(crate) fn price_next_call(db: &Database, turn: &str, model: Option<&str>) {
    let prices = model.and_then(|id| {
        let connection = db.lock().ok()?;
        let row = crate::ui_settings::model_record(&connection, id).ok()??;
        let catalog = ui_store::get(&connection, "catalog-model", id).ok().flatten();
        let mut entry = catalog.filter(|catalog| catalog["model"] == row["model"]).unwrap_or(row);
        if entry["usd_per_1k_input"].as_f64().is_none()
            && entry["model"].as_str().is_some_and(|m| m.ends_with(":free"))
        {
            entry["usd_per_1k_input"] = json!(0.0);
            entry["usd_per_1k_output"] = json!(0.0);
            entry["usd_per_1k_cached_input"] = json!(0.0);
        }
        Some((task_scope(&connection, turn).ok()?, entry))
    });
    CALL_PRICES.with(|slot| *slot.borrow_mut() = prices.map(|(scope, prices)| (Arc::downgrade(db), scope, prices)));
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    pub enabled: bool,
    pub max_duration_seconds: u64,
    pub max_model_calls: u32,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub route_limits: Option<RouteLimits>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RouteLimits {
    codex:u32,
    loopback:u32,
    remote:u32,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            route_limits: None,
            max_duration_seconds: PersistencePolicy::DEFAULT_DURATION_SECONDS,
            max_model_calls: PersistencePolicy::DEFAULT_MODEL_CALLS,
        }
    }
}
impl Policy {
    pub(crate) fn parse(value: &Value) -> io::Result<Self> {
        let mut value = value.clone();
        if let Some(object) = value.as_object_mut() {
            object.remove("revision");
        }
        let policy: Self = serde_json::from_value(value).map_err(io::Error::other)?;
        if !(1..=PersistencePolicy::MAX_DURATION_SECONDS).contains(&policy.max_duration_seconds)
            || !(1..=PersistencePolicy::MAX_MODEL_CALLS).contains(&policy.max_model_calls)
        {
            return Err(io::Error::other(
                "Persistence must allow 1–604800 seconds and 1–100000 actual model calls",
            ));
        }
        Ok(policy)
    }
}
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}
pub(crate) fn scope(db: &Database, turn: &str) -> io::Result<String> {
    let connection = db.lock().map_err(|_| io::Error::other("Task scope unavailable"))?;
    task_scope(&connection, turn)
}

pub(crate) fn task_scope(db: &Connection, turn: &str) -> io::Result<String> {
    let linked = match ui_store::get(db, "task-scope", turn) {
        Ok(value) => value,
        Err(rusqlite::Error::SqliteFailure(_, Some(message))) if message.starts_with("no such table") => None,
        Err(error) => return Err(io::Error::other(error)),
    };
    if let Some(root) = linked.as_ref().and_then(|value| value["root"].as_str()) {
        return Ok(root.into());
    }
    Ok(turn_configuration(db, turn)?
        .and_then(|config| config["request_budget_id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| turn.to_owned()))
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS ui_request_budgets(
        id TEXT PRIMARY KEY, started_at_ms INTEGER NOT NULL, deadline_ms INTEGER NOT NULL,
        max_model_calls INTEGER NOT NULL, used_model_calls INTEGER NOT NULL DEFAULT 0,
        max_duration_ms INTEGER NOT NULL DEFAULT 0,active_ms INTEGER NOT NULL DEFAULT 0,
        cached_tokens INTEGER NOT NULL DEFAULT 0,last_call_cached_tokens INTEGER,cache_usage_calls INTEGER NOT NULL DEFAULT 0,
        reported_input_tokens INTEGER NOT NULL DEFAULT 0,reported_output_tokens INTEGER NOT NULL DEFAULT 0,
        input_usage_calls INTEGER NOT NULL DEFAULT 0,output_usage_calls INTEGER NOT NULL DEFAULT 0,
        reported_fresh_input_tokens INTEGER NOT NULL DEFAULT 0,fresh_input_usage_calls INTEGER NOT NULL DEFAULT 0,
        last_call_input_tokens INTEGER,last_call_output_tokens INTEGER);
        CREATE TABLE IF NOT EXISTS ui_attempt_streak(turn TEXT PRIMARY KEY,digest BLOB NOT NULL,attempts INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS ui_cache_window(
            id INTEGER PRIMARY KEY CHECK(id=1),start_ms INTEGER NOT NULL,end_ms INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS ui_cache_usage(
            start_ms INTEGER NOT NULL,budget TEXT NOT NULL,provider TEXT NOT NULL,
            calls INTEGER NOT NULL,paired INTEGER NOT NULL,input INTEGER NOT NULL,cached INTEGER NOT NULL,
            PRIMARY KEY(start_ms,budget,provider));
        CREATE TABLE IF NOT EXISTS ui_request_recovery(budget TEXT NOT NULL,agent TEXT NOT NULL,state TEXT NOT NULL,PRIMARY KEY(budget,agent));
        CREATE TABLE IF NOT EXISTS ui_request_activity(budget TEXT NOT NULL,run TEXT NOT NULL,lease TEXT NOT NULL,process TEXT NOT NULL,paused INTEGER NOT NULL,heartbeat_ms INTEGER NOT NULL,PRIMARY KEY(budget,run,lease));")?;
    let columns: Vec<String> = db
        .prepare("PRAGMA table_info(ui_request_budgets)")?
        .query_map([], |r| r.get(1))?
        .collect::<Result<_, _>>()?;
    if !columns.iter().any(|name| name == "max_duration_ms") {
        db.execute_batch("ALTER TABLE ui_request_budgets ADD COLUMN max_duration_ms INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE ui_request_budgets ADD COLUMN active_ms INTEGER NOT NULL DEFAULT 0;
            UPDATE ui_request_budgets SET max_duration_ms=MAX(0,deadline_ms-started_at_ms),active_ms=MIN(MAX(0,deadline_ms-started_at_ms),MAX(0,CAST(strftime('%s','now') AS INTEGER)*1000-started_at_ms));")?;
    }
    if !columns.iter().any(|name| name == "cached_tokens") {
        db.execute_batch("ALTER TABLE ui_request_budgets ADD COLUMN cached_tokens INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE ui_request_budgets ADD COLUMN last_call_cached_tokens INTEGER;")?;
    }
    // Upgrade columns independently so an interrupted migration can be resumed.
    for (name, definition) in [
        ("execution_policy", "TEXT"),
        ("stop_at_ms", "INTEGER"),
        ("route_limits", "TEXT"),
        ("route_calls", "TEXT NOT NULL DEFAULT '{}'"),
        ("context_selection_used", "INTEGER NOT NULL DEFAULT 0"),
        ("reported_input_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("reported_output_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("input_usage_calls", "INTEGER NOT NULL DEFAULT 0"),
        ("output_usage_calls", "INTEGER NOT NULL DEFAULT 0"),
        ("cache_usage_calls", "INTEGER NOT NULL DEFAULT 0"),
        ("reported_fresh_input_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("fresh_input_usage_calls", "INTEGER NOT NULL DEFAULT 0"),
        ("last_call_input_tokens", "INTEGER"),
        ("last_call_output_tokens", "INTEGER"),
        ("reported_cost_usd", "REAL NOT NULL DEFAULT 0"),
        ("cost_usage_calls", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !columns.iter().any(|column| column == name) {
            db.execute_batch(&format!("ALTER TABLE ui_request_budgets ADD COLUMN {name} {definition}"))?;
        }
    }
    Ok(())
}
/// One optional selection across retries, workers and resumes. Leave room for
/// the real answer. Normal model invocation accounting still charges the call.
pub(crate) fn claim_selection(db: &Connection, scope: &str) -> rusqlite::Result<bool> {
    db.execute("UPDATE ui_request_budgets SET context_selection_used=1
        WHERE id=? AND context_selection_used=0 AND used_model_calls+1<max_model_calls
        AND active_ms+10000<max_duration_ms", [scope]).map(|rows| rows == 1)
}

pub(crate) fn settings(db: &Connection) -> io::Result<Policy> {
    ui_store::get(db, "setting", "persistence")
        .map_err(io::Error::other)?
        .map(|value| Policy::parse(&value))
        .unwrap_or_else(|| Ok(Policy::default()))
}
pub(crate) fn configuration_for_turn(db: &Database, turn: &str) -> io::Result<Option<Value>> {
    let db = db
        .lock()
        .map_err(|_| io::Error::other("Pinned request configuration unavailable"))?;
    turn_configuration(&db, turn)
}

pub(crate) fn turn_configuration(db: &Connection, turn: &str) -> io::Result<Option<Value>> {
    let text: Option<String> = db
        .query_row(
            "SELECT spec FROM ui_runtime_runs WHERE json_extract(spec,'$.turn')=?",
            [turn],
            |r| r.get(0),
        )
        .optional()
        .map_err(io::Error::other)?;
    text.map(|text| {
        serde_json::from_str::<Value>(&text)
            .map(|run| run["input"]["configuration"].clone())
            .map_err(io::Error::other)
    })
    .transpose()
}
/// Only called during a new request's admission transaction, never on recovery.
pub(crate) fn admit(db: &Connection, id: &str, configuration: &mut Value) -> io::Result<()> {
    let mut policy = settings(db)?;
    if crate::ui_pause::paused(db) {
        return Err(io::Error::other("All execution is paused. Resume Kageha before starting work."));
    }
    if configuration["execution_policy"]["mode"] == "standard" {
        policy.max_model_calls = policy.max_model_calls.min(128);
        policy.max_duration_seconds = policy.max_duration_seconds.min(1800);
    }
    let stop = match &configuration["stop_at_ms"] {
        Value::Null => None,
        v => Some(v.as_i64().filter(|t| *t > now_ms() && policy.enabled)
            .ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"A hard stop requires a future timestamp and enabled request budgets"))?),
    };
    configuration["persistence"] = json!(policy);
    if !policy.enabled {
        return Ok(());
    }
    let now = now_ms();
    db.execute("INSERT INTO ui_request_budgets(id,started_at_ms,deadline_ms,max_model_calls,max_duration_ms,execution_policy,stop_at_ms,route_limits) VALUES (?,?,?,?,?,?,?,?)",
        params![id,now,now+policy.max_duration_seconds as i64*1000,policy.max_model_calls,policy.max_duration_seconds as i64*1000,configuration.get("execution_policy").map(Value::to_string),stop,policy.route_limits.as_ref().map(|v|json!(v).to_string())]).map_err(io::Error::other)?;
    configuration["request_budget_id"] = json!(id);
    Ok(())
}
static PROCESS: OnceLock<String> = OnceLock::new();
static CLOCKS: OnceLock<Mutex<HashMap<(usize, String), Weak<ActiveClock>>>> = OnceLock::new();
pub(crate) fn process_id() -> &'static str {
    PROCESS.get_or_init(|| uuid::Uuid::new_v4().to_string())
}
// Settle immediately at a pause transition, outside the app database lock.
// Waiting for the next heartbeat can charge a short pause or expire a near-limit task.
pub(crate) fn refresh_clocks(db: &Database) -> io::Result<()> {
    let Some(registry) = CLOCKS.get() else { return Ok(()) };
    let clocks: Vec<_> = registry.lock()
        .map_err(|_| io::Error::other("Active clock registry unavailable"))?
        .values().filter_map(Weak::upgrade)
        .filter(|clock| Arc::ptr_eq(&clock.db,db)).collect();
    for clock in clocks {
        let mut state=clock.state.lock().map_err(|_|io::Error::other("Active clock unavailable"))?;
        clock.settle(&mut state)?;
    }
    Ok(())
}
struct ClockState {
    held: bool,
    active: HashMap<(String, String), usize>,
    last: Instant,
    accrued: Duration,
    limit: Duration,
}
struct ActiveClock {
    db: Database,
    id: String,
    state: Mutex<ClockState>,
    origin: Instant,
    stop_at_ms: Option<i64>,
    expiry: AtomicU64,
}
impl ActiveClock {
    fn ticks(&self, instant: Instant) -> u64 {
        instant.duration_since(self.origin).as_nanos().min(u128::from(u64::MAX)) as u64
    }
    fn update_expiry(&self, state: &ClockState) {
        let remaining = state.limit.saturating_sub(state.accrued);
        let expiry = if remaining.is_zero() {
            0
        } else if !state.held && state.active.values().any(|paused| *paused == 0) {
            self.ticks(state.last)
                .saturating_add(remaining.as_nanos().min(u128::from(u64::MAX)) as u64)
        } else {
            u64::MAX
        };
        self.expiry.store(expiry, Ordering::Release);
    }
    fn settle(&self, state: &mut ClockState) -> io::Result<()> {
        self.settle_at(state, Instant::now())
    }
    fn settle_at(&self, state: &mut ClockState, now: Instant) -> io::Result<()> {
        let held = crate::ui_pause::paused(&*self.db.lock().map_err(|_|io::Error::other("Pause state unavailable"))?);
        if !state.held && state.active.values().any(|paused| *paused == 0) {
            state.accrued = state
                .accrued
                .saturating_add(now.duration_since(state.last))
                .min(state.limit);
        }
        state.held = held;
        state.last = now;
        let mut db = self
            .db
            .lock()
            .map_err(|_| io::Error::other("Active budget unavailable"))?;
        let tx = db.transaction().map_err(io::Error::other)?;
        tx.execute(
            "UPDATE ui_request_budgets SET active_ms=? WHERE id=?",
            params![state.accrued.as_millis() as u64, self.id],
        )
        .map_err(io::Error::other)?;
        tx.execute(
            "UPDATE ui_request_activity SET heartbeat_ms=? WHERE budget=? AND process=?",
            params![now_ms(), self.id, process_id()],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
        self.update_expiry(state);
        Ok(())
    }
    fn change(&self, key: &(String, String), operation: i8) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("Active budget unavailable"))?;
        self.settle(&mut state)?;
        match operation {
            0 => {
                state.active.insert(key.clone(), 0);
            }
            1 => {
                if let Some(paused) = state.active.get_mut(key) {
                    *paused += 1;
                }
            }
            -1 => {
                if let Some(paused) = state.active.get_mut(key) {
                    *paused = paused.saturating_sub(1);
                }
            }
            _ => {
                state.active.remove(key);
            }
        }
        let db = self
            .db
            .lock()
            .map_err(|_| io::Error::other("Active budget unavailable"))?;
        if let Some(paused) = state.active.get(key) {
            db.execute("INSERT INTO ui_request_activity VALUES (?,?,?,?,?,?) ON CONFLICT(budget,run,lease) DO UPDATE SET paused=excluded.paused,heartbeat_ms=excluded.heartbeat_ms",params![self.id,key.0,key.1,process_id(),*paused as i64,now_ms()]).map_err(io::Error::other)?;
        } else {
            db.execute(
                "DELETE FROM ui_request_activity WHERE budget=? AND run=? AND lease=?",
                params![self.id, key.0, key.1],
            )
            .map_err(io::Error::other)?;
        }
        drop(db);
        self.update_expiry(&state);
        Ok(())
    }
}
/// At service startup discard abandoned heartbeat rows, including those for
/// finished requests that will never open another clock. Keep all accrued time.
pub(crate) fn clear_stale_activity(db: &Connection) -> rusqlite::Result<usize> {
    db.execute("DELETE FROM ui_request_activity WHERE process<>?", [process_id()])
}

fn clock(db: &Database, id: &str) -> io::Result<Arc<ActiveClock>> {
    let mut clocks = CLOCKS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| io::Error::other("Active clock registry unavailable"))?;
    let key = (Arc::as_ptr(db) as usize, id.to_owned());
    if let Some(clock) = clocks.get(&key).and_then(Weak::upgrade) {
        return Ok(clock);
    };
    let (accrued, max_ms, stop_at_ms) = {
        let connection = db
            .lock()
            .map_err(|_| io::Error::other("Active budget unavailable"))?;
        let row: Option<(i64, i64, Option<i64>)> = connection
            .query_row(
                "SELECT active_ms,max_duration_ms,stop_at_ms FROM ui_request_budgets WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(io::Error::other)?;
        row.ok_or_else(|| io::Error::other("Pinned request budget is missing"))?
    };
    let origin = Instant::now();
    let clock = Arc::new(ActiveClock {
        db: db.clone(),
        id: id.into(),
        state: Mutex::new(ClockState {
            held: false,
            active: HashMap::new(),
            last: origin,
            accrued: Duration::from_millis(accrued.max(0) as u64),
            limit: Duration::from_millis(max_ms.max(0) as u64),
        }),
        origin,
        stop_at_ms,
        expiry: AtomicU64::new(if accrued >= max_ms { 0 } else { u64::MAX }),
    });
    clocks.insert(key, Arc::downgrade(&clock));
    let weak = Arc::downgrade(&clock);
    std::thread::Builder::new()
        .name("request-active-clock".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(2000));
            let Some(clock) = weak.upgrade() else { break };
            if let Ok(mut state) = clock.state.lock() {
                if clock.settle(&mut state).is_err() {
                    clock.expiry.store(0, Ordering::Release);
                }
            };
        })
        .map_err(io::Error::other)?;
    Ok(clock)
}
struct DurableBudget {
    clock: Arc<ActiveClock>,
    lease: Option<(String, String)>,
}
// Keep only counts in the opt-in window. Route IDs are resolved locally and
// never persisted in this table. The budget groups retries and worker calls.
fn observe_cache(db: &Connection, budget: &str, protocol: &str, source: Option<&str>, usage: Option<&ModelUsage>) -> rusqlite::Result<()> {
    let Some(start) = db.query_row(
        "SELECT w.start_ms FROM ui_cache_window w JOIN ui_request_budgets b ON b.id=?1
         WHERE b.started_at_ms >= w.start_ms AND ?2 >= w.start_ms AND ?2 < w.end_ms",
        params![budget, now_ms()], |r| r.get::<_, i64>(0)).optional()? else { return Ok(()) };
    let row = source.and_then(|id| crate::ui_settings::model_record(db, id).ok().flatten());
    let provider = match protocol {
        "codex_app_server" => "openai-codex-app",
        "gemini_grounded_search" => "gemini",
        _ => row.as_ref().and_then(|r| r["provider"].as_str())
            .filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)))
            .unwrap_or("unattributed"),
    };
    let pair = usage.and_then(|u| u.input_tokens.zip(u.cached_tokens))
        .filter(|&(i,c)| c <= i && i <= i64::MAX as u64);
    let (input, cached) = pair.unwrap_or_default();
    db.execute("INSERT INTO ui_cache_usage VALUES(?,?,?,?,?,?,?)
        ON CONFLICT(start_ms,budget,provider) DO UPDATE SET
        calls=calls+excluded.calls,paired=paired+excluded.paired,
        input=input+excluded.input,cached=cached+excluded.cached",
        params![start,budget,provider,usage.is_none(),pair.is_some(),input,cached])?;
    Ok(())
}
impl BudgetPort for DurableBudget {
    fn observe_provider(&self, protocol: &str, source: Option<&str>, usage: Option<&ModelUsage>) {
        if let Ok(db) = self.clock.db.lock() {
            let _ = observe_cache(&db, &self.clock.id, protocol, source, usage);
        }
    }

    fn check(&self) -> io::Result<()> {
        if self.clock.stop_at_ms.is_some_and(|t|now_ms()>=t) {
            return Err(io::Error::other(BudgetExceeded::new("Request reached its explicit stop time")));
        }
        if self.clock.ticks(Instant::now()) >= self.clock.expiry.load(Ordering::Acquire) {
            return Err(io::Error::other(BudgetExceeded::new(
                "Request reached its active execution time limit",
            )));
        };
        Ok(())
    }
    fn suspend(&self) -> io::Result<()> {
        if let Some(key) = &self.lease {
            self.clock.change(key, 1)?;
        }
        Ok(())
    }
    fn resume(&self) -> io::Result<()> {
        if let Some(key) = &self.lease {
            self.clock.change(key, -1)?;
        }
        Ok(())
    }
    fn before_model_invocation(&self) -> io::Result<()> {
        self.before_provider(ProviderRoute::Remote)
    }
    fn before_provider(&self,route:ProviderRoute) -> io::Result<()> {
        let path=match route {
            ProviderRoute::Codex=>"$.codex", ProviderRoute::Loopback=>"$.loopback", ProviderRoute::Remote=>"$.remote"
        };
        self.check()?;
        {
            let mut state = self
                .clock
                .state
                .lock()
                .map_err(|_| io::Error::other("Active budget unavailable"))?;
            self.clock.settle(&mut state)?;
        }
        let db = self
            .clock
            .db
            .lock()
            .map_err(|_| io::Error::other("Request budget unavailable"))?;
        self.check()?;
        if crate::ui_pause::paused(&db) {
            return Err(io::Error::new(io::ErrorKind::Interrupted,"Global pause before model dispatch"));
        }
        let updated=db.execute("UPDATE ui_request_budgets SET used_model_calls=used_model_calls+1,
            route_calls=json_set(route_calls,?2,coalesce(json_extract(route_calls,?2),0)+1)
            WHERE id=?1 AND used_model_calls<max_model_calls AND active_ms<max_duration_ms
            AND (route_limits IS NULL OR coalesce(json_extract(route_calls,?2),0)<json_extract(route_limits,?2))",
            params![self.clock.id,path]).map_err(io::Error::other)?;
        if updated == 1 {
            drop(db);
            self.publish_aggregate();
            return Ok(());
        };
        Err(io::Error::other(BudgetExceeded::new(
            "Request reached its route, aggregate model-call or active execution limit",
        )))
    }
    /// Records only provider-reported usage. Counts of reported calls distinguish
    /// missing usage from zero usage; failed calls and older rows may lack reports.
    fn record_usage(&self, usage: &ModelUsage) -> io::Result<()> {
        let cost = CALL_PRICES.with(|slot| slot.borrow_mut().take())
            .filter(|(db, scope, _)| scope == &self.clock.id && db.upgrade().is_some_and(|db| Arc::ptr_eq(&db, &self.clock.db)))
            .and_then(|(_, _, prices)| usage_cost(usage, &prices));
        let cached = usage.cached_tokens.map(|tokens| tokens.min(i64::MAX as u64) as i64);
        let input = usage.input_tokens.map(|tokens| tokens.min(i64::MAX as u64) as i64);
        let output = usage.output_tokens.map(|tokens| tokens.min(i64::MAX as u64) as i64);
        let fresh = usage.input_tokens.zip(usage.cached_tokens)
            .and_then(|(input, cached)| input.checked_sub(cached))
            .map(|tokens| tokens.min(i64::MAX as u64) as i64);
        self.clock
            .db
            .lock()
            .map_err(|_| io::Error::other("Request budget unavailable"))?
            .execute(
                "UPDATE ui_request_budgets SET
                    last_call_cached_tokens=?1,cached_tokens=CASE WHEN cached_tokens>9223372036854775807-COALESCE(?1,0) THEN 9223372036854775807 ELSE cached_tokens+COALESCE(?1,0) END,
                    last_call_input_tokens=?2,last_call_output_tokens=?3,
                    reported_input_tokens=CASE WHEN reported_input_tokens>9223372036854775807-COALESCE(?2,0) THEN 9223372036854775807 ELSE reported_input_tokens+COALESCE(?2,0) END,
                    reported_output_tokens=CASE WHEN reported_output_tokens>9223372036854775807-COALESCE(?3,0) THEN 9223372036854775807 ELSE reported_output_tokens+COALESCE(?3,0) END,
                    input_usage_calls=input_usage_calls+CASE WHEN ?2 IS NULL THEN 0 ELSE 1 END,
                    output_usage_calls=output_usage_calls+CASE WHEN ?3 IS NULL THEN 0 ELSE 1 END,
                    cache_usage_calls=cache_usage_calls+CASE WHEN ?1 IS NULL THEN 0 ELSE 1 END,
                    reported_fresh_input_tokens=CASE WHEN reported_fresh_input_tokens>9223372036854775807-COALESCE(?4,0) THEN 9223372036854775807 ELSE reported_fresh_input_tokens+COALESCE(?4,0) END,
                    fresh_input_usage_calls=fresh_input_usage_calls+CASE WHEN ?4 IS NULL THEN 0 ELSE 1 END,
                    reported_cost_usd=reported_cost_usd+COALESCE(?5,0),
                    cost_usage_calls=cost_usage_calls+CASE WHEN ?5 IS NULL THEN 0 ELSE 1 END WHERE id=?6",
                params![cached, input, output, fresh, cost, self.clock.id],
            )
            .map_err(io::Error::other)?;
        self.publish_aggregate();
        Ok(())
    }
}
impl DurableBudget {
    /// Publish aggregate usage to the originating chat, including calls made by workers.
    fn publish_aggregate(&self) {
        let target=self.clock.db.lock().ok().and_then(|db|db.query_row(
            "SELECT json_extract(spec,'$.session'),json_extract(spec,'$.turn') FROM ui_runtime_runs WHERE id=?",
            [&self.clock.id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))
        ).optional().ok().flatten());
        if let Some((chat, turn)) = target {
            let _ = publish(
                &self.clock.db,
                &json!({"request_budget_id":self.clock.id}),
                &chat,
                &turn,
            );
        }
    }
}
#[cfg(test)]
pub(crate) fn handle(db: &Database, configuration: &Value) -> io::Result<Option<BudgetHandle>> {
    let Some(id) = configuration["request_budget_id"].as_str() else {
        return Ok(None);
    };
    Ok(Some(Arc::new(DurableBudget {
        clock: clock(db, id)?,
        lease: None,
    })))
}
pub(crate) struct ActivityLease {
    clock: Arc<ActiveClock>,
    key: (String, String),
}
impl Drop for ActivityLease {
    fn drop(&mut self) {
        if self.clock.change(&self.key, 2).is_err() {
            self.clock.expiry.store(0, Ordering::Release);
        }
    }
}
pub(crate) fn begin(
    db: &Database,
    configuration: &Value,
    run: &str,
    lease: &str,
) -> io::Result<(Option<BudgetHandle>, Option<ActivityLease>)> {
    let Some(id) = configuration["request_budget_id"].as_str() else {
        return Ok((None, None));
    };
    let clock = clock(db, id)?;
    let key = (run.to_owned(), lease.to_owned());
    clock.change(&key, 0)?;
    Ok((
        Some(Arc::new(DurableBudget {
            clock: clock.clone(),
            lease: Some(key.clone()),
        })),
        Some(ActivityLease { clock, key }),
    ))
}
pub(crate) fn snapshot(db: &Connection, id: &str) -> io::Result<Value> {
    let row = db.query_row(
        "SELECT started_at_ms,max_duration_ms,active_ms,max_model_calls,used_model_calls,cached_tokens,last_call_cached_tokens,
            reported_input_tokens,reported_output_tokens,input_usage_calls,output_usage_calls,last_call_input_tokens,
            last_call_output_tokens,cache_usage_calls,reported_fresh_input_tokens,fresh_input_usage_calls,reported_cost_usd,cost_usage_calls
            FROM ui_request_budgets WHERE id=?",
        [id],
        |r| Ok((
            r.get::<_,i64>(0)?, r.get::<_,i64>(1)?, r.get::<_,i64>(2)?, r.get::<_,u32>(3)?,
            r.get::<_,u32>(4)?, r.get::<_,i64>(5)?, r.get::<_,Option<i64>>(6)?,
            r.get::<_,i64>(7)?, r.get::<_,i64>(8)?, r.get::<_,u32>(9)?, r.get::<_,u32>(10)?,
            r.get::<_,Option<i64>>(11)?, r.get::<_,Option<i64>>(12)?, r.get::<_,u32>(13)?,
            r.get::<_,i64>(14)?, r.get::<_,u32>(15)?, r.get::<_,f64>(16)?, r.get::<_,u32>(17)?,
        )),
    ).optional().map_err(io::Error::other)?;
    let (started, max_ms, active, max, used, cached, last_cached, input, output, input_calls, output_calls, last_input, last_output, cache_calls, fresh, fresh_calls, cost, cost_calls) =
        row.ok_or_else(|| io::Error::other("Pinned request budget is missing"))?;
    // A single-call historical row proves its cache report through the last-call field.
    let cache_calls = cache_calls.max(u32::from(used == 1 && last_cached.is_some()));
    let mut state = json!({"id":id,"started_at_ms":started,"max_duration_ms":max_ms,"active_duration_ms":active,"max_model_calls":max,"used_model_calls":used,"remaining_model_calls":max.saturating_sub(used),"remaining_duration_ms":max_ms.saturating_sub(active).max(0),"cached_tokens":cached,"last_call_cached_tokens":last_cached,
            "reported_input_tokens":input,"reported_output_tokens":output,"input_usage_calls":input_calls,"output_usage_calls":output_calls,"cache_usage_calls":cache_calls,"last_call_input_tokens":last_input,"last_call_output_tokens":last_output,
            "reported_fresh_input_tokens":fresh,"fresh_input_usage_calls":fresh_calls});
    let (decision,stop,limits,calls): (Option<String>,Option<i64>,Option<String>,String)=db.query_row(
        "SELECT execution_policy,stop_at_ms,route_limits,route_calls FROM ui_request_budgets WHERE id=?", [id],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(io::Error::other)?;
    if let Some(limits)=limits {state["route_limits"]=serde_json::from_str(&limits)?;}
    state["route_calls"]=serde_json::from_str(&calls)?;
    if let Some(policy)=decision {state["execution_policy"]=serde_json::from_str(&policy)?;}
    if let Some(t)=stop {state["stop_at_ms"]=json!(t);}
    state["cost_usd"] = if cost_calls > 0 && cost_calls >= used && cost.is_finite() { json!(cost) } else { Value::Null };
    Ok(state)
}

fn usage_cost(usage: &ModelUsage, prices: &Value) -> Option<f64> {
    let rate = |field: &str| prices[field].as_f64().filter(|rate| rate.is_finite() && *rate >= 0.0);
    let input_rate = rate("usd_per_1k_input")?;
    let output_rate = rate("usd_per_1k_output")?;
    let input = usage.input_tokens?;
    let output = usage.output_tokens?;
    let cached = usage.cached_tokens?;
    let cached_rate = if cached == 0 { input_rate } else { rate("usd_per_1k_cached_input")? };
    Some((input.checked_sub(cached)? as f64 * input_rate + cached as f64 * cached_rate + output as f64 * output_rate) / 1000.0)
}
#[cfg(test)]
pub(crate) fn available(db: &Connection, configuration: &Value) -> io::Result<bool> {
    let Some(id) = configuration["request_budget_id"].as_str() else {
        return Ok(false);
    };
    let state = snapshot(db, id)?;
    Ok(state["remaining_model_calls"].as_u64().unwrap_or(0) > 0
        && state["remaining_duration_ms"].as_u64().unwrap_or(0) > 0)
}

pub(crate) fn erase_chat(db:&Connection, chat:&str)->rusqlite::Result<()> {
    let roots={
        let mut query=db.prepare("SELECT DISTINCT json_extract(spec,'$.input.configuration.request_budget_id') FROM ui_runtime_runs WHERE json_extract(spec,'$.session')=? AND json_extract(spec,'$.parent_run') IS NULL AND json_extract(spec,'$.input.configuration.request_budget_id')=json_extract(spec,'$.turn')")?;
        let rows=query.query_map([chat],|row|row.get::<_,String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for root in roots {
        for table in ["ui_request_activity","ui_request_recovery"] {
            db.execute(&format!("DELETE FROM {table} WHERE budget=?"),[&root])?;
        }
        db.execute("DELETE FROM ui_request_budgets WHERE id=?",[root])?;
    }
    db.execute("DELETE FROM ui_attempt_streak WHERE substr(turn,1,length(?1)+1)=?1||'/'",[chat])?;
    for table in ["ui_documents","ui_document_history"] {
        db.execute(&format!("DELETE FROM {table} WHERE kind='task-completion' AND substr(id,1,length(?1)+1)=?1||'/'"),[chat])?;
    }
    Ok(())
}
pub(crate) fn publish(
    db: &Database,
    configuration: &Value,
    chat: &str,
    turn: &str,
) -> io::Result<()> {
    let Some(id) = configuration["request_budget_id"].as_str() else {
        return Ok(());
    };
    // Serialize the snapshot read and journal append so concurrent worker
    // updates cannot publish an older aggregate at a newer sequence.
    let mut connection = db.lock().map_err(|_| io::Error::other("Request budget unavailable"))?;
    let tx = connection.transaction().map_err(io::Error::other)?;
    let state = snapshot(&tx, id)?;
    crate::webui::insert_event(
        &tx,
        chat,
        turn,
        "event",
        json!({"kind":"request_budget","payload":state}),
    ).map_err(io::Error::other)?;
    tx.execute("UPDATE ui_runtime_results SET result=json_set(result,'$.request_budget',json(?)) WHERE turn=?",params![state.to_string(),turn]).map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)?;
    drop(connection);
    crate::ui_session_events::notify();
    Ok(())
}
pub(crate) fn policy(
    db: &Connection,
    configuration: &Value,
) -> io::Result<Option<kageha_core::contracts::execution::PersistencePolicy>> {
    if configuration["persistence"].is_null() {
        return Ok(None);
    };
    let policy = Policy::parse(&configuration["persistence"])?;
    if !policy.enabled {
        return Ok(None);
    };
    let id = configuration["request_budget_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("Pinned request budget is missing"))?;
    let state = snapshot(db, id)?;
    let remaining = state["remaining_duration_ms"].as_u64().unwrap_or(0);
    let calls: u32 = serde_json::from_value(state["remaining_model_calls"].clone())?;
    if remaining == 0 || calls == 0 {
        return Err(io::Error::other(BudgetExceeded::new(
            "Request persistence limit reached",
        )));
    };
    Ok(Some(kageha_core::contracts::execution::PersistencePolicy {
        enabled: true,
        max_model_calls: policy.max_model_calls.min(calls),
        // The policy advertises whole seconds, but the durable clock checks the exact limit.
        max_duration_seconds: policy.max_duration_seconds.min(remaining.div_ceil(1000)),
    }))
}
#[cfg(test)]
fn recovery(db: &Connection, configuration: &Value, agent: &str) -> io::Result<Value> {
    let Some(id) = configuration["request_budget_id"].as_str() else {
        return Ok(Value::Null);
    };
    let text: Option<String> = db
        .query_row(
            "SELECT state FROM ui_request_recovery WHERE budget=? AND agent=?",
            params![id, agent],
            |r| r.get(0),
        )
        .optional()
        .map_err(io::Error::other)?;
    text.map(|text| serde_json::from_str(&text).map_err(io::Error::other))
        .unwrap_or(Ok(Value::Null))
}
#[cfg(test)]
fn save_recovery(
    db: &Connection,
    configuration: &Value,
    agent: &str,
    state: &Value,
) -> io::Result<()> {
    let Some(id) = configuration["request_budget_id"].as_str() else {
        return Ok(());
    };
    db.execute("INSERT INTO ui_request_recovery VALUES (?,?,?) ON CONFLICT(budget,agent) DO UPDATE SET state=excluded.state",params![id,agent,state.to_string()]).map_err(io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn active_fixture() -> (Database, Value) {
        let connection = Connection::open_in_memory().unwrap();
        ui_store::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        let mut config = json!({});
        admit(&connection, "root", &mut config).unwrap();
        (
            crate::agent_host::DatabaseState::open(connection).unwrap(),
            config,
        )
    }
    fn advance(clock: &ActiveClock, milliseconds: u64) {
        let mut state = clock.state.lock().unwrap();
        let next = state.last + Duration::from_millis(milliseconds);
        clock.settle_at(&mut state, next).unwrap();
        state.last = Instant::now();
        clock.update_expiry(&state);
    }
    #[test]
    fn route_caps_block_unapproved_fallback_without_consuming_root_calls() {
        let (db,_)=active_fixture();
        let mut config=json!({});
        {
            let c=db.lock().unwrap();
            ui_store::put(&c,"setting","persistence",json!({"enabled":true,"max_duration_seconds":120,"max_model_calls":8,
                "route_limits":{"codex":1,"remote":0,"loopback":2}})).unwrap();
            admit(&c,"limited",&mut config).unwrap();
        }
        let b=handle(&db,&config).unwrap().unwrap();
        b.before_provider(ProviderRoute::Codex).unwrap();
        assert!(b.before_provider(ProviderRoute::Codex).is_err());
        assert!(b.before_provider(ProviderRoute::Remote).is_err());
        b.before_provider(ProviderRoute::Loopback).unwrap();
        let s=snapshot(&db.lock().unwrap(),"limited").unwrap();
        assert_eq!(s["used_model_calls"],2);
        assert_eq!(s["route_calls"],json!({"codex":1,"loopback":1}));
    }

    #[test]
    fn global_pause_excludes_time_and_blocks_calls_and_sleep_hold() {
        let (db,config)=active_fixture();
        crate::runtime_host::initialize(&db.lock().unwrap()).unwrap();
        db.lock().unwrap().execute("UPDATE ui_request_budgets SET execution_policy=? WHERE id='root'",[json!({"mode":"persistent"}).to_string()]).unwrap();
        let (budget,_lease)=begin(&db,&config,"r","lease").unwrap();
        let budget=budget.unwrap();
        let c=clock(&db,"root").unwrap();
        assert_eq!(crate::ui_execution_policy::status(&db,None).unwrap()["wake_requested"],true);
        assert_eq!(crate::ui_execution_policy::status(&db,Some(true)).unwrap()["wake_requested"],false);
        assert_eq!(c.expiry.load(Ordering::Acquire),u64::MAX);
        let before=c.state.lock().unwrap().accrued;
        advance(&c,3_600_000);
        assert_eq!(before,c.state.lock().unwrap().accrued);
        assert!(budget.before_model_invocation().is_err());
        crate::ui_execution_policy::status(&db,Some(false)).unwrap();
        budget.before_model_invocation().unwrap();
        assert_eq!(snapshot(&db.lock().unwrap(),"root").unwrap()["used_model_calls"],1);
    }

    #[test]
    fn explicit_stop_survives_reopen_and_standard_never_expands_limits() {
        let (db,_)=active_fixture();
        let mut config=json!({"execution_policy":{"mode":"standard"},"stop_at_ms":now_ms()+60000});
        admit(&db.lock().unwrap(),"deadline",&mut config).unwrap();
        assert_eq!(config["persistence"]["max_model_calls"],128);
        db.lock().unwrap().execute("UPDATE ui_request_budgets SET stop_at_ms=1 WHERE id='deadline'",[]).unwrap();
        assert!(handle(&db,&config).unwrap().unwrap().check().is_err());
    }

    #[test]
    fn cache_window_separates_routes_and_rejects_missing_or_invalid_counts() {
        let (db, _) = active_fixture();
        let db = db.lock().unwrap();
        let track = |protocol, usage: Option<ModelUsage>| observe_cache(&db, "root", protocol, None, usage.as_ref()).unwrap();
        track("codex_app_server", None);
        db.execute("INSERT INTO ui_cache_window VALUES(1,0,?)", [now_ms()+60000]).unwrap();
        track("codex_app_server", None);
        track("gemini_grounded_search", None);
        track("codex_app_server", Some(ModelUsage{input_tokens:Some(100), cached_tokens:Some(70), output_tokens:None}));
        track("gemini_grounded_search", Some(ModelUsage{input_tokens:Some(30), cached_tokens:None, output_tokens:None}));
        track("gemini_grounded_search", None);
        track("gemini_grounded_search", Some(ModelUsage{input_tokens:Some(30), cached_tokens:Some(50), output_tokens:None}));
        db.execute("UPDATE ui_cache_window SET end_ms=1", []).unwrap();
        track("codex_app_server", None);
        let counts = |provider| db.query_row("SELECT calls,paired,input,cached FROM ui_cache_usage WHERE provider=?", [provider],
            |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?))).unwrap();
        assert_eq!(counts("openai-codex-app"), (1,1,100,70));
        assert_eq!(counts("gemini"), (2,0,0,0));
    }

    #[test]
    fn cost_requires_known_pricing_and_usage_and_discounts_only_reported_cache() {
        let mut usage = ModelUsage { input_tokens: Some(1000), output_tokens: Some(100), cached_tokens: Some(800) };
        let prices = json!({"usd_per_1k_input":0.01,"usd_per_1k_output":0.03,"usd_per_1k_cached_input":0.001});
        assert!((usage_cost(&usage, &prices).unwrap() - 0.0058).abs() < 1e-10);
        assert!(usage_cost(&usage, &json!({})).is_none());
        usage.cached_tokens = None;
        assert!(usage_cost(&usage, &prices).is_none());
        let no_discount = json!({"usd_per_1k_input":0.01,"usd_per_1k_output":0.03});
        assert!(usage_cost(&usage, &no_discount).is_none());
        usage.cached_tokens = Some(0);
        assert!((usage_cost(&usage, &no_discount).unwrap() - 0.013).abs() < 1e-10);
        usage.cached_tokens = Some(800);
        assert!(usage_cost(&usage, &no_discount).is_none());
        usage.output_tokens = None;
        assert!(usage_cost(&usage, &prices).is_none());
    }

    #[test]
    fn active_clock_excludes_waiting_and_counts_parallel_workers_once() {
        let (db, config) = active_fixture();
        let (main, main_lease) = begin(&db, &config, "main", "lease-main").unwrap();
        let (worker, worker_lease) = begin(&db, &config, "worker", "lease-worker").unwrap();
        let clock = clock(&db, "root").unwrap();
        advance(&clock, 100);
        let accrued = snapshot(&db.lock().unwrap(), "root").unwrap()["active_duration_ms"]
            .as_i64()
            .unwrap();
        assert!(
            (100..150).contains(&accrued),
            "parallel workers must not multiply active time: {accrued}"
        );
        main.as_ref().unwrap().suspend().unwrap();
        worker.as_ref().unwrap().suspend().unwrap();
        let paused = snapshot(&db.lock().unwrap(), "root").unwrap()["active_duration_ms"]
            .as_i64()
            .unwrap();
        advance(&clock, 10_000);
        assert_eq!(
            snapshot(&db.lock().unwrap(), "root").unwrap()["active_duration_ms"],
            paused
        );
        main.as_ref().unwrap().check().unwrap();
        worker.as_ref().unwrap().resume().unwrap();
        advance(&clock, 100);
        assert!(
            snapshot(&db.lock().unwrap(), "root").unwrap()["active_duration_ms"]
                .as_i64()
                .unwrap()
                >= paused + 100
        );
        drop(main_lease);
        drop(worker_lease);
        let leases: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM ui_request_activity", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leases, 0);
    }
    #[test]
    fn cancellation_and_panics_release_active_leases() {
        let (db, config) = active_fixture();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (_budget, _lease) = begin(&db, &config, "cancelled", "lease").unwrap();
            panic!("simulated executor cancellation");
        }));
        assert!(result.is_err());
        let count: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM ui_request_activity", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        let state = snapshot(&db.lock().unwrap(), "root").unwrap();
        let remaining = state["remaining_duration_ms"].clone();
        let clock = clock(&db, "root").unwrap();
        advance(&clock, 10_000);
        assert_eq!(
            snapshot(&db.lock().unwrap(), "root").unwrap()["remaining_duration_ms"],
            remaining
        );
    }
    #[test]
    fn reopening_uses_last_accrual_and_reconciles_stale_activity_without_downtime() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("active.sqlite");
        let config = {
            let connection = Connection::open(&path).unwrap();
            ui_store::initialize(&connection).unwrap();
            initialize(&connection).unwrap();
            let mut config = json!({});
            admit(&connection, "root", &mut config).unwrap();
            connection
                .execute(
                    "UPDATE ui_request_budgets SET active_ms=1500,used_model_calls=4",
                    [],
                )
                .unwrap();
            connection.execute("INSERT INTO ui_request_activity VALUES ('root','old-run','old-lease','old-process',0,1)",[]).unwrap();
            config
        };
        let db = crate::agent_host::DatabaseState::open(Connection::open(path).unwrap()).unwrap();
        {
            let conn = db.lock().unwrap();
            conn.execute("INSERT INTO ui_request_activity VALUES ('finished','other','lease','old-process',0,1)", []).unwrap();
            assert_eq!(clear_stale_activity(&conn).unwrap(), 2);
        }
        let (budget, lease) = begin(&db, &config, "resumed", "new-lease").unwrap();
        assert_eq!(clear_stale_activity(&db.lock().unwrap()).unwrap(), 0);
        let before = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert_eq!(before["used_model_calls"], 4);
        assert!((1500..1600).contains(&before["active_duration_ms"].as_i64().unwrap()));
        let stale: i64 = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM ui_request_activity WHERE process='old-process'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stale, 0);
        budget.unwrap().before_model_invocation().unwrap();
        drop(lease);
        assert_eq!(
            snapshot(&db.lock().unwrap(), "root").unwrap()["used_model_calls"],
            5
        );
    }
    #[test]
    fn selection_is_shared_across_reopen_and_reserves_the_last_call() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("selection.sqlite");
        let db = Connection::open(&path).unwrap();
        initialize(&db).unwrap();
        db.execute_batch("INSERT INTO ui_request_budgets(id,started_at_ms,deadline_ms,max_model_calls,max_duration_ms)
            VALUES ('root',0,60000,2,60000),('last',0,60000,1,60000)").unwrap();
        assert!(claim_selection(&db, "root").unwrap());
        drop(db);
        let db = Connection::open(path).unwrap();
        assert!(!claim_selection(&db, "root").unwrap());
        assert!(!claim_selection(&db, "last").unwrap());
        assert!(!claim_selection(&db, "missing").unwrap());
    }

    #[test]
    fn modes_share_the_full_request_budget_across_pause_and_reopen() {
        const HOUR: u64 = 60 * 60 * 1000;
        const FIRST_CALLS: u32 = 64;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("long-goal.sqlite");
        let connection = Connection::open(&path).unwrap();
        ui_store::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        ui_store::put(&connection, "setting", "persistence", json!({
            "enabled":true,"max_duration_seconds":21600,"max_model_calls":160
        })).unwrap();
        let mut config = json!({"agent_mode":"goal"});
        admit(&connection, "root", &mut config).unwrap();
        let policy_for = |db: &Connection, mode: &str| {
            let mut config = config.clone();
            config["agent_mode"] = json!(mode);
            policy(db, &config).unwrap().unwrap()
        };
        assert_eq!(policy_for(&connection, "goal").max_model_calls, 160);
        assert_eq!(policy_for(&connection, "normal").max_model_calls, 160);
        assert_eq!(policy_for(&connection, "plan").max_model_calls, 160);

        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let real_start = Instant::now();
        let (budget, lease) = begin(&db, &config, "goal-first", "lease-first").unwrap();
        let budget = budget.unwrap();
        let first = clock(&db, "root").unwrap();
        advance(&first, 2 * HOUR);
        for _ in 0..FIRST_CALLS {
            budget.before_model_invocation().unwrap();
        }
        budget.suspend().unwrap();
        let paused = snapshot(&db.lock().unwrap(), "root").unwrap();
        advance(&first, 8 * HOUR);
        assert_eq!(snapshot(&db.lock().unwrap(), "root").unwrap(), paused);
        drop(lease);
        drop(budget);
        drop(first);
        drop(db);

        let db = crate::agent_host::DatabaseState::open(Connection::open(path).unwrap()).unwrap();
        let (budget, lease) = begin(&db, &config, "goal-second", "lease-second").unwrap();
        let budget = budget.unwrap();
        let second = clock(&db, "root").unwrap();
        advance(&second, 3 * HOUR);
        budget.before_model_invocation().unwrap();
        let active = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert_eq!(active["max_duration_ms"], 6 * HOUR);
        assert_eq!(active["max_model_calls"], 160);
        assert_eq!(active["used_model_calls"], FIRST_CALLS + 1);
        // The two advances contribute exactly five hours. The live clock also
        // charges time spent doing real work, which varies with runner load.
        let active_ms = active["active_duration_ms"].as_u64().unwrap();
        let real_ms = real_start.elapsed().as_millis() as u64;
        assert!((5 * HOUR..=5 * HOUR + real_ms).contains(&active_ms),
            "recorded {active_ms} ms with {real_ms} ms of elapsed real time");
        assert_eq!(policy_for(&db.lock().unwrap(), "goal").max_model_calls, 160 - FIRST_CALLS - 1);
        advance(&second, HOUR);
        assert!(kageha_core::contracts::request_budget::is_exceeded(&budget.before_model_invocation().unwrap_err()));
        drop(lease);
        let exhausted = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert_eq!(exhausted["active_duration_ms"], 6 * HOUR);
        assert_eq!(exhausted["used_model_calls"], FIRST_CALLS + 1);
    }

    #[test]
    fn the_runtime_can_use_the_remaining_fraction_of_a_second() {
        let (db, config) = active_fixture();
        let db = db.lock().unwrap();
        db.execute("UPDATE ui_request_budgets SET active_ms=max_duration_ms-500,used_model_calls=max_model_calls-1", []).unwrap();
        assert!(available(&db, &config).unwrap());
        let policy = policy(&db, &config).unwrap().unwrap();
        assert_eq!(policy.max_duration_seconds, 1);
        assert_eq!(policy.max_model_calls, 1);
    }
    #[test]
    fn shared_budget_reservations_survive_handle_recreation_and_never_reset() {
        let connection = Connection::open_in_memory().unwrap();
        ui_store::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        ui_store::put(
            &connection,
            "setting",
            "persistence",
            json!({"enabled":true,"max_duration_seconds":7200,"max_model_calls":2}),
        )
        .unwrap();
        let mut config = json!({});
        admit(&connection, "request", &mut config).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        handle(&db, &config)
            .unwrap()
            .unwrap()
            .before_model_invocation()
            .unwrap();
        let worker = handle(&db, &config).unwrap().unwrap();
        {
            let connection = db.lock().unwrap();
            worker.check().unwrap();
            assert_eq!(
                snapshot(&connection, "request").unwrap()["used_model_calls"],
                1
            );
        }
        worker.before_model_invocation().unwrap();
        assert!(worker.before_model_invocation().is_err());
        assert_eq!(
            snapshot(&db.lock().unwrap(), "request").unwrap()["used_model_calls"],
            2
        );
    }
    #[test]
    fn expired_and_missing_budgets_fail_closed_and_legacy_has_no_budget() {
        let connection = Connection::open_in_memory().unwrap();
        ui_store::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        let mut config = json!({});
        admit(&connection, "request", &mut config).unwrap();
        connection
            .execute(
                "UPDATE ui_request_budgets SET active_ms=max_duration_ms",
                [],
            )
            .unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        assert!(handle(&db, &config)
            .unwrap()
            .unwrap()
            .before_model_invocation()
            .is_err());
        assert!(handle(&db, &json!({"request_budget_id":"missing"})).is_err());
        assert!(handle(&db, &json!({})).unwrap().is_none());
    }
    #[test]
    fn reopening_database_preserves_aggregate_and_recovery_checkpoint() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("requests.sqlite");
        let config = {
            let connection = Connection::open(&path).unwrap();
            ui_store::initialize(&connection).unwrap();
            initialize(&connection).unwrap();
            let mut config = json!({});
            admit(&connection, "root", &mut config).unwrap();
            let db = crate::agent_host::DatabaseState::open(connection).unwrap();
            handle(&db, &config)
                .unwrap()
                .unwrap()
                .before_model_invocation()
                .unwrap();
            save_recovery(
                &db.lock().unwrap(),
                &config,
                "session",
                &json!({"segments":3}),
            )
            .unwrap();
            config
        };
        let reopened = Connection::open(path).unwrap();
        initialize(&reopened).unwrap();
        assert_eq!(snapshot(&reopened, "root").unwrap()["used_model_calls"], 1);
        assert_eq!(policy(&reopened, &config).unwrap().unwrap().max_model_calls, 4999);
        assert_eq!(
            recovery(&reopened, &config, "session").unwrap()["segments"],
            3
        );
        assert!(recovery(&reopened, &config, "worker-session")
            .unwrap()
            .is_null());
    }

    #[test]
    fn invocations_can_use_the_entire_configured_model_budget() {
        let (db, config) = active_fixture();
        let budget = handle(&db, &config).unwrap().unwrap();
        db.lock().unwrap().execute("UPDATE ui_request_budgets SET max_model_calls=3 WHERE id='root'", []).unwrap();
        budget.before_model_invocation().unwrap();
        budget.before_model_invocation().unwrap();
        budget.before_model_invocation().unwrap();
        assert!(budget.before_model_invocation().is_err());
    }

    #[test]
    fn cached_tokens_are_recorded_per_call_and_cumulatively() {
        let (db, config) = active_fixture();
        let budget = handle(&db, &config).unwrap().unwrap();
        let fresh = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert_eq!(fresh["cached_tokens"], 0);
        assert_eq!(fresh["cache_usage_calls"], 0);
        assert!(fresh["last_call_cached_tokens"].is_null());
        let reported = |cached| ModelUsage { input_tokens: Some(10), output_tokens: Some(1), cached_tokens: cached };
        budget.record_usage(&reported(Some(1024))).unwrap();
        budget.record_usage(&reported(Some(512))).unwrap();
        let state = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert_eq!(state["last_call_cached_tokens"], 512);
        assert_eq!(state["cached_tokens"], 1536);
        assert_eq!(state["reported_input_tokens"], 20);
        assert_eq!(state["fresh_input_usage_calls"], 0);
        assert_eq!(state["reported_output_tokens"], 2);
        assert_eq!(state["input_usage_calls"], 2);
        assert_eq!(state["output_usage_calls"], 2);
        assert_eq!(state["last_call_input_tokens"], 10);
        assert_eq!(state["last_call_output_tokens"], 1);
        budget.record_usage(&reported(None)).unwrap();
        let state = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert!(state["last_call_cached_tokens"].is_null());
        assert_eq!(state["cached_tokens"], 1536);
        assert_eq!(state["cache_usage_calls"], 2);
        budget.record_usage(&ModelUsage::default()).unwrap();
        let state = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert!(state["last_call_input_tokens"].is_null());
        assert!(state["last_call_output_tokens"].is_null());
        assert_eq!(state["reported_input_tokens"], 30);
        assert_eq!(state["reported_output_tokens"], 3);
        assert_eq!(state["input_usage_calls"], 3);
        assert_eq!(state["output_usage_calls"], 3);
        budget.record_usage(&ModelUsage { input_tokens: Some(0), output_tokens: None, cached_tokens: Some(0) }).unwrap();
        let state = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert_eq!(state["reported_fresh_input_tokens"], 0);
        assert_eq!(state["fresh_input_usage_calls"], 1);
        assert_eq!(state["input_usage_calls"], 4);
        assert_eq!(state["output_usage_calls"], 3);
        assert_eq!(state["last_call_input_tokens"], 0);
        assert_eq!(state["last_call_cached_tokens"], 0);
        assert_eq!(state["cache_usage_calls"], 3);
        assert!(state["last_call_output_tokens"].is_null());
        budget.record_usage(&ModelUsage { input_tokens: Some(40), output_tokens: None, cached_tokens: Some(30) }).unwrap();
        let state = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert_eq!(state["reported_fresh_input_tokens"], 10);
        assert_eq!(state["fresh_input_usage_calls"], 2);
        assert_eq!(state["last_call_cached_tokens"], 30);
        assert_eq!(state["cache_usage_calls"], 4);
    }

    #[test]
    fn reported_usage_totals_saturate_without_sqlite_integer_overflow() {
        let (db, config) = active_fixture();
        let budget = handle(&db, &config).unwrap().unwrap();
        let usage = ModelUsage { input_tokens: Some(u64::MAX), output_tokens: Some(u64::MAX), cached_tokens: Some(u64::MAX) };
        budget.record_usage(&usage).unwrap();
        budget.record_usage(&usage).unwrap();
        let state = snapshot(&db.lock().unwrap(), "root").unwrap();
        assert_eq!(state["reported_input_tokens"], i64::MAX);
        assert_eq!(state["reported_output_tokens"], i64::MAX);
        assert_eq!(state["cached_tokens"], i64::MAX);
    }
    #[test]
    fn legacy_budget_table_gains_cache_columns() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE ui_request_budgets(id TEXT PRIMARY KEY, started_at_ms INTEGER NOT NULL, deadline_ms INTEGER NOT NULL,
            max_model_calls INTEGER NOT NULL, used_model_calls INTEGER NOT NULL DEFAULT 0,
            max_duration_ms INTEGER NOT NULL DEFAULT 0,active_ms INTEGER NOT NULL DEFAULT 0);
            INSERT INTO ui_request_budgets(id,started_at_ms,deadline_ms,max_model_calls) VALUES ('old',0,1000,5);").unwrap();
        initialize(&connection).unwrap();
        let state = snapshot(&connection, "old").unwrap();
        assert_eq!(state["cached_tokens"], 0);
        assert!(state["last_call_cached_tokens"].is_null());
        assert_eq!(state["reported_input_tokens"], 0);
        assert_eq!(state["reported_output_tokens"], 0);
        assert_eq!(state["input_usage_calls"], 0);
        assert_eq!(state["output_usage_calls"], 0);
        assert!(state["last_call_input_tokens"].is_null());
        assert!(state["last_call_output_tokens"].is_null());
        initialize(&connection).unwrap();
    }

    #[test]
    fn policy_changes_only_apply_to_new_requests() {
        let connection = Connection::open_in_memory().unwrap();
        ui_store::initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        let mut first = json!({});
        admit(&connection, "first", &mut first).unwrap();
        ui_store::put(
            &connection,
            "setting",
            "persistence",
            json!({
                "enabled":false,"max_duration_seconds":60,"max_model_calls":4
            }),
        )
        .unwrap();
        let mut second = json!({});
        admit(&connection, "second", &mut second).unwrap();
        assert_eq!(first["persistence"]["max_model_calls"], 5000);
        assert_eq!(first["persistence"]["max_duration_seconds"], 86400);
        assert_eq!(first["request_budget_id"], "first");
        assert_eq!(second["persistence"]["enabled"], false);
        assert!(second["request_budget_id"].is_null());
        assert!(available(&connection, &first).unwrap());
        assert!(!available(&connection, &second).unwrap());
    }

    #[test]
    fn settings_accept_up_to_100000_calls_and_7_days() {
        let parse = |calls: u64, seconds: u64| {
            Policy::parse(&json!({"enabled":true,"max_model_calls":calls,"max_duration_seconds":seconds}))
        };
        assert!(parse(100_000, 604_800).is_ok());
        assert!(parse(1, 1).is_ok());
        assert!(parse(100_001, 86_400).is_err());
        assert!(parse(5_000, 604_801).is_err());
        assert!(parse(0, 86_400).is_err());
    }
}
