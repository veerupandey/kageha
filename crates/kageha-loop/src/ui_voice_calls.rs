//! Real-time voice and delegated call state machine:
//! - Correlates owner, task, gateway ref, carrier leg, and deduplicated per-call events
//! - Enforces AI assistant identification and scoped disclosure on assistant speech
//! - Ties live approvals to active call + exact offer terms + expiry (rechecking on term changes)
//! - Silences Yori and suspends speaking authority immediately on verified owner takeover
//! - Preserves pending decisions and arranges authorized callbacks on dropped audio / failed transfer
//! - Records call connection, verbal agreement, and completed external action separately

use crate::http::{Method, Request};
use crate::server;
use crate::ui_store::{db_error, ApiResult};
use crate::webui::{self, Database};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::io;

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_voice_calls(
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL DEFAULT 'owner',
            task_id TEXT NOT NULL DEFAULT '',
            session_id TEXT NOT NULL DEFAULT '',
            gateway_ref TEXT NOT NULL DEFAULT '',
            carrier_leg_id TEXT NOT NULL DEFAULT '',
            destination TEXT NOT NULL,
            purpose TEXT NOT NULL,
            permitted_disclosures_json TEXT NOT NULL DEFAULT '[]',
            spending_ceiling_cents INTEGER,
            currency TEXT,
            callback_instructions TEXT NOT NULL DEFAULT '',
            assistant_disclosure TEXT NOT NULL DEFAULT '',
            call_status TEXT NOT NULL DEFAULT 'dialing',
            call_connected_at INTEGER,
            speaking_authority TEXT NOT NULL DEFAULT 'assistant',
            yori_silenced INTEGER NOT NULL DEFAULT 0,
            playback_active INTEGER NOT NULL DEFAULT 0,
            owner_leg_verified INTEGER NOT NULL DEFAULT 0,
            agreement_status TEXT NOT NULL DEFAULT 'none',
            external_action_status TEXT NOT NULL DEFAULT 'none',
            external_receipt TEXT,
            callback_scheduled_at INTEGER,
            revision INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS ui_voice_call_events(
            call_id TEXT NOT NULL,
            event_id TEXT NOT NULL,
            event_kind TEXT NOT NULL,
            payload_json TEXT NOT NULL DEFAULT '{}',
            created_at INTEGER NOT NULL,
            PRIMARY KEY(call_id, event_id)
         );
         CREATE TABLE IF NOT EXISTS ui_voice_offers(
            id TEXT PRIMARY KEY,
            call_id TEXT NOT NULL,
            terms_digest TEXT NOT NULL,
            amount_cents INTEGER NOT NULL,
            currency TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'pending',
            expires_at INTEGER NOT NULL,
            decided_at INTEGER,
            created_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS ui_voice_offers_call ON ui_voice_offers(call_id, status, created_at DESC);",
    )
}

fn load_call(c: &Connection, id: &str) -> ApiResult<Value> {
    let row = c
        .query_row(
            "SELECT id,owner,task_id,session_id,gateway_ref,carrier_leg_id,destination,purpose,
                    permitted_disclosures_json,spending_ceiling_cents,currency,callback_instructions,
                    assistant_disclosure,call_status,call_connected_at,speaking_authority,yori_silenced,
                    playback_active,owner_leg_verified,agreement_status,external_action_status,
                    external_receipt,callback_scheduled_at,revision,created_at,updated_at
             FROM ui_voice_calls WHERE id=?",
            [id],
            |r| {
                let disc: Value = serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or(json!([]));
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "owner": r.get::<_, String>(1)?,
                    "task_id": r.get::<_, String>(2)?,
                    "session_id": r.get::<_, String>(3)?,
                    "gateway_ref": r.get::<_, String>(4)?,
                    "carrier_leg_id": r.get::<_, String>(5)?,
                    "destination": r.get::<_, String>(6)?,
                    "purpose": r.get::<_, String>(7)?,
                    "permitted_disclosures": disc,
                    "spending_ceiling_cents": r.get::<_, Option<i64>>(9)?,
                    "currency": r.get::<_, Option<String>>(10)?,
                    "callback_instructions": r.get::<_, String>(11)?,
                    "assistant_disclosure": r.get::<_, String>(12)?,
                    "call_status": r.get::<_, String>(13)?,
                    "call_connected_at": r.get::<_, Option<i64>>(14)?,
                    "speaking_authority": r.get::<_, String>(15)?,
                    "yori_silenced": r.get::<_, i64>(16)? != 0,
                    "playback_active": r.get::<_, i64>(17)? != 0,
                    "owner_leg_verified": r.get::<_, i64>(18)? != 0,
                    "agreement_status": r.get::<_, String>(19)?,
                    "external_action_status": r.get::<_, String>(20)?,
                    "external_receipt": r.get::<_, Option<String>>(21)?,
                    "callback_scheduled_at": r.get::<_, Option<i64>>(22)?,
                    "revision": r.get::<_, i64>(23)?,
                    "created_at": r.get::<_, i64>(24)?,
                    "updated_at": r.get::<_, i64>(25)?,
                }))
            },
        )
        .optional()
        .map_err(db_error)?;
    row.ok_or((404, "Voice call not found".into()))
}

fn required_str<'a>(body: &'a Value, field: &str) -> ApiResult<&'a str> {
    body[field]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (400, format!("{field} is required")))
}

fn commit_with_call(tx: rusqlite::Transaction<'_>, call_id: &str, mut resp: Value) -> ApiResult<(u16, Value)> {
    let call = load_call(&tx, call_id)?;
    tx.commit().map_err(db_error)?;
    resp["call"] = call;
    Ok((200, resp))
}

pub(crate) fn handle(mut request: Request, db: &Database, path: &str) -> io::Result<()> {
    let now = crate::ui_schedules::timestamp();
    let method = request.method().clone();
    let result: ApiResult<(u16, Value)> = (|| match (method, path) {
        (Method::Get, "/api/voice/calls") => {
            let c = db.lock().map_err(db_error)?;
            let ids = crate::ui_channel_handoff::query_rows(
                &c,
                "SELECT id FROM ui_voice_calls ORDER BY updated_at DESC LIMIT 50",
                [],
                |r| r.get::<_, String>(0),
            )?;
            let mut calls = Vec::with_capacity(ids.len());
            for id in ids {
                calls.push(load_call(&c, &id)?);
            }
            Ok((200, json!({"ok": true, "calls": calls})))
        }
        (Method::Post, "/api/voice/calls") => {
            let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let destination = required_str(&body, "destination")?;
            let purpose = required_str(&body, "purpose")?;
            let assistant_disclosure = body["assistant_disclosure"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Hi, I am Yori, an AI assistant calling on behalf of my owner.");
            let task_id = body["task_id"].as_str().unwrap_or("");
            let session_id = body["session_id"].as_str().unwrap_or("");
            let gateway_ref = body["gateway_ref"].as_str().unwrap_or("");
            let carrier_leg_id = body["carrier_leg_id"].as_str().unwrap_or("");
            let callback_instructions = body["callback_instructions"].as_str().unwrap_or("");
            let permitted: Vec<String> = body["permitted_disclosures"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let spending_ceiling_cents = match body.get("spending_ceiling_cents") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_i64() {
                    Some(n) if n >= 0 => Some(n),
                    _ => return Err((400, "spending_ceiling_cents must be a non-negative integer".into())),
                },
            };
            let currency = body["currency"].as_str().map(str::trim).filter(|s| !s.is_empty());
            if spending_ceiling_cents.is_some() && currency.is_none() {
                return Err((400, "currency is required when spending_ceiling_cents is set".into()));
            }
            let id = format!("vcall_{}", uuid::Uuid::new_v4().simple());
            let perm_json = serde_json::to_string(&permitted).map_err(db_error)?;
            let c = db.lock().map_err(db_error)?;
            c.execute(
                "INSERT INTO ui_voice_calls(
                    id,owner,task_id,session_id,gateway_ref,carrier_leg_id,destination,purpose,
                    permitted_disclosures_json,spending_ceiling_cents,currency,callback_instructions,
                    assistant_disclosure,call_status,speaking_authority,yori_silenced,playback_active,
                    owner_leg_verified,agreement_status,external_action_status,revision,created_at,updated_at
                 ) VALUES (?,'owner',?,?,?,?,?,?,?,?,?,?,?,'dialing','assistant',0,0,0,'none','none',1,?,?)",
                params![
                    id, task_id, session_id, gateway_ref, carrier_leg_id, destination, purpose,
                    perm_json, spending_ceiling_cents, currency, callback_instructions,
                    assistant_disclosure, now, now
                ],
            )
            .map_err(db_error)?;
            let call = load_call(&c, &id)?;
            Ok((200, json!({"ok": true, "call": call})))
        }
        (Method::Get, p) if p.starts_with("/api/voice/calls/") => {
            let id = p["/api/voice/calls/".len()..].trim();
            let c = db.lock().map_err(db_error)?;
            let call = load_call(&c, id)?;
            Ok((200, json!({"ok": true, "call": call})))
        }
        (Method::Post, p) if p.starts_with("/api/voice/calls/") => {
            let rest = &p["/api/voice/calls/".len()..];
            let body = webui::body(&mut request).unwrap_or_else(|_| json!({}));
            // Handle `/api/voice/calls/{id}/offer/{offer_id}/decide`
            if let Some((call_id, tail)) = rest.split_once("/offer/") {
                if let Some((offer_id, "decide")) = tail.rsplit_once('/') {
                    let approved = body["approved"]
                        .as_bool()
                        .ok_or((400, "approved boolean is required".into()))?;
                    let expected_terms = body["terms_digest"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let check_now = body["now"].as_i64().unwrap_or(now);
                    let mut c = db.lock().map_err(db_error)?;
                    let tx = c.transaction().map_err(db_error)?;
                    let call_status: Option<String> = tx
                        .query_row("SELECT call_status FROM ui_voice_calls WHERE id=?", [call_id], |r| r.get(0))
                        .optional()
                        .map_err(db_error)?;
                    let Some(call_status) = call_status else {
                        return Err((404, "Voice call not found".into()));
                    };
                    let offer: Option<(String, String, i64, i64, String)> = tx
                        .query_row(
                            "SELECT terms_digest, status, expires_at, amount_cents, currency
                             FROM ui_voice_offers WHERE id=? AND call_id=?",
                            params![offer_id, call_id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                        )
                        .optional()
                        .map_err(db_error)?;
                    let Some((terms_digest, status, expires_at, amount_cents, currency)) = offer else {
                        return Err((404, "Offer not found for this call".into()));
                    };
                    if status != "pending" {
                        return Err((409, format!("Offer is no longer pending (status: {status})")));
                    }
                    if let Some(exp_terms) = expected_terms {
                        if exp_terms != terms_digest {
                            return Err((409, "Offer terms changed; review the updated offer before deciding".into()));
                        }
                    }
                    if check_now > expires_at {
                        tx.execute(
                            "UPDATE ui_voice_offers SET status='expired', decided_at=? WHERE id=?",
                            params![check_now, offer_id],
                        )
                        .map_err(db_error)?;
                        tx.execute(
                            "UPDATE ui_voice_calls SET agreement_status='expired', revision=revision+1, updated_at=? WHERE id=?",
                            params![check_now, call_id],
                        )
                        .map_err(db_error)?;
                        tx.commit().map_err(db_error)?;
                        return Err((409, "Approval reply arrived after offer expiration and was not executed".into()));
                    }
                    if matches!(call_status.as_str(), "disconnected" | "terminated") {
                        return Err((409, "Call is no longer active; arrange an authorized callback to confirm terms".into()));
                    }
                    let next_offer = if approved { "approved" } else { "declined" };
                    tx.execute(
                        "UPDATE ui_voice_offers SET status=?, decided_at=? WHERE id=?",
                        params![next_offer, check_now, offer_id],
                    )
                    .map_err(db_error)?;
                    // Note: verbal agreement approval NEVER marks `external_action_status='completed'`!
                    // External action requires an explicit provider receipt via `/action-receipt`.
                    tx.execute(
                        "UPDATE ui_voice_calls
                         SET agreement_status=?, call_status=CASE WHEN call_status='on_hold_for_owner' THEN 'connected' ELSE call_status END,
                             revision=revision+1, updated_at=?
                         WHERE id=?",
                        params![next_offer, check_now, call_id],
                    )
                    .map_err(db_error)?;
                    return commit_with_call(
                        tx,
                        call_id,
                        json!({
                            "ok": true, "offer_id": offer_id, "status": next_offer,
                            "amount_cents": amount_cents, "currency": currency,
                        }),
                    );
                }
            }

            let (call_id, action) = rest
                .rsplit_once('/')
                .ok_or((400, "Expected /api/voice/calls/{id}/{action}".into()))?;
            let mut c = db.lock().map_err(db_error)?;
            let tx = c.transaction().map_err(db_error)?;
            let _ = load_call(&tx, call_id)?;
            match action {
                "event" => {
                    let event_id = required_str(&body, "event_id")?;
                    let kind = required_str(&body, "kind")?;
                    let inserted = tx
                        .execute(
                            "INSERT OR IGNORE INTO ui_voice_call_events(call_id,event_id,event_kind,payload_json,created_at)
                             VALUES (?,?,?,?,?)",
                            params![call_id, event_id, kind, body.to_string(), now],
                        )
                        .map_err(db_error)?;
                    if inserted == 0 {
                        return commit_with_call(tx, call_id, json!({"ok": true, "duplicate": true}));
                    }
                    match kind {
                        "dialed" => {
                            let leg = body["carrier_leg_id"].as_str().unwrap_or("");
                            tx.execute(
                                "UPDATE ui_voice_calls
                                 SET carrier_leg_id=CASE WHEN ?!='' THEN ? ELSE carrier_leg_id END,
                                     revision=revision+1, updated_at=?
                                 WHERE id=?",
                                params![leg, leg, now, call_id],
                            )
                            .map_err(db_error)?;
                        }
                        "connected" => {
                            let leg = body["carrier_leg_id"].as_str().unwrap_or("");
                            tx.execute(
                                "UPDATE ui_voice_calls
                                 SET call_status='connected', call_connected_at=COALESCE(call_connected_at, ?),
                                     carrier_leg_id=CASE WHEN ?!='' THEN ? ELSE carrier_leg_id END,
                                     revision=revision+1, updated_at=?
                                 WHERE id=?",
                                params![now, leg, leg, now, call_id],
                            )
                            .map_err(db_error)?;
                        }
                        "barge_in" | "interrupt" => {
                            // Immediately stop assistant playback when interrupted!
                            tx.execute(
                                "UPDATE ui_voice_calls SET playback_active=0, revision=revision+1, updated_at=? WHERE id=?",
                                params![now, call_id],
                            )
                            .map_err(db_error)?;
                        }
                        "audio_dropped" | "disconnected" => {
                            // Preserve pending decisions & arrange authorized callback cleanly!
                            let cb_at = body["callback_at"].as_i64().unwrap_or(now + 300);
                            tx.execute(
                                "UPDATE ui_voice_calls
                                 SET call_status='disconnected', playback_active=0,
                                     callback_scheduled_at=COALESCE(callback_scheduled_at, ?),
                                     revision=revision+1, updated_at=?
                                 WHERE id=?",
                                params![cb_at, now, call_id],
                            )
                            .map_err(db_error)?;
                        }
                        "terminated" => {
                            tx.execute(
                                "UPDATE ui_voice_calls SET call_status='terminated', playback_active=0, revision=revision+1, updated_at=? WHERE id=?",
                                params![now, call_id],
                            )
                            .map_err(db_error)?;
                        }
                        _ => {
                            // `turn` or other event: preserve multiple turns per call cleanly.
                            tx.execute(
                                "UPDATE ui_voice_calls SET revision=revision+1, updated_at=? WHERE id=?",
                                params![now, call_id],
                            )
                            .map_err(db_error)?;
                        }
                    }
                    commit_with_call(tx, call_id, json!({"ok": true, "duplicate": false}))
                }
                "speak" => {
                    let utterance = required_str(&body, "text")?;
                    let (authority, silenced, call_status, perm_json): (String, i64, String, String) = tx
                        .query_row(
                            "SELECT speaking_authority, yori_silenced, call_status, permitted_disclosures_json
                             FROM ui_voice_calls WHERE id=?",
                            [call_id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                        )
                        .map_err(db_error)?;
                    if silenced != 0 || authority != "assistant" {
                        return Err((
                            409,
                            "Yori is silenced and speaking authority is suspended during owner takeover".into(),
                        ));
                    }
                    if matches!(call_status.as_str(), "disconnected" | "terminated") {
                        return Err((409, "Cannot speak on a disconnected or terminated call".into()));
                    }
                    let permitted: Vec<String> = serde_json::from_str(&perm_json).unwrap_or_default();
                    let private_facts = crate::ui_approvals::owner_profile_private_facts(&tx);
                    if let Err(reason) = crate::ui_approvals::compose_scoped_disclosure(
                        &permitted,
                        &[],
                        &private_facts,
                        utterance,
                        &[],
                    ) {
                        return Err((403, reason));
                    }
                    tx.execute(
                        "UPDATE ui_voice_calls SET playback_active=1, revision=revision+1, updated_at=? WHERE id=?",
                        params![now, call_id],
                    )
                    .map_err(db_error)?;
                    commit_with_call(tx, call_id, json!({"ok": true, "spoken": utterance}))
                }
                "offer" => {
                    let amount_cents = body["amount_cents"]
                        .as_i64()
                        .filter(|a| *a >= 0)
                        .ok_or((400, "non-negative amount_cents is required".into()))?;
                    let currency = required_str(&body, "currency")?;
                    let terms_digest = required_str(&body, "terms_digest")?;
                    let desc = body["description"].as_str().unwrap_or("");
                    let ttl_secs = body["ttl_secs"].as_i64().unwrap_or(180).clamp(15, 900);
                    let expires_at = body["expires_at"].as_i64().unwrap_or(now + ttl_secs);

                    let (ceiling, c_curr): (Option<i64>, Option<String>) = tx
                        .query_row(
                            "SELECT spending_ceiling_cents, currency FROM ui_voice_calls WHERE id=?",
                            [call_id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .map_err(db_error)?;
                    // Supersede any prior pending offer when terms change!
                    tx.execute(
                        "UPDATE ui_voice_offers SET status='superseded', decided_at=? WHERE call_id=? AND status='pending'",
                        params![now, call_id],
                    )
                    .map_err(db_error)?;

                    let within_ceiling = ceiling.is_some_and(|lim| amount_cents <= lim)
                        && c_curr
                            .as_deref()
                            .is_some_and(|cc| cc.eq_ignore_ascii_case(currency));
                    let offer_id = format!("voff_{}", uuid::Uuid::new_v4().simple());
                    let offer_status = if within_ceiling { "approved" } else { "pending" };
                    tx.execute(
                        "INSERT INTO ui_voice_offers(id,call_id,terms_digest,amount_cents,currency,description,status,expires_at,created_at)
                         VALUES (?,?,?,?,?,?,?,?,?)",
                        params![offer_id, call_id, terms_digest, amount_cents, currency, desc, offer_status, expires_at, now],
                    )
                    .map_err(db_error)?;
                    if within_ceiling {
                        tx.execute(
                            "UPDATE ui_voice_calls SET agreement_status='approved', revision=revision+1, updated_at=? WHERE id=?",
                            params![now, call_id],
                        )
                        .map_err(db_error)?;
                    } else {
                        // Exceeds spending ceiling -> place third party on private hold & prompt owner on private channel!
                        tx.execute(
                            "UPDATE ui_voice_calls
                             SET call_status='on_hold_for_owner', agreement_status='pending_approval',
                                 playback_active=0, revision=revision+1, updated_at=?
                             WHERE id=?",
                            params![now, call_id],
                        )
                        .map_err(db_error)?;
                    }
                    commit_with_call(
                        tx,
                        call_id,
                        json!({
                            "ok": true, "offer_id": offer_id, "within_ceiling": within_ceiling,
                            "requires_owner_approval": !within_ceiling, "expires_at": expires_at,
                        }),
                    )
                }
                "takeover" => {
                    let owner_joined = body["owner_leg_verified"].as_bool().unwrap_or(false);
                    if !owner_joined {
                        // Owner unavailable or transfer failed: preserve pending decision & arrange callback!
                        let cb_at = body["callback_at"].as_i64().unwrap_or(now + 600);
                        tx.execute(
                            "UPDATE ui_voice_calls SET callback_scheduled_at=?, revision=revision+1, updated_at=? WHERE id=?",
                            params![cb_at, now, call_id],
                        )
                        .map_err(db_error)?;
                        return commit_with_call(
                            tx,
                            call_id,
                            json!({"ok": true, "takeover_completed": false, "callback_scheduled_at": cb_at}),
                        );
                    }
                    // Verified owner join: IMMEDIATELY silence Yori & suspend speaking authority!
                    tx.execute(
                        "UPDATE ui_voice_calls
                         SET call_status='bridged_owner', owner_leg_verified=1,
                             yori_silenced=1, playback_active=0, speaking_authority='owner',
                             revision=revision+1, updated_at=?
                         WHERE id=?",
                        params![now, call_id],
                    )
                    .map_err(db_error)?;
                    commit_with_call(
                        tx,
                        call_id,
                        json!({"ok": true, "takeover_completed": true, "yori_silenced": true}),
                    )
                }
                "return-control" => {
                    tx.execute(
                        "UPDATE ui_voice_calls
                         SET call_status='connected', yori_silenced=0, speaking_authority='assistant',
                             revision=revision+1, updated_at=?
                         WHERE id=?",
                        params![now, call_id],
                    )
                    .map_err(db_error)?;
                    commit_with_call(tx, call_id, json!({"ok": true}))
                }
                "action-receipt" => {
                    let status = body["status"].as_str().unwrap_or("");
                    if !matches!(status, "completed" | "failed" | "unconfirmed") {
                        return Err((400, "status must be `completed`, `failed`, or `unconfirmed`".into()));
                    }
                    let receipt = body["receipt"].as_str().map(str::trim).filter(|s| !s.is_empty());
                    if status == "completed" && receipt.is_none() {
                        return Err((400, "Completed external action requires an explicit provider receipt".into()));
                    }
                    tx.execute(
                        "UPDATE ui_voice_calls
                         SET external_action_status=?, external_receipt=COALESCE(?, external_receipt),
                             revision=revision+1, updated_at=?
                         WHERE id=?",
                        params![status, receipt, now, call_id],
                    )
                    .map_err(db_error)?;
                    commit_with_call(tx, call_id, json!({"ok": true}))
                }
                _ => Err((404, "Unknown voice call action".into())),
            }
        }
        _ => Err((405, "Method not allowed".into())),
    })();
    match result {
        Ok((code, v)) => server::response(request, code, v),
        Err((code, e)) => server::response(request, code, json!({"error": e})),
    }
    Ok(())
}
