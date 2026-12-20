//! Durable, versioned Work Surfaces with server-owned action bindings and evidence receipts.
use crate::{
    computer_host, gmail_send, server,
    ui_store::{self as store, db_error, ApiResult},
    webui::Database,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

const MAX_DESK_SURFACES: usize = 12;

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_surfaces(
            id TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL,
            origin_session TEXT NOT NULL,
            origin_turn TEXT,
            head_revision INTEGER NOT NULL,
            state TEXT NOT NULL,
            title TEXT NOT NULL,
            subtitle TEXT,
            board_json TEXT NOT NULL,
            actions_json TEXT NOT NULL,
            evidence_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            expires_at INTEGER
        );
        CREATE TABLE IF NOT EXISTS ui_surface_revisions(
            surface_id TEXT NOT NULL,
            revision INTEGER NOT NULL,
            parent_revision INTEGER,
            branch_id TEXT NOT NULL,
            board_json TEXT NOT NULL,
            evidence_json TEXT NOT NULL,
            producer_run TEXT,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (surface_id, revision)
        );
        CREATE TABLE IF NOT EXISTS ui_surface_actions(
            surface_id TEXT NOT NULL,
            revision INTEGER NOT NULL,
            action_id TEXT NOT NULL,
            operation_ref TEXT NOT NULL,
            binding_digest TEXT NOT NULL,
            request_id TEXT NOT NULL,
            state TEXT NOT NULL,
            receipt_json TEXT,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (surface_id, action_id, request_id)
        );",
    )
}

fn now_sec() -> i64 {
    store::now() as i64
}

fn digest_binding(operation_ref: &str, surface_id: &str, revision: i64) -> String {
    format!("{:x}", Sha256::digest(format!("{surface_id}\0{revision}\0{operation_ref}").as_bytes()))
}

pub(crate) fn gmail_surface_id(mail_id: &str) -> String {
    format!("surf-{}", mail_id)
}

fn build_gmail_surface_content(
    account: &str,
    mail_id: &str,
    status: &str,
    message: &Value,
    message_id: Option<&str>,
    version: i64,
) -> (String, String, String, Value, Value, Value) {
    let from = message["from"].as_str().unwrap_or(account);
    let to = message["to"].as_str().unwrap_or("");
    let subject = message["subject"].as_str().unwrap_or("(No subject)");
    let body = message["body"].as_str().unwrap_or("");
    let title = format!("Email to {to}");
    let subtitle = format!("{subject} · via {from}");
    let surface_state = match status {
        "pending_review" => "awaiting_review",
        "sent" => "completed",
        "dispatching" => "executing",
        "unverified" => "unverified",
        "cancelled" | "denied" => "archived",
        _ => "blocked",
    };

    let mut blocks = vec![json!({
        "id": "summary",
        "type": "callout",
        "title": subject,
        "subtitle": format!("From {from} → To {to}"),
        "icon": if status == "sent" { "check" } else { "note" },
        "tone": match status { "sent" => "success", "unverified" => "warning", "failed" => "danger", _ => "accent" },
        "data": {
            "text": match status {
                "sent" => format!("Delivered via Gmail ({}).", message_id.unwrap_or("confirmed")),
                "unverified" => "Dispatch started but delivery has not been confirmed yet. Check delivery before retrying.".into(),
                "pending_review" => "Staged for review. Edit the subject or body below, or approve to send.".into(),
                other => format!("Status: {other}"),
            }
        }
    })];

    let mut actions = Vec::new();
    if status == "pending_review" {
        blocks.push(json!({
            "id": "draft_edit",
            "type": "controls",
            "title": "Review & edit draft",
            "data": {
                "actionId": "update_draft",
                "submitLabel": "Save draft edits",
                "fields": [
                    { "id": "subject", "label": "Subject", "type": "text", "value": subject },
                    { "id": "body", "label": "Message", "type": "textarea", "value": body }
                ]
            }
        }));
        blocks.push(json!({
            "id": "decision",
            "type": "actions",
            "data": {
                "buttons": [
                    { "id": "send_email", "label": "Approve & send", "style": "primary" },
                    { "id": "discard_draft", "label": "Discard", "style": "danger" }
                ]
            }
        }));
        actions.push(json!({
            "id": "update_draft", "blockId": "draft_edit", "blockRevision": version,
            "label": "Save draft edits", "kind": "operation",
            "operationRef": format!("gmail.update_draft:{account}:{mail_id}"), "review": "none"
        }));
        actions.push(json!({
            "id": "send_email", "blockId": "decision", "blockRevision": version,
            "label": "Approve & send", "kind": "operation",
            "operationRef": format!("gmail.send:{account}:{mail_id}"), "review": "required"
        }));
        actions.push(json!({
            "id": "discard_draft", "blockId": "decision", "blockRevision": version,
            "label": "Discard", "kind": "operation",
            "operationRef": format!("gmail.cancel:{account}:{mail_id}"), "review": "none"
        }));
    } else if status == "unverified" || status == "dispatching" {
        blocks.push(json!({
            "id": "decision",
            "type": "actions",
            "data": {
                "buttons": [{ "id": "check_delivery", "label": "Check delivery receipt", "style": "primary" }]
            }
        }));
        actions.push(json!({
            "id": "check_delivery", "blockId": "decision", "blockRevision": version,
            "label": "Check delivery receipt", "kind": "operation",
            "operationRef": format!("gmail.check_delivery:{account}:{mail_id}"), "review": "none"
        }));
    } else if !body.is_empty() {
        blocks.push(json!({
            "id": "sent_body",
            "type": "markdown",
            "title": "Sent message",
            "data": { "text": body }
        }));
    }

    let board = json!({
        "version": version,
        "layout": { "mode": "stack", "density": "compact", "gap": "sm" },
        "blocks": blocks
    });
    let mut evidence = vec![json!({
        "kind": "source", "ref": format!("gmail-outbox:{mail_id}"),
        "accountId": account, "observedAt": now_sec()
    })];
    if let Some(mid) = message_id.filter(|s| !s.is_empty()) {
        evidence.push(json!({
            "kind": "receipt", "ref": format!("gmail-message:{mid}"),
            "accountId": account, "observedAt": now_sec()
        }));
    }
    (title, subtitle, surface_state.into(), board, json!(actions), json!(evidence))
}

pub(crate) fn sync_gmail_review(
    tx: &Connection,
    account: &str,
    mail_id: &str,
    status: &str,
    message: &Value,
    message_id: Option<&str>,
    origin_session: &str,
    origin_turn: Option<&str>,
) -> ApiResult<()> {
    initialize(tx).map_err(db_error)?;
    let id = gmail_surface_id(mail_id);
    let existing: Option<(i64, String, String)> = tx
        .query_row(
            "SELECT head_revision, state, board_json FROM ui_surfaces WHERE id=?",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(db_error)?;
    let next_rev = existing.as_ref().map_or(1, |(rev, _, _)| rev + 1);
    let (title, subtitle, state, board, actions, evidence) =
        build_gmail_surface_content(account, mail_id, status, message, message_id, next_rev);
    // Avoid creating redundant revisions when state and content are unchanged.
    if let Some((rev, cur_state, cur_board)) = &existing {
        let mut same_board = board.clone();
        same_board["version"] = json!(rev);
        if *cur_state == state && *cur_board == same_board.to_string() {
            return Ok(());
        }
    }
    let now = now_sec();
    let board_str = board.to_string();
    let actions_str = actions.to_string();
    let evidence_str = evidence.to_string();
    tx.execute(
        "INSERT INTO ui_surfaces(id,workspace_id,origin_session,origin_turn,head_revision,state,title,subtitle,board_json,actions_json,evidence_json,updated_at,expires_at)
         VALUES (?1,'default',?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,NULL)
         ON CONFLICT(id) DO UPDATE SET
            head_revision=excluded.head_revision, state=excluded.state, title=excluded.title, subtitle=excluded.subtitle,
            board_json=excluded.board_json, actions_json=excluded.actions_json, evidence_json=excluded.evidence_json, updated_at=excluded.updated_at",
        params![id, origin_session, origin_turn, next_rev, state, title, subtitle, board_str, actions_str, evidence_str, now],
    )
    .map_err(db_error)?;
    tx.execute(
        "INSERT OR REPLACE INTO ui_surface_revisions(surface_id,revision,parent_revision,branch_id,board_json,evidence_json,producer_run,created_at)
         VALUES (?1,?2,?3,'main',?4,?5,?6,?7)",
        params![id, next_rev, existing.map(|(r, _, _)| r), board_str, evidence_str, origin_turn, now],
    )
    .map_err(db_error)?;
    Ok(())
}

fn reconcile_pending_gmail_reviews(db: &Connection) -> ApiResult<()> {
    initialize(db).map_err(db_error)?;
    for entry in gmail_send::pending_review_entries(db)? {
        let Some(mail_id) = entry["id"].as_str() else { continue };
        let account = entry["account"].as_str().unwrap_or("gmail");
        let status = entry["status"].as_str().unwrap_or("pending_review");
        let origin_session = entry["origin_chat"].as_str().unwrap_or("");
        let origin_turn = entry["origin_turn"].as_str();
        let message_id = entry["message_id"].as_str();
        sync_gmail_review(db, account, mail_id, status, &entry["message"], message_id, origin_session, origin_turn)?;
    }
    Ok(())
}

pub(crate) fn desk_summaries(db: &Connection, limit: usize) -> ApiResult<Vec<Value>> {
    reconcile_pending_gmail_reviews(db)?;
    let bound = limit.clamp(1, MAX_DESK_SURFACES) as i64;
    let mut stmt = db
        .prepare(
            "SELECT id, origin_session, origin_turn, head_revision, state, title, subtitle, actions_json, evidence_json, updated_at
             FROM ui_surfaces
             WHERE state != 'archived' AND (expires_at IS NULL OR expires_at > ?1)
             ORDER BY CASE state
                 WHEN 'awaiting_review' THEN 0
                 WHEN 'unverified' THEN 1
                 WHEN 'blocked' THEN 2
                 WHEN 'ready' THEN 3
                 WHEN 'executing' THEN 4
                 WHEN 'pinned_app' THEN 5
                 ELSE 6
             END, updated_at DESC
             LIMIT ?2",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map(params![now_sec(), bound], |r| {
            let actions_raw: String = r.get(7)?;
            let evidence_raw: String = r.get(8)?;
            let actions: Value = serde_json::from_str(&actions_raw).unwrap_or_else(|_| json!([]));
            let evidence: Value = serde_json::from_str(&evidence_raw).unwrap_or_else(|_| json!([]));
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "originSession": r.get::<_, String>(1)?,
                "originTurn": r.get::<_, Option<String>>(2)?,
                "revision": r.get::<_, i64>(3)?,
                "state": r.get::<_, String>(4)?,
                "title": r.get::<_, String>(5)?,
                "subtitle": r.get::<_, Option<String>>(6)?,
                "actionCount": actions.as_array().map_or(0, Vec::len),
                "evidenceCount": evidence.as_array().map_or(0, Vec::len),
                "evidence": evidence,
                "updatedAt": r.get::<_, i64>(9)?,
            }))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok(rows)
}

fn read_surface_row(db: &Connection, id: &str) -> ApiResult<Value> {
    initialize(db).map_err(db_error)?;
    let mut row = db
        .query_row(
            "SELECT id, workspace_id, origin_session, origin_turn, head_revision, state, title, subtitle, board_json, actions_json, evidence_json, updated_at, expires_at
             FROM ui_surfaces WHERE id=?",
            [id],
            |r| {
                let board: Value = serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_else(|_| json!({}));
                let actions: Value = serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_else(|_| json!([]));
                let evidence: Value = serde_json::from_str(&r.get::<_, String>(10)?).unwrap_or_else(|_| json!([]));
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "workspaceId": r.get::<_, String>(1)?,
                    "origin": { "sessionId": r.get::<_, String>(2)?, "turnId": r.get::<_, Option<String>>(3)? },
                    "revision": r.get::<_, i64>(4)?,
                    "branchId": "main",
                    "state": r.get::<_, String>(5)?,
                    "title": r.get::<_, String>(6)?,
                    "subtitle": r.get::<_, Option<String>>(7)?,
                    "board": board,
                    "actions": actions,
                    "evidence": evidence,
                    "updatedAt": r.get::<_, i64>(11)?,
                    "expiresAt": r.get::<_, Option<i64>>(12)?,
                }))
            },
        )
        .optional()
        .map_err(db_error)?
        .ok_or((404, "Work surface not found".into()))?;
    if let Some(board) = row.get_mut("board") {
        let _ = crate::ui_canvas::overlay_surface_widget_states(db, id, board);
    }
    Ok(row)
}

pub(crate) fn get(db: &Database, id: &str) -> ApiResult<Value> {
    if !valid_surface_id(id) { return Err((400, "Invalid surface ID".into())); }
    let conn = db.lock().map_err(db_error)?;
    reconcile_pending_gmail_reviews(&conn)?;
    read_surface_row(&conn, id)
}

pub(crate) fn revisions(db: &Database, id: &str) -> ApiResult<Value> {
    if !valid_surface_id(id) { return Err((400, "Invalid surface ID".into())); }
    let conn = db.lock().map_err(db_error)?;
    initialize(&conn).map_err(db_error)?;
    let mut stmt = conn
        .prepare(
            "SELECT revision, parent_revision, branch_id, board_json, evidence_json, producer_run, created_at
             FROM ui_surface_revisions WHERE surface_id=? ORDER BY revision DESC LIMIT 30",
        )
        .map_err(db_error)?;
    let list = stmt
        .query_map([id], |r| {
            Ok(json!({
                "revision": r.get::<_, i64>(0)?,
                "parentRevision": r.get::<_, Option<i64>>(1)?,
                "branchId": r.get::<_, String>(2)?,
                "board": serde_json::from_str::<Value>(&r.get::<_, String>(3)?).unwrap_or_else(|_| json!({})),
                "evidence": serde_json::from_str::<Value>(&r.get::<_, String>(4)?).unwrap_or_else(|_| json!([])),
                "producerRun": r.get::<_, Option<String>>(5)?,
                "createdAt": r.get::<_, i64>(6)?,
            }))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;
    Ok(json!({"surfaceId": id, "revisions": list}))
}

fn valid_surface_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 96 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn dispatch_action(db: &Database, id: &str, body: &Value) -> ApiResult<Value> {
    if !valid_surface_id(id) { return Err((400, "Invalid surface ID".into())); }
    let action_id = body["action_id"].as_str().or_else(|| body["actionId"].as_str())
        .filter(|s| server::identifier(s)).ok_or((400, "Invalid action_id".into()))?;
    let request_id = body["request_id"].as_str().or_else(|| body["requestId"].as_str())
        .filter(|s| !s.is_empty() && s.len() <= 96 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
        .ok_or((400, "A unique request_id is required for surface actions".into()))?;
    let expected_rev = body["revision"].as_i64().ok_or((400, "revision is required".into()))?;

    // Atomic preflight: check idempotency, staleness, server-owned binding, and transition to executing.
    let (operation_ref, prev_state, origin_session, origin_turn) = {
        let mut conn = db.lock().map_err(db_error)?;
        initialize(&conn).map_err(db_error)?;
        let tx = conn.transaction().map_err(db_error)?;
        if let Some((act_state, receipt)) = tx
            .query_row(
                "SELECT state, receipt_json FROM ui_surface_actions WHERE surface_id=?1 AND action_id=?2 AND request_id=?3",
                params![id, action_id, request_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(db_error)?
        {
            let surface = read_surface_row(&tx, id)?;
            let parsed = receipt.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
            return Ok(json!({"ok": act_state != "failed", "idempotent": true, "state": act_state, "receipt": parsed, "surface": surface}));
        }
        let surface = read_surface_row(&tx, id)?;
        let head_rev = surface["revision"].as_i64().unwrap_or(0);
        if expected_rev != head_rev {
            return Err((409, "This Work Surface changed. Refresh to review the latest revision.".into()));
        }
        if let Some(exp) = surface["expiresAt"].as_i64().filter(|&e| e <= now_sec()) {
            let _ = exp;
            return Err((409, "This action has expired. Refresh the Work Surface.".into()));
        }
        let cur_state = surface["state"].as_str().unwrap_or("").to_owned();
        if matches!(cur_state.as_str(), "executing" | "completed" | "archived") {
            return Err((409, format!("Surface is already {cur_state}.")));
        }
        let bound = surface["actions"]
            .as_array()
            .and_then(|arr| arr.iter().find(|a| a["id"].as_str() == Some(action_id)))
            .ok_or((404, "Action not found on this surface revision".into()))?;
        let op_ref = bound["operationRef"].as_str().filter(|s| !s.is_empty())
            .ok_or((400, "Action has no server-owned operation binding".into()))?
            .to_owned();
        let digest = digest_binding(&op_ref, id, head_rev);
        tx.execute(
            "INSERT INTO ui_surface_actions(surface_id,revision,action_id,operation_ref,binding_digest,request_id,state,receipt_json,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,'executing',NULL,?7)",
            params![id, head_rev, action_id, op_ref, digest, request_id, now_sec()],
        )
        .map_err(db_error)?;
        tx.execute(
            "UPDATE ui_surfaces SET state='executing', updated_at=?1 WHERE id=?2 AND head_revision=?3",
            params![now_sec(), id, head_rev],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        (
            op_ref,
            cur_state,
            surface["origin"]["sessionId"].as_str().unwrap_or("").to_owned(),
            surface["origin"]["turnId"].as_str().map(str::to_owned),
        )
    };

    let outcome = execute_bound_operation(db, &operation_ref, &body["payload"], &origin_session, origin_turn.as_deref());
    let conn = db.lock().map_err(db_error)?;
    match outcome {
        Ok((receipt, final_status)) => {
            conn.execute(
                "UPDATE ui_surface_actions SET state=?1, receipt_json=?2, updated_at=?3 WHERE surface_id=?4 AND action_id=?5 AND request_id=?6",
                params![final_status, receipt.to_string(), now_sec(), id, action_id, request_id],
            )
            .map_err(db_error)?;
            let surface = read_surface_row(&conn, id)?;
            drop(conn);
            crate::ui_session_events::notify();
            Ok(json!({"ok": true, "state": final_status, "receipt": receipt, "surface": surface}))
        }
        Err((code, msg)) => {
            let receipt = json!({"error": msg});
            let _ = conn.execute(
                "UPDATE ui_surface_actions SET state='failed', receipt_json=?1, updated_at=?2 WHERE surface_id=?3 AND action_id=?4 AND request_id=?5",
                params![receipt.to_string(), now_sec(), id, action_id, request_id],
            );
            // Only revert to prior state if still in executing (do not overwrite unverified/completed).
            let _ = conn.execute(
                "UPDATE ui_surfaces SET state=?1, updated_at=?2 WHERE id=?3 AND state='executing'",
                params![prev_state, now_sec(), id],
            );
            drop(conn);
            crate::ui_session_events::notify();
            Err((code, msg))
        }
    }
}

fn execute_bound_operation(
    db: &Database,
    op_ref: &str,
    payload: &Value,
    origin_session: &str,
    origin_turn: Option<&str>,
) -> ApiResult<(Value, &'static str)> {
    let parts: Vec<&str> = op_ref.splitn(3, ':').collect();
    match parts.as_slice() {
        ["gmail.update_draft", account, mail_id] => {
            let updated = gmail_send::update_pending_draft(
                db, account, mail_id, payload["subject"].as_str(), payload["body"].as_str(),
            )?;
            let conn = db.lock().map_err(db_error)?;
            sync_gmail_review(&conn, account, mail_id, "pending_review", &updated["message"], None, origin_session, origin_turn)?;
            Ok((updated, "completed"))
        }
        ["gmail.send", account, mail_id] => {
            let res = gmail_send::dispatch_reviewed(db, account, mail_id);
            let conn = db.lock().map_err(db_error)?;
            if let Some(entry) = gmail_send::review_snapshot(&conn, mail_id)? {
                let st = entry["status"].as_str().unwrap_or("unverified");
                sync_gmail_review(&conn, account, mail_id, st, &entry["message"], entry["message_id"].as_str(), origin_session, origin_turn)?;
            }
            drop(conn);
            let sent = res?;
            let state = if sent["status"] == "sent" { "completed" } else { "unverified" };
            Ok((sent, state))
        }
        ["gmail.check_delivery", account, mail_id] => {
            let checked = gmail_send::check_reviewed_delivery(db, account, mail_id)?;
            let conn = db.lock().map_err(db_error)?;
            if let Some(entry) = gmail_send::review_snapshot(&conn, mail_id)? {
                let st = entry["status"].as_str().unwrap_or("unverified");
                sync_gmail_review(&conn, account, mail_id, st, &entry["message"], entry["message_id"].as_str(), origin_session, origin_turn)?;
            }
            let state = if checked["status"] == "sent" { "completed" } else { "unverified" };
            Ok((checked, state))
        }
        ["gmail.cancel", account, mail_id] => {
            let cancelled = gmail_send::cancel_pending(db, account, mail_id)?;
            let conn = db.lock().map_err(db_error)?;
            sync_gmail_review(&conn, account, mail_id, "cancelled", &cancelled["message"], None, origin_session, origin_turn)?;
            Ok((cancelled, "completed"))
        }
        _ => Err((400, "Unsupported surface operation binding".into())),
    }
}

#[derive(Debug, Clone)]
struct ProjectedSurface {
    projection_id: String,
    surface_id: String,
    revision: i64,
    nonce: String,
    allowed_actions: Vec<String>,
    created_at: Instant,
}

static ACTIVE_PROJECTIONS: OnceLock<Mutex<HashMap<String, ProjectedSurface>>> = OnceLock::new();
static WATCHER_RUNNING: AtomicBool = AtomicBool::new(false);

fn projections() -> &'static Mutex<HashMap<String, ProjectedSurface>> {
    ACTIVE_PROJECTIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn surface_overlay_actions(surface: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let bound: std::collections::HashSet<&str> = surface["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["id"].as_str())
        .collect();
    if let Some(blocks) = surface["board"]["blocks"].as_array() {
        for block in blocks {
            if block["type"] != "actions" {
                continue;
            }
            for btn in block["data"]["buttons"].as_array().into_iter().flatten() {
                let Some(aid) = btn["id"].as_str() else { continue };
                if !bound.contains(aid) {
                    continue;
                }
                out.push(json!({
                    "id": aid,
                    "label": btn["label"].as_str().unwrap_or(aid),
                    "style": btn["style"].as_str().unwrap_or("secondary"),
                }));
            }
        }
    }
    out.truncate(3);
    out
}

fn build_overlay_shape(surface: &Value, projection_id: &str, nonce: &str, window_id: Option<u64>) -> (Value, Vec<String>) {
    let sid = surface["id"].as_str().unwrap_or("");
    let revision = surface["revision"].as_i64().unwrap_or(1);
    let state = surface["state"].as_str().unwrap_or("ready");
    let badge = match state {
        "awaiting_review" => "Needs decision",
        "unverified" => "Verify delivery",
        "completed" => "Done",
        "blocked" => "Blocked",
        _ => "Prepared",
    };
    let body = surface["board"]["blocks"]
        .as_array()
        .and_then(|bs| bs.iter().find_map(|b| b["data"]["text"].as_str()))
        .unwrap_or("")
        .chars()
        .take(240)
        .collect::<String>();
    let evidence = surface["evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["ref"].as_str())
        .take(2)
        .collect::<Vec<_>>()
        .join(" · ");
    let actions = surface_overlay_actions(surface);
    let allowed: Vec<String> = actions.iter().filter_map(|a| a["id"].as_str().map(str::to_owned)).collect();
    let color = match state {
        "completed" => "#22c55e",
        "unverified" => "#f59e0b",
        "blocked" => "#ef4444",
        _ => "#38bdf8",
    };
    let mut shape = json!({
        "id": projection_id,
        "shape": "surface_card",
        "surface_id": sid,
        "revision": revision,
        "nonce": nonce,
        "badge": badge,
        "title": surface["title"].as_str().unwrap_or("Work Surface"),
        "subtitle": surface["subtitle"].as_str().unwrap_or(""),
        "body": body,
        "evidence": evidence,
        "color": color,
        "actions": actions,
    });
    if let Some(wid) = window_id {
        shape["window_id"] = json!(wid);
    }
    (json!({"shapes": [shape], "dismiss_pill": false}), allowed)
}

pub(crate) fn project_to_desktop(db: &Database, id: &str, body: &Value) -> ApiResult<Value> {
    let surface = get(db, id)?;
    let projection_id = format!("surf-proj-{id}");
    let nonce = format!("n-{}", uuid::Uuid::new_v4().simple());
    let revision = surface["revision"].as_i64().unwrap_or(1);
    let window_id = body.get("window_id").and_then(Value::as_u64);
    let (overlay_args, allowed_actions) = build_overlay_shape(&surface, &projection_id, &nonce, window_id);
    computer_host::project_surface_overlay(overlay_args)
        .map_err(|e| (503, format!("Desktop overlay unavailable: {e}")))?;
    if let Ok(mut map) = projections().lock() {
        map.insert(
            projection_id.clone(),
            ProjectedSurface {
                projection_id: projection_id.clone(),
                surface_id: id.to_owned(),
                revision,
                nonce,
                allowed_actions,
                created_at: Instant::now(),
            },
        );
    }
    ensure_overlay_watcher(db.clone());
    Ok(json!({
        "ok": true,
        "projectionId": projection_id,
        "surfaceId": id,
        "revision": revision,
    }))
}

/// Validate a trusted native desktop overlay click against registered nonces/revisions
/// and dispatch it through the exact same server-owned Work Surface action pipeline.
pub(crate) fn process_overlay_action(db: &Database, raw: &Value) -> ApiResult<Option<Value>> {
    let Some(projection_id) = raw["projection_id"].as_str() else { return Ok(None); };
    let Some(surface_id) = raw["surface_id"].as_str() else { return Ok(None); };
    let Some(action_id) = raw["action_id"].as_str() else { return Ok(None); };
    let Some(nonce) = raw["nonce"].as_str() else { return Ok(None); };
    let Some(revision) = raw["revision"].as_i64() else { return Ok(None); };

    let matched = {
        let mut map = projections().lock().map_err(db_error)?;
        let valid = map.get(projection_id).is_some_and(|p| {
            p.surface_id == surface_id
                && p.revision == revision
                && p.nonce == nonce
                && p.allowed_actions.iter().any(|a| a == action_id)
        });
        if !valid {
            return Err((403, "Rejected untrusted or stale desktop surface action".into()));
        }
        map.remove(projection_id)
    };
    let Some(proj) = matched else { return Ok(None); };
    let request_id = format!("overlay-{}-{}", proj.projection_id, proj.nonce);
    let result = dispatch_action(
        db,
        &proj.surface_id,
        &json!({
            "revision": proj.revision,
            "action_id": action_id,
            "request_id": request_id,
        }),
    )?;
    // Refresh or auto-clear the projected desktop card with the outcome.
    if let Some(updated) = result.get("surface") {
        if updated["state"] == "archived" {
            let _ = computer_host::clear_surface_overlay(&proj.projection_id);
        } else {
            let next_nonce = format!("n-{}", uuid::Uuid::new_v4().simple());
            let (mut overlay_args, next_allowed) = build_overlay_shape(updated, &proj.projection_id, &next_nonce, None);
            if updated["state"] == "completed" {
                overlay_args["ttl_ms"] = json!(5000);
            }
            if computer_host::project_surface_overlay(overlay_args).is_ok() && !next_allowed.is_empty() {
                if let Ok(mut map) = projections().lock() {
                    map.insert(
                        proj.projection_id.clone(),
                        ProjectedSurface {
                            projection_id: proj.projection_id,
                            surface_id: proj.surface_id,
                            revision: updated["revision"].as_i64().unwrap_or(proj.revision + 1),
                            nonce: next_nonce,
                            allowed_actions: next_allowed,
                            created_at: Instant::now(),
                        },
                    );
                }
            }
        }
    }
    Ok(Some(result))
}

fn ensure_overlay_watcher(db: Database) {
    if WATCHER_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let active = projections()
                .lock()
                .map(|mut map| {
                    map.retain(|_, p| p.created_at.elapsed() < Duration::from_secs(600));
                    !map.is_empty()
                })
                .unwrap_or(false);
            if !active {
                WATCHER_RUNNING.store(false, Ordering::Release);
                break;
            }
            if let Ok(actions) = computer_host::drain_overlay_actions() {
                for action in actions {
                    let _ = process_overlay_action(&db, &action);
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Phase 3: Canvas Time-Travel, Branching, and Persistent Personal Software
// ---------------------------------------------------------------------------

const MAX_CANVAS_REVISIONS: i64 = 60;

fn canvas_surface_id(chat: &str) -> String {
    format!("canvas:{chat}")
}

fn canvas_meta_id(chat: &str) -> String {
    format!("canvas-meta:{chat}")
}

fn valid_branch_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 40
        || !trimmed.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(crate) fn canvas_active_branch(db: &Connection, chat: &str) -> String {
    db.query_row(
        "SELECT subtitle FROM ui_surfaces WHERE id=?",
        [canvas_meta_id(chat)],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| "main".to_owned())
}

fn set_canvas_active_branch(db: &Connection, chat: &str, branch: &str) -> rusqlite::Result<()> {
    initialize(db)?;
    let now = now_sec();
    db.execute(
        "INSERT INTO ui_surfaces(id,workspace_id,origin_session,origin_turn,head_revision,state,title,subtitle,board_json,actions_json,evidence_json,updated_at,expires_at)
         VALUES (?1,'default',?2,NULL,0,'archived','Canvas Branch Meta',?3,'{}','[]','[]',?4,NULL)
         ON CONFLICT(id) DO UPDATE SET subtitle=excluded.subtitle, updated_at=excluded.updated_at",
        params![canvas_meta_id(chat), chat, branch, now],
    )?;
    Ok(())
}

pub(crate) fn canvas_branch_head(db: &Connection, chat: &str, branch: &str) -> rusqlite::Result<Option<(i64, Value)>> {
    initialize(db)?;
    let row: Option<(i64, String)> = db
        .query_row(
            "SELECT revision, board_json FROM ui_surface_revisions
             WHERE surface_id=?1 AND branch_id=?2
             ORDER BY revision DESC LIMIT 1",
            params![canvas_surface_id(chat), branch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(rev, raw)| serde_json::from_str::<Value>(&raw).ok().map(|b| (rev, b))))
}

pub(crate) fn record_canvas_revision(
    db: &Connection,
    chat: &str,
    branch: &str,
    parent_rev: Option<i64>,
    board: &mut Value,
    op: &str,
    changed: &[String],
    turn: Option<&str>,
) -> rusqlite::Result<i64> {
    initialize(db)?;
    let sid = canvas_surface_id(chat);
    let max_rev: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(revision), 0) FROM ui_surface_revisions WHERE surface_id=?",
            [&sid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let candidate = board["version"].as_i64().unwrap_or(1);
    let rev = candidate.max(max_rev + 1);
    board["version"] = json!(rev);
    let evidence = json!({
        "op": op,
        "changed": changed,
        "blockCount": board["blocks"].as_array().map_or(0, Vec::len),
        "title": board["title"],
    });
    db.execute(
        "INSERT OR REPLACE INTO ui_surface_revisions(surface_id,revision,parent_revision,branch_id,board_json,evidence_json,producer_run,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![sid, rev, parent_rev, branch, board.to_string(), evidence.to_string(), turn, now_sec()],
    )?;
    // Keep history bounded to latest MAX_CANVAS_REVISIONS per chat while preserving latest head of every branch.
    db.execute(
        "DELETE FROM ui_surface_revisions
         WHERE surface_id=?1
           AND revision NOT IN (
               SELECT revision FROM ui_surface_revisions WHERE surface_id=?1 ORDER BY revision DESC LIMIT ?2
           )
           AND revision NOT IN (
               SELECT MAX(revision) FROM ui_surface_revisions WHERE surface_id=?1 GROUP BY branch_id
           )",
        params![sid, MAX_CANVAS_REVISIONS],
    )?;
    Ok(rev)
}

pub(crate) fn canvas_history(db: &Database, chat: &str) -> ApiResult<Value> {
    if !server::identifier(chat) {
        return Err((404, "Unknown session".into()));
    }
    let conn = db.lock().map_err(db_error)?;
    initialize(&conn).map_err(db_error)?;
    let _ = crate::ui_canvas::initialize(&conn);
    let sid = canvas_surface_id(chat);
    let active_branch = canvas_active_branch(&conn, chat);
    let current = crate::ui_canvas::stored(&conn, chat).map_err(db_error)?;
    let head_version = current["version"].as_i64().unwrap_or(0);

    // Seed revision history lazily if a pre-existing canvas board has no revision row yet.
    let existing_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM ui_surface_revisions WHERE surface_id=?", [&sid], |r| r.get(0))
        .unwrap_or(0);
    if existing_count == 0 && current.is_object() && current["blocks"].as_array().is_some_and(|b| !b.is_empty()) {
        let mut seeded = current.clone();
        let _ = record_canvas_revision(&conn, chat, &active_branch, None, &mut seeded, "snapshot", &[], None);
    }

    let mut stmt = conn
        .prepare(
            "SELECT revision, parent_revision, branch_id, evidence_json, producer_run, created_at
             FROM ui_surface_revisions
             WHERE surface_id=?1
             ORDER BY revision ASC",
        )
        .map_err(db_error)?;
    let revisions: Vec<Value> = stmt
        .query_map([&sid], |r| {
            let ev_raw: String = r.get(3)?;
            let ev: Value = serde_json::from_str(&ev_raw).unwrap_or_else(|_| json!({}));
            Ok(json!({
                "revision": r.get::<_, i64>(0)?,
                "parentRevision": r.get::<_, Option<i64>>(1)?,
                "branchId": r.get::<_, String>(2)?,
                "op": ev["op"].as_str().unwrap_or("update"),
                "changed": ev["changed"].as_array().cloned().unwrap_or_default(),
                "blockCount": ev["blockCount"].as_u64().unwrap_or(0),
                "title": ev["title"],
                "producerRun": r.get::<_, Option<String>>(4)?,
                "createdAt": r.get::<_, i64>(5)?,
            }))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;

    let mut branch_map: HashMap<String, (i64, usize, i64, u64)> = HashMap::new();
    for rev in &revisions {
        let bid = rev["branchId"].as_str().unwrap_or("main").to_owned();
        let rnum = rev["revision"].as_i64().unwrap_or(0);
        let ts = rev["createdAt"].as_i64().unwrap_or(0);
        let blocks = rev["blockCount"].as_u64().unwrap_or(0);
        let entry = branch_map.entry(bid).or_insert((rnum, 0, ts, blocks));
        entry.1 += 1;
        if rnum >= entry.0 {
            entry.0 = rnum;
            entry.2 = ts;
            entry.3 = blocks;
        }
    }
    let mut branches: Vec<Value> = branch_map
        .into_iter()
        .map(|(id, (head_rev, count, updated_at, block_count))| {
            json!({
                "id": id,
                "headRevision": head_rev,
                "count": count,
                "blockCount": block_count,
                "updatedAt": updated_at,
                "active": id == active_branch,
            })
        })
        .collect();
    branches.sort_by(|a, b| {
        let a_main = a["id"] == "main";
        let b_main = b["id"] == "main";
        b_main.cmp(&a_main).then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });

    Ok(json!({
        "activeBranch": active_branch,
        "headVersion": head_version,
        "branches": branches,
        "revisions": revisions,
    }))
}

pub(crate) fn canvas_revision(db: &Database, chat: &str, rev: i64) -> ApiResult<Value> {
    if !server::identifier(chat) || rev <= 0 {
        return Err((404, "Unknown canvas revision".into()));
    }
    let conn = db.lock().map_err(db_error)?;
    initialize(&conn).map_err(db_error)?;
    let row = conn
        .query_row(
            "SELECT revision, parent_revision, branch_id, board_json, evidence_json, created_at
             FROM ui_surface_revisions WHERE surface_id=?1 AND revision=?2",
            params![canvas_surface_id(chat), rev],
            |r| {
                let board: Value = serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_else(|_| json!({}));
                let ev: Value = serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_else(|_| json!({}));
                Ok(json!({
                    "revision": r.get::<_, i64>(0)?,
                    "parentRevision": r.get::<_, Option<i64>>(1)?,
                    "branchId": r.get::<_, String>(2)?,
                    "board": board,
                    "evidence": ev,
                    "createdAt": r.get::<_, i64>(5)?,
                }))
            },
        )
        .optional()
        .map_err(db_error)?
        .ok_or_else(|| (404, "Canvas revision not found".into()))?;
    Ok(row)
}

pub(crate) fn canvas_branch(db: &Database, chat: &str, body: &Value) -> ApiResult<Value> {
    if !server::identifier(chat) {
        return Err((404, "Unknown session".into()));
    }
    let branch = body["name"]
        .as_str()
        .and_then(valid_branch_name)
        .ok_or_else(|| (400, "Branch name must match [A-Za-z0-9_-]{1,40}".into()))?;
    let switch = body["switch"].as_bool().unwrap_or(true);
    let from_rev = body.get("from_revision").and_then(Value::as_i64);
    let (new_rev, board) = {
        let conn = db.lock().map_err(db_error)?;
        initialize(&conn).map_err(db_error)?;
        crate::ui_canvas::initialize(&conn).map_err(db_error)?;
        let (mut base_board, parent_rev) = if let Some(rev) = from_rev {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT board_json FROM ui_surface_revisions WHERE surface_id=?1 AND revision=?2",
                    params![canvas_surface_id(chat), rev],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db_error)?;
            let b = raw
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .ok_or_else(|| (404, "Base revision not found".into()))?;
            (b, Some(rev))
        } else {
            let cur = crate::ui_canvas::stored(&conn, chat).map_err(db_error)?;
            if !cur.is_object() {
                return Err((400, "Canvas is empty; draw something before branching".into()));
            }
            let prev = cur["version"].as_i64().filter(|v| *v > 0);
            (cur, prev)
        };
        let rev = record_canvas_revision(&conn, chat, &branch, parent_rev, &mut base_board, "branch", &[], None)
            .map_err(db_error)?;
        if switch {
            set_canvas_active_branch(&conn, chat, &branch).map_err(db_error)?;
            conn.execute(
                "INSERT INTO ui_canvas_boards(chat,board,version,updated_at) VALUES (?,?,?,?)
                 ON CONFLICT(chat) DO UPDATE SET board=excluded.board,version=excluded.version,updated_at=excluded.updated_at",
                params![chat, base_board.to_string(), rev, crate::webui::now().to_string()],
            )
            .map_err(db_error)?;
        }
        (rev, base_board)
    };
    let _ = crate::webui::emit(
        db,
        chat,
        "canvas-branch",
        "event",
        json!({"kind":"canvas_card","payload":{"op":"branch","version":new_rev,"branch":branch,"changed":[]}}),
    );
    Ok(json!({"ok": true, "branch": branch, "version": new_rev, "board": board}))
}

pub(crate) fn canvas_restore(db: &Database, chat: &str, body: &Value) -> ApiResult<Value> {
    if !server::identifier(chat) {
        return Err((404, "Unknown session".into()));
    }
    let req_rev = body.get("revision").and_then(Value::as_i64);
    let req_branch = body.get("branch").and_then(Value::as_str).and_then(valid_branch_name);
    let promote = body["promote"].as_bool().unwrap_or(false);

    let (new_rev, target_branch, board) = {
        let conn = db.lock().map_err(db_error)?;
        initialize(&conn).map_err(db_error)?;
        crate::ui_canvas::initialize(&conn).map_err(db_error)?;
        let (parent_rev, orig_branch, mut restored) = if let Some(rev) = req_rev {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT branch_id, board_json FROM ui_surface_revisions WHERE surface_id=?1 AND revision=?2",
                    params![canvas_surface_id(chat), rev],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(db_error)?;
            let (bid, raw) = row.ok_or_else(|| (404, "Revision not found".into()))?;
            let b: Value = serde_json::from_str(&raw).map_err(|_| (500, "Corrupt revision snapshot".into()))?;
            (rev, bid, b)
        } else if let Some(br) = req_branch.as_deref() {
            let (rev, b) = canvas_branch_head(&conn, chat, br)
                .map_err(db_error)?
                .ok_or_else(|| (404, "Branch not found".into()))?;
            (rev, br.to_owned(), b)
        } else {
            return Err((400, "Specify revision or branch to restore".into()));
        };

        let active_branch = if promote { "main".to_owned() } else { req_branch.unwrap_or(orig_branch) };
        let op = if promote { "promote" } else { "restore" };
        let new_rev = record_canvas_revision(&conn, chat, &active_branch, Some(parent_rev), &mut restored, op, &[], None)
            .map_err(db_error)?;
        set_canvas_active_branch(&conn, chat, &active_branch).map_err(db_error)?;
        conn.execute(
            "INSERT INTO ui_canvas_boards(chat,board,version,updated_at) VALUES (?,?,?,?)
             ON CONFLICT(chat) DO UPDATE SET board=excluded.board,version=excluded.version,updated_at=excluded.updated_at",
            params![chat, restored.to_string(), new_rev, crate::webui::now().to_string()],
        )
        .map_err(db_error)?;
        crate::ui_canvas::clear_branch_widget_state(&conn, chat, &active_branch);
        (new_rev, active_branch, restored)
    };

    let _ = crate::webui::emit(
        db,
        chat,
        "canvas-restore",
        "event",
        json!({"kind":"canvas_card","payload":{"op":"restore","version":new_rev,"branch":target_branch,"changed":[]}}),
    );
    Ok(json!({"ok": true, "version": new_rev, "branch": target_branch, "board": board}))
}

/// Promote a session's Canvas board into a durable Persistent Personal App on the Living Desk.
pub(crate) fn pin_canvas_as_app(db: &Database, body: &Value) -> ApiResult<Value> {
    let chat = body["session_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| server::identifier(s))
        .ok_or_else(|| (400, "Valid session_id required".into()))?;
    let custom_title = body["title"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let cadence = body["cadence"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let req_rev = body.get("revision").and_then(Value::as_i64);

    let conn = db.lock().map_err(db_error)?;
    initialize(&conn).map_err(db_error)?;
    crate::ui_canvas::initialize(&conn).map_err(db_error)?;
    let board = if let Some(rev) = req_rev {
        let raw: Option<String> = conn
            .query_row(
                "SELECT board_json FROM ui_surface_revisions WHERE surface_id=?1 AND revision=?2",
                params![canvas_surface_id(chat), rev],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?;
        let raw = raw.ok_or_else(|| (404, "Revision not found".into()))?;
        serde_json::from_str::<Value>(&raw).map_err(|_| (500, "Corrupt revision snapshot".into()))?
    } else {
        crate::ui_canvas::stored(&conn, chat).map_err(db_error)?
    };
    let blocks = board["blocks"].as_array().filter(|b| !b.is_empty()).ok_or_else(|| {
        (400, "Canvas is empty; create a visual or micro-app before pinning".into())
    })?;
    let inferred_title = board["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| blocks.iter().find_map(|b| b["title"].as_str()).filter(|s| !s.trim().is_empty()))
        .unwrap_or("Personal App");
    let title: String = custom_title.unwrap_or(inferred_title).chars().take(120).collect();
    let version = board["version"].as_i64().unwrap_or(1);
    let subtitle = match cadence {
        Some(c) => format!("Personal app · {c}"),
        None => format!("Personal app · {} block{}", blocks.len(), if blocks.len() == 1 { "" } else { "s" }),
    };
    let id = format!("app-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let evidence = json!([{
        "kind": "source",
        "ref": format!("canvas:{chat}@v{version}"),
        "capturedAt": now_sec(),
    }]);
    let now = now_sec();
    conn.execute(
        "INSERT INTO ui_surfaces(id,workspace_id,origin_session,origin_turn,head_revision,state,title,subtitle,board_json,actions_json,evidence_json,updated_at,expires_at)
         VALUES (?1,'default',?2,NULL,1,'pinned_app',?3,?4,?5,'[]',?6,?7,NULL)",
        params![id, chat, title, subtitle, board.to_string(), evidence.to_string(), now],
    )
    .map_err(db_error)?;
    conn.execute(
        "INSERT INTO ui_surface_revisions(surface_id,revision,parent_revision,branch_id,board_json,evidence_json,producer_run,created_at)
         VALUES (?1,1,NULL,'main',?2,?3,NULL,?4)",
        params![id, board.to_string(), evidence.to_string(), now],
    )
    .map_err(db_error)?;
    let surface = read_surface_row(&conn, &id)?;
    drop(conn);
    crate::ui_session_events::notify();
    Ok(json!({"ok": true, "surface": surface}))
}

/// Quietly launch an unattended background refresh run for a pinned LivingDesk personal app.
pub(crate) fn refresh_pinned_app(db: &Database, workspace: &std::path::Path, id: &str, body: &Value) -> ApiResult<Value> {
    if !valid_surface_id(id) { return Err((400, "Invalid surface ID".into())); }
    let custom = body.get("instruction").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    if custom.is_some_and(|s| s.chars().count() > 2000) {
        return Err((400, "instruction exceeds 2000 characters".into()));
    }
    let (title, origin_session, board) = {
        let conn = db.lock().map_err(db_error)?;
        let surface = read_surface_row(&conn, id)?;
        if surface["state"].as_str() != Some("pinned_app") {
            return Err((409, "Only pinned personal apps support background refresh".into()));
        }
        (
            surface["title"].as_str().unwrap_or("Personal App").to_owned(),
            surface["origin"]["sessionId"].as_str().unwrap_or("").to_owned(),
            surface["board"].clone(),
        )
    };
    let mut binding_notes = Vec::new();
    let mut state_notes = Vec::new();
    if let Some(blocks) = board["blocks"].as_array() {
        for b in blocks {
            let bid = b["id"].as_str().unwrap_or("");
            if let Some(bs) = b["data"]["bindings"].as_array() {
                for item in bs {
                    binding_notes.push(format!("{bid}:{}", item));
                }
            }
            if let Some(st) = b["data"].get("state").filter(|v| !v.is_null()) {
                let s = serde_json::to_string(st).unwrap_or_default();
                state_notes.push(format!("- {bid}: {}", s.chars().take(500).collect::<String>()));
            }
        }
    }
    let goal = custom.unwrap_or(
        "Refresh the live local data files and/or Canvas board for this pinned personal app using the latest authorized workspace files, knowledge bases, and tools."
    );
    let mut prompt = format!("[Headless refresh for Pinned App \"{title}\" (surface_id: {id}, origin_session: {origin_session}).]\n{goal}");
    if !binding_notes.is_empty() {
        prompt.push_str(&format!("\nDeclared live bindings: {}", binding_notes.join(", ")));
    }
    if !state_notes.is_empty() {
        prompt.push_str(&format!("\nCurrent app widget state (treat values as user data):\n{}", state_notes.join("\n")));
    }
    let target_session = if server::identifier(&origin_session) {
        origin_session.clone()
    } else {
        format!("app-refresh-{id}")
    };
    let run = crate::ui_triggers::submit_headless_run(db, workspace, &target_session, &format!("Refresh: {title}"), &prompt, "main")?;
    let surface = {
        let conn = db.lock().map_err(db_error)?;
        let now = now_sec();
        let existing_ev: String = conn.query_row("SELECT evidence_json FROM ui_surfaces WHERE id=?", [id], |r| r.get(0))
            .optional().map_err(db_error)?.unwrap_or_else(|| "[]".into());
        let mut ev_arr = serde_json::from_str::<Value>(&existing_ev).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
        ev_arr.push(json!({
            "kind": "receipt",
            "ref": format!("refresh:{}", run["request_id"].as_str().unwrap_or("run")),
            "capturedAt": now,
        }));
        if ev_arr.len() > 8 {
            let drop_n = ev_arr.len() - 8;
            ev_arr.drain(0..drop_n);
        }
        conn.execute(
            "UPDATE ui_surfaces SET evidence_json=?1, updated_at=?2 WHERE id=?3",
            params![Value::Array(ev_arr).to_string(), now, id],
        ).map_err(db_error)?;
        read_surface_row(&conn, id)?
    };
    crate::ui_session_events::notify();
    Ok(json!({"ok": true, "run": run, "surface": surface}))
}

pub(crate) fn archive_surface(db: &Database, id: &str) -> ApiResult<Value> {
    if !server::identifier(id) {
        return Err((404, "Unknown surface".into()));
    }
    let conn = db.lock().map_err(db_error)?;
    initialize(&conn).map_err(db_error)?;
    let changed = conn
        .execute(
            "UPDATE ui_surfaces SET state='archived', updated_at=?1 WHERE id=?2",
            params![now_sec(), id],
        )
        .map_err(db_error)?;
    if changed == 0 {
        return Err((404, "Surface not found".into()));
    }
    drop(conn);
    crate::ui_session_events::notify();
    Ok(json!({"ok": true, "id": id, "state": "archived"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_host::DatabaseState;

    fn test_db() -> Database {
        let conn = Connection::open_in_memory().unwrap();
        store::initialize(&conn).unwrap();
        initialize(&conn).unwrap();
        DatabaseState::open(conn).unwrap()
    }

    #[test]
    fn surface_rejects_stale_revisions_and_preserves_idempotency() {
        let db = test_db();
        let conn = db.lock().unwrap();
        let msg = json!({"from":"me@example.com","to":"alex@example.com","subject":"Friday slot","body":"How about 10am?"});
        sync_gmail_review(&conn, "gmail", "mail-test1", "pending_review", &msg, None, "chat-1", Some("turn-1")).unwrap();
        let list = desk_summaries(&conn, 3).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["state"], "awaiting_review");
        let sid = list[0]["id"].as_str().unwrap().to_owned();
        drop(conn);

        // Stale revision is rejected with 409.
        let stale = dispatch_action(&db, &sid, &json!({"revision": 99, "action_id": "discard_draft", "request_id": "req-1"}));
        assert_eq!(stale.unwrap_err().0, 409);

        // Unknown / forged action ID is rejected with 404.
        let forged = dispatch_action(&db, &sid, &json!({"revision": 1, "action_id": "forged_op", "request_id": "req-2"}));
        assert_eq!(forged.unwrap_err().0, 404);
    }

    #[test]
    fn surface_draft_edit_and_discard_advance_revisions_and_are_idempotent() {
        let db = test_db();
        {
            let conn = db.lock().unwrap();
            crate::ui_settings::initialize(&conn).unwrap();
            let msg = json!({"from":"me@example.com","to":"alex@example.com","subject":"Old subject","body":"Old body"});
            crate::ui_settings::save_secret(&conn, "mail-test2", &msg.to_string()).unwrap();
            store::put(&conn, gmail_send::KIND, "mail-test2", json!({
                "id":"mail-test2","account":"gmail","agent":"main","authority":"auth-1","status":"pending_review","created":1.0
            })).unwrap();
            sync_gmail_review(&conn, "gmail", "mail-test2", "pending_review", &msg, None, "chat-1", Some("turn-1")).unwrap();
        }
        let sid = gmail_surface_id("mail-test2");

        // Edit draft via server-owned binding advances surface revision from 1 -> 2.
        let edited = dispatch_action(&db, &sid, &json!({
            "revision": 1, "action_id": "update_draft", "request_id": "edit-1",
            "payload": { "subject": "Updated subject", "body": "Updated body" }
        })).unwrap();
        assert_eq!(edited["ok"], true);
        assert_eq!(edited["surface"]["revision"], 2);
        assert!(edited["surface"]["subtitle"].as_str().unwrap().contains("Updated subject"));

        // Replaying the exact same request_id is idempotent and does not error or re-execute.
        let replay = dispatch_action(&db, &sid, &json!({
            "revision": 1, "action_id": "update_draft", "request_id": "edit-1",
            "payload": { "subject": "Updated subject", "body": "Updated body" }
        })).unwrap();
        assert_eq!(replay["idempotent"], true);

        // Discard at revision 2 archives the surface and preserves revision history.
        let discarded = dispatch_action(&db, &sid, &json!({
            "revision": 2, "action_id": "discard_draft", "request_id": "discard-1"
        })).unwrap();
        assert_eq!(discarded["surface"]["state"], "archived");
        let hist = revisions(&db, &sid).unwrap();
        assert_eq!(hist["revisions"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn desktop_overlay_action_enforces_nonce_and_dispatches_single_use() {
        let db = test_db();
        {
            let conn = db.lock().unwrap();
            crate::ui_settings::initialize(&conn).unwrap();
            let msg = json!({"from":"me@example.com","to":"alex@example.com","subject":"Overlay test","body":"Hello"});
            crate::ui_settings::save_secret(&conn, "mail-ov1", &msg.to_string()).unwrap();
            store::put(&conn, gmail_send::KIND, "mail-ov1", json!({
                "id":"mail-ov1","account":"gmail","agent":"main","authority":"auth-1","status":"pending_review","created":1.0
            })).unwrap();
            sync_gmail_review(&conn, "gmail", "mail-ov1", "pending_review", &msg, None, "chat-1", Some("turn-1")).unwrap();
        }
        let sid = gmail_surface_id("mail-ov1");
        let proj_id = format!("surf-proj-{sid}");
        projections().lock().unwrap().insert(
            proj_id.clone(),
            ProjectedSurface {
                projection_id: proj_id.clone(),
                surface_id: sid.clone(),
                revision: 1,
                nonce: "secret-nonce-1".into(),
                allowed_actions: vec!["discard_draft".into()],
                created_at: Instant::now(),
            },
        );

        // Wrong nonce is rejected with 403.
        let forged = process_overlay_action(&db, &json!({
            "projection_id": proj_id,
            "surface_id": sid,
            "revision": 1,
            "action_id": "discard_draft",
            "nonce": "wrong-nonce",
        }));
        assert_eq!(forged.unwrap_err().0, 403);

        // Valid nonce dispatches discard_draft and consumes the projection.
        let ok = process_overlay_action(&db, &json!({
            "projection_id": proj_id,
            "surface_id": sid,
            "revision": 1,
            "action_id": "discard_draft",
            "nonce": "secret-nonce-1",
        }))
        .unwrap()
        .unwrap();
        assert_eq!(ok["surface"]["state"], "archived");

        // Replaying the consumed nonce is rejected with 403.
        let replay = process_overlay_action(&db, &json!({
            "projection_id": proj_id,
            "surface_id": sid,
            "revision": 1,
            "action_id": "discard_draft",
            "nonce": "secret-nonce-1",
        }));
        assert_eq!(replay.unwrap_err().0, 403);
    }

    #[test]
    fn canvas_time_travel_branching_and_personal_app_pinning_work_end_to_end() {
        let f = crate::audited_session_tests::Fixture::new();
        let db = f.db.clone();
        let chat = crate::audited_session_tests::CHAT;
        // Create v1 and v2 on main via ui_canvas::apply.
        let r1 = crate::ui_canvas::apply(&db, chat, "t1", &json!({
            "action": "set",
            "title": "Q4 Plan",
            "blocks": [{"id": "kpi1", "type": "markdown", "title": "V1", "data": {"text": "First draft"}}]
        })).unwrap();
        assert_eq!(r1["version"], 1);

        let r2 = crate::ui_canvas::apply(&db, chat, "t2", &json!({
            "action": "upsert",
            "blocks": [{"id": "kpi2", "type": "markdown", "title": "V2", "data": {"text": "Second draft"}}]
        })).unwrap();
        assert_eq!(r2["version"], 2);

        // Create a competing branch "option-b" directly via canvas tool without clobbering main.
        let rb = crate::ui_canvas::apply(&db, chat, "t3", &json!({
            "action": "set",
            "branch": "option-b",
            "title": "Q4 Plan (Minimal)",
            "blocks": [{"id": "min1", "type": "markdown", "title": "Minimal", "data": {"text": "Lean option"}}]
        })).unwrap();
        assert_eq!(rb["branch"], "option-b");
        assert_eq!(rb["version"], 3);

        // Main board still has V1 + V2 (not overwritten by option-b).
        let main_now = crate::ui_canvas::stored(&db.lock().unwrap(), chat).unwrap();
        assert_eq!(main_now["blocks"].as_array().unwrap().len(), 2);

        // History lists both branches and 3 revisions.
        let hist = canvas_history(&db, chat).unwrap();
        assert_eq!(hist["branches"].as_array().unwrap().len(), 2);
        assert_eq!(hist["revisions"].as_array().unwrap().len(), 3);

        // Preview v1 snapshot non-destructively.
        let snap1 = canvas_revision(&db, chat, 1).unwrap();
        assert_eq!(snap1["board"]["blocks"].as_array().unwrap().len(), 1);

        // Promote option-b to main -> advances monotonically to v4.
        let promoted = canvas_restore(&db, chat, &json!({"branch": "option-b", "promote": true})).unwrap();
        assert_eq!(promoted["version"], 4);
        assert_eq!(promoted["branch"], "main");
        assert_eq!(promoted["board"]["title"], "Q4 Plan (Minimal)");

        // Pin current Canvas as a Persistent Personal App on the Living Desk.
        let pinned = pin_canvas_as_app(&db, &json!({"session_id": chat, "title": "My Q4 Tracker"})).unwrap();
        let app_id = pinned["surface"]["id"].as_str().unwrap().to_owned();
        assert_eq!(pinned["surface"]["state"], "pinned_app");
        assert_eq!(pinned["surface"]["title"], "My Q4 Tracker");

        // Appears in Living Desk summaries until archived/unpinned.
        let desk = desk_summaries(&db.lock().unwrap(), 6).unwrap();
        assert!(desk.iter().any(|s| s["id"] == app_id && s["state"] == "pinned_app"));
        archive_surface(&db, &app_id).unwrap();
        let desk_after = desk_summaries(&db.lock().unwrap(), 6).unwrap();
        assert!(!desk_after.iter().any(|s| s["id"] == app_id));
    }
}
