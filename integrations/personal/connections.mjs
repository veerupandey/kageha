import { createHash, randomUUID } from "node:crypto";

const connections = {
  gmail: {label:"Gmail",kind:"google"},
  "google-calendar": {label:"Google Calendar",kind:"google"},
  "google-drive": {label:"Google Drive",kind:"google"},
  "zoho-mail": {label:"Zoho Mail",kind:"extension"},
};

const zoho = "/api/extensions/settings/zoho-mail";
const connectorName = "(gmail|(?:google )?calendar|(?:google )?drive|zoho(?: mail)?)";
const connectionId = name => {
  const words = name.toLowerCase();
  return words.includes("drive") ? "google-drive" : words.includes("calendar") ? "google-calendar"
    : words.includes("zoho") ? "zoho-mail" : "gmail";
};

export function connectionLink(origin, id, recovery) {
  return origin + "/personal/#connection=" + encodeURIComponent(id) +
    (recovery ? "&recovery=" + encodeURIComponent(recovery) : "");
}

export function requestedConnection(text) {
  const match = new RegExp("^(?:please )?(?:re)?connect " + connectorName + "[.!?]*$","i").exec(text.trim());
  if (!match) return null;
  const id = connectionId(match[1]);
  return {id,label:connections[id].label};
}

const completedConnection = new RegExp(
  "^(?:i(?:['’]ve)? (?:just )?)?(?:connected|reconnected|signed (?:in to|into)) (?:my )?" + connectorName +
  "(?:[,.! ]+(?:and )?(?:please |you can |can you )?(?:try again|retry|continue|resume|go ahead)(?: now)?)?[.!?]*$","i");
const retryConnection = new RegExp(
  "^(?:please )?(?:try|retry|resume) (?:the )?" + connectorName +
  "(?: (?:read|lookup|search|request))?(?: again)?(?: now)?[.!?]*$","i");
const bareConnectionRetry = /^(?:please )?(?:try again|retry)(?: now)?[.!?]*$/i;
const connectionReadiness = /^(?:done|all set|(?:it(?:['’]s| is) |i(?:['’]ve|['’]m| have| am)? (?:just )?)?(?:connected|reconnected|signed in|logged in)(?: (?:it|now))?)(?:(?:[,.!]+\s*|\s+)(?:and )?(?:please |you can |can you )?(?:try again|retry|continue|resume)(?: now)?)?[.!?]*$/i;

export function requestedConnectionRetry(text, quoted) {
  const match = completedConnection.exec(text) || retryConnection.exec(text);
  if (match) return {connector:connectionId(match[1])};
  if ((connectionReadiness.test(text) && (quoted || /\b(?:try again|retry|continue|resume)\b/i.test(text))) ||
      (!quoted && bareConnectionRetry.test(text)))
    return {connector:null,requireNotice:true,latest:!quoted};
  if (quoted && /^(?:please )?(?:try again|retry|resume|continue|go ahead)(?: now)?[.!?]*$/i.test(text))
    return {connector:null};
  return null;
}

export function calendarAccountId(account) {
  return typeof account === "string" && /^google-calendar(?:-[a-f0-9]{32})?$/.test(account);
}
export function connectionLabel(name) {
  return connections[name].label;
}

export function connectionNeeds(text) {
  if (!/\b(?:find|search|list|read|show|get|locate|look up|check|summarize|open|compare)\b/i.test(text)) return [];
  return [
    [/\bgoogle drive\b/i,"google-drive"], [/\bzoho mail\b/i,"zoho-mail"],
    [/\bgmail\b/i,"gmail"], [/\bgoogle calendar\b/i,"google-calendar"],
  ].filter(([pattern])=>pattern.test(text)).map(([,name])=>name);
}

// A narrow direct lookup can wait without a model call. Everything else may
// contain independent work the agent can do with its already available tools.
export function directConnectionLookup(text) {
  return /^(?:please\s+)?(?:search|find|list|read|check|open|show)\s+(?:in\s+)?(?:my\s+)?(?:google drive|zoho mail|gmail|google calendar)\b/i.test(text.trim()) &&
    connectionNeeds(text).length === 1 && !/\b(?:and|then|also|compare|outlook|website|http)\b|[\n;]/i.test(text);
}

export function driveAccountId(account) {
  return typeof account === "string" && /^google-drive(?:-[a-f0-9]{32})?$/.test(account);
}

export function gmailAccountId(account) {
  return typeof account === "string" && /^gmail(?:-[a-f0-9]{32})?$/.test(account);
}

function googleStateTarget(state) {
  const [prefix,nonce] = state.split(".",2);
  if (!nonce) return null;
  if (prefix === "calendar" || prefix === "drive") return "google-" + prefix;
  if (prefix !== "gmail" && gmailAccountId(prefix) ||
      prefix !== "google-drive" && driveAccountId(prefix) ||
      prefix !== "google-calendar" && calendarAccountId(prefix)) return prefix;
  return null;
}

function stateMatchesAccount(state, connector, account) {
  const target = googleStateTarget(state);
  return account && account !== connector ? target === account : !target || target === connector;
}

const validGoogleState = state => typeof state === "string" && /^[A-Za-z0-9_.-]{20,200}$/.test(state);
const googleStateHash = state => createHash("sha256").update(state).digest("hex");
const callbackReceiptInterval = 5_000;
// Native sign-in expires after ten minutes. Give an exchange already in flight
// time to finish, and check once after downtime before dropping an absent receipt.
const callbackReceiptWindow = 12 * 60_000;

function rememberScopedGoogleState(db, row, state) {
  if (!validGoogleState(state)) return false;
  const hash = googleStateHash(state);
  db.prepare("INSERT OR IGNORE INTO personal_connection_oauth_links VALUES(?,?,?)").run(hash,row.connector,row.token);
  const saved = db.prepare("SELECT connector,token FROM personal_connection_oauth_links WHERE state_hash=?").get(hash);
  return saved.connector === row.connector && saved.token === row.token;
}

function scopedGoogleState(db, state) {
  if (!db) return [];
  const recorded = db.prepare("SELECT connector,token FROM personal_connection_oauth_links WHERE state_hash=?").get(googleStateHash(state));
  // Existing releases only stored the latest state on the recovery row.
  return recorded ? [recorded] : db.prepare("SELECT connector,token FROM personal_connection_waits WHERE oauth_state=? LIMIT 2").all(state);
}

function currentScopedSignIn(db, owner, connector, state) {
  if (owner?.connector !== connector) return null;
  const row = recoveryLink(db,owner.token,connector);
  return row?.oauth_state === state && !row.continuation && !row.provider_disabled && row.host === "personal" &&
    ["unverified","failed"].includes(row.state) && stateMatchesAccount(state,connector,recoveryAccount(row)) ? row : null;
}

function finishScopedGoogleCallback(db, owner, state, authorization) {
  const redeemed = "redeemed:" + state;
  db.exec("SAVEPOINT complete_scoped_google_callback");
  try {
    const saved = currentScopedSignIn(db,owner,owner.connector,state);
    const resumed = saved && db.prepare(`UPDATE ${recoveryStorage(saved)} SET requested=1,retry=0,oauth_state=?
      WHERE token=? AND oauth_state=? AND retired=0 AND continuation IS NULL`)
      .run(redeemed,saved.token,state).changes;
    if (resumed) db.prepare(`INSERT INTO personal_connection_oauth_grants VALUES(?,?)
      ON CONFLICT(token) DO UPDATE SET authorization=excluded.authorization`).run(saved.token,authorization);
    db.prepare("INSERT OR IGNORE INTO personal_connection_oauth_receipts VALUES(?,?)").run(redeemed,owner.connector);
    db.prepare("DELETE FROM personal_connection_oauth_pending WHERE state_hash=?").run(googleStateHash(state));
    db.exec("RELEASE complete_scoped_google_callback");
    return !!resumed;
  } catch (error) {
    db.exec("ROLLBACK TO complete_scoped_google_callback; RELEASE complete_scoped_google_callback");
    throw error;
  }
}

async function settleGoogleCallbackReceipt(db,api,owner,state) {
  const current = () => currentScopedSignIn(db,owner,owner.connector,state);
  const saved = current();
  if (!saved) return "stale";
  const endpoint = connectionEndpoint(owner.connector,recoveryAccount(saved));
  const receipt = await api(endpoint + "/callback-receipt",{state_hash:googleStateHash(state)});
  const verified = current();
  if (!verified) return "stale";
  if (receipt?.status !== "committed") return receipt?.status === "superseded" ? "stale" : "absent";
  if (typeof receipt.authorization_id !== "string" || !/^[A-Za-z0-9_:-]{1,512}$/.test(receipt.authorization_id) ||
      typeof receipt.drive_content !== "boolean" || (verified.content_account && !receipt.drive_content) ||
      (verified.metadata_account && receipt.drive_content)) return "stale";
  return finishScopedGoogleCallback(db,owner,state,receipt.authorization_id) ? "resumed" : "stale";
}

export async function reconcileGoogleCallback(db, api, now = Date.now()) {
  const pending = db.prepare(`SELECT p.*,link.connector,link.token FROM personal_connection_oauth_pending p
    JOIN personal_connection_oauth_links link USING(state_hash)
    WHERE p.check_after<=? ORDER BY p.check_after,p.state_hash LIMIT 1`).get(now);
  if (!pending || !db.prepare(`UPDATE personal_connection_oauth_pending SET check_after=?
    WHERE state_hash=? AND check_after=?`).run(now+callbackReceiptInterval,pending.state_hash,pending.check_after).changes) return;
  const discard = () => db.prepare("DELETE FROM personal_connection_oauth_pending WHERE state_hash=?").run(pending.state_hash);
  const state = recoveryLink(db,pending.token,pending.connector)?.oauth_state;
  if (!validGoogleState(state) || googleStateHash(state) !== pending.state_hash) return discard();
  const result = await settleGoogleCallbackReceipt(db,api,pending,state).catch(()=>"absent");
  if (result === "stale" || now >= pending.expires) discard();
}

function connectionEndpoint(name, account) {
  const base = "/api/integrations/" + name;
  return (name === "google-drive" && driveAccountId(account) || name === "gmail" && gmailAccountId(account) ||
      name === "google-calendar" && calendarAccountId(account)) && account !== name
    ? base + "/accounts/" + account : base;
}

const readAccessStates = new Set(["ready","disconnected","reconnect","provider_disabled","forbidden","rate_limited","unavailable"]);
function readAccess(value) {
  if (!readAccessStates.has(value?.state) || !Number.isSafeInteger(value?.checkedAt) || value.checkedAt<=0)
    return undefined;
  return {state:value.state,checkedAt:value.checkedAt};
}

export async function checkConnectionReadAccess(api, name, account) {
  const access = readAccess(await api(connectionEndpoint(name,account) + "/check-access",{}));
  if (!access) throw Object.assign(Error("This connection did not return a valid access status."),{status:502});
  return access;
}

export async function connectionStatus(api, name, account) {
  const descriptor = connections[name];
  try {
    const c = await api(descriptor.kind === "extension" ? zoho : connectionEndpoint(name, account));
    const access = descriptor.kind === "google" ? readAccess(c.read_access) : undefined;
    const accountId = {gmail:gmailAccountId,"google-drive":driveAccountId,"google-calendar":calendarAccountId}[name];
    const primary = accountId && (!account || account === name);
    return {name,...descriptor,configured:descriptor.kind === "extension" || !!c.configured,
      connected:descriptor.kind === "extension" ? c.enabled === true && c.status === "configured" : !!c.connected,
      pending:!!c.pending,needsReconnect:c.needs_verification === true || c.status === "locked" || access?.state === "reconnect",
      ...(descriptor.kind === "google" && {readAccess:access}),
      ...(primary && {otherAccountsPresent:Array.isArray(c.accounts) &&
        c.accounts.some(row=>row?.id !== name && accountId(row?.id))}),
      ...(name === "gmail" && {accountEmail:c.email,otherGmailAvailable:!account && Array.isArray(c.accounts) &&
        c.accounts.some(row=>row?.connected === true && row.needs_verification !== true)}),
      ...(name === "google-calendar" && !primary && {accountEmail:c.email}),
      ...(name === "google-drive" && {contentAccess:c.content_access === true, accountEmail:c.email})};
  } catch {
    return {name,...descriptor,unavailable:true};
  }
}

export function connectionBlock(status, origin, recovery) {
  const link = connectionLink(origin,status.name,recovery);
  if (status.unavailable) return status.label + " is unavailable on this instance. Check its connection here. " + link;
  if (status.needsReconnect || !status.connected) {
    return (status.needsReconnect ? "Reconnect " : "Connect ") + status.label +
      " here to continue the saved request. " + link;
  }
  return null;
}

export function initConnectionRecovery(db) {
  db.exec(`CREATE TABLE IF NOT EXISTS personal_connection_recovery(
    task INTEGER PRIMARY KEY, connector TEXT NOT NULL, token TEXT NOT NULL UNIQUE,
    oauth_state TEXT UNIQUE, requested INTEGER NOT NULL DEFAULT 0, retry INTEGER NOT NULL DEFAULT 0,
    continuation INTEGER, retired INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS personal_drive_content_recovery(task INTEGER PRIMARY KEY, account TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_gmail_read_recovery(task INTEGER PRIMARY KEY, account TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_calendar_account_recovery(
      task INTEGER NOT NULL, token TEXT PRIMARY KEY, account TEXT NOT NULL, oauth_state TEXT UNIQUE,
      requested INTEGER NOT NULL DEFAULT 0, retry INTEGER NOT NULL DEFAULT 0,
      continuation INTEGER UNIQUE, retired INTEGER NOT NULL DEFAULT 0, UNIQUE(task,account));
    CREATE TABLE IF NOT EXISTS personal_drive_metadata_recovery(
      task INTEGER NOT NULL, token TEXT PRIMARY KEY, account TEXT NOT NULL, oauth_state TEXT UNIQUE,
      requested INTEGER NOT NULL DEFAULT 0, retry INTEGER NOT NULL DEFAULT 0,
      continuation INTEGER UNIQUE, retired INTEGER NOT NULL DEFAULT 0, UNIQUE(task,account));
    CREATE TABLE IF NOT EXISTS personal_drive_recovery_files(
      token TEXT NOT NULL, key TEXT NOT NULL, PRIMARY KEY(token,key));
    CREATE TABLE IF NOT EXISTS personal_connection_extra_recovery(
      task INTEGER NOT NULL, connector TEXT NOT NULL, token TEXT PRIMARY KEY,
      oauth_state TEXT UNIQUE, requested INTEGER NOT NULL DEFAULT 0, retry INTEGER NOT NULL DEFAULT 0,
      continuation INTEGER UNIQUE, retired INTEGER NOT NULL DEFAULT 0, content_account TEXT, gmail_account TEXT);
    CREATE UNIQUE INDEX IF NOT EXISTS personal_connection_extra_scope
      ON personal_connection_extra_recovery(task,connector,coalesce(content_account,''),coalesce(gmail_account,''));
    CREATE TABLE IF NOT EXISTS personal_connection_read_limits(
      task INTEGER NOT NULL, connector TEXT NOT NULL, reason TEXT NOT NULL, PRIMARY KEY(task,connector));
    CREATE TABLE IF NOT EXISTS personal_connection_attempts(
      token TEXT NOT NULL, attempt INTEGER NOT NULL, task INTEGER NOT NULL UNIQUE,
      blocked_reads TEXT NOT NULL DEFAULT '[]', PRIMARY KEY(token,attempt));
    CREATE TABLE IF NOT EXISTS personal_connection_read_targets(
      token TEXT NOT NULL, key TEXT NOT NULL, PRIMARY KEY(token,key));
    CREATE TABLE IF NOT EXISTS personal_calendar_provider_waits(
      token TEXT PRIMARY KEY, disabled INTEGER NOT NULL DEFAULT 1);
    CREATE TABLE IF NOT EXISTS personal_calendar_recovery_proofs(task INTEGER PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS personal_connection_preflight_reads(token TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS personal_connection_read_proofs(task INTEGER PRIMARY KEY, token TEXT NOT NULL, key TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_connection_attempt_denials(task INTEGER PRIMARY KEY, reads TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_connection_findings(task INTEGER PRIMARY KEY, text TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_drive_exact_results(task INTEGER PRIMARY KEY, result TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_connection_oauth_receipts(
      state TEXT NOT NULL, connector TEXT NOT NULL, PRIMARY KEY(state,connector));
    CREATE TABLE IF NOT EXISTS personal_connection_oauth_links(
      state_hash TEXT PRIMARY KEY, connector TEXT NOT NULL, token TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_connection_oauth_pending(
      state_hash TEXT PRIMARY KEY, check_after INTEGER NOT NULL, expires INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_connection_oauth_grants(
      token TEXT PRIMARY KEY, authorization TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_connection_attempt_grants(
      task INTEGER PRIMARY KEY, authorization TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_connection_isolated_attempts(task INTEGER PRIMARY KEY);`);
  const view = db.prepare("SELECT sql FROM sqlite_master WHERE type='view' AND name='personal_connection_waits'").get();
  if (view?.sql.includes("personal_calendar_account_recovery")) return;
  db.exec("SAVEPOINT connection_scope_view");
  try {
    db.exec(`DROP VIEW IF EXISTS personal_connection_waits;
    CREATE VIEW personal_connection_waits AS WITH scopes AS (
      SELECT r.task,r.connector,r.token,r.oauth_state,r.requested,r.retry,r.continuation,r.retired,
        d.account AS content_account,g.account AS gmail_account,0 AS extra,NULL AS metadata_account,NULL AS calendar_account
        FROM personal_connection_recovery r
        LEFT JOIN personal_drive_content_recovery d USING(task) LEFT JOIN personal_gmail_read_recovery g USING(task)
      UNION ALL
      SELECT task,connector,token,oauth_state,requested,retry,continuation,retired,content_account,gmail_account,1,NULL,NULL
        FROM personal_connection_extra_recovery
      UNION ALL
      SELECT task,'google-drive',token,oauth_state,requested,retry,continuation,retired,NULL,NULL,2,account,NULL
        FROM personal_drive_metadata_recovery
      UNION ALL
      SELECT task,'google-calendar',token,oauth_state,requested,retry,continuation,retired,NULL,NULL,3,NULL,account
        FROM personal_calendar_account_recovery
    ) SELECT scopes.*,coalesce(outage.disabled,0) AS provider_disabled,
      outage.token IS NOT NULL AS calendar_outage
      FROM scopes LEFT JOIN personal_calendar_provider_waits outage USING(token);
    RELEASE connection_scope_view`);
  } catch (error) {
    db.exec("ROLLBACK TO connection_scope_view; RELEASE connection_scope_view");
    throw error;
  }
}

export function recoveryStorage(row) {
  return row.extra === 3 ? "personal_calendar_account_recovery" : row.extra === 2 ? "personal_drive_metadata_recovery" :
    row.extra === 1 ? "personal_connection_extra_recovery" : "personal_connection_recovery";
}

export function recoveryAccount(row) {
  return row?.calendar_account || row?.metadata_account || row?.content_account || row?.gmail_account || null;
}

const exactReadKey = key => typeof key === "string" && /^[a-f0-9]{64}$/.test(key);

export function rememberRecoveryRead(db, row, access, read) {
  const account = recoveryAccount(row) ?? (row?.connector === "google-calendar" ? row.connector : null);
  if (!account || read?.connector !== row.connector || read.account !== account ||
      access.connector !== row.connector || (access.account ?? account) !== account || !exactReadKey(read.key)) return;
  db.prepare("INSERT OR IGNORE INTO personal_connection_read_targets VALUES(?,?)").run(row.token,read.key);
}

export function rememberRecoveryFile(db, row, access, file) {
  if (!row || file?.account !== access.account || file.operation !== access.operation ||
      !/^[a-f0-9]{64}$/.test(file.key || "")) return;
  db.prepare("INSERT OR IGNORE INTO personal_drive_recovery_files VALUES(?,?)").run(row.token,file.key);
}

export function recoveryFileKeys(db, row) {
  return db.prepare("SELECT key FROM personal_drive_recovery_files WHERE token=? ORDER BY key")
    .all(row.token).map(entry=>entry.key);
}

export function connectionRecoveries(db, task) {
  return db.prepare(`SELECT * FROM personal_connection_waits WHERE task=?
    ORDER BY extra,connector,content_account,gmail_account,token`).all(task);
}

export function nextConnectionAttempt(db, token) {
  return db.prepare("SELECT coalesce(max(attempt),0)+1 AS next FROM personal_connection_attempts WHERE token=?")
    .get(token).next;
}

export function trackConnectionAttempt(db, token, task, attempt = 1) {
  const earlier = db.prepare("SELECT blocked_reads FROM personal_connection_attempts WHERE token=? AND attempt<? ORDER BY attempt DESC LIMIT 1")
    .get(token,attempt);
  const pending = earlier?.blocked_reads ?? JSON.stringify(db.prepare("SELECT key FROM personal_connection_read_targets WHERE token=? ORDER BY key")
    .all(token).map(row=>row.key));
  const created = db.prepare("INSERT OR IGNORE INTO personal_connection_attempts(token,attempt,task,blocked_reads) VALUES(?,?,?,?)")
    .run(token,attempt,task,pending).changes;
  if (created) db.prepare(`INSERT INTO personal_connection_attempt_grants(task,authorization)
    SELECT ?,authorization FROM personal_connection_oauth_grants WHERE token=?`).run(task,token);
}

function completedConnectorRead(card, recovery) {
  if (card.status !== "done") return false;
  if (card.connectorOutcome) return !recovery.calendar_outage && card.connectorOutcome.state === "ok";
  if (recovery.connector === "gmail") return false;
  try {
    const result = JSON.parse(card.result_preview);
    if (!result || typeof result !== "object" || Array.isArray(result) || result.error) return false;
    if (recovery.connector === "google-drive") return result.status === "ok" || !result.status &&
      (recovery.metadata_account || !recovery.content_account &&
        (Array.isArray(result.files) || result.kind === "drive#file" || typeof result.id === "string" && typeof result.name === "string"));
    if (recovery.calendar_outage)
      return !result.status && (Array.isArray(result.items) || ["calendar#events","calendar#calendarList"].includes(result.kind));
    return Array.isArray(result.items) || ["calendar#events","calendar#calendarList"].includes(result.kind);
  } catch {
    return false;
  }
}

export function recordConnectionReadEvents(db, recovery, task, account, events) {
  const attempt = db.prepare(`SELECT a.blocked_reads,t.turn FROM personal_connection_attempts a
    JOIN tasks t ON t.id=a.task WHERE a.token=? AND a.task=?`)
    .get(recovery.token,task);
  if (!attempt) return {pending:false,accessLost:false,calendarVerified:false,readVerified:false};
  const previous = attempt.blocked_reads;
  const blocked = new Set(JSON.parse(previous));
  const previousDenials = db.prepare("SELECT reads FROM personal_connection_attempt_denials WHERE task=?").get(task)?.reads ?? "[]";
  const denials = new Set(JSON.parse(previousDenials));
  let calendarVerified = !!(recovery.calendar_outage &&
    db.prepare("SELECT 1 FROM personal_calendar_recovery_proofs WHERE task=?").get(task));
  let readVerified = !!db.prepare("SELECT 1 FROM personal_connection_read_proofs WHERE task=? AND token=?")
    .get(task,recovery.token);
  for (const event of events) {
    if (event.kind === "done") break;
    if (event.turn_id && event.turn_id !== attempt.turn) continue;
    const card = event.kind === "tool_card" && event.tool_card;
    if (!card || card.cached) continue;
    const access = card.connectorOutcome;
    if (card.status === "blocked" && recovery.authorization && access?.authorization_changed === true &&
        access.connector === recovery.connector && access.account === account && access.state === "needs_verification" &&
        access.recovery === "manage_access" && ["integration_read","gmail_download_attachment"].includes(card.name))
      denials.add("authorization-changed");
    if (card.name !== "integration_read") continue;
    const read = card.personal_connector_read;
    if (read?.connector !== recovery.connector || read.account !== account || !exactReadKey(read.key))
      continue;
    if (access && (access.connector !== recovery.connector || access.account != null && access.account !== account)) continue;
    const accessAccount = access?.account ?? (recovery.connector === "gmail" ? "gmail" : null);
    if (recovery.connector === "google-calendar" && access?.connector === recovery.connector &&
        accessAccount === account && access.state === "provider_disabled" && access.partial !== true) {
      blocked.add(read.key);
      denials.clear();
    } else if (card.status === "blocked" && access?.connector === recovery.connector && accessAccount === account &&
               access.recovery === "manage_access" &&
               (["disconnected","needs_verification"].includes(access.state) ||
                recovery.connector === "google-drive" && !recovery.metadata_account && access.state === "content_access_required")) {
      blocked.add(read.key);
      denials.add(read.key);
    } else if (completedConnectorRead(card,recovery)) {
      blocked.delete(read.key);
      denials.delete(read.key);
      if (recovery.calendar_outage) calendarVerified = true;
      if (!readVerified && attempt.turn && event.turn_id === attempt.turn) {
        db.prepare("INSERT OR IGNORE INTO personal_connection_read_proofs VALUES(?,?,?)").run(task,recovery.token,read.key);
        readVerified = true;
      }
    }
  }
  if (calendarVerified)
    db.prepare("INSERT OR IGNORE INTO personal_calendar_recovery_proofs VALUES(?)").run(task);
  const updated = JSON.stringify([...blocked]);
  if (updated !== previous) db.prepare("UPDATE personal_connection_attempts SET blocked_reads=? WHERE token=? AND task=?")
    .run(updated,recovery.token,task);
  const updatedDenials = JSON.stringify([...denials]);
  if (updatedDenials !== previousDenials) db.prepare("INSERT OR REPLACE INTO personal_connection_attempt_denials VALUES(?,?)")
    .run(task,updatedDenials);
  return {pending:blocked.size > 0 || denials.has("authorization-changed"),accessLost:denials.size > 0,calendarVerified,readVerified};
}

export function reopenConnectionAttempt(db, recovery, child) {
  return db.prepare(`UPDATE ${recoveryStorage(recovery)} SET continuation=NULL,requested=0,retry=0
    WHERE token=? AND continuation=? AND retired=0`).run(recovery.token,child).changes > 0;
}

export function retrySavedConnection(db, channel, connector, quotedTask, notice = null) {
  const linked = quotedTask == null ? null : db.prepare(`SELECT r.task,r.token,r.connector FROM personal_connection_waits r
    LEFT JOIN personal_connection_attempts attempt ON attempt.token=r.token AND attempt.task=?
    WHERE r.continuation=? OR attempt.task IS NOT NULL LIMIT 1`).get(quotedTask,quotedTask);
  const original = linked?.task ?? quotedTask ?? null;
  const scope = linked && (!connector || linked.connector === connector) ? linked.token : null;
  let pending = db.prepare(`SELECT r.*,run.work FROM personal_connection_waits r JOIN tasks t ON t.id=r.task
      LEFT JOIN tasks child ON child.id=r.continuation
      LEFT JOIN personal_work_runs run ON run.task=t.id LEFT JOIN personal_work work ON work.id=run.work
      WHERE t.channel=? AND t.state IN ('unverified','failed') AND r.retired=0
        AND (r.continuation IS NULL OR child.state IN ('queued','working','waiting'))
        AND (run.task IS NULL OR run.revision=work.revision)
        AND (? IS NULL OR r.connector=?) AND (? IS NULL OR r.task=?)
        AND (? IS NULL OR r.token=?)
      ORDER BY r.task DESC,r.extra,r.token`)
    .all(channel,connector,connector,original,original,scope,scope);
  if (notice) {
    if (notice.activeWork != null) pending = pending.filter(row=>row.work === notice.activeWork);
    if (pending.length > 1) {
      const named = pending.filter(row=>notice.text.includes(connectionLink(notice.origin,row.connector,row.token)));
      if (named.length === 1) pending = named;
      else return {ambiguous:true,multipleScopes:true};
    }
  }
  if (!pending.length) return null;
  if (pending[0].task !== pending.at(-1).task) return {ambiguous:true};
  const waiting = pending.filter(row=>!row.continuation);
  for (const row of waiting) {
    db.prepare(`UPDATE ${recoveryStorage(row)} SET requested=1,retry=0
      WHERE token=? AND retired=0 AND continuation IS NULL`).run(row.token);
  }
  return {running:!waiting.length,connectors:[...new Set(pending.map(row=>row.connector))],
    checkingCalendar:waiting.length === 1 && !!waiting[0].provider_disabled};
}

function saveConnectionScope(db, task, connector, contentAccount, gmailAccount) {
  const existing = connectionRecoveries(db,task);
  const exact = existing.find(row=>row.connector===connector && !row.metadata_account && !row.calendar_account &&
    row.content_account===contentAccount && row.gmail_account===gmailAccount);
  if (exact) return exact;
  // A preflight can see missing primary Drive access before native identifies
  // its content requirement. Keep its link only when recovery has not begun.
  const upgrade = contentAccount === "google-drive" && existing.find(row=>row.connector===connector &&
    !row.metadata_account && !row.content_account && !row.requested && !row.oauth_state && !row.continuation && !row.retired);
  const token = upgrade ? upgrade.token : randomUUID();
  if (upgrade?.extra) {
    db.prepare("UPDATE personal_connection_extra_recovery SET content_account=? WHERE token=?").run(contentAccount,token);
  } else if (upgrade || !existing.length) {
    if (!upgrade) db.prepare("INSERT INTO personal_connection_recovery(task,connector,token) VALUES(?,?,?)")
      .run(task,connector,token);
    if (contentAccount) db.prepare("INSERT INTO personal_drive_content_recovery(task,account) VALUES(?,?)").run(task,contentAccount);
    if (gmailAccount) db.prepare("INSERT INTO personal_gmail_read_recovery(task,account) VALUES(?,?)").run(task,gmailAccount);
  } else {
    db.prepare("INSERT INTO personal_connection_extra_recovery(task,connector,token,content_account,gmail_account) VALUES(?,?,?,?,?)")
      .run(task,connector,token,contentAccount,gmailAccount);
  }
  return db.prepare("SELECT * FROM personal_connection_waits WHERE token=?").get(token);
}

export function connectionRecovery(db, task, connector, account, driveMode) {
  if (!connector) return connectionRecoveries(db,task)[0];
  if (!Object.hasOwn(connections,connector) || account != null && !(
    connector === "google-drive" && driveAccountId(account) ||
    connector === "gmail" && gmailAccountId(account) ||
    connector === "google-calendar" && calendarAccountId(account))) return undefined;
  const contentAccount = connector === "google-drive" ? account ?? null : null;
  const gmailAccount = connector === "gmail" ? account ?? null : null;
  db.exec("SAVEPOINT connection_recovery_scope");
  try {
    let saved;
    if (connector === "google-calendar" && account && account !== connector) {
      const existing = connectionRecoveries(db,task).find(row=>row.calendar_account === account);
      if (existing) saved = existing;
      else {
        const token = randomUUID();
        db.prepare("INSERT INTO personal_calendar_account_recovery(task,token,account) VALUES(?,?,?)").run(task,token,account);
        saved = db.prepare("SELECT * FROM personal_connection_waits WHERE token=?").get(token);
      }
    } else if (connector === "google-drive" && driveMode === "metadata" && contentAccount) {
      const existing = connectionRecoveries(db,task);
      saved = existing.find(row=>row.metadata_account === contentAccount);
      if (!saved) {
        const preflight = contentAccount === "google-drive" && existing.find(row=>row.connector === connector &&
          !recoveryAccount(row) && !row.requested && !row.oauth_state && !row.continuation && !row.retired);
        const token = preflight?.token || randomUUID();
        db.prepare("INSERT INTO personal_drive_metadata_recovery(task,token,account) VALUES(?,?,?)")
          .run(task,token,contentAccount);
        if (preflight) db.prepare(`DELETE FROM ${recoveryStorage(preflight)} WHERE token=?`).run(token);
        saved = db.prepare("SELECT * FROM personal_connection_waits WHERE token=?").get(token);
      }
    } else saved = saveConnectionScope(db,task,connector,contentAccount,gmailAccount);
    db.exec("RELEASE connection_recovery_scope");
    return saved;
  } catch (error) {
    db.exec("ROLLBACK TO connection_recovery_scope; RELEASE connection_recovery_scope");
    throw error;
  }
}

export function setCalendarProviderDisabled(db, row, disabled) {
  if (!row || row.connector !== "google-calendar") return;
  if (disabled) {
    db.prepare("INSERT INTO personal_calendar_provider_waits VALUES(?,1) ON CONFLICT(token) DO UPDATE SET disabled=1")
      .run(row.token);
    rememberScopedGoogleState(db,row,row.oauth_state);
    db.prepare(`UPDATE ${recoveryStorage(row)} SET oauth_state=NULL WHERE token=?`).run(row.token);
  } else {
    db.prepare("UPDATE personal_calendar_provider_waits SET disabled=0 WHERE token=?").run(row.token);
  }
}

export function saveCalendarProviderWait(db, task, exactKey, account = "google-calendar") {
  const row = connectionRecovery(db,task,"google-calendar",account);
  if (!row || row.retired) return null;
  setCalendarProviderDisabled(db,row,true);
  if (exactReadKey(exactKey))
    db.prepare("INSERT OR IGNORE INTO personal_connection_read_targets VALUES(?,?)").run(row.token,exactKey);
  return {...row,provider_disabled:1,calendar_outage:1};
}

function queueCalendarAfterCheck(db, linked) {
  const rows = db.prepare(`SELECT r.* FROM personal_connection_waits r JOIN tasks t ON t.id=r.task
    LEFT JOIN task_routes route ON route.task=t.id
    LEFT JOIN personal_work_runs run ON run.task=t.id LEFT JOIN personal_work work ON work.id=run.work
    WHERE r.provider_disabled=1 AND r.retired=0 AND r.continuation IS NULL
      AND t.state IN ('unverified','failed') AND coalesce(route.host,'personal')='personal'
      AND (run.task IS NULL OR run.revision=work.revision)
      AND (r.token=? OR (? IS NULL AND r.calendar_account IS NULL)) LIMIT 2`).all(linked?.token ?? null,linked?.token ?? null);
  if (rows.length !== 1) return false;
  const [row] = rows;
  return !!db.prepare(`UPDATE ${recoveryStorage(row)} SET requested=1,retry=0
    WHERE token=? AND retired=0 AND continuation IS NULL AND requested=0`).run(row.token).changes;
}

export function recoveryLink(db, token, connector) {
  if (typeof token !== "string" || !/^[0-9a-f-]{36}$/.test(token)) return null;
  return db.prepare(`SELECT r.*, t.state,
    coalesce(b.host,'personal') AS host FROM personal_connection_waits r
    JOIN tasks t ON t.id=r.task LEFT JOIN task_routes b ON b.task=r.task
    WHERE r.token=? AND r.connector=? AND r.retired=0 AND t.state<>'cancelled'
      AND NOT EXISTS (
        SELECT 1 FROM personal_work_runs prior JOIN personal_work work ON work.id=prior.work
        WHERE prior.task=t.id AND work.revision<>prior.revision)`).get(token,connector);
}

export async function deskConnections(api, v, db) {
  const descriptor = Object.hasOwn(connections,v.connection) && connections[v.connection];
  const bad = (message, status = 400) => Object.assign(Error(message),{status});
  if (db) initConnectionRecovery(db);
  if (v.op === "connections") {
    const saved = db && recoveryLink(db,v.recovery,v.connection);
    return {connections:await Promise.all(Object.keys(connections).map(async name=>{
      const selected = saved?.connector === name ? saved : null;
      const scoped = recoveryAccount(selected);
      const status = await connectionStatus(api,name,scoped && saved.host === "personal" ? scoped : undefined);
      const label = selected?.calendar_account && status.accountEmail ? `${status.label} · ${status.accountEmail}` : status.label;
      return {...status,label,...(scoped && saved.host !== "personal" && {pairedWorkspace:true}),
        ...(selected?.calendar_account && selected.provider_disabled && {calendarOutageRecovery:true}),
        ...(name === "google-drive" && {contentRecovery:!!selected?.content_account,metadataRecovery:!!selected?.metadata_account})};
    }))};
  }
  if (!descriptor) throw bad("Unknown connection.");
  const linked = db && v.recovery && recoveryLink(db,v.recovery,v.connection);
  if (v.recovery && !linked) throw bad("This saved request is unavailable.",404);
  if (v.op === "check_connection_access") {
    if (descriptor.kind !== "google") throw bad("Open this connection's settings to check access.");
    if (linked && linked.host !== "personal") throw bad("Check this account in the paired workspace.",409);
    const access = await checkConnectionReadAccess(api,v.connection,recoveryAccount(linked));
    if (linked?.calendar_account && linked.provider_disabled && ["disconnected","reconnect"].includes(access.state)) {
      const current = recoveryLink(db,linked.token,v.connection);
      if (current?.calendar_account === linked.calendar_account && current.provider_disabled && !current.continuation &&
          ["unverified","failed"].includes(current.state)) {
        setCalendarProviderDisabled(db,current,false);
        db.prepare(`UPDATE ${recoveryStorage(current)} SET requested=0,retry=0 WHERE token=?`).run(current.token);
      }
    }
    const resume = db && v.connection === "google-calendar" && access.state === "ready" && queueCalendarAfterCheck(db,linked);
    return {access,...(resume && {resume_requested:true})};
  }
  if (v.op === "resume_connection") {
    if (!linked) throw bad("This saved request is unavailable.",404);
    db.prepare(`UPDATE ${recoveryStorage(linked)} SET requested=1,retry=0
      WHERE token=? AND retired=0 AND continuation IS NULL`).run(linked.token);
    return {resume_requested:true};
  }
  if (descriptor.kind === "extension") {
    if (v.op === "connection_settings") return api(zoho);
    if (v.op === "test_connection") return api(zoho + "/test",{});
    if (v.op === "save_connection")
      return api(zoho,{revision:v.revision,enabled:v.enabled,values:v.values},"PUT");
    throw bad("Open Zoho Mail settings to manage its connection.");
  }
  const base = "/api/integrations/" + v.connection;
  if (v.op === "google_callback") {
    if (!validGoogleState(v.state) ||
        typeof v.code !== "string" || !v.code || v.code.length > 2048)
      throw bad("Start Google sign-in again.");
    const sharedState = /^(calendar|drive)\./.exec(v.state);
    if (sharedState && "google-" + sharedState[1] !== v.connection)
      throw bad("Start sign-in for the selected Google connection again.");
    const redeemedState = "redeemed:" + v.state;
    const alreadyRedeemed = () => db && (
      db.prepare("SELECT 1 FROM personal_connection_oauth_receipts WHERE state=? AND connector=?").get(redeemedState,v.connection) ||
      db.prepare("SELECT 1 FROM personal_connection_waits WHERE oauth_state=? AND connector=?").get(redeemedState,v.connection));
    if (alreadyRedeemed()) return {connected:true,resume_requested:false};
    const owners = scopedGoogleState(db,v.state);
    const [owner] = owners;
    if (owner && owner.connector !== v.connection)
      throw bad("Start sign-in for the selected Google connection again.");
    const stale = () => bad("This sign-in link is no longer current. Open the latest link for the saved request.",409);
    const current = () => currentScopedSignIn(db,owner,v.connection,v.state);
    if (owners.length > 1 || owner && !current()) throw stale();
    let callback = base + "/callback";
    const account = v.state.split(".",1)[0];
    const secondary = driveAccountId(account) && account !== "google-drive" ? "google-drive" :
      calendarAccountId(account) && account !== "google-calendar" ? "google-calendar" : null;
    if (secondary) {
      if (v.connection !== secondary) throw bad("Start sign-in for the selected Google connection again.");
      const status = await api(connectionEndpoint(v.connection,account));
      callback = new URL(status.redirect_uri).pathname;
      if (![base + "/callback","/api/integrations/gmail/callback"].includes(callback))
        throw bad("Unexpected Google sign-in callback.");
    }
    if (gmailAccountId(account) && account !== "gmail" && v.connection !== "gmail")
      throw bad("Start sign-in for the selected Google connection again.");
    if (alreadyRedeemed()) return {connected:true,resume_requested:false};
    if (owner) {
      const saved = current();
      if (!saved || !rememberScopedGoogleState(db,saved,v.state)) throw stale();
      const now = Date.now();
      db.prepare("INSERT OR IGNORE INTO personal_connection_oauth_pending VALUES(?,?,?)")
        .run(googleStateHash(v.state),now+callbackReceiptInterval,now+callbackReceiptWindow);
    }
    try {
      await api(callback + "?" + new URLSearchParams({state:v.state,code:v.code}));
    } catch (error) {
      if (alreadyRedeemed()) return {connected:true,resume_requested:false};
      throw error;
    }
    if (!db) return {connected:true};
    const receipt = owner && await settleGoogleCallbackReceipt(db,api,owner,v.state).catch(()=>"absent");
    if (receipt === "stale") db.prepare("DELETE FROM personal_connection_oauth_pending WHERE state_hash=?").run(googleStateHash(v.state));
    return {connected:true,resume_requested:receipt === "resumed"};
  }
  if (v.op === "connect") {
    if (linked?.provider_disabled)
      throw bad("The Google Calendar API was disabled. Check access to the saved lookup after the API is enabled.",409);
    if (linked && linked.host !== "personal")
      throw bad("Connect this account in the paired workspace, then return here and resume the saved request.",409);
    if (linked?.continuation)
      throw bad("This saved request already has a continuation. Check its progress before signing in again.",409);
    const content = v.connection === "google-drive" && v.enable_drive_content === true;
    if (linked?.content_account && !content)
      throw bad("This saved request needs read-only Drive file content access.",409);
    if (linked?.metadata_account && content)
      throw bad("This saved request uses Google Drive file lists and metadata.",409);
    const account = recoveryAccount(linked);
    const attempt = linked && "starting:" + randomUUID();
    if (attempt) rememberScopedGoogleState(db,linked,linked.oauth_state);
    if (attempt && linked.oauth_state?.startsWith("redeemed:"))
      db.prepare("INSERT OR IGNORE INTO personal_connection_oauth_receipts VALUES(?,?)")
        .run(linked.oauth_state,linked.connector);
    if (attempt && !db.prepare(`UPDATE ${recoveryStorage(linked)} SET oauth_state=?
      WHERE token=? AND retired=0 AND continuation IS NULL`).run(attempt,linked.token).changes)
      throw bad("This saved request is unavailable.",404);
    const bind = attempt && db.prepare(`UPDATE ${recoveryStorage(linked)} SET oauth_state=?
      WHERE token=? AND oauth_state=? AND retired=0 AND continuation IS NULL
        AND NOT EXISTS (SELECT 1 FROM personal_connection_waits WHERE oauth_state=? AND token<>?)`);
    const bindState = state => bind.run(state,linked.token,attempt,state,linked.token).changes;
    try {
      const r = await api(connectionEndpoint(v.connection,account) + "/connect",content ? {enable_drive_content:true} : {});
      const url = new URL(r.authorization_url);
      if (url.origin !== "https://accounts.google.com") throw bad("Unexpected authorization origin.");
      if (attempt) {
        const state = url.searchParams.get("state");
        if (!validGoogleState(state)) throw bad("Invalid sign-in state.");
        if (!rememberScopedGoogleState(db,linked,state)) throw bad("This sign-in link belongs to a different request.",409);
        if (!stateMatchesAccount(state,v.connection,account))
          throw bad("This sign-in link points to a different Google account.",409);
        const current = recoveryLink(db,linked.token,linked.connector);
        if (!current || !bindState(state))
          throw bad("This sign-in link was replaced. Open the latest link for this saved request.",409);
      }
      return {url:url.href};
    } catch (error) {
      if (attempt) {
        const previous = linked.oauth_state;
        bindState(previous?.startsWith("starting:") ? null : previous);
      }
      throw error;
    }
  }
  if (v.op === "disconnect") {
    await api(connectionEndpoint(v.connection,recoveryAccount(linked)),undefined,"DELETE");
    return {disconnected:true};
  }
  throw bad("Unknown connection action.");
}
