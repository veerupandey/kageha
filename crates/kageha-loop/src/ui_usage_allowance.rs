//! Per-owner managed usage allowance with atomic concurrent reserve/settle metering,
//! separate managed vs owner-paid route enforcement, explicit consent for personal fallback,
//! missing-cost tracking, and one-time depletion notification state.

use crate::http::{Method, Request};
use crate::server;
use crate::ui_store::{db_error, ApiResult};
use crate::webui::{self, Database};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::io;

const ALLOWED_CALL_KINDS: &[&str] = &["direct", "scheduled", "worker", "reflection", "media"];

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_managed_allowance(
            owner TEXT PRIMARY KEY,
            currency TEXT NOT NULL DEFAULT 'USD',
            limit_cents INTEGER NOT NULL DEFAULT 0,
            reserved_cents INTEGER NOT NULL DEFAULT 0,
            settled_cents INTEGER NOT NULL DEFAULT 0,
            personal_fallback_consent INTEGER NOT NULL DEFAULT 0,
            depleted_notified_at INTEGER,
            revision INTEGER NOT NULL DEFAULT 1,
            updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS ui_allowance_reservations(
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            provider_request_key TEXT NOT NULL UNIQUE,
            call_kind TEXT NOT NULL,
            route_payer TEXT NOT NULL,
            model TEXT NOT NULL DEFAULT '',
            estimated_cents INTEGER NOT NULL,
            actual_cents INTEGER,
            cost_known INTEGER NOT NULL DEFAULT 1,
            status TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            settled_at INTEGER
         );
         CREATE INDEX IF NOT EXISTS ui_allowance_res_owner
            ON ui_allowance_reservations(owner, status, created_at DESC);
         CREATE TABLE IF NOT EXISTS ui_blocked_allowance(
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            chat_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            turn_id TEXT NOT NULL,
            call_kind TEXT NOT NULL,
            reason TEXT NOT NULL DEFAULT 'allowance_depleted',
            expires_at INTEGER,
            status TEXT NOT NULL DEFAULT 'blocked',
            created_at INTEGER NOT NULL,
            resumed_at INTEGER,
            UNIQUE(chat_id, request_id)
         );
         CREATE INDEX IF NOT EXISTS ui_blocked_allowance_owner
            ON ui_blocked_allowance(owner, status, created_at ASC);",
    )
}

pub(crate) fn is_managed_mode() -> bool {
    std::env::var("KAGEHA_MANAGED_MODE").ok().is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}
pub(crate) fn next_attempt_key(prefix: &str) -> String { format!("{prefix}:att-{}", uuid::Uuid::new_v4().simple()) }
pub(crate) fn estimate_attempt_cents(_model: &str, est_tokens: u64) -> i64 { ((est_tokens / 10_000) as i64 + 1).clamp(1, 25) }

pub(crate) fn observed_budget_cost(db: &Database, turn: &str) -> Option<(f64, u32)> {
    let c = db.lock().ok()?;
    let scope = crate::ui_persistence::task_scope(&c, turn).ok()?;
    c.query_row("SELECT reported_cost_usd, cost_usage_calls FROM ui_request_budgets WHERE id=?", [scope], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten()
}

pub(crate) fn record_blocked_work(db: &Database, owner: &str, chat_id: &str, request_id: &str, turn_id: &str, call_kind: &str, expires_at: Option<i64>, now: i64) -> ApiResult<String> {
    let id = format!("blk_{}", uuid::Uuid::new_v4().simple());
    db.lock().map_err(db_error)?.execute(
        "INSERT INTO ui_blocked_allowance(id,owner,chat_id,request_id,turn_id,call_kind,reason,expires_at,status,created_at) VALUES (?,?,?,?,?,?,'allowance_depleted',?,'blocked',?) ON CONFLICT(chat_id,request_id) DO NOTHING",
        params![id, owner, chat_id, request_id, turn_id, call_kind, expires_at, now],
    ).map_err(db_error)?;
    Ok(id)
}

fn finalize_allowance_update(tx: rusqlite::Transaction<'_>, owner: &str, can_resume: bool, now: i64) -> ApiResult<Value> {
    let mut resumed = Vec::new();
    if can_resume {
        tx.execute("UPDATE ui_blocked_allowance SET status='expired' WHERE owner=? AND status='blocked' AND expires_at IS NOT NULL AND expires_at<=?", params![owner, now]).map_err(db_error)?;
        let rows: Vec<(String, String, String, String, String)> = {
            let mut st = tx.prepare("SELECT id,chat_id,request_id,turn_id,call_kind FROM ui_blocked_allowance WHERE owner=? AND status='blocked' AND (expires_at IS NULL OR expires_at>?) ORDER BY created_at ASC").map_err(db_error)?;
            let out = st.query_map(params![owner, now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).map_err(db_error)?.collect::<Result<_, _>>().map_err(db_error)?;
            out
        };
        for (id, chat_id, request_id, turn_id, call_kind) in rows {
            let cancelled: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=? AND request_id=? AND status='cancelled')", params![chat_id, request_id], |r| r.get(0)).unwrap_or(false);
            if cancelled {
                tx.execute("UPDATE ui_blocked_allowance SET status='cancelled' WHERE id=? AND status='blocked'", [&id]).map_err(db_error)?;
                continue;
            }
            if tx.execute("UPDATE ui_blocked_allowance SET status='ready_to_resume', resumed_at=? WHERE id=? AND status='blocked'", params![now, id]).map_err(db_error)? == 1 {
                resumed.push(json!({"id": id, "chat_id": chat_id, "request_id": request_id, "turn_id": turn_id, "call_kind": call_kind}));
            }
        }
        if !resumed.is_empty() {
            let nid = format!("allowance-resumed-{owner}-{now}-{}", uuid::Uuid::new_v4().simple());
            let body = format!("Capacity restored: {} paused item(s) are ready to continue safely without repeating prior external effects.", resumed.len());
            tx.execute("INSERT OR IGNORE INTO ui_notifications(id,schedule_id,kind,title,body,origin_session_id,session_id,status,priority,created_at) VALUES (?,NULL,'allowance_resumed','Paused work ready to resume',?,'owner',NULL,'unread','normal',?)", params![nid, body, now]).map_err(db_error)?;
        }
    }
    let mut view = snapshot_tx(&tx, owner)?;
    tx.commit().map_err(db_error)?;
    view["resumed_count"] = json!(resumed.len());
    view["resumed_items"] = json!(resumed);
    Ok(view)
}

pub(crate) fn configure(
    db: &Database,
    owner: &str,
    currency: &str,
    limit_cents: i64,
    personal_fallback_consent: Option<bool>,
    now: i64,
) -> ApiResult<Value> {
    if limit_cents < 0 { return Err((400, "limit_cents must be non-negative".into())); }
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let (reserved, settled, prev_consent, prev_depleted): (i64, i64, i64, Option<i64>) = tx
        .query_row("SELECT reserved_cents, settled_cents, personal_fallback_consent, depleted_notified_at FROM ui_managed_allowance WHERE owner=?", [owner], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional().map_err(db_error)?.unwrap_or((0, 0, 0, None));
    let consent = personal_fallback_consent.map(|b| i64::from(b)).unwrap_or(prev_consent);
    let remaining = limit_cents.saturating_sub(reserved.saturating_add(settled));
    let next_depleted = if remaining > 0 { None } else { prev_depleted };
    tx.execute(
        "INSERT INTO ui_managed_allowance(owner,currency,limit_cents,reserved_cents,settled_cents,personal_fallback_consent,depleted_notified_at,revision,updated_at) VALUES (?,?,?,0,0,?,?,1,?)
         ON CONFLICT(owner) DO UPDATE SET currency=excluded.currency, limit_cents=excluded.limit_cents, personal_fallback_consent=excluded.personal_fallback_consent, depleted_notified_at=excluded.depleted_notified_at, revision=ui_managed_allowance.revision+1, updated_at=excluded.updated_at",
        params![owner, currency, limit_cents, consent, next_depleted, now],
    ).map_err(db_error)?;
    finalize_allowance_update(tx, owner, remaining > 0 || consent != 0, now)
}

pub(crate) fn set_personal_fallback_consent(db: &Database, owner: &str, consent: bool, now: i64) -> ApiResult<Value> {
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    if tx.execute("UPDATE ui_managed_allowance SET personal_fallback_consent=?, revision=revision+1, updated_at=? WHERE owner=?", params![i64::from(consent), now, owner]).map_err(db_error)? == 0 {
        return Err((404, "No managed allowance is configured for this owner".into()));
    }
    finalize_allowance_update(tx, owner, consent, now)
}

#[allow(clippy::too_many_arguments)]
fn insert_reservation(
    tx: &Connection,
    owner: &str,
    key: &str,
    call_kind: &str,
    route_payer: &str,
    model: &str,
    estimated_cents: i64,
    now: i64,
) -> ApiResult<String> {
    let res_id = format!("alw_{}", uuid::Uuid::new_v4().simple());
    tx.execute(
        "INSERT INTO ui_allowance_reservations(id,owner,provider_request_key,call_kind,route_payer,model,estimated_cents,status,created_at)
         VALUES (?,?,?,?,?,?,?,'reserved',?)",
        params![res_id, owner, key, call_kind, route_payer, model, estimated_cents, now],
    )
    .map_err(db_error)?;
    Ok(res_id)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn reserve(
    db: &Database,
    owner: &str,
    provider_request_key: &str,
    call_kind: &str,
    model: &str,
    estimated_cents: i64,
    requested_route: &str,
    now: i64,
) -> ApiResult<Value> {
    let key = provider_request_key.trim();
    if key.is_empty() {
        return Err((400, "provider_request_key is required".into()));
    }
    if !ALLOWED_CALL_KINDS.contains(&call_kind) {
        return Err((
            400,
            format!("call_kind must be one of {}", ALLOWED_CALL_KINDS.join(", ")),
        ));
    }
    if estimated_cents < 0 {
        return Err((400, "estimated_cents must be non-negative".into()));
    }
    if !matches!(requested_route, "managed" | "owner_paid") {
        return Err((400, "requested_route must be `managed` or `owner_paid`".into()));
    }

    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;

    // Idempotent check by provider_request_key first:
    // - Replaying an exact in-flight `reserved` request returns idempotently.
    // - Reusing a key after terminal settlement/release or with mismatched attributes is rejected (409)!
    let existing: Option<(String, String, String, String, i64, String)> = tx
        .query_row(
            "SELECT id, owner, route_payer, call_kind, estimated_cents, status
             FROM ui_allowance_reservations WHERE provider_request_key=?",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()
        .map_err(db_error)?;
    if let Some((res_id, prev_owner, route_payer, kind, est, status)) = existing {
        if prev_owner != owner || kind != call_kind || est != estimated_cents {
            return Err((409, "provider_request_key already exists with different attributes".into()));
        }
        if status != "reserved" {
            return Err((409, format!("provider_request_key is already finalized (status: {status})")));
        }
        tx.commit().map_err(db_error)?;
        return Ok(json!({
            "ok": true,
            "replayed": true,
            "reservation_id": res_id,
            "provider_request_key": key,
            "route_payer": route_payer,
            "call_kind": kind,
            "estimated_cents": est,
            "status": status,
        }));
    }

    if requested_route == "owner_paid" {
        let res_id = insert_reservation(&tx, owner, key, call_kind, "owner_paid", model, estimated_cents, now)?;
        tx.commit().map_err(db_error)?;
        return Ok(json!({
            "ok": true, "replayed": false, "reservation_id": res_id,
            "provider_request_key": key, "route_payer": "owner_paid",
            "estimated_cents": estimated_cents, "status": "reserved",
        }));
    }

    // Managed route: enforce atomic allowance ceiling!
    let row: Option<(i64, i64, i64, i64, Option<i64>)> = tx
        .query_row(
            "SELECT limit_cents, reserved_cents, settled_cents, personal_fallback_consent, depleted_notified_at
             FROM ui_managed_allowance WHERE owner=?",
            [owner],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((limit, reserved, settled, consent, depleted_at)) = row else {
        return Err((402, "No managed allowance configured for this owner".into()));
    };
    let used = reserved.saturating_add(settled);
    if used.saturating_add(estimated_cents) <= limit {
        let updated = tx
            .execute(
                "UPDATE ui_managed_allowance
                 SET reserved_cents=reserved_cents+?, revision=revision+1, updated_at=?
                 WHERE owner=? AND (reserved_cents + settled_cents + ?) <= limit_cents",
                params![estimated_cents, now, owner, estimated_cents],
            )
            .map_err(db_error)?;
        if updated == 1 {
            let res_id = insert_reservation(&tx, owner, key, call_kind, "managed", model, estimated_cents, now)?;
            tx.commit().map_err(db_error)?;
            return Ok(json!({
                "ok": true, "replayed": false, "reservation_id": res_id,
                "provider_request_key": key, "route_payer": "managed",
                "estimated_cents": estimated_cents, "status": "reserved",
            }));
        }
    }

    // Managed allowance depleted — mark `depleted_notified_at` ONCE atomically and emit one durable notification.
    let should_notify_once = depleted_at.is_none();
    if should_notify_once {
        let marked = tx
            .execute(
                "UPDATE ui_managed_allowance SET depleted_notified_at=?, revision=revision+1, updated_at=? WHERE owner=? AND depleted_notified_at IS NULL",
                params![now, now, owner],
            )
            .map_err(db_error)?;
        if marked == 1 {
            let rev: i64 = tx.query_row("SELECT revision FROM ui_managed_allowance WHERE owner=?", [owner], |r| r.get(0)).unwrap_or(1);
            let body = if consent != 0 {
                "Your managed usage allowance has been reached. Requests are now routing via your personal provider."
            } else {
                "Your managed usage allowance has been reached. Deterministic reminders still work; top up or enable personal-provider fallback in Settings to resume."
            };
            tx.execute("INSERT OR IGNORE INTO ui_notifications(id,schedule_id,kind,title,body,origin_session_id,session_id,status,priority,created_at) VALUES (?,NULL,'allowance_depleted','Managed usage allowance reached',?,'owner',NULL,'unread','high',?)",
                params![format!("allowance-depleted-{owner}-{rev}"), body, now]).map_err(db_error)?;
        }
    }

    // Separate managed vs owner-paid routes: NEVER switch payer without explicit personal fallback consent!
    if consent != 0 {
        let res_id = insert_reservation(&tx, owner, key, call_kind, "owner_paid", model, estimated_cents, now)?;
        tx.commit().map_err(db_error)?;
        return Ok(json!({
            "ok": true, "replayed": false, "reservation_id": res_id,
            "provider_request_key": key, "route_payer": "owner_paid",
            "fallback_applied": true, "should_notify_once": should_notify_once,
            "estimated_cents": estimated_cents, "status": "reserved",
        }));
    }

    tx.commit().map_err(db_error)?;
    Ok(json!({
        "ok": false,
        "code": "allowance_depleted",
        "fallback_requires_consent": true,
        "should_notify_once": should_notify_once,
        "deterministic_reminders_available": true,
        "error": "Managed allowance is exhausted; explicit consent is required before switching to a personal provider.",
    }))
}

pub(crate) fn settle(
    db: &Database,
    provider_request_key: &str,
    actual_cents: Option<i64>,
    status: &str,
    now: i64,
) -> ApiResult<Value> {
    if !matches!(status, "settled" | "released" | "uncertain") {
        return Err((400, "status must be `settled`, `released`, or `uncertain`".into()));
    }
    if actual_cents.is_some_and(|a| a < 0) {
        return Err((400, "actual_cents must be non-negative".into()));
    }
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let row: Option<(String, String, String, i64, String)> = tx
        .query_row(
            "SELECT id, owner, route_payer, estimated_cents, status
             FROM ui_allowance_reservations WHERE provider_request_key=?",
            [provider_request_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((res_id, owner, route_payer, est_cents, prev_status)) = row else {
        return Err((404, "Allowance reservation not found".into()));
    };
    // Idempotent settle-once per provider request!
    if prev_status == "settled" || prev_status == "released" {
        tx.commit().map_err(db_error)?;
        return Ok(json!({
            "ok": true,
            "idempotent": true,
            "reservation_id": res_id,
            "status": prev_status,
        }));
    }
    let cost_known = if actual_cents.is_some() { 1i64 } else { 0i64 };
    if route_payer == "managed" {
        match status {
            "settled" => {
                // If actual cost data is missing, track `cost_known=0` explicitly and settle conservatively at estimate.
                let charge = actual_cents.unwrap_or(est_cents);
                tx.execute(
                    "UPDATE ui_managed_allowance
                     SET reserved_cents=MAX(0, reserved_cents-?),
                         settled_cents=settled_cents+?,
                         revision=revision+1, updated_at=?
                     WHERE owner=?",
                    params![est_cents, charge, now, owner],
                )
                .map_err(db_error)?;
            }
            "released" => {
                tx.execute(
                    "UPDATE ui_managed_allowance
                     SET reserved_cents=MAX(0, reserved_cents-?),
                         revision=revision+1, updated_at=?
                     WHERE owner=?",
                    params![est_cents, now, owner],
                )
                .map_err(db_error)?;
            }
            "uncertain" => {
                // Preserve reserved capacity until reconciled.
            }
            _ => {}
        }
    }
    tx.execute(
        "UPDATE ui_allowance_reservations
         SET actual_cents=?, cost_known=?, status=?, settled_at=?
         WHERE id=?",
        params![actual_cents, cost_known, status, now, res_id],
    )
    .map_err(db_error)?;
    let snap = snapshot_tx(&tx, &owner)?;
    tx.commit().map_err(db_error)?;
    Ok(json!({
        "ok": true,
        "idempotent": false,
        "reservation_id": res_id,
        "status": status,
        "cost_known": cost_known != 0,
        "allowance": snap,
    }))
}

fn snapshot_tx(tx: &Connection, owner: &str) -> ApiResult<Value> {
    let row: Option<(String, i64, i64, i64, i64, Option<i64>, i64)> = tx
        .query_row(
            "SELECT currency, limit_cents, reserved_cents, settled_cents, personal_fallback_consent, depleted_notified_at, revision
             FROM ui_managed_allowance WHERE owner=?",
            [owner],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()
        .map_err(db_error)?;
    let missing_cost_count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM ui_allowance_reservations WHERE owner=? AND cost_known=0 AND status='settled'",
            [owner],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let blocked_count: i64 = tx.query_row("SELECT COUNT(*) FROM ui_blocked_allowance WHERE owner=? AND status='blocked'", [owner], |r| r.get(0)).unwrap_or(0);
    let Some((currency, limit, reserved, settled, consent, depleted_at, rev)) = row else {
        return Ok(json!({"configured": false, "managed_mode": is_managed_mode(), "owner": owner, "missing_cost_count": missing_cost_count, "blocked_count": blocked_count}));
    };
    let used = reserved.saturating_add(settled);
    let remaining = limit.saturating_sub(used).max(0);
    Ok(json!({
        "configured": true,
        "managed_mode": is_managed_mode(),
        "owner": owner,
        "currency": currency,
        "limit_cents": limit,
        "reserved_cents": reserved,
        "settled_cents": settled,
        "remaining_cents": remaining,
        "depleted": used >= limit,
        "depleted_notified_at": depleted_at,
        "personal_fallback_consent": consent != 0,
        "missing_cost_count": missing_cost_count,
        "blocked_count": blocked_count,
        "revision": rev,
    }))
}

/// Reserves allowance for a production inference turn ONLY when a managed allowance is configured
/// for this owner (keeping self-hosted local runs zero-ceremony). Returns:
/// - `Ok(None)` when no managed allowance is configured
/// - `Ok(Some(res))` when reserved (or fell back with explicit consent)
/// - `Err((402, msg))` when managed allowance is depleted without explicit personal fallback consent
pub(crate) fn reserve_if_configured(
    db: &Database,
    owner: &str,
    provider_request_key: &str,
    call_kind: &str,
    model: &str,
    estimated_cents: i64,
    now: i64,
) -> ApiResult<Option<Value>> {
    let configured: bool = {
        let c = db.lock().map_err(db_error)?;
        c.query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_managed_allowance WHERE owner=?)",
            [owner],
            |r| r.get(0),
        )
        .map_err(db_error)?
    };
    if !configured {
        if is_managed_mode() {
            return Err((402, "Managed allowance is required in managed mode before running inference".into()));
        }
        return Ok(None);
    }
    let res = reserve(
        db,
        owner,
        provider_request_key,
        call_kind,
        model,
        estimated_cents,
        "managed",
        now,
    )?;
    if res["ok"] == true {
        Ok(Some(res))
    } else {
        Err((
            402,
            res["error"]
                .as_str()
                .unwrap_or("Managed allowance is exhausted")
                .to_string(),
        ))
    }
}

pub(crate) fn handle(mut request: Request, db: &Database, path: &str) -> io::Result<()> {
    let now = crate::ui_schedules::timestamp();
    let method = request.method().clone();
    let result: ApiResult<(u16, Value)> = (|| match (method, path) {
        (Method::Get, "/api/allowance") => {
            let c = db.lock().map_err(db_error)?;
            let snap = snapshot_tx(&c, "owner")?;
            Ok((200, json!({"ok": true, "allowance": snap})))
        }
        (Method::Put | Method::Post, "/api/allowance") => {
            let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let currency = body["currency"].as_str().unwrap_or("USD").trim();
            let limit_cents = body["limit_cents"]
                .as_i64()
                .ok_or((400, "limit_cents integer is required".into()))?;
            let consent = body.get("personal_fallback_consent").and_then(Value::as_bool);
            let snap = configure(db, "owner", currency, limit_cents, consent, now)?;
            Ok((200, json!({"ok": true, "allowance": snap})))
        }
        (Method::Post, "/api/allowance/reserve") => {
            let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let key = body["provider_request_key"].as_str().unwrap_or("");
            let call_kind = body["call_kind"].as_str().unwrap_or("direct");
            let model = body["model"].as_str().unwrap_or("");
            let est = body["estimated_cents"]
                .as_i64()
                .ok_or((400, "estimated_cents integer is required".into()))?;
            let route = body["requested_route"].as_str().unwrap_or("managed");
            let res = reserve(db, "owner", key, call_kind, model, est, route, now)?;
            let status = if res["ok"] == true { 200 } else { 402 };
            Ok((status, res))
        }
        (Method::Post, "/api/allowance/consent") => {
            let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let consent = body
                .get("personal_fallback_consent")
                .and_then(Value::as_bool)
                .ok_or((400, "personal_fallback_consent boolean is required".into()))?;
            let snap = set_personal_fallback_consent(db, "owner", consent, now)?;
            Ok((200, json!({"ok": true, "allowance": snap})))
        }
        (Method::Post, "/api/allowance/settle") => {
            let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let key = body["provider_request_key"].as_str().unwrap_or("");
            let actual = body.get("actual_cents").and_then(Value::as_i64);
            let status = body["status"].as_str().unwrap_or("settled");
            let res = settle(db, key, actual, status, now)?;
            Ok((200, res))
        }
        _ => Err((405, "Method not allowed".into())),
    })();
    match result {
        Ok((code, v)) => server::response(request, code, v),
        Err((code, e)) => server::response(request, code, json!({"error": e})),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Database {
        let c = Connection::open_in_memory().unwrap();
        crate::ui_schedules::initialize(&c).unwrap();
        c.execute_batch("CREATE TABLE IF NOT EXISTS native_chat_turns(sequence INTEGER PRIMARY KEY AUTOINCREMENT, chat_id TEXT, request_id TEXT, message TEXT, answer TEXT, status TEXT);").unwrap();
        initialize(&c).unwrap();
        crate::agent_host::DatabaseState::open(c).unwrap()
    }

    #[test]
    fn depletion_notifies_once_and_resumes_non_expired_blocked_work_once() {
        let db = test_db();
        configure(&db, "owner", "USD", 5, Some(false), 1_000).unwrap();
        assert_eq!(reserve(&db, "owner", "k1", "direct", "gpt-5", 5, "managed", 1_001).unwrap()["ok"], true);
        let r2 = reserve(&db, "owner", "k2", "direct", "gpt-5", 2, "managed", 1_002).unwrap();
        assert_eq!((&r2["ok"], &r2["code"], &r2["should_notify_once"]), (&json!(false), &json!("allowance_depleted"), &json!(true)));
        assert_eq!(reserve(&db, "owner", "k3", "scheduled", "gpt-5", 2, "managed", 1_003).unwrap()["should_notify_once"], false);
        let n: i64 = db.lock().unwrap().query_row("SELECT COUNT(*) FROM ui_notifications WHERE kind='allowance_depleted'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);

        record_blocked_work(&db, "owner", "c1", "req-expired", "t1", "scheduled", Some(1_500), 1_005).unwrap();
        record_blocked_work(&db, "owner", "c1", "req-live", "t2", "direct", Some(5_000), 1_006).unwrap();
        let topped = configure(&db, "owner", "USD", 20, None, 2_000).unwrap();
        assert_eq!((&topped["resumed_count"], &topped["resumed_items"][0]["request_id"]), (&json!(1), &json!("req-live")));
        assert_eq!(configure(&db, "owner", "USD", 30, None, 2_001).unwrap()["resumed_count"], 0);
    }

    #[test]
    fn explicit_personal_fallback_consent_resumes_and_routes_owner_paid() {
        let db = test_db();
        configure(&db, "owner", "USD", 0, Some(false), 1_000).unwrap();
        let b = reserve(&db, "owner", "k1", "direct", "gpt-5", 2, "managed", 1_001).unwrap();
        assert_eq!((&b["ok"], &b["fallback_requires_consent"]), (&json!(false), &json!(true)));
        record_blocked_work(&db, "owner", "c1", "req-1", "t1", "direct", None, 1_002).unwrap();
        let c = set_personal_fallback_consent(&db, "owner", true, 1_010).unwrap();
        assert_eq!((&c["personal_fallback_consent"], &c["resumed_count"]), (&json!(true), &json!(1)));
        let fb = reserve(&db, "owner", "k2", "direct", "gpt-5", 2, "managed", 1_011).unwrap();
        assert_eq!((&fb["ok"], &fb["route_payer"], &fb["fallback_applied"]), (&json!(true), &json!("owner_paid"), &json!(true)));
    }
}
