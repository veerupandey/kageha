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
            ON ui_allowance_reservations(owner, status, created_at DESC);",
    )
}

pub(crate) fn configure(
    db: &Database,
    owner: &str,
    currency: &str,
    limit_cents: i64,
    personal_fallback_consent: Option<bool>,
    now: i64,
) -> ApiResult<Value> {
    if limit_cents < 0 {
        return Err((400, "limit_cents must be non-negative".into()));
    }
    let mut c = db.lock().map_err(db_error)?;
    let tx = c.transaction().map_err(db_error)?;
    let prev: Option<(i64, i64, i64, Option<i64>)> = tx
        .query_row(
            "SELECT reserved_cents, settled_cents, personal_fallback_consent, depleted_notified_at
             FROM ui_managed_allowance WHERE owner=?",
            [owner],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(db_error)?;
    let (reserved, settled, prev_consent, prev_depleted) = prev.unwrap_or((0, 0, 0, None));
    let consent = personal_fallback_consent
        .map(|b| if b { 1i64 } else { 0i64 })
        .unwrap_or(prev_consent);
    let remaining = limit_cents.saturating_sub(reserved.saturating_add(settled));
    let next_depleted = if remaining > 0 { None } else { prev_depleted };
    tx.execute(
        "INSERT INTO ui_managed_allowance(owner,currency,limit_cents,reserved_cents,settled_cents,personal_fallback_consent,depleted_notified_at,revision,updated_at)
         VALUES (?,?,?,0,0,?,?,1,?)
         ON CONFLICT(owner) DO UPDATE SET
           currency=excluded.currency,
           limit_cents=excluded.limit_cents,
           personal_fallback_consent=excluded.personal_fallback_consent,
           depleted_notified_at=excluded.depleted_notified_at,
           revision=ui_managed_allowance.revision+1,
           updated_at=excluded.updated_at",
        params![owner, currency, limit_cents, consent, next_depleted, now],
    )
    .map_err(db_error)?;
    let view = snapshot_tx(&tx, owner)?;
    tx.commit().map_err(db_error)?;
    Ok(view)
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

    // Idempotent check by provider_request_key first: never double-reserve on retries.
    let existing: Option<(String, String, String, i64, String)> = tx
        .query_row(
            "SELECT id, route_payer, call_kind, estimated_cents, status
             FROM ui_allowance_reservations WHERE provider_request_key=?",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(db_error)?;
    if let Some((res_id, route_payer, kind, est, status)) = existing {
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

    // Managed allowance depleted — mark `depleted_notified_at` ONCE atomically.
    let should_notify_once = depleted_at.is_none();
    if should_notify_once {
        tx.execute(
            "UPDATE ui_managed_allowance SET depleted_notified_at=?, revision=revision+1, updated_at=? WHERE owner=? AND depleted_notified_at IS NULL",
            params![now, now, owner],
        )
        .map_err(db_error)?;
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
    let Some((currency, limit, reserved, settled, consent, depleted_at, rev)) = row else {
        return Ok(json!({
            "configured": false,
            "owner": owner,
            "missing_cost_count": missing_cost_count,
        }));
    };
    let remaining = limit.saturating_sub(reserved.saturating_add(settled));
    Ok(json!({
        "configured": true,
        "owner": owner,
        "currency": currency,
        "limit_cents": limit,
        "reserved_cents": reserved,
        "settled_cents": settled,
        "remaining_cents": remaining,
        "depleted": remaining == 0,
        "depleted_notified_at": depleted_at,
        "personal_fallback_consent": consent != 0,
        "missing_cost_count": missing_cost_count,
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
        .unwrap_or(false)
    };
    if !configured {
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
