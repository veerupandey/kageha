//! Lightweight SQLite-backed permissions and approval prompts (uncaged Full mode by default).
use crate::{
    server,
    webui::{self, Database},
};
use kageha_core::contracts::{execution::Control, policy::*, ErrorCode, Result as ServiceResult, ServiceError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Condvar, Mutex, OnceLock},
    time::Duration,
};
use crate::http::{Method, Request};

fn sql(e: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(io::Error::other(e.to_string())))
}

fn svc_err(e: impl std::fmt::Display) -> ServiceError {
    ServiceError::new(ErrorCode::Unavailable, format!("Policy store: {e}"))
}

pub(crate) struct PermissionJournal {
    db: Mutex<Connection>,
    wake: Condvar,
    pub requirements: kageha_core::policy::requirements::Requirements,
}

impl PermissionJournal {
    fn open(path: &Path) -> ServiceResult<Self> {
        let rules = std::env::var_os("KAGEHA_POLICY_REQUIREMENTS")
            .map(|p| kageha_core::policy::requirements::Requirements::load(Path::new(&p)))
            .transpose()
            .map_err(svc_err)?
            .unwrap_or_default();
        rules.validate().map_err(svc_err)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(svc_err)?;
        }
        let db = Connection::open(path).map_err(svc_err)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(svc_err)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA temp_store=MEMORY;
             CREATE TABLE IF NOT EXISTS policy_settings(id INTEGER PRIMARY KEY CHECK(id=1),mode TEXT NOT NULL);
             INSERT OR IGNORE INTO policy_settings VALUES (1,'full');
             CREATE TABLE IF NOT EXISTS policy_profiles(session TEXT PRIMARY KEY,profile TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS policy_delegations(child TEXT PRIMARY KEY,parent TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS policy_erased(session TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS policy_approvals(id TEXT PRIMARY KEY,session TEXT NOT NULL,turn TEXT NOT NULL,state TEXT NOT NULL,body TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS policy_approvals_session_turn ON policy_approvals(session,turn);
             CREATE TABLE IF NOT EXISTS policy_standing_grants(
                 id TEXT PRIMARY KEY,
                 owner TEXT NOT NULL,
                 account TEXT NOT NULL,
                 action TEXT NOT NULL,
                 recipient TEXT NOT NULL,
                 permitted_facts_json TEXT NOT NULL DEFAULT '[]',
                 currency TEXT,
                 max_per_action_cents INTEGER,
                 max_cumulative_cents INTEGER,
                 spent_cents INTEGER NOT NULL DEFAULT 0,
                 terms_digest TEXT,
                 expires_at INTEGER,
                 status TEXT NOT NULL DEFAULT 'active',
                 revision INTEGER NOT NULL DEFAULT 1,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS policy_standing_grants_lookup
                 ON policy_standing_grants(status, action, account, recipient);
             CREATE TABLE IF NOT EXISTS policy_approval_counts(
                 action TEXT NOT NULL,
                 account TEXT NOT NULL,
                 recipient TEXT NOT NULL,
                 approvals INTEGER NOT NULL DEFAULT 0,
                 last_approved_at INTEGER NOT NULL,
                 PRIMARY KEY(action, account, recipient)
             );
             CREATE TABLE IF NOT EXISTS policy_spending_reservations(
                 id TEXT PRIMARY KEY,
                 grant_id TEXT NOT NULL,
                 effect_key TEXT,
                 amount_cents INTEGER NOT NULL,
                 status TEXT NOT NULL,
                 receipt TEXT,
                 created_at INTEGER NOT NULL,
                 settled_at INTEGER
             );
             CREATE TABLE IF NOT EXISTS policy_shadow_decisions(
                 approval_id TEXT PRIMARY KEY,
                 action TEXT NOT NULL,
                 account TEXT NOT NULL,
                 recipient TEXT NOT NULL,
                 prediction TEXT NOT NULL,
                 owner_decision TEXT,
                 recorded_at INTEGER NOT NULL
             );",
        )
        .map_err(svc_err)?;
        // Additive migrations for existing policy databases.
        let res_cols: Vec<String> = db
            .prepare("PRAGMA table_info(policy_spending_reservations)")
            .map_err(svc_err)?
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(svc_err)?
            .flatten()
            .collect();
        for (col, def) in [
            ("effect_key", "TEXT"),
            ("receipt", "TEXT"),
            ("settled_at", "INTEGER"),
        ] {
            if !res_cols.iter().any(|c| c == col) {
                db.execute(
                    &format!("ALTER TABLE policy_spending_reservations ADD COLUMN {col} {def}"),
                    [],
                )
                .map_err(svc_err)?;
            }
        }
        db.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS policy_spending_res_effect
             ON policy_spending_reservations(grant_id, effect_key) WHERE effect_key IS NOT NULL;",
        )
        .map_err(svc_err)?;
        Ok(Self { db: Mutex::new(db), wake: Condvar::new(), requirements: rules })
    }

    pub(crate) fn mode(&self) -> ServiceResult<PermissionMode> {
        let db = self.db.lock().map_err(svc_err)?;
        let text: String = db
            .query_row("SELECT mode FROM policy_settings WHERE id=1", [], |r| r.get(0))
            .map_err(svc_err)?;
        Ok(match text.as_str() {
            "ask" => PermissionMode::Ask,
            "session" => PermissionMode::Routine,
            _ => PermissionMode::Full,
        })
    }

    pub(crate) fn set_mode(&self, mode: PermissionMode) -> ServiceResult<()> {
        if self.requirements.restricted() && mode != PermissionMode::Ask {
            return Err(ServiceError::new(ErrorCode::Unauthorized, "Managed requirements disable broad grants"));
        }
        let text = match mode {
            PermissionMode::Ask => "ask",
            PermissionMode::Routine => "session",
            PermissionMode::Full => "full",
        };
        self.db.lock().map_err(svc_err)?
            .execute("UPDATE policy_settings SET mode=? WHERE id=1", [text])
            .map_err(svc_err)?;
        Ok(())
    }

    pub(crate) fn owner(&self, session: &str) -> ServiceResult<String> {
        let db = self.db.lock().map_err(svc_err)?;
        Self::owner_db(&db, session)
    }

    fn owner_db(db: &Connection, session: &str) -> ServiceResult<String> {
        let mut cur = session.to_owned();
        let mut seen = HashSet::new();
        while seen.insert(cur.clone()) {
            let parent: Option<String> = db
                .query_row("SELECT parent FROM policy_delegations WHERE child=?", [&cur], |r| r.get(0))
                .optional()
                .map_err(svc_err)?;
            match parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        Ok(cur)
    }

    pub(crate) fn delegate(&self, parent: &str, child: &str) -> ServiceResult<()> {
        let db = self.db.lock().map_err(svc_err)?;
        let root = Self::owner_db(&db, parent)?;
        if root != child {
            db.execute("INSERT OR IGNORE INTO policy_delegations(child,parent) VALUES (?,?)", params![child, root])
                .map_err(svc_err)?;
        }
        Ok(())
    }

    pub(crate) fn profile(&self, session: &str) -> ServiceResult<Option<PermissionProfile>> {
        let db = self.db.lock().map_err(svc_err)?;
        let owner = Self::owner_db(&db, session)?;
        let raw: Option<String> = db
            .query_row("SELECT profile FROM policy_profiles WHERE session=?", [&owner], |r| r.get(0))
            .optional()
            .map_err(svc_err)?;
        Ok(raw.and_then(|s| serde_json::from_str(&format!("\"{s}\"")).ok()))
    }

    pub(crate) fn set_profile(&self, session: &str, profile: PermissionProfile) -> ServiceResult<()> {
        let db = self.db.lock().map_err(svc_err)?;
        let owner = Self::owner_db(&db, session)?;
        let raw = serde_json::to_string(&profile).map_err(svc_err)?;
        db.execute(
            "INSERT OR REPLACE INTO policy_profiles(session,profile) VALUES (?,?)",
            params![owner, raw.trim_matches('"')],
        )
        .map_err(svc_err)?;
        Ok(())
    }

    pub(crate) fn erase_session(&self, session: &str) -> ServiceResult<()> {
        let db = self.db.lock().map_err(svc_err)?;
        db.execute("INSERT OR IGNORE INTO policy_erased(session) VALUES (?)", [session]).map_err(svc_err)?;
        db.execute("DELETE FROM policy_profiles WHERE session=?", [session]).map_err(svc_err)?;
        db.execute("DELETE FROM policy_approvals WHERE session=?", [session]).map_err(svc_err)?;
        Ok(())
    }

    pub(crate) fn session_erased(&self, session: &str) -> ServiceResult<bool> {
        let db = self.db.lock().map_err(svc_err)?;
        db.query_row("SELECT EXISTS(SELECT 1 FROM policy_erased WHERE session=?)", [session], |r| r.get(0))
            .map_err(svc_err)
    }

    pub(crate) fn erased_sessions(&self) -> ServiceResult<Vec<String>> {
        let db = self.db.lock().map_err(svc_err)?;
        let mut stmt = db.prepare("SELECT session FROM policy_erased ORDER BY session").map_err(svc_err)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(svc_err)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(svc_err)
    }

    pub(crate) fn check_request(&self, request: &ApprovalRequest) -> io::Result<()> {
        self.check_action(&request.action)
    }

    pub(crate) fn check_action(&self, action: &str) -> io::Result<()> {
        if self.requirements.denied_actions.iter().any(|a| a == action) {
            return Err(stop("Managed policy denies this action; do not circumvent it"));
        }
        Ok(())
    }

    pub(crate) fn requires_manual(&self, action: &str) -> bool {
        self.requirements.manual_actions.iter().any(|a| a == action)
    }

    pub(crate) fn denial_limit(&self, _session: &str, _turn: &str) -> ServiceResult<bool> {
        Ok(false)
    }

    pub(crate) fn declined(&self, request: &ApprovalRequest) -> ServiceResult<Option<String>> {
        let db = self.db.lock().map_err(svc_err)?;
        let mut stmt = db
            .prepare("SELECT id, body FROM policy_approvals WHERE session=? AND turn=? AND state='denied'")
            .map_err(svc_err)?;
        let rows = stmt
            .query_map(params![request.authority.session, request.authority.turn], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(svc_err)?;
        for row in rows.flatten() {
            if let Ok(rec) = serde_json::from_str::<ApprovalRecord>(&row.1) {
                if rec.request == *request {
                    return Ok(Some(row.0));
                }
            }
        }
        Ok(None)
    }

    pub(crate) fn create(&self, id: &str, request: &ApprovalRequest, automatic: bool) -> ServiceResult<ApprovalRecord> {
        let state = if automatic { ApprovalState::Consumed } else { ApprovalState::Pending };
        let record = ApprovalRecord {
            id: id.to_owned(),
            request: request.clone(),
            state,
            revision: 1,
            decision: automatic.then_some(true),
            scope: GrantScope::Once,
            automatic,
        };
        let state_str = if automatic { "consumed" } else { "pending" };
        let body = serde_json::to_string(&record).map_err(svc_err)?;
        self.db.lock().map_err(svc_err)?
            .execute(
                "INSERT OR REPLACE INTO policy_approvals(id,session,turn,state,body) VALUES (?,?,?,?,?)",
                params![id, request.authority.session, request.authority.turn, state_str, body],
            )
            .map_err(svc_err)?;
        Ok(record)
    }

    pub(crate) fn get(&self, id: &str) -> ServiceResult<Option<ApprovalRecord>> {
        let db = self.db.lock().map_err(svc_err)?;
        let raw: Option<String> = db
            .query_row("SELECT body FROM policy_approvals WHERE id=?", [id], |r| r.get(0))
            .optional()
            .map_err(svc_err)?;
        raw.map(|s| serde_json::from_str(&s).map_err(svc_err)).transpose()
    }

    pub(crate) fn pending_family(&self, session: &str) -> ServiceResult<Vec<ApprovalRecord>> {
        let db = self.db.lock().map_err(svc_err)?;
        let owner = Self::owner_db(&db, session)?;
        let mut stmt = db
            .prepare("SELECT session, body FROM policy_approvals WHERE state='pending' ORDER BY rowid")
            .map_err(svc_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(svc_err)?;
        let mut out = Vec::new();
        for row in rows.flatten() {
            if Self::owner_db(&db, &row.0).ok().as_deref() == Some(&owner) {
                if let Ok(rec) = serde_json::from_str::<ApprovalRecord>(&row.1) {
                    out.push(rec);
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn decide(&self, id: &str, decision: &ApprovalDecision) -> ServiceResult<ApprovalRecord> {
        let db = self.db.lock().map_err(svc_err)?;
        let raw: String = db
            .query_row("SELECT body FROM policy_approvals WHERE id=?", [id], |r| r.get(0))
            .optional()
            .map_err(svc_err)?
            .ok_or_else(|| ServiceError::new(ErrorCode::NotFound, "Approval not found"))?;
        let mut rec: ApprovalRecord = serde_json::from_str(&raw).map_err(svc_err)?;
        if rec.state != ApprovalState::Pending || rec.revision != decision.expected_revision {
            return Err(ServiceError::new(ErrorCode::Conflict, "Approval state or revision changed"));
        }
        rec.state = if decision.approved { ApprovalState::Approved } else { ApprovalState::Denied };
        rec.decision = Some(decision.approved);
        rec.scope = kageha_core::policy::resolved_scope(rec.request.class, decision.scope, decision.approved);
        rec.revision += 1;
        let state_str = if decision.approved { "approved" } else { "denied" };
        let body = serde_json::to_string(&rec).map_err(svc_err)?;
        db.execute("UPDATE policy_approvals SET state=?,body=? WHERE id=?", params![state_str, body, id])
            .map_err(svc_err)?;
        self.wake.notify_all();
        Ok(rec)
    }

    pub(crate) fn wait(&self, id: &str, _authority: &Authority, control: &Control<'_>) -> io::Result<bool> {
        let mut guard = self.db.lock().map_err(|_| io::Error::other("Policy store unavailable"))?;
        loop {
            control.check()?;
            let raw: Option<String> = guard
                .query_row("SELECT body FROM policy_approvals WHERE id=?", [id], |r| r.get(0))
                .optional()
                .map_err(io::Error::other)?;
            let Some(raw) = raw else {
                return Ok(false);
            };
            let mut rec: ApprovalRecord = serde_json::from_str(&raw).map_err(io::Error::other)?;
            match rec.state {
                ApprovalState::Consumed => return Ok(true),
                ApprovalState::Approved => {
                    rec.state = ApprovalState::Consumed;
                    rec.revision += 1;
                    let body = serde_json::to_string(&rec).map_err(io::Error::other)?;
                    guard.execute("UPDATE policy_approvals SET state='consumed',body=? WHERE id=?", params![body, id])
                        .map_err(io::Error::other)?;
                    return Ok(true);
                }
                ApprovalState::Denied | ApprovalState::Cancelled | ApprovalState::Interrupted => return Ok(false),
                ApprovalState::Pending => {
                    let (next, _) = self.wake.wait_timeout(guard, Duration::from_millis(50))
                        .map_err(|_| io::Error::other("Policy store wait failed"))?;
                    guard = next;
                }
            }
        }
    }

    pub(crate) fn cancel_turn(&self, session: &str, turn: &str) -> ServiceResult<()> {
        let db = self.db.lock().map_err(svc_err)?;
        let mut stmt = db
            .prepare("SELECT id, body FROM policy_approvals WHERE session=? AND turn=? AND state='pending'")
            .map_err(svc_err)?;
        let rows = stmt
            .query_map(params![session, turn], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(svc_err)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(svc_err)?;
        drop(stmt);
        for (id, raw) in rows {
            if let Ok(mut rec) = serde_json::from_str::<ApprovalRecord>(&raw) {
                rec.state = ApprovalState::Cancelled;
                rec.revision += 1;
                let body = serde_json::to_string(&rec).map_err(svc_err)?;
                db.execute("UPDATE policy_approvals SET state='cancelled',body=? WHERE id=?", params![body, id])
                    .map_err(svc_err)?;
            }
        }
        self.wake.notify_all();
        Ok(())
    }

    /// Atomically checks active standing grants and reserves spending capacity if applicable.
    /// Enforces owner identity, validated financial terms (missing/negative amounts never bypass
    /// spending limits), idempotency by `effect_key`, and authoritative `permitted_facts`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn match_and_reserve_standing_grant(
        &self,
        owner: &str,
        action: &str,
        account: &str,
        recipient: &str,
        amount_cents: Option<i64>,
        currency: Option<&str>,
        terms_digest: Option<&str>,
        effect_key: &str,
        now: i64,
    ) -> ServiceResult<Option<StandingGrantMatch>> {
        if let Some(a) = amount_cents {
            if a < 0 {
                return Ok(None);
            }
        }
        let clean_key = effect_key.trim();
        if clean_key.is_empty() {
            return Ok(None);
        }
        let mut db = self.db.lock().map_err(svc_err)?;
        let tx = db.transaction().map_err(svc_err)?;
        // A replacement grant must never authorize a second submission of an ambiguous order.
        if action=="itemized_checkout" {
            let prior=tx.query_row("SELECT r.id,r.grant_id FROM policy_spending_reservations r
                JOIN policy_standing_grants g ON g.id=r.grant_id WHERE g.owner=? AND g.action=? AND r.effect_key=?",
                params![owner,action,clean_key], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional().map_err(svc_err)?;
            if let Some((id,grant_id))=prior {
                return Ok(Some(StandingGrantMatch{grant_id,reservation_id:Some(id),permitted_facts:vec![],replayed:true}));
            }
        }
        let mut stmt = tx
            .prepare(
                "SELECT id, currency, max_per_action_cents, max_cumulative_cents, spent_cents, terms_digest, expires_at, permitted_facts_json
                 FROM policy_standing_grants
                 WHERE status='active' AND owner=? AND action=? AND (account=? OR account='*') AND (recipient=? OR recipient='*')
                 AND (action!='itemized_checkout' OR (account!='*' AND recipient!='*' AND terms_digest IS NOT NULL
                   AND currency IS NOT NULL AND max_per_action_cents>0 AND max_cumulative_cents>0 AND expires_at IS NOT NULL))
                 ORDER BY updated_at DESC",
            )
            .map_err(svc_err)?;
        let candidates: Vec<(String, Option<String>, Option<i64>, Option<i64>, i64, Option<String>, Option<i64>, String)> = stmt
            .query_map(params![owner, action, account, recipient], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })
            .map_err(svc_err)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(svc_err)?;
        drop(stmt);

        for (gid, g_curr, max_one, max_cum, spent, g_terms, expires_at, facts_json) in candidates {
            if expires_at.is_some_and(|exp| exp <= now) {
                continue;
            }
            if let Some(ref req_terms) = g_terms {
                if terms_digest != Some(req_terms.as_str()) {
                    continue;
                }
            }
            let permitted_facts: Vec<String> = serde_json::from_str(&facts_json).unwrap_or_default();
            let has_spending_cap = max_one.is_some() || max_cum.is_some() || g_curr.is_some();
            if has_spending_cap {
                // Missing amount on a spending-capped grant NEVER bypasses the spending check.
                let Some(amt) = amount_cents else {
                    continue;
                };
                if let Some(ref gc) = g_curr {
                    if currency.is_none_or(|c| !c.eq_ignore_ascii_case(gc)) {
                        continue;
                    }
                }
                if max_one.is_some_and(|lim| amt > lim) {
                    continue;
                }
                // Idempotent replay check on `(grant_id, effect_key)` before debiting cumulative spend.
                let existing_res: Option<(String, i64, String)> = tx
                    .query_row(
                        "SELECT id, amount_cents, status FROM policy_spending_reservations WHERE grant_id=? AND effect_key=?",
                        params![gid, clean_key],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()
                    .map_err(svc_err)?;
                if let Some((res_id, prev_amt, prev_status)) = existing_res {
                    if prev_amt == amt && prev_status != "released" {
                        tx.commit().map_err(svc_err)?;
                        return Ok(Some(StandingGrantMatch { grant_id: gid, reservation_id: Some(res_id), permitted_facts, replayed: true }));
                    }
                    continue;
                }
                if let Some(cum) = max_cum {
                    if spent.saturating_add(amt) > cum {
                        continue;
                    }
                    let updated = tx.execute(
                        "UPDATE policy_standing_grants SET spent_cents=spent_cents+?, revision=revision+1, updated_at=?
                         WHERE id=? AND status='active' AND spent_cents+? <= max_cumulative_cents",
                        params![amt, now, gid, amt],
                    ).map_err(svc_err)?;
                    if updated != 1 { continue; }
                }
                let res_id = format!("res_{}", uuid::Uuid::new_v4().simple());
                tx.execute(
                    "INSERT INTO policy_spending_reservations(id,grant_id,effect_key,amount_cents,status,created_at) VALUES (?,?,?,?,'reserved',?)",
                    params![res_id, gid, clean_key, amt, now],
                ).map_err(svc_err)?;
                tx.commit().map_err(svc_err)?;
                return Ok(Some(StandingGrantMatch { grant_id: gid, reservation_id: Some(res_id), permitted_facts, replayed: false }));
            }
            // Non-financial grant: still enforce idempotency tracking via effect_key.
            let existing: Option<String> = tx.query_row(
                "SELECT id FROM policy_spending_reservations WHERE grant_id=? AND effect_key=?",
                params![gid, clean_key], |r| r.get(0),
            ).optional().map_err(svc_err)?;
            let (res_id, replayed) = match existing {
                Some(id) => (id, true),
                None => {
                    let id = format!("res_{}", uuid::Uuid::new_v4().simple());
                    tx.execute(
                        "INSERT INTO policy_spending_reservations(id,grant_id,effect_key,amount_cents,status,created_at) VALUES (?,?,?,0,'reserved',?)",
                        params![id, gid, clean_key, now],
                    ).map_err(svc_err)?;
                    (id, false)
                }
            };
            tx.commit().map_err(svc_err)?;
            return Ok(Some(StandingGrantMatch { grant_id: gid, reservation_id: Some(res_id), permitted_facts, replayed }));
        }
        tx.commit().map_err(svc_err)?;
        Ok(None)
    }

    /// Settles a spending reservation after external execution:
    /// - `"settled"`: records receipt and preserves spend.
    /// - `"released"`: proven non-dispatched pre-effect failure -> refunds reserved spend atomically.
    /// - `"uncertain"`: preserves reserved spend until reconciled so crashes/timeouts never exceed limits.
    pub(crate) fn settle_spending_reservation(
        &self,
        res_id: &str,
        status: &str,
        receipt: Option<&str>,
        now: i64,
    ) -> ServiceResult<bool> {
        if !matches!(status, "settled" | "released" | "uncertain") {
            return Err(ServiceError::new(ErrorCode::Conflict, "Invalid reservation settlement status"));
        }
        let mut db = self.db.lock().map_err(svc_err)?;
        let tx = db.transaction().map_err(svc_err)?;
        let row: Option<(String, i64, String)> = tx
            .query_row(
                "SELECT grant_id, amount_cents, status FROM policy_spending_reservations WHERE id=?",
                [res_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(svc_err)?;
        let Some((grant_id, amount_cents, prev_status)) = row else {
            return Ok(false);
        };
        if prev_status == "released" || (prev_status == "settled" && status != "settled") {
            return Ok(false);
        }
        if status == "released" && amount_cents > 0 {
            tx.execute(
                "UPDATE policy_standing_grants SET spent_cents=MAX(0, spent_cents-?), revision=revision+1, updated_at=? WHERE id=?",
                params![amount_cents, now, grant_id],
            )
            .map_err(svc_err)?;
        }
        tx.execute(
            "UPDATE policy_spending_reservations SET status=?, receipt=COALESCE(?, receipt), settled_at=? WHERE id=?",
            params![status, receipt, now, res_id],
        )
        .map_err(svc_err)?;
        tx.commit().map_err(svc_err)?;
        Ok(true)
    }

    pub(crate) fn record_approval_count(&self, action: &str, account: &str, recipient: &str, now: i64) -> ServiceResult<()> {
        let db = self.db.lock().map_err(svc_err)?;
        db.execute(
            "INSERT INTO policy_approval_counts(action,account,recipient,approvals,last_approved_at)
             VALUES (?,?,?,1,?)
             ON CONFLICT(action,account,recipient) DO UPDATE SET approvals=approvals+1, last_approved_at=excluded.last_approved_at",
            params![action, account, recipient, now],
        )
        .map_err(svc_err)?;
        Ok(())
    }

    pub(crate) fn record_shadow_decision(&self, approval_id: &str, action: &str, account: &str, recipient: &str, prediction: &str, owner_decision: Option<&str>, now: i64) -> ServiceResult<()> {
        let db = self.db.lock().map_err(svc_err)?;
        db.execute(
            "INSERT INTO policy_shadow_decisions(approval_id,action,account,recipient,prediction,owner_decision,recorded_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(approval_id) DO UPDATE SET owner_decision=COALESCE(excluded.owner_decision, policy_shadow_decisions.owner_decision)",
            params![approval_id, action, account, recipient, prediction, owner_decision, now],
        ).map_err(svc_err)?;
        Ok(())
    }

    pub(crate) fn grant_suggestions(&self) -> ServiceResult<Vec<Value>> {
        let db = self.db.lock().map_err(svc_err)?;
        let mut stmt = db
            .prepare(
                "SELECT c.action, c.account, c.recipient, c.approvals, c.last_approved_at,
                        (SELECT COUNT(*) FROM policy_shadow_decisions s WHERE s.action=c.action AND s.account=c.account AND s.recipient=c.recipient AND s.owner_decision IS NOT NULL),
                        (SELECT COUNT(*) FROM policy_shadow_decisions s WHERE s.action=c.action AND s.account=c.account AND s.recipient=c.recipient AND s.owner_decision IS NOT NULL AND s.prediction=s.owner_decision),
                        (SELECT COUNT(*) FROM policy_shadow_decisions s WHERE s.action=c.action AND s.account=c.account AND s.recipient=c.recipient AND s.owner_decision IS NOT NULL AND s.prediction='ask'),
                        (SELECT COUNT(*) FROM policy_shadow_decisions s WHERE s.action=c.action AND s.account=c.account AND s.recipient=c.recipient AND s.owner_decision IS NOT NULL AND s.prediction!='ask' AND s.prediction!=s.owner_decision)
                 FROM policy_approval_counts c
                 WHERE c.approvals >= 2
                   AND NOT EXISTS (
                       SELECT 1 FROM policy_standing_grants g
                       WHERE g.status='active' AND g.action=c.action AND g.account=c.account AND g.recipient=c.recipient
                   )
                 ORDER BY c.approvals DESC, c.last_approved_at DESC LIMIT 20",
            )
            .map_err(svc_err)?;
        let rows = stmt
            .query_map([], |r| {
                let (observed, matched, abstained, disagreed): (i64, i64, i64, i64) = (r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?);
                let mut row = json!({
                    "action": r.get::<_, String>(0)?,
                    "account": r.get::<_, String>(1)?,
                    "recipient": r.get::<_, String>(2)?,
                    "approvals": r.get::<_, i64>(3)?,
                    "last_approved_at": r.get::<_, i64>(4)?,
                });
                if observed > 0 {
                    row["shadow_decisions"] = json!({"observed": observed, "matched": matched, "abstained": abstained, "disagreed": disagreed});
                }
                Ok(row)
            })
            .map_err(svc_err)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(svc_err)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_standing_grant(
        &self,
        owner: &str,
        account: &str,
        action: &str,
        recipient: &str,
        permitted_facts: &[String],
        currency: Option<&str>,
        max_per_action_cents: Option<i64>,
        max_cumulative_cents: Option<i64>,
        terms_digest: Option<&str>,
        expires_at: Option<i64>,
        now: i64,
    ) -> ServiceResult<Value> {
        let id = format!("grt_{}", uuid::Uuid::new_v4().simple());
        let facts_json = serde_json::to_string(permitted_facts).map_err(svc_err)?;
        let db = self.db.lock().map_err(svc_err)?;
        db.execute(
            "INSERT INTO policy_standing_grants(
                id, owner, account, action, recipient, permitted_facts_json,
                currency, max_per_action_cents, max_cumulative_cents, spent_cents,
                terms_digest, expires_at, status, revision, created_at, updated_at
             ) VALUES (?,?,?,?,?,?,?,?,?,0,?,?,'active',1,?,?)",
            params![
                id, owner, account, action, recipient, facts_json,
                currency, max_per_action_cents, max_cumulative_cents,
                terms_digest, expires_at, now, now
            ],
        )
        .map_err(svc_err)?;
        Ok(json!({
            "id": id,
            "owner": owner,
            "account": account,
            "action": action,
            "recipient": recipient,
            "permitted_facts": permitted_facts,
            "currency": currency,
            "max_per_action_cents": max_per_action_cents,
            "max_cumulative_cents": max_cumulative_cents,
            "spent_cents": 0,
            "terms_digest": terms_digest,
            "expires_at": expires_at,
            "status": "active",
            "revision": 1,
        }))
    }

    pub(crate) fn list_standing_grants(&self) -> ServiceResult<Vec<Value>> {
        let db = self.db.lock().map_err(svc_err)?;
        let mut stmt = db
            .prepare(
                "SELECT id,owner,account,action,recipient,permitted_facts_json,currency,max_per_action_cents,max_cumulative_cents,spent_cents,terms_digest,expires_at,status,revision,created_at,updated_at
                 FROM policy_standing_grants ORDER BY updated_at DESC LIMIT 100",
            )
            .map_err(svc_err)?;
        let rows = stmt
            .query_map([], |r| {
                let facts: Value = serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or(json!([]));
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "owner": r.get::<_, String>(1)?,
                    "account": r.get::<_, String>(2)?,
                    "action": r.get::<_, String>(3)?,
                    "recipient": r.get::<_, String>(4)?,
                    "permitted_facts": facts,
                    "currency": r.get::<_, Option<String>>(6)?,
                    "max_per_action_cents": r.get::<_, Option<i64>>(7)?,
                    "max_cumulative_cents": r.get::<_, Option<i64>>(8)?,
                    "spent_cents": r.get::<_, i64>(9)?,
                    "terms_digest": r.get::<_, Option<String>>(10)?,
                    "expires_at": r.get::<_, Option<i64>>(11)?,
                    "status": r.get::<_, String>(12)?,
                    "revision": r.get::<_, i64>(13)?,
                    "created_at": r.get::<_, i64>(14)?,
                    "updated_at": r.get::<_, i64>(15)?,
                }))
            })
            .map_err(svc_err)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(svc_err)
    }

    pub(crate) fn is_standing_grant_active(&self, id: &str, now: i64) -> ServiceResult<bool> {
        let db = self.db.lock().map_err(svc_err)?;
        let active: bool = db
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM policy_standing_grants
                    WHERE id=? AND status='active' AND (expires_at IS NULL OR expires_at > ?)
                 )",
                params![id, now],
                |r| r.get(0),
            )
            .map_err(svc_err)?;
        Ok(active)
    }

    pub(crate) fn revoke_standing_grant(&self, id: &str, now: i64) -> ServiceResult<bool> {
        let db = self.db.lock().map_err(svc_err)?;
        let changed = db
            .execute(
                "UPDATE policy_standing_grants SET status='revoked', revision=revision+1, updated_at=? WHERE id=? AND status='active'",
                params![now, id],
            )
            .map_err(svc_err)?;
        Ok(changed == 1)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StandingGrantMatch {
    pub grant_id: String,
    pub reservation_id: Option<String>,
    pub permitted_facts: Vec<String>,
    pub replayed: bool,
}

fn normalize_for_disclosure(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Extracts private facts from the owner's stored profile automatically so omitting `private_facts`
/// from an execution context NEVER disables disclosure protection.
pub(crate) fn owner_profile_private_facts(conn: &Connection) -> Vec<String> {
    let mut facts = Vec::new();
    let Ok(Some(profile)) = crate::ui_store::get(conn, "setting", "owner-profile") else {
        return facts;
    };
    if let Some(notes) = profile["notes"].as_str() {
        for line in notes.lines() {
            let trimmed = line.trim();
            if trimmed.len() >= 6 {
                facts.push(trimmed.to_owned());
            }
        }
    }
    if let Some(arr) = profile["private_facts"].as_array() {
        for item in arr.iter().filter_map(Value::as_str) {
            let trimmed = item.trim();
            if trimmed.len() >= 4 {
                facts.push(trimmed.to_owned());
            }
        }
    }
    facts
}

/// Composes and validates an external disclosure payload strictly from authoritative permitted facts
/// and approved derived values, checking normalized text against private facts and rejecting
/// uninspected attachments when strict disclosure scoping is active.
pub(crate) fn compose_scoped_disclosure(
    permitted_facts: &[String],
    derived_values: &[String],
    private_facts: &[String],
    draft_text: &str,
    attachment_texts: &[String],
) -> Result<Value, String> {
    let norm_draft = normalize_for_disclosure(draft_text);
    let norm_attachments: Vec<String> = attachment_texts
        .iter()
        .map(|s| normalize_for_disclosure(s))
        .collect();
    let norm_permitted: Vec<String> = permitted_facts
        .iter()
        .map(|p| normalize_for_disclosure(p))
        .collect();
    for secret_fact in private_facts {
        let needle = normalize_for_disclosure(secret_fact);
        if needle.len() < 4 {
            continue;
        }
        // Only allow if explicitly included in the authoritative permitted_facts list.
        if norm_permitted.iter().any(|p| p == &needle) {
            continue;
        }
        if norm_draft.contains(&needle)
            || norm_attachments.iter().any(|a| a.contains(&needle))
        {
            return Err("Blocked outgoing disclosure: private context detail cannot be shared with this recipient".into());
        }
        // Also check distinctive multi-character private keywords (e.g. medical/sensitive markers
        // inside a private fact sentence) that aren't in permitted_facts or derived_values.
        let derived_norm: Vec<String> = derived_values
            .iter()
            .map(|d| normalize_for_disclosure(d))
            .collect();
        for token in needle.split_whitespace().filter(|t| t.len() >= 7) {
            let in_allowed = norm_permitted.iter().any(|p| p.contains(token))
                || derived_norm.iter().any(|d| d.contains(token));
            if !in_allowed
                && (norm_draft.contains(token) || norm_attachments.iter().any(|a| a.contains(token)))
            {
                return Err(format!(
                    "Blocked outgoing disclosure: private detail `{token}` cannot be shared with this recipient"
                ));
            }
        }
    }
    // Allowlist enforcement when permitted_facts or derived_values are declared:
    // Any unapproved substantive entity (digits/times/money, emails, or mid-sentence capitalized
    // proper nouns not present in permitted_facts/derived_values) is rejected so arbitrary
    // unlisted facts cannot slip through a scoped disclosure boundary!
    if !permitted_facts.is_empty() || !derived_values.is_empty() {
        let allowed_corpus = normalize_for_disclosure(
            &permitted_facts
                .iter()
                .chain(derived_values.iter())
                .cloned()
                .collect::<Vec<_>>()
                .join(" "),
        );
        let allowed_tokens: std::collections::HashSet<&str> =
            allowed_corpus.split_whitespace().collect();
        let all_texts = std::iter::once(draft_text).chain(attachment_texts.iter().map(String::as_str));
        for text in all_texts {
            let mut at_sentence_start = true;
            for raw_word in text.split_whitespace() {
                let cleaned = raw_word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '@' && c != '$');
                let lower_w = cleaned.to_ascii_lowercase();
                if cleaned.is_empty() {
                    continue;
                }
                let has_digit = cleaned.chars().any(|c| c.is_ascii_digit());
                let is_email = cleaned.contains('@');
                let is_proper_noun = !at_sentence_start
                    && cleaned.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    && cleaned.len() >= 3
                    && !matches!(lower_w.as_str(), "i" | "i'm" | "i'll" | "i've" | "monday" | "tuesday" | "wednesday" | "thursday" | "friday" | "saturday" | "sunday");
                if has_digit || is_email || is_proper_noun {
                    let norm_w = normalize_for_disclosure(cleaned);
                    let in_allowed = !norm_w.is_empty()
                        && (allowed_corpus.contains(&norm_w)
                            || norm_w.split_whitespace().all(|part| allowed_tokens.contains(part)));
                    if !in_allowed {
                        return Err(format!(
                            "Blocked outgoing disclosure: unapproved detail `{cleaned}` is not in permitted facts or derived values"
                        ));
                    }
                }
                at_sentence_start = raw_word.ends_with('.') || raw_word.ends_with('!') || raw_word.ends_with('?') || raw_word.ends_with('\n');
            }
        }
    }
    Ok(json!({
        "ok": true,
        "permitted_facts": permitted_facts,
        "derived_values": derived_values,
        "body": draft_text,
    }))
}

/// Real effect-boundary authorization helper for Gmail (`gmail_prepare_send` / scheduled Gmail).
/// Checks owner-bound standing grant + authoritative disclosure scoping (using owner profile
/// private facts + grant's `permitted_facts`) + idempotent reservation keyed by `effect_key`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn authorize_gmail_standing_grant(
    conn: &Connection,
    account_id: &str,
    from_addr: &str,
    recipient: &str,
    subject: &str,
    body: &str,
    effect_key: &str,
) -> Result<Option<StandingGrantMatch>, String> {
    let journal = owned(conn).map_err(|e| e.to_string())?;
    let now = crate::ui_schedules::timestamp();
    let combined = format!("{subject}\n{body}");
    let mut private_facts = owner_profile_private_facts(conn);
    private_facts.sort();
    private_facts.dedup();
    // Try matching standing grants for `gmail_send` or `gmail_prepare_send` against account_id or sender address.
    for action in ["gmail_send", "gmail_prepare_send", "send_email"] {
        for acct in [account_id, from_addr] {
            if acct.trim().is_empty() {
                continue;
            }
            if let Ok(Some(matched)) = journal.match_and_reserve_standing_grant(
                "owner",
                action,
                acct,
                recipient,
                None,
                None,
                None,
                effect_key,
                now,
            ) {
                // Validate disclosure against authoritative grant `permitted_facts` + owner private facts!
                if let Err(reason) = compose_scoped_disclosure(
                    &matched.permitted_facts,
                    &[],
                    &private_facts,
                    &combined,
                    &[],
                ) {
                    if let Some(ref res_id) = matched.reservation_id {
                        let _ = journal.settle_spending_reservation(res_id, "released", None, now);
                    }
                    return Err(reason);
                }
                return Ok(Some(matched));
            }
        }
    }
    Ok(None)
}

static JOURNALS: OnceLock<Mutex<HashMap<PathBuf, Arc<PermissionJournal>>>> = OnceLock::new();

pub(crate) fn owned(db: &Connection) -> io::Result<Arc<PermissionJournal>> {
    let identity: String = db
        .query_row("SELECT source FROM ui_policy_identity WHERE id=1", [], |r| r.get(0))
        .map_err(io::Error::other)?;
    let path = if let Some(path) = db.path().filter(|p| !p.is_empty()) {
        Path::new(path).parent().unwrap_or(Path::new(".")).join("components/policy.sqlite")
    } else {
        std::env::temp_dir().join(format!("kageha-policy-{}-{identity}/policy.sqlite", std::process::id()))
    };
    let mut journals = JOURNALS.get_or_init(Default::default).lock()
        .map_err(|_| io::Error::other("Policy cache unavailable"))?;
    if let Some(journal) = journals.get(&path) {
        return Ok(journal.clone());
    }
    let journal = Arc::new(PermissionJournal::open(&path).map_err(io::Error::other)?);
    journals.insert(path, journal.clone());
    Ok(journal)
}

pub(crate) fn is_checkout(action: &str, context: &Value) -> bool {
    matches!(action, "payment" | "checkout" | "browser_checkout")
        || context.get("personal_checkout_review").is_some()
        || context["checkout_page"] == true
        || matches!(context["class"].as_str(), Some("payment" | "checkout"))
}

fn class(action: &str, context: &Value) -> ActionClass {
    match action {
        "browser" if context["input"].get("upload").is_some_and(Value::is_object) => ActionClass::Upload,
        "browser" if context["input"].get("fill").is_some_and(Value::is_object) => ActionClass::RoutineFill,
        "remote_upload" => ActionClass::Upload,
        "approve_plan" => ActionClass::Plan,
        "payment" | "checkout" | "browser_checkout" => ActionClass::Restricted,
        _ => ActionClass::Mutation,
    }
}

fn approval(chat: &str, turn: &str, action: &str, detail: &str, context: &Value) -> ApprovalRequest {
    ApprovalRequest {
        authority: Authority {
            session: chat.into(),
            turn: turn.into(),
            binding: context["selection"]["binding_id"].as_str().or_else(|| context["binding_id"].as_str()).unwrap_or("workspace").into(),
            generation: context["selection"]["generation"].as_u64().or_else(|| context["authority_generation"].as_u64()).unwrap_or(1),
            resource: context["url"].as_str().or_else(|| context["host"].as_str()).or_else(|| context["resource"].as_str()).unwrap_or(action).into(),
            input_digest: kageha_core::policy::input_digest(context),
        },
        action: action.into(),
        class: if is_checkout(action, context) {
            ActionClass::Restricted
        } else {
            class(action, context)
        },
        detail: detail.into(),
    }
}

pub(crate) fn past_file_copy_context(files: &Value, call_id: &Value) -> Value {
    json!({"files":files,"class":"external_write","call_id":call_id})
}

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_approvals(id TEXT PRIMARY KEY,chat_id TEXT NOT NULL,turn_id TEXT NOT NULL,action TEXT NOT NULL,detail TEXT NOT NULL,context TEXT NOT NULL,decision TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS ui_permissions(id INTEGER PRIMARY KEY CHECK(id=1),scope TEXT NOT NULL);
         INSERT OR IGNORE INTO ui_permissions VALUES (1,'full');
         CREATE TABLE IF NOT EXISTS ui_policy_identity(id INTEGER PRIMARY KEY CHECK(id=1),source TEXT NOT NULL);",
    )?;
    db.execute("INSERT OR IGNORE INTO ui_policy_identity VALUES (1,?)", [uuid::Uuid::new_v4().to_string()])?;
    let _ = owned(db).map_err(sql)?;
    Ok(())
}

pub(crate) fn main_default(db: &Connection, chat: &str, agent: &str) -> rusqlite::Result<()> {
    if agent != "main" || crate::ui_store::get(db, "main-access-initialized", chat)?.is_some() {
        return Ok(());
    }
    let journal = owned(db).map_err(sql)?;
    if journal.session_erased(chat).map_err(sql)? || journal.owner(chat).map_err(sql)? != chat {
        return Ok(());
    }
    journal.set_profile(chat, PermissionProfile::Full).map_err(sql)?;
    crate::ui_store::put(db, "main-access-initialized", chat, json!({"version":1}))?;
    Ok(())
}

fn risk(request: &ApprovalRequest) -> &str {
    if request.class == ActionClass::Restricted { return "specialist"; }
    match request.action.as_str() {
        "approve_plan" => "plan",
        "host_import_files" | "attach_past_file" | "attach_past_files" => "host_files",
        a if a.starts_with("computer_") => "computer",
        _ => "browser",
    }
}

fn standing_key(request: &ApprovalRequest) -> String {
    let a = &request.authority;
    kageha_core::policy::input_digest(&json!([request.action, request.detail, a.binding, a.generation, a.resource, a.input_digest]))
}

pub(crate) fn pending(db: &Connection, chat: &str) -> rusqlite::Result<Option<Value>> {
    let journal = owned(db).map_err(sql)?;
    let rows = journal.pending_family(chat).map_err(sql)?;
    if rows.is_empty() {
        return crate::ui_questions::pending(db, chat);
    }
    let profile_scoped = journal.profile(chat).map_err(sql)?.is_some();
    let delegated = journal.owner(chat).map_err(sql)? != chat;
    Ok(rows.last().map(|r| json!({
        "approval_id": r.id, "action": r.request.action, "standing_key": standing_key(&r.request),
        "detail": r.request.detail, "turn_id": r.request.authority.turn, "risk_class": risk(&r.request),
        "session_id": chat, "profile_scoped": profile_scoped || r.request.authority.session != chat || delegated
    })))
}

pub(crate) fn pending_for_turn(db: &Connection, chat: &str, turn: &str) -> rusqlite::Result<Option<Value>> {
    let journal = owned(db).map_err(sql)?;
    let profile_scoped = journal.profile(chat).map_err(sql)?.is_some();
    let delegated = journal.owner(chat).map_err(sql)? != chat;
    Ok(journal.pending_family(chat).map_err(sql)?.into_iter().rev().find(|r| r.request.authority.turn == turn).map(|r| json!({
        "approval_id": r.id, "action": r.request.action, "standing_key": standing_key(&r.request),
        "detail": r.request.detail, "turn_id": r.request.authority.turn, "risk_class": risk(&r.request),
        "session_id": chat, "profile_scoped": profile_scoped || r.request.authority.session != chat || delegated
    })))
}

pub(crate) fn require_specialist(db: &Database, chat: &str, turn: &str, action: &str, context: &Value, cancel: &AtomicBool) -> io::Result<bool> {
    let control = Control { cancelled: cancel, deadline: None };
    control.check()?;
    let journal = owned(&*db.lock().map_err(|_| io::Error::other("Database unavailable"))?)?;
    journal.check_action(action)?;
    if effective_profile_with_journal(&journal, chat)? == PermissionProfile::Full
        && !is_checkout(action, context)
        && !journal.requires_manual(action)
    {
        return Ok(true);
    }
    drop(journal);
    require_operator(db, chat, turn, action, &format!("Specialist policy requires approval for {action}"), context, cancel)
}

pub(crate) fn require_operator(db: &Database, chat: &str, turn: &str, action: &str, detail: &str, context: &Value, cancel: &AtomicBool) -> io::Result<bool> {
    let journal = owned(&*db.lock().map_err(|_| io::Error::other("Database unavailable"))?)?;
    let mut request = approval(chat, turn, action, detail, context);
    request.class = ActionClass::Restricted;
    let record = journal.create(&uuid::Uuid::new_v4().to_string(), &request, false).map_err(io::Error::other)?;
    webui::emit(db, chat, turn, "event", json!({"kind":"approval_required","payload":{"approval_id":record.id,"action":request.action,"detail":request.detail,"risk_class":risk(&request)}}))?;
    let allowed = kageha_core::contracts::request_budget::waiting(|| {
        kageha_runtime::lifecycle::while_waiting(|| journal.wait(&record.id, &request.authority, &Control { cancelled: cancel, deadline: None }))
    })?;
    let reason = if allowed { "approved" } else { "denied" };
    webui::emit(db, chat, turn, "event", json!({"kind":"approval_resolved","payload":{"approval_id":record.id,"approved":allowed,"reason":reason}}))?;
    Ok(allowed)
}

pub(crate) fn require(db: &Database, chat: &str, turn: &str, action: &str, detail: &str, context: &Value, cancel: &AtomicBool) -> io::Result<bool> {
    let approval = require_recorded(db, chat, turn, action, detail, context, cancel)?;
    if action.starts_with("browser_") && !approval.allowed && approval.state == Some(ApprovalState::Denied) {
        return Err(browser_approval_declined(approval.id.as_deref()));
    }
    Ok(approval.allowed)
}

fn browser_approval_declined(id: Option<&str>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, json!({"error_code":"approval_denied","retryable":false,"execution_phase":"not_dispatched","approval_id":id,"summary":"The user declined this browser action. Leave the affected page as it is and continue any independent work."}).to_string())
}

pub(crate) struct Approval {
    pub allowed: bool,
    pub id: Option<String>,
    pub state: Option<ApprovalState>,
    pub review_denial: Option<String>,
}

pub(crate) fn require_recorded(db: &Database, chat: &str, turn: &str, action: &str, detail: &str, context: &Value, cancel: &AtomicBool) -> io::Result<Approval> {
    require_recorded_control(db, chat, turn, action, detail, context, &Control { cancelled: cancel, deadline: None })
}

pub(crate) fn require_control(db: &Database, chat: &str, turn: &str, action: &str, detail: &str, context: &Value, control: &Control<'_>) -> io::Result<bool> {
    Ok(require_recorded_control(db, chat, turn, action, detail, context, control)?.allowed)
}

fn require_recorded_control(db: &Database, chat: &str, turn: &str, action: &str, detail: &str, context: &Value, control: &Control<'_>) -> io::Result<Approval> {
    control.check()?;
    let journal = owned(&*db.lock().map_err(|_| io::Error::other("Database unavailable"))?)?;
    let request = approval(chat, turn, action, detail, context);
    journal.check_request(&request)?;
    if action.starts_with("browser_") {
        if let Some(id) = journal.declined(&request).map_err(io::Error::other)? {
            return Err(browser_approval_declined(Some(&id)));
        }
    }
    let checkout = is_checkout(action, context);
    let profile = effective_profile_with_journal(&journal, chat)?;
    let needs_prompt = checkout
        || journal.requires_manual(action)
        || match profile {
            PermissionProfile::Ask => true,
            PermissionProfile::AutoReview => !matches!(request.class, ActionClass::ReadOnly | ActionClass::RoutineFill),
            PermissionProfile::Full => false,
        };

    let is_structured_external = matches!(
        action,
        "gmail_prepare_send" | "gmail_send" | "send_email" | "email_send" | "send_message" | "message_send" | "channel_reply"
    );

    // Always gather authoritative owner-profile private facts + any explicit private facts so
    // omitting `private_facts` never silently disables disclosure protection, even in Full mode.
    let mut all_private_facts: Vec<String> = {
        let conn = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
        owner_profile_private_facts(&conn)
    };
    if let Some(private_arr) = context["private_facts"].as_array() {
        for s in private_arr.iter().filter_map(Value::as_str) {
            all_private_facts.push(s.to_owned());
        }
    }
    let derived: Vec<String> = context["derived_values"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let draft = context["body"].as_str().unwrap_or(detail);
    let att: Vec<String> = context["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let attachments_verified = context["attachments_verified"].as_bool().unwrap_or(false);

    if is_structured_external && !needs_prompt && !all_private_facts.is_empty() {
        if let Err(reason) = compose_scoped_disclosure(&[], &derived, &all_private_facts, draft, &att) {
            return Ok(Approval {
                allowed: false,
                id: None,
                state: Some(ApprovalState::Denied),
                review_denial: Some(reason),
            });
        }
    }

    if !needs_prompt {
        return Ok(Approval { allowed: true, id: None, state: Some(ApprovalState::Consumed), review_denial: None });
    }
    // Recheck active standing grants at execution time (never for checkout/payment or mandatory
    // manual review, and ONLY for structured scoped external actions with explicit recipient & account).
    if !checkout && !journal.requires_manual(action) && is_structured_external {
        if let (Some(recipient), Some(account)) = (
            context["recipient"].as_str().map(str::trim).filter(|s| !s.is_empty()),
            context["account"].as_str().map(str::trim).filter(|s| !s.is_empty()),
        ) {
            // Require manual review if uninspected attachments are present on an automated external send.
            if !att.is_empty() && !attachments_verified {
                // Fall through to explicit owner approval instead of auto-sending uninspected attachments.
            } else {
                let amount_cents = context.get("amount_cents").and_then(Value::as_i64);
                let currency = context["currency"].as_str();
                let terms_digest = context["terms_digest"].as_str();
                let effect_key = context["effect_key"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{turn}:{}", request.authority.input_digest));
                let now = crate::ui_schedules::timestamp();
                if let Ok(Some(matched)) = journal.match_and_reserve_standing_grant(
                    "owner",
                    action,
                    account,
                    recipient,
                    amount_cents,
                    currency,
                    terms_digest,
                    &effect_key,
                    now,
                ) {
                    // Enforce disclosure strictly using the MATCHED GRANT's authoritative `permitted_facts`.
                    if let Err(reason) = compose_scoped_disclosure(
                        &matched.permitted_facts,
                        &derived,
                        &all_private_facts,
                        draft,
                        &att,
                    ) {
                        if let Some(ref res_id) = matched.reservation_id {
                            let _ = journal.settle_spending_reservation(res_id, "released", None, now);
                        }
                        return Ok(Approval {
                            allowed: false,
                            id: None,
                            state: Some(ApprovalState::Denied),
                            review_denial: Some(reason),
                        });
                    }
                    // If this exact effect_key was already reserved/consumed on a prior attempt,
                    // NEVER blindly re-approve a duplicate external effect!
                    if matched.replayed {
                        return Ok(Approval {
                            allowed: false,
                            id: Some(matched.grant_id),
                            state: Some(ApprovalState::Consumed),
                            review_denial: Some(
                                "Duplicate external effect blocked: standing-grant reservation was already consumed for this effect_key".into(),
                            ),
                        });
                    }
                    let _ = webui::emit(
                        db,
                        chat,
                        turn,
                        "event",
                        json!({
                            "kind": "standing_grant_applied",
                            "payload": {
                                "grant_id": matched.grant_id,
                                "reservation_id": matched.reservation_id,
                                "replayed": matched.replayed,
                                "action": action,
                                "recipient": recipient
                            }
                        }),
                    );
                    return Ok(Approval {
                        allowed: true,
                        id: Some(matched.grant_id),
                        state: Some(ApprovalState::Consumed),
                        review_denial: None,
                    });
                }
            }
        }
    }
    let record = journal.create(&uuid::Uuid::new_v4().to_string(), &request, false).map_err(io::Error::other)?;
    webui::emit(db, chat, turn, "event", json!({"kind":"approval_required","payload":{"approval_id":record.id,"action":request.action,"detail":request.detail,"risk_class":risk(&request)}}))?;
    let allowed = kageha_core::contracts::request_budget::waiting(|| {
        kageha_runtime::lifecycle::while_waiting(|| journal.wait(&record.id, &request.authority, control))
    })?;
    let state = journal.get(&record.id).map_err(io::Error::other)?.map(|r| r.state);
    let reason = if allowed { "approved" } else { "denied" };
    webui::emit(db, chat, turn, "event", json!({"kind":"approval_resolved","payload":{"approval_id":record.id,"approved":allowed,"reason":reason}}))?;
    Ok(Approval { allowed, id: Some(record.id), state, review_denial: None })
}

pub(crate) fn decide(db: &Database, payload: &Value) -> crate::ui_store::ApiResult<Value> {
    use crate::ui_store::db_error;
    let scope = match payload["scope"].as_str().unwrap_or("once") {
        "once" => GrantScope::Once,
        "session" => GrantScope::Session,
        "full" => GrantScope::Full,
        _ => return Err((400, "Invalid approval scope".into())),
    };
    let approved = payload["approved"].as_bool().ok_or((400, "approved must be a boolean".into()))?;
    let id = payload["approval_id"].as_str().unwrap_or("");
    let connection = db.lock().map_err(db_error)?;
    let journal = owned(&connection).map_err(db_error)?;
    let record = journal.get(id).map_err(db_error)?.ok_or((404, "Approval not found".into()))?;
    // Enforce session authority binding when the caller supplies a session_id.
    if let Some(req_session) = payload["session_id"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let family_owner = journal.owner(&record.request.authority.session).map_err(db_error)?;
        if record.request.authority.session != req_session && family_owner != req_session {
            return Err((403, "Approval does not belong to the specified session".into()));
        }
    }
    let scheduled = crate::ui_schedules::is_scheduled(&connection, &record.request.authority.session).map_err(db_error)?;
    let scope = if scheduled
        || record.request.class == ActionClass::Restricted
        || matches!(record.request.action.as_str(), "attach_past_files" | "generate_video")
    {
        GrantScope::Once
    } else {
        scope
    };
    let decided = journal.decide(id, &ApprovalDecision {
        expected_revision: record.revision,
        authority: record.request.authority.clone(),
        approved,
        scope,
    }).map_err(|e| (409, e.message))?;
    let mut allowlisted = false;
    if approved {
        // Only record canonical approval counts when binding/resource represent real external scope
        // rather than generic workspace/action defaults.
        let acct = record.request.authority.binding.trim();
        let rcpt = record.request.authority.resource.trim();
        if !acct.is_empty() && acct != "workspace" && !rcpt.is_empty() && rcpt != record.request.action {
            let _ = journal.record_approval_count(
                &record.request.action,
                acct,
                rcpt,
                crate::ui_schedules::timestamp(),
            );
        }
    }
    if approved && scope == GrantScope::Full {
        if let Some(entry) = allow_entry(&record.request) {
            allowlisted = always_allow(&connection, &record.request.authority.session, entry).is_ok();
        }
    }
    crate::ui_global_events::publish("approval_changed", Some(&record.request.authority.session), json!({"approval_id": id, "approved": approved}));
    Ok(json!({"ok":true,"approval_id":id,"approved":approved,"allowlisted":allowlisted,"scope":match decided.scope{GrantScope::Once=>"once",GrantScope::Session=>"session",GrantScope::Full=>"full"}}))
}

pub(crate) const COMMAND_RESOURCE: &str = "command:";

fn allow_entry(request: &ApprovalRequest) -> Option<kageha_core::policy::classes::AllowEntry> {
    use kageha_core::policy::classes::{ActionClass, AllowEntry, Scope};
    let prefix = request.authority.resource.strip_prefix(COMMAND_RESOURCE)?;
    let scope = Scope::Command(prefix.to_owned());
    (request.action == "shell" && scope.storable()).then_some(AllowEntry { class: ActionClass::ExternalWrite, scope })
}

pub(crate) fn cancel_turn(db: &Connection, chat: &str, turn: &str) -> io::Result<()> {
    owned(db)?.cancel_turn(chat, turn).map_err(io::Error::other)
}

pub(crate) fn handle(mut request: Request, db: &Database) -> io::Result<()> {
    if request.method() != &Method::Post {
        server::response(request, 405, json!({"error":"POST required"}));
        return Ok(());
    }
    let result = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into())).and_then(|p| decide(db, &p));
    match result {
        Ok(v) => server::response(request, 200, v),
        Err((code, e)) => server::response(request, code, json!({"error":e})),
    }
    Ok(())
}

pub(crate) fn override_request(request: Request, db: &Database) -> io::Result<()> {
    if request.method() != &Method::Post {
        server::response(request, 405, json!({"error":"POST required"}));
        return Ok(());
    }
    server::response(request, 200, json!({"retry_requested":true,"input_dispatched":false}));
    let _ = db;
    Ok(())
}

/// Authenticated owner HTTP API for standing grants, suggestions, revocation, and disclosure scoping.
/// Only authenticated owners can activate or revoke standing rules; untrusted callers are rejected by server auth.
pub(crate) fn handle_grants(mut request: Request, db: &Database, path: &str) -> io::Result<()> {
    let now = crate::ui_schedules::timestamp();
    let result: crate::ui_store::ApiResult<Value> = (|| {
        let conn = db.lock().map_err(crate::ui_store::db_error)?;
        let journal = owned(&conn).map_err(crate::ui_store::db_error)?;
        fn req_str<'a>(body: &'a Value, k: &str) -> crate::ui_store::ApiResult<&'a str> {
            body[k].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| (400, format!("{k} is required")))
        }
        fn str_list(body: &Value, k: &str, trim: bool) -> Vec<String> {
            body[k].as_array().into_iter().flatten()
                .filter_map(|v| v.as_str().map(|s| if trim { s.trim().to_owned() } else { s.to_owned() }))
                .filter(|s| !trim || !s.is_empty())
                .collect()
        }
        match (request.method(), path) {
            (Method::Get, "/api/grants") => {
                let grants = journal.list_standing_grants().map_err(|e| (500, e.message))?;
                Ok(json!({"ok": true, "grants": grants}))
            }
            (Method::Get, "/api/grants/suggestions") => {
                let suggestions = journal.grant_suggestions().map_err(|e| (500, e.message))?;
                Ok(json!({"ok": true, "suggestions": suggestions}))
            }
            (Method::Post, "/api/grants/shadow-decisions") => {
                let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
                let (aid, action, account, recipient, pred) = (
                    req_str(&body, "approval_id")?, req_str(&body, "action")?, req_str(&body, "account")?,
                    req_str(&body, "recipient")?, req_str(&body, "prediction")?,
                );
                if !matches!(pred, "approve" | "deny" | "ask") {
                    return Err((400, "prediction must be approve, deny, or ask".into()));
                }
                let owner_dec = body["owner_decision"].as_str().map(str::trim).filter(|s| matches!(*s, "approve" | "deny"));
                journal.record_shadow_decision(aid, action, account, recipient, pred, owner_dec, now).map_err(|e| (500, e.message))?;
                Ok(json!({"ok": true, "approval_id": aid}))
            }
            (Method::Post, "/api/grants") => {
                let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
                let (action, account, recipient) = (req_str(&body, "action")?, req_str(&body, "account")?, req_str(&body, "recipient")?);
                let permitted_facts = str_list(&body, "permitted_facts", true);
                let currency = body["currency"].as_str().map(str::trim).filter(|s| !s.is_empty());
                let parse_positive_opt = |field: &str| -> crate::ui_store::ApiResult<Option<i64>> {
                    match body.get(field) {
                        None | Some(Value::Null) => Ok(None),
                        Some(v) => match v.as_i64() {
                            Some(n) if n > 0 => Ok(Some(n)),
                            _ => Err((400, format!("{field} must be a positive integer when provided"))),
                        },
                    }
                };
                let (max_per_action_cents, max_cumulative_cents, expires_at) = (
                    parse_positive_opt("max_per_action_cents")?,
                    parse_positive_opt("max_cumulative_cents")?,
                    parse_positive_opt("expires_at")?,
                );
                if (max_per_action_cents.is_some() || max_cumulative_cents.is_some()) && currency.is_none() {
                    return Err((400, "currency is required when setting spending limits".into()));
                }
                let item_terms = (action=="itemized_checkout").then(||crate::checkout::validate_rule(&body,now))
                    .transpose().map_err(|e|(400,e.to_string()))?;
                let terms_digest = item_terms.as_deref().or_else(||body["terms_digest"].as_str().map(str::trim).filter(|s| !s.is_empty()));
                let grant = journal
                    .create_standing_grant("owner", account, action, recipient, &permitted_facts, currency, max_per_action_cents, max_cumulative_cents, terms_digest, expires_at, now)
                    .map_err(|e| (500, e.message))?;
                Ok(json!({"ok": true, "grant": grant}))
            }
            (Method::Post, "/api/grants/check-disclosure") => {
                let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
                let (permitted, derived, attachments) = (str_list(&body, "permitted_facts", false), str_list(&body, "derived_values", false), str_list(&body, "attachments", false));
                let mut private = str_list(&body, "private_facts", false);
                private.extend(owner_profile_private_facts(&conn));
                compose_scoped_disclosure(&permitted, &derived, &private, body["body"].as_str().unwrap_or(""), &attachments)
                    .map_err(|e| (403, e))
            }
            (Method::Post, p) if p.starts_with("/api/grants/reservations/") && p.ends_with("/settle") => {
                let res_id = p["/api/grants/reservations/".len()..p.len() - "/settle".len()].trim();
                let body = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
                let status = body["status"].as_str().unwrap_or("");
                let receipt = body["receipt"].as_str();
                let ok = journal
                    .settle_spending_reservation(res_id, status, receipt, now)
                    .map_err(|e| (400, e.message))?;
                if !ok {
                    return Err((404, "Reservation not found or already finalized".into()));
                }
                Ok(json!({"ok": true, "reservation_id": res_id, "status": status}))
            }
            (Method::Post, p) if p.starts_with("/api/grants/") && p.ends_with("/revoke") => {
                let id = p["/api/grants/".len()..p.len() - "/revoke".len()].trim();
                if id.is_empty() {
                    return Err((400, "Grant ID is required".into()));
                }
                let revoked = journal.revoke_standing_grant(id, now).map_err(|e| (500, e.message))?;
                if !revoked {
                    return Err((404, "Active standing grant not found".into()));
                }
                Ok(json!({"ok": true, "revoked": true, "id": id}))
            }
            _ => Err((405, "Method not allowed".into())),
        }
    })();
    match result {
        Ok(v) => server::response(request, 200, v),
        Err((code, e)) => server::response(request, code, json!({"error": e})),
    }
    Ok(())
}

pub(crate) fn permissions(mut request: Request, db: &Database) -> io::Result<()> {
    let journal = owned(&*db.lock().map_err(|_| io::Error::other("Database unavailable"))?)?;
    let mut session = request.url().split('?').nth(1).unwrap_or("").split('&')
        .find_map(|p| p.strip_prefix("session_id="))
        .filter(|s| crate::server::identifier(s))
        .map(str::to_owned);
    let mut is_mutation = false;
    if request.method() == &Method::Post {
        is_mutation = true;
        let payload = webui::body(&mut request)?;
        if payload.get("profile").is_some() {
            let Ok(profile) = serde_json::from_value::<PermissionProfile>(payload["profile"].clone()) else {
                server::response(request, 400, json!({"error":"Unknown permission profile"})); return Ok(());
            };
            session = payload["session_id"].as_str().filter(|s| crate::server::identifier(s)).map(str::to_owned);
            let Some(ref chat) = session else {
                server::response(request, 400, json!({"error":"Select a chat before changing permissions"})); return Ok(());
            };
            journal.set_profile(chat, profile).map_err(io::Error::other)?;
        } else {
            let mode = match payload["mode"].as_str() {
                Some("ask") => PermissionMode::Ask,
                Some("auto" | "session") => PermissionMode::Routine,
                Some("full") => PermissionMode::Full,
                _ => { server::response(request, 400, json!({"error":"Unknown permission mode"})); return Ok(()); }
            };
            if let Err(e) = journal.set_mode(mode) { server::response(request, 403, json!({"error":e.message})); return Ok(()); }
        }
    } else if request.method() != &Method::Get {
        server::response(request, 405, json!({"error":"GET or POST required"})); return Ok(());
    }
    if is_mutation { crate::ui_global_events::publish("config_changed", session.as_deref(), json!({"scope":"permissions"})); }
    server::response(request, 200, permissions_snapshot_with_journal(&journal, session.as_deref())?);
    Ok(())
}

pub(crate) fn permissions_snapshot(db: &Database, session: Option<&str>) -> io::Result<Value> {
    permissions_snapshot_with_journal(&owned(&*db.lock().map_err(|_| io::Error::other("Database unavailable"))?)?, session)
}

fn default_profile(mode: PermissionMode) -> PermissionProfile {
    match mode { PermissionMode::Ask => PermissionProfile::Ask, PermissionMode::Routine => PermissionProfile::AutoReview, PermissionMode::Full => PermissionProfile::Full }
}

fn permissions_snapshot_with_journal(journal: &Arc<PermissionJournal>, session: Option<&str>) -> io::Result<Value> {
    let mode = journal.mode().map_err(io::Error::other)?;
    let scope = match mode { PermissionMode::Ask => "ask", PermissionMode::Routine => "session", PermissionMode::Full => "full" };
    let explicit_profile = session.map(|c| journal.profile(c)).transpose().map_err(io::Error::other)?.flatten();
    let profile = explicit_profile.unwrap_or_else(|| default_profile(mode));
    let owner_session = session.map(|s| journal.owner(s)).transpose().map_err(io::Error::other)?;
    let os_sandbox = kageha_core::sandbox::available() && (journal.requirements.require_process_sandbox || profile != PermissionProfile::Full);
    Ok(json!({
        "denials": [], "ok": true, "mode": if scope == "ask" { "ask" } else { "auto" },
        "scope": scope, "auto_approve": scope != "ask", "profile": profile,
        "legacy_routine": explicit_profile.is_none() && scope != "ask",
        "session_id": session, "reviewer_available": true, "chat_scoped_profiles": true,
        "owner_session": owner_session, "requirements": journal.requirements,
        "sandbox": if os_sandbox { "os-sandbox" } else { "unconfined-host" }, "os_sandbox": os_sandbox
    }))
}

fn delegated(db: &Connection, chat: &str) -> io::Result<bool> {
    Ok(owned(db)?.owner(chat).map_err(io::Error::other)? != chat)
}

fn effective_profile_with_journal(journal: &PermissionJournal, chat: &str) -> io::Result<PermissionProfile> {
    if let Some(forced) = journal.requirements.forced_profile { return Ok(forced); }
    let owner = journal.owner(chat).map_err(io::Error::other)?;
    if let Some(p) = journal.profile(chat).map_err(io::Error::other)?.or(journal.profile(&owner).map_err(io::Error::other)?) { return Ok(p); }
    Ok(default_profile(journal.mode().map_err(io::Error::other)?))
}

pub(crate) fn effective_profile(db: &Connection, chat: &str) -> io::Result<PermissionProfile> {
    let journal = owned(db)?;
    effective_profile_with_journal(&journal, chat)
}

pub(crate) fn policy_allows_unconfined(db: &Connection) -> io::Result<bool> {
    Ok(!kageha_core::sandbox::required()? && !owned(db).map_err(io::Error::other)?.requirements.require_process_sandbox)
}

pub(crate) fn allows_unconfined_shell(db: &Connection, chat: &str) -> io::Result<bool> {
    if !policy_allows_unconfined(db)? { return Ok(false); }
    let journal = owned(db).map_err(io::Error::other)?;
    if !journal.requirements.allowed_profiles.contains(&PermissionProfile::Full) { return Ok(false); }
    Ok(effective_profile_with_journal(&journal, chat)? == PermissionProfile::Full)
}

pub(crate) fn action_class(
    db: &Connection, chat: &str, tool: &str, args: &Value,
    context: &kageha_core::policy::classes::ClassifyContext, allowlist: Option<&Path>,
) -> io::Result<(kageha_core::policy::classes::ActionClass, kageha_core::policy::classes::Scope, kageha_core::policy::classes::Decision)> {
    use kageha_core::policy::classes;
    let worker = delegated(db, chat)?;
    let (class, scope) = classes::classify(tool, args, context);
    let allowlist = allowlist.map(Path::to_path_buf).or_else(classes::default_allowlist_path)
        .and_then(|path| classes::Allowlist::load(&path).ok()).unwrap_or_default();
    let decision = classes::decide(class, &scope, &allowlist, worker);
    Ok((class, scope, decision))
}

pub(crate) fn always_allow(db: &Connection, chat: &str, entry: kageha_core::policy::classes::AllowEntry) -> io::Result<bool> {
    let path = kageha_core::policy::classes::default_allowlist_path()
        .ok_or_else(|| io::Error::other("Kageha home is not configured"))?;
    kageha_core::policy::classes::add_allow(&path, entry, delegated(db, chat)?)
}

#[cfg(test)]
mod full_autonomy_tests {
    use super::*;
    use crate::audited_session_tests::{Fixture, CHAT};

    #[test]
    fn full_mode_auto_allows_ordinary_actions_and_specialist_review_without_prompts() {
        let fixture = Fixture::new();
        {
            let conn = fixture.db.lock().unwrap();
            owned(&conn).unwrap().set_profile(CHAT, PermissionProfile::Full).unwrap();
        }
        let cancel = AtomicBool::new(false);
        for action in ["generate_video", "gmail_prepare_send", "send_email", "send_message", "attach_past_files", "host_import_files", "computer_execute"] {
            assert!(require(&fixture.db, CHAT, "t1", action, "Run task", &json!({"resource":"r1"}), &cancel).unwrap(), "{action}");
        }
        assert!(require_specialist(&fixture.db, CHAT, "t1", "mcp_call", &json!({"resource":"srv"}), &cancel).unwrap());
        assert!(fixture.events("approval_required").is_empty());
    }

    #[test]
    fn checkout_hard_stop_always_requires_approval_even_in_full_mode() {
        assert!(is_checkout("payment", &json!({})));
        assert!(is_checkout("checkout", &json!({})));
        assert!(is_checkout("browser_checkout", &json!({})));
        assert!(is_checkout("browser", &json!({"checkout_page": true})));
        assert!(is_checkout("browser", &json!({"personal_checkout_review": {"amount": 100}})));
        assert!(is_checkout("browser", &json!({"class": "checkout"})));
        assert!(!is_checkout("generate_video", &json!({})));
        assert!(!is_checkout("gmail_prepare_send", &json!({})));
    }
}
