//! Wave 4: Private Eval Lab & Counterfactual Workflow Insights (read-only over persisted tables).
use crate::http::{Method, Request};
use crate::ui_prompt_budget::Profile;
use crate::ui_store::{db_error, ApiResult};
use crate::webui::Database;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io;

pub(crate) fn handle(request: Request, db: &Database, path: &str) -> io::Result<()> {
    if *request.method() != Method::Get {
        crate::server::response(request, 405, json!({"error":"GET required"}));
        return Ok(());
    }
    let result = match path {
        "/api/eval/summary" => summary(db, crate::webui::query(request.url(), "limit").parse().unwrap_or(50).clamp(1, 500)),
        "/api/eval/insights" => insights(db),
        _ => Err((404, "route_not_found".into())),
    };
    match result {
        Ok(value) => crate::server::response(request, 200, value),
        Err((status, error)) => crate::server::response(request, status, json!({"error": error})),
    }
    Ok(())
}

fn profile_footprints() -> Value {
    const TOOLS: &[&str] = &[
        "shell", "read_file", "write_file", "edit_file", "browser", "browser_secret", "computer",
        "overlay_draw", "overlay_clear", "web_search", "web_fetch", "memory_search", "memory_put",
        "scheduled_jobs", "canvas", "ui", "ask_human", "task_plan", "discover_capabilities",
        "skill_read", "skill_author", "view_image", "integration_read", "mcp_call", "agent_spawn", "agent_wait", "agent_cancel",
    ];
    let catalog: Vec<Value> = TOOLS.iter().map(|n| json!({"type":"function","function":{"name":n,"description":"","parameters":{"type":"object"}}})).collect();
    let measure = |p: Profile| {
        let active: Vec<Value> = catalog.iter().filter(|t| p.core_tool(t)).cloned().collect();
        let schema_bytes: usize = active.iter().map(|t| t.to_string().len()).sum();
        let prompt_bytes = crate::ui_prompt::environment(&active, p).map(|s| s.len()).unwrap_or(0);
        json!({"tool_count": active.len(), "schema_bytes": schema_bytes, "prompt_bytes": prompt_bytes})
    };
    json!({"freehand": measure(Profile::Freehand), "lean": measure(Profile::Lean), "guided": measure(Profile::Guided)})
}

pub(crate) fn summary(db: &Database, limit: usize) -> ApiResult<Value> {
    let conn = db.lock().map_err(db_error)?;
    let mut stmt = conn.prepare("SELECT chat_id, request_id, status FROM native_chat_turns WHERE status IN ('completed','failed','cancelled','error','interrupted','unverified') ORDER BY sequence DESC LIMIT ?1").map_err(db_error)?;
    let turns: Vec<(String, String, String)> = stmt.query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(db_error)?.filter_map(Result::ok).collect();
    let mut receipts_by_turn: HashMap<String, (u64, u64)> = HashMap::new();
    if let Ok(mut s) = conn.prepare("SELECT turn_id, COUNT(*), COALESCE(SUM(duration_ms),0) FROM ui_operation_receipts GROUP BY turn_id") {
        for (k, c, d) in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))).into_iter().flatten().flatten() {
            receipts_by_turn.insert(k, (c.max(0) as u64, d.max(0) as u64));
        }
    }
    let mut approvals_by_turn: HashMap<String, u64> = HashMap::new();
    if let Ok(mut s) = conn.prepare("SELECT turn_id, COUNT(*) FROM ui_approvals GROUP BY turn_id") {
        for (k, c) in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).into_iter().flatten().flatten() {
            approvals_by_turn.insert(k, c.max(0) as u64);
        }
    }
    let mut budgets_by_turn: HashMap<String, (u64, u64)> = HashMap::new();
    if let Ok(mut s) = conn.prepare("SELECT id, active_ms, used_model_calls FROM ui_request_budgets") {
        for (k, ms, calls) in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))).into_iter().flatten().flatten() {
            budgets_by_turn.insert(k, (ms.max(0) as u64, calls.max(0) as u64));
        }
    }
    let (mut completed, mut total_receipts, mut total_calls, mut attention_events) = (0u64, 0u64, 0u64, 0u64);
    let mut durations: Vec<u64> = Vec::new();
    for (chat, req, status) in &turns {
        let tid = format!("{chat}/{req}");
        if status == "completed" { completed += 1; }
        if let Some(&(rc, dur)) = receipts_by_turn.get(&tid) {
            total_receipts += rc;
            if !budgets_by_turn.contains_key(&tid) && dur > 0 { durations.push(dur); }
        }
        if let Some(&(active_ms, calls)) = budgets_by_turn.get(&tid) {
            total_calls += calls;
            if active_ms > 0 { durations.push(active_ms); }
        }
        attention_events += approvals_by_turn.get(&tid).copied().unwrap_or(0);
    }
    durations.sort_unstable();
    let total = turns.len() as u64;
    Ok(json!({
        "turns_evaluated": total,
        "completed_turns": completed,
        "verified_outcomes": Value::Null,
        "completion_rate": (total > 0).then(|| completed as f64 / total as f64),
        "median_duration_ms": (!durations.is_empty()).then(|| durations[durations.len() / 2]),
        "mean_duration_ms": (!durations.is_empty()).then(|| durations.iter().sum::<u64>() / durations.len() as u64),
        "total_model_calls": total_calls,
        "total_receipts": total_receipts,
        "human_attention_events": attention_events,
        "attention_source": "approval_prompts",
        "completions_per_attention_event": (attention_events > 0).then(|| completed as f64 / attention_events as f64),
        "profiles": profile_footprints(),
    }))
}

pub(crate) fn insights(db: &Database) -> ApiResult<Value> {
    let conn = db.lock().map_err(db_error)?;
    let mut items: Vec<Value> = Vec::new();
    if let Ok(mut s) = conn.prepare("SELECT r.schedule_id, COUNT(*), MAX(r.name) FROM ui_schedule_runs r JOIN native_chat_turns t ON t.chat_id=r.session AND t.request_id=r.request WHERE t.status='completed' AND TRIM(COALESCE(t.answer,''))='SILENT_OK' GROUP BY r.schedule_id HAVING COUNT(*) >= 3") {
        for (sid, count, name) in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))).into_iter().flatten().flatten() {
            items.push(json!({"kind":"silent_schedule_relaxation","evidence_ids":[sid],"occurrences":count,"recommendation":format!("Schedule '{name}' had {count} recorded silent runs; consider exception-only alerts or a wider cadence.")}));
        }
    }
    if let Ok(mut s) = conn.prepare("SELECT action, COUNT(*) FROM ui_approvals WHERE decision='approved' GROUP BY action HAVING COUNT(*) >= 2") {
        for (action, count) in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).into_iter().flatten().flatten() {
            if !crate::ui_approvals::is_checkout(&action, &Value::Null) {
                items.push(json!({"kind":"repeated_approval_grant","evidence_ids":[action],"occurrences":count,"potential_interruptions_saved":count - 1,"recommendation":format!("Action '{action}' was approved manually {count} times; a scoped standing grant or Full autonomy mode can eliminate repeat prompts.")}));
            }
        }
    }
    let mut by_turn: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Ok(mut s) = conn.prepare("SELECT turn_id, operation FROM ui_operation_receipts WHERE ok=1 ORDER BY id ASC") {
        for (tid, op) in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).into_iter().flatten().flatten() {
            by_turn.entry(tid).or_default().push(op);
        }
    }
    let mut by_sig: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
    for (tid, ops) in by_turn { if ops.len() >= 2 { by_sig.entry(ops).or_default().push(tid); } }
    for (ops, turns) in by_sig {
        if turns.len() >= 2 {
            items.push(json!({"kind":"repeatable_skill_candidate","evidence_ids":turns,"occurrences":turns.len(),"step_count":ops.len(),"sequence":ops,"recommendation":format!("Verified {}-step workflow ran {} times; compile it via `kg skill compile <name>`.", ops.len(), turns.len())}));
        }
    }
    Ok(json!({"count": items.len(), "insights": items}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_summary_and_counterfactual_insights_use_persisted_evidence() {
        let conn = crate::webui::test_mem_db();
        conn.execute_batch(
            "INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES ('c1','r1','check','SILENT_OK','completed'),('c2','r2','check','SILENT_OK','completed'),('c3','r3','check','SILENT_OK','completed'),('c4','r4','fail','','failed');
             INSERT INTO ui_schedule_runs(schedule_id,due,due_local,session,request,turn,name,delivery) VALUES ('s1',1,'t1','c1','r1','c1/r1','Morning Check','chat'),('s1',2,'t2','c2','r2','c2/r2','Morning Check','chat'),('s1',3,'t3','c3','r3','c3/r3','Morning Check','chat');
             INSERT INTO ui_approvals(id,chat_id,turn_id,action,detail,context,decision) VALUES ('a1','c1','c1/r1','gmail_send','d','{}','approved'),('a2','c2','c2/r2','gmail_send','d','{}','approved'),('a3','c1','c1/r1','checkout','d','{}','approved'),('a4','c2','c2/r2','checkout','d','{}','approved');
             INSERT INTO ui_operation_receipts(chat_id,turn_id,operation,effect,ok,duration_ms,summary,created_at) VALUES ('c1','c1/r1','memory.search','read',1,10,'ok',1),('c1','c1/r1','ui.apply','ui',1,20,'ok',2),('c2','c2/r2','memory.search','read',1,15,'ok',3),('c2','c2/r2','ui.apply','ui',1,25,'ok',4);",
        ).unwrap();
        let db = crate::agent_host::DatabaseState::open(conn).unwrap();
        let rep = summary(&db, 50).unwrap();
        assert_eq!((&rep["turns_evaluated"], &rep["completed_turns"], &rep["human_attention_events"]), (&json!(4), &json!(3), &json!(4)));
        assert!(rep["verified_outcomes"].is_null());
        assert!(rep["profiles"]["freehand"]["tool_count"].as_u64().unwrap() < rep["profiles"]["lean"]["tool_count"].as_u64().unwrap());
        assert!(rep["profiles"]["freehand"]["schema_bytes"].as_u64().unwrap() < rep["profiles"]["lean"]["schema_bytes"].as_u64().unwrap());
        let ins = insights(&db).unwrap();
        let kinds: Vec<&str> = ins["insights"].as_array().unwrap().iter().filter_map(|v| v["kind"].as_str()).collect();
        for expected in ["silent_schedule_relaxation", "repeated_approval_grant", "repeatable_skill_candidate"] {
            assert!(kinds.contains(&expected), "{expected}: {ins}");
        }
        assert!(!ins.to_string().contains("\"checkout\""));
    }
}
