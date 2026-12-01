import { createHash } from "node:crypto";
import { atomic, notice } from "./assistant.mjs";
import { formatZonedInstant } from "./zoned-time.mjs";

export const inboxMonitor = "owner:calendar-inbox";
export const stopMonitoring = text =>
  /^(?:please[ ,]+)?(?:cancel|stop|pause) (?:all )?(?:background )?(?:monitoring|monitors)(?:[, ]+please)?[.!]?$/i.test(text.trim());

const boundedText = (text, limit) =>
  typeof text === "string" ? text.replace(/[\p{Cc}\p{Cf}]+/gu, " ").replace(/\s+/g, " ").trim().slice(0, limit) : "";
const digestKey = (watch, source, id, revision) =>
  "monitor:" + createHash("sha256").update(JSON.stringify([watch, source, id, revision])).digest("hex");

export function initMonitors(db) {
  db.exec(`CREATE TABLE IF NOT EXISTS monitor_rules(
    watch TEXT PRIMARY KEY, kind TEXT NOT NULL, stop_at INTEGER,
    status TEXT NOT NULL DEFAULT 'active', checked INTEGER);
    CREATE TABLE IF NOT EXISTS monitor_sources(
      watch TEXT, source TEXT, cursor INTEGER, status TEXT NOT NULL,
      PRIMARY KEY(watch,source));
    CREATE TABLE IF NOT EXISTS monitor_seen(
      watch TEXT, source TEXT, item TEXT, revision TEXT NOT NULL, seen INTEGER NOT NULL,
      PRIMARY KEY(watch,source,item));
    CREATE TABLE IF NOT EXISTS monitor_digest(id TEXT PRIMARY KEY, watch TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS monitor_outbox(id TEXT PRIMARY KEY, watch TEXT NOT NULL, stop_at INTEGER);
    CREATE TABLE IF NOT EXISTS monitor_legacy_tasks(task INTEGER PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS monitor_cancellations(task INTEGER PRIMARY KEY, retry INTEGER NOT NULL DEFAULT 0);`);
}

export function setMonitor(db, watch, kind, stopAt) {
  db.prepare(`INSERT INTO monitor_rules(watch,kind,stop_at) VALUES(?,?,?)
    ON CONFLICT(watch) DO UPDATE SET kind=excluded.kind,stop_at=excluded.stop_at,status='active',checked=NULL`)
    .run(watch, kind, stopAt);
}

export function monitorNotice(db, id, channel, text, watch, stopAt = null) {
  notice(db, id, channel, text);
  db.prepare(`INSERT OR IGNORE INTO monitor_outbox SELECT id,?,? FROM outbox
    WHERE id=? OR instr(id, ? || ':')=1`).run(watch, stopAt, id, id);
}

function removePending(db, watch) {
  db.prepare("DELETE FROM digest WHERE id IN (SELECT id FROM monitor_digest WHERE watch=?)").run(watch);
  db.prepare("DELETE FROM monitor_digest WHERE watch=?").run(watch);
  db.prepare(`UPDATE outbox SET state='cancelled' WHERE state IN ('pending','scheduled')
    AND id IN (SELECT id FROM monitor_outbox WHERE watch=?)`).run(watch);
}

export function retireMonitor(db, watch, status = "stopped") {
  db.prepare("DELETE FROM watches WHERE id=? AND interval_ms>0").run(watch);
  db.prepare("UPDATE monitor_rules SET status=? WHERE watch=?").run(status, watch);
  removePending(db, watch);
}

export function expireMonitors(db, now = Date.now()) {
  for (const {watch} of db.prepare("SELECT watch FROM monitor_rules WHERE status='active' AND stop_at<=?").all(now))
    atomic(db, () => retireMonitor(db, watch, "expired"));
  db.prepare(`UPDATE outbox SET state='cancelled' WHERE state IN ('pending','scheduled')
    AND id IN (SELECT id FROM monitor_outbox WHERE stop_at<=?)`).run(now);
}

const hasReservationContacts = db => db.prepare(
  "SELECT 1 FROM pragma_table_info('reservation_contacts') WHERE name='monitor_stopped'",
).get();

// Called inside the authenticated inbound message transaction.
export function stopAllMonitors(db, now = Date.now()) {
  db.prepare(`INSERT OR REPLACE INTO meta(id,value)
    SELECT 'monitor-stop-task', CAST(COALESCE(MAX(id),0) AS TEXT) FROM tasks`).run();
  const active = db.prepare("SELECT id FROM watches WHERE interval_ms>0").all();
  for (const {id} of active) retireMonitor(db, id);
  db.prepare(`UPDATE outbox SET state='cancelled' WHERE state IN ('pending','scheduled')
    AND (id GLOB 'event:*:offer' OR id GLOB 'gmail-reconnect:*')`).run();
  let reservations = 0;
  if (hasReservationContacts(db)) {
    const rows = db.prepare(`UPDATE reservation_contacts SET monitor_stopped=1
      WHERE monitor_stopped=0 RETURNING task,reply,until_ms,monitor_until`).all();
    reservations = rows.filter(r => !r.reply && Math.min(r.until_ms, r.monitor_until ?? r.until_ms) > now).length;
    for (const {task} of rows) {
      removePending(db, "reservation:" + task);
      db.prepare(`UPDATE outbox SET state='cancelled' WHERE id IN (?,?)
        AND state IN ('pending','scheduled')`).run("vendor-reply:" + task, "vendor-post:" + task);
    }
  }
  return active.length || reservations
    ? "I’ve stopped background monitoring."
    : "Background monitoring is already off.";
}

export function followReservationReply(db, reference, stopAt, now = Date.now()) {
  if (!hasReservationContacts(db)) return null;
  const rows = db.prepare(`SELECT reference,mail,until_ms,reply FROM reservation_contacts c
    WHERE (? IS NULL OR reference=?) AND until_ms>? AND phase='posted'
    AND NOT EXISTS (SELECT 1 FROM reservation_contacts newer WHERE newer.reference=c.reference AND newer.task>c.task)
    ORDER BY task DESC LIMIT 2`).all(reference ?? null, reference ?? null, now);
  if (rows.length !== 1) return null;
  const row = rows[0];
  const cutoff = Math.min(stopAt ?? row.until_ms, row.until_ms);
  if (!row.reply) db.prepare(`UPDATE reservation_contacts SET monitor_stopped=0, monitor_until=?, next_ms=?
    WHERE reference=? AND mail=?`).run(cutoff, now, row.reference, row.mail);
  return {reference:row.reference, stop_at:new Date(cutoff).toISOString(), already_replied:!!row.reply};
}

export function migrateMonitors(db) {
  atomic(db, () => {
    if (!db.prepare("INSERT OR IGNORE INTO meta VALUES('monitor-migration-v1','1')").run().changes) return;
    for (const row of db.prepare("SELECT * FROM watches WHERE interval_ms>0").all()) {
      const builtIn = [inboxMonitor, "config:inbox-calendar"].includes(row.id);
      setMonitor(db, row.id, builtIn ? "inbox_calendar" : "legacy", null);
      if (!builtIn) retireMonitor(db, row.id, "needs_deadline");
      db.prepare(`INSERT OR IGNORE INTO monitor_legacy_tasks(task)
        SELECT id FROM tasks WHERE request LIKE 'watch-%' AND text=?`).run(row.instruction);
    }
    // The shipped inbox monitor and the known legacy Orto loop can already have
    // orphaned runs even when their original watch row has been removed.
    db.exec(`INSERT OR IGNORE INTO monitor_legacy_tasks(task)
      SELECT id FROM tasks WHERE request LIKE 'watch-%' AND
      (text LIKE 'Calendar invitations with attached ICS files have a dedicated owner subscription.%'
      OR text LIKE 'Check the existing Orto Artisan Pasta TouchBistro reservation chat for a staff reply%');
      INSERT OR IGNORE INTO monitor_cancellations(task)
        SELECT id FROM tasks WHERE id IN (SELECT task FROM monitor_legacy_tasks)
        AND state IN ('working','waiting') AND session IS NOT NULL AND turn IS NOT NULL;
      UPDATE tasks SET state='cancelled',decision=NULL,progress='Background check retired',retry=0
        WHERE id IN (SELECT task FROM monitor_legacy_tasks)
        AND state IN ('queued','working','waiting');
      UPDATE commands SET state='failed' WHERE state='pending' AND task IN (SELECT task FROM monitor_legacy_tasks);
      UPDATE outbox SET state='cancelled' WHERE state IN ('pending','scheduled') AND id GLOB 'gmail-reconnect:*';
      UPDATE outbox SET state='cancelled' WHERE state IN ('pending','scheduled') AND EXISTS (
        SELECT 1 FROM monitor_legacy_tasks AS t WHERE id IN ('result:'||t.task,'task-ack:'||t.task,'milestone:'||t.task)
          OR id GLOB ('result:'||t.task||':*') OR id GLOB ('decision:'||t.task||':*') OR id GLOB ('failure:'||t.task||':*')); `);
  });
}

function queueFinding(db, watch, channel, source, item, revision, note, now) {
  const key = digestKey(watch, source, item, revision);
  db.prepare("INSERT OR IGNORE INTO digest VALUES(?,?,?,?)").run(key, channel, note, now);
  db.prepare("INSERT OR IGNORE INTO monitor_digest VALUES(?,?)").run(key, watch);
}

const providers = {
  gmail: {
    path: "gmail",
    query: (now, cursor) => ({ since: Math.floor((cursor ?? now) / 1000) - 1 }),
    finding(item, cursor, now) {
      const received = Number(item.received);
      if (!Number.isSafeInteger(received) || received <= (cursor ?? now)) return null;
      return { revision: String(received), note: "Important email: " + boundedText(item.title, 160) };
    },
  },
  calendar: {
    path: "google-calendar",
    query: now => ({ from: new Date(now).toISOString(), until: new Date(now + 14 * 86400000).toISOString() }),
    finding(item, cursor, now, previous) {
      const start = item.start?.dateTime || item.start?.date;
      const title = boundedText(item.title, 160);
      if (!item.revision || (!title && !previous)) return null;
      if (item.status === "cancelled")
        return { revision: item.revision, note: previous ? "Calendar event cancelled: " + previous.title : null, title: previous?.title };
      if (typeof start !== "string" || !Number.isFinite(Date.parse(start))) return null;
      const when = item.start.date ? start : formatZonedInstant(start, item.start.timeZone || "UTC", {
        year:"numeric",month:"short",day:"numeric",hour:"numeric",minute:"2-digit",timeZoneName:"short",
      });
      return { revision: item.revision, title, note: "Calendar: " + title + " · " + when };
    },
  },
};

async function fetchItems(api, provider, now, cursor, signal) {
  let page;
  const seen = new Set();
  const items = [];
  do {
    signal.throwIfAborted();
    const response = await api("/api/integrations/" + provider.path + "/monitor-read",
      { ...provider.query(now, cursor), page }, "POST", signal);
    if (!Array.isArray(response.items)) throw Error("Invalid connector response");
    items.push(...response.items);
    page = response.nextPage;
    if (page && (seen.has(page) || seen.size >= 4)) throw Error("Monitor page limit reached");
    if (page) seen.add(page);
  } while (page);
  return items;
}

export function monitorWorker(db, api, clock = Date.now) {
  const running = new Map();
  function stillActive(watch, generation, now = clock()) {
    return db.prepare(`SELECT 1 FROM monitor_rules r JOIN watches w ON w.id=r.watch
      WHERE w.id=? AND r.status='active' AND r.checked=?
      AND (r.stop_at IS NULL OR r.stop_at>?)`).get(watch, generation, now);
  }
  async function check(row, started, signal) {
    for (const [source, provider] of Object.entries(providers)) {
      if (!stillActive(row.id, started) || signal.aborted) return;
      const prior = db.prepare("SELECT cursor FROM monitor_sources WHERE watch=? AND source=?").get(row.id, source);
      const cursor = prior?.cursor ?? (source === "gmail" ? started - 60000 : null);
      try {
        const items = await fetchItems(api, provider, started, cursor, signal);
        atomic(db, () => {
          if (!stillActive(row.id, started) || signal.aborted) return;
          for (const item of items) {
            if (typeof item?.id !== "string" || !item.id || item.id.length > 512) continue;
            const last = db.prepare("SELECT revision FROM monitor_seen WHERE watch=? AND source=? AND item=?").get(row.id, source, item.id);
            const previous = last && JSON.parse(last.revision);
            const finding = provider.finding(item, cursor, started, previous);
            if (!finding || finding.revision === previous?.revision) continue;
            db.prepare("INSERT OR REPLACE INTO monitor_seen VALUES(?,?,?,?,?)")
              .run(row.id, source, item.id, JSON.stringify({revision:finding.revision,title:finding.title}), started);
            // Calendar uses its first successful read as a quiet baseline.
            if (finding.note && (source !== "calendar" || prior?.cursor))
              queueFinding(db, row.id, row.channel, source, item.id, finding.revision, finding.note, started);
          }
          db.prepare("INSERT OR REPLACE INTO monitor_sources VALUES(?,?,?,'ready')").run(row.id, source, started);
          db.prepare("DELETE FROM monitor_seen WHERE watch=? AND source=? AND seen<?")
            .run(row.id, source, started - 30 * 86400000);
        });
      } catch (error) {
        if (stillActive(row.id, started) && !signal.aborted)
          db.prepare("INSERT OR REPLACE INTO monitor_sources VALUES(?,?,?,?)")
            .run(row.id, source, cursor, [401,403,409].includes(error.status) ? "connection" : "unavailable");
      }
    }
  }
  function tick() {
    const now = clock();
    expireMonitors(db, now);
    for (const [id, run] of running) if (!stillActive(id, run.started, now)) run.controller.abort();
    const rows = db.prepare(`SELECT w.*,r.stop_at FROM watches w JOIN monitor_rules r ON w.id=r.watch
      WHERE w.interval_ms>0 AND w.due<=? AND r.status='active' AND r.kind='inbox_calendar'
      AND (r.stop_at IS NULL OR r.stop_at>?) ORDER BY w.due LIMIT 16`).all(now, now);
    for (const row of rows) {
      if (running.has(row.id)) continue;
      const claimed = atomic(db, () => {
        const next = row.due + (Math.floor((now - row.due) / row.interval_ms) + 1) * row.interval_ms;
        if (!db.prepare("UPDATE watches SET due=? WHERE id=? AND due=?").run(next, row.id, row.due).changes) return false;
        db.prepare("UPDATE monitor_rules SET checked=? WHERE watch=?").run(now, row.id);
        return true;
      });
      if (!claimed) continue;
      const controller = new AbortController();
      running.set(row.id, {controller, started:now});
      void check(row, now, controller.signal).finally(() => running.delete(row.id));
    }
  }
  tick.close = () => { for (const run of running.values()) run.controller.abort(); };
  return tick;
}

export function monitorHealth(db) {
  return db.prepare(`SELECT s.source,s.status,s.cursor FROM monitor_sources s
    JOIN watches w ON w.id=s.watch JOIN monitor_rules r ON r.watch=w.id
    WHERE r.kind='inbox_calendar' ORDER BY s.cursor DESC`).all()
    .filter((row, index, rows) => rows.findIndex(other => other.source === row.source) === index);
}
