import { createHash } from "node:crypto";
import moment from "moment-timezone";

export function initSourceReminders(db) {
  db.exec(`CREATE TABLE IF NOT EXISTS source_reminders (
    id TEXT PRIMARY KEY, source TEXT NOT NULL, slot TEXT NOT NULL, revision INTEGER NOT NULL,
    timezone TEXT NOT NULL, wording TEXT NOT NULL, due INTEGER NOT NULL, session TEXT NOT NULL, cancelled INTEGER DEFAULT 0
  )`);
  if (
    !db
      .prepare("PRAGMA table_info(source_reminders)")
      .all()
      .some((c) => c.name === "notification_text")
  )
    db.exec("ALTER TABLE source_reminders ADD COLUMN notification_text TEXT");
}
function sourceKey(id, slot) {
  return "source:" + createHash("sha256").update(JSON.stringify([id, slot])).digest("hex");
}

export function retireSourceNotice(db, id) {
  // A reminder may have moved from the watch table to the outbox before
  // this source revision arrived. Keep claimed or uncertain delivery evidence.
  db.prepare(`UPDATE outbox SET state='cancelled' WHERE id GLOB ?
    AND state IN ('pending','scheduled') AND receipt IS NULL`).run("watch:" + id + ":*");
}

export function cancelInvitation(db, event) {
  const id = sourceKey(event.id, "day_of");
  // Retain the revision even when Gmail returned the cancellation before the invite.
  const written = db.prepare(`INSERT INTO source_reminders(id,source,slot,revision,timezone,wording,due,session,cancelled)
    VALUES(?,?,'day_of',?,'UTC',?,0,'',1)
    ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,cancelled=1
    WHERE source_reminders.revision<=excluded.revision`)
    .run(id, event.id, event.revision, event.title);
  if (!written.changes) return "That cancellation belongs to an older invitation revision.";
  db.prepare("DELETE FROM watches WHERE id=?").run(id);
  retireSourceNotice(db, id);
  return event.title + " reminder cancelled.";
}

// A newer source revision replaces the pending watch at the same logical slot.
// Keep the row after firing so replaying a sync cannot schedule the old date again.
export function sourceReminder(
  db,
  t,
  args,
  due,
  interval,
  notification = null,
) {
  const source = args.source;
  if (
    typeof source.id !== "string" ||
    !source.id ||
    source.id.length > 500 ||
    !["prepare", "day_of", "follow_up"].includes(source.slot) ||
    typeof source.timezone !== "string" ||
    typeof source.wording !== "string" ||
    !source.wording.trim() ||
    source.wording.length > 1000 ||
    !Number.isSafeInteger(source.revision) ||
    source.revision < 0 ||
    !Number.isSafeInteger(due) ||
    !Number.isSafeInteger(interval) ||
    interval !== 0
  )
    throw Error("Invalid event reminder");
  if (!moment.tz.zone(source.timezone))
    throw Error("Unknown reminder timezone");
  const civil = moment.tz(due, source.timezone).format("YYYY-MM-DD[T]HH:mm");
  if (!args.due.startsWith(civil))
    throw Error("Reminder offset and local timezone disagree");
  const id = sourceKey(source.id, source.slot);
  const prior = db
    .prepare("SELECT revision,due,cancelled FROM source_reminders WHERE id=?")
    .get(id);
  if (prior && prior.revision >= source.revision) {
    if (prior.revision === source.revision && prior.due !== due)
      throw Error("Changed time requires a newer source revision");
    return {
      watch_id: id,
      due: new Date(prior.due).toISOString(),
      revision: prior.revision,
      cancelled: !!prior.cancelled,
    };
  }
  if (prior) retireSourceNotice(db, id);
  db.prepare(
    `INSERT INTO source_reminders(id,source,slot,revision,timezone,wording,due,session,notification_text) VALUES(?,?,?,?,?,?,?,?,?)
    ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,timezone=excluded.timezone,wording=excluded.wording,due=excluded.due,session=excluded.session,notification_text=excluded.notification_text,cancelled=0`,
  ).run(
    id,
    source.id,
    source.slot,
    source.revision,
    source.timezone,
    source.wording,
    due,
    t.session,
    notification,
  );
  db.prepare("INSERT OR REPLACE INTO watches VALUES(?,?,?,?,?)").run(
    id,
    args.instruction,
    due,
    0,
    t.channel,
  );
  return {
    watch_id: id,
    due: new Date(due).toISOString(),
    timezone: source.timezone,
    revision: source.revision,
  };
}
