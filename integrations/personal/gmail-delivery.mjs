import { createHash } from "node:crypto";
import { atomic, notice } from "./assistant.mjs";
import { collectResults, queueResults } from "./results.mjs";
import { deliveryBinding, deliveryRows, protectScheduledOutput } from "./scheduled-jobs.mjs";

const channelNames = new Map([["imessage", "iMessage"], ["whatsapp", "WhatsApp"]]);
const receiptStates = new Set(["sent", "delivered", "read"]);
const finishedStates = new Set([...receiptStates, "failed", "cancelled", "uncertain"]);
const reject = (message, status) => Object.assign(Error(message), { status });
const prefixes = turn => [`result:gmail-${turn}`, `file:gmail-${turn}`, `result:preview:file:gmail-${turn}`];

export function canSendGmailWhatsApp(db, cfg, id, owner) {
  if (!cfg.whatsappSelfChat || (cfg.hosted && db.prepare("SELECT 1 FROM meta WHERE id='hosted-suspended'").get()) ||
      db.prepare("SELECT value FROM meta WHERE id='whatsapp-owner'").get()?.value !== owner) return false;
  const binding = deliveryBinding(db, cfg, "whatsapp");
  return !!binding && !!db.prepare(`SELECT 1 FROM personal_scheduled_outbox p
    JOIN personal_gmail_deliveries d ON d.turn=? AND d.binding=p.binding AND d.channel='whatsapp'
    WHERE p.id=? AND p.binding=? AND d.expires>?`).get(
      id.match(/(?:result|file):gmail-([a-f0-9]{32})(?::|$)/)?.[1] ?? "", id, binding, Math.floor(Date.now()/1000));
}

// These records track delivery of an existing Rust turn. They never start a Personal task.
export function gmailDeliveryQueue(db, cfg, api) {
  db.exec(`CREATE TABLE IF NOT EXISTS personal_gmail_deliveries (
    turn TEXT PRIMARY KEY, session TEXT NOT NULL, request TEXT NOT NULL, binding TEXT NOT NULL,
    expires INTEGER NOT NULL, cursor INTEGER NOT NULL DEFAULT 0, retry INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'pending', channel TEXT NOT NULL DEFAULT 'imessage'
  );
  CREATE INDEX IF NOT EXISTS personal_gmail_delivery_poll ON personal_gmail_deliveries(state,retry);`);
  if (!db.prepare("PRAGMA table_info(personal_gmail_deliveries)").all().some(column => column.name === "channel")) {
    db.exec("ALTER TABLE personal_gmail_deliveries ADD COLUMN channel TEXT NOT NULL DEFAULT 'imessage'");
  }
  const find = db.prepare("SELECT * FROM personal_gmail_deliveries WHERE turn=?");
  const currentBinding = channel => channel === "whatsapp" && !cfg.whatsappSelfChat
    ? null : deliveryBinding(db, cfg, channel);

  function track(data) {
    const channel = data.channel ?? "imessage";
    if (!channelNames.has(channel)) throw reject("Invalid Gmail delivery channel", 400);
    const owner = currentBinding(channel);
    if (!owner) throw reject(`Pair ${channelNames.get(channel)} in Kageha Personal first`, 409);
    if (data.op === "binding") return { binding: owner };
    const { session, request, turn, expires } = data;
    if (data.op !== "track" || !/^gmail-[a-f0-9]{32}$/.test(session ?? "") ||
        !/^gmail-in-[a-f0-9]{32}$/.test(request ?? "") ||
        turn !== createHash("sha256").update(session + ":" + request).digest("hex").slice(0, 32) ||
        !Number.isSafeInteger(expires) || expires > Math.floor(Date.now() / 1000) + 1860) {
      throw reject("Invalid Gmail run", 400);
    }
    if (data.binding !== owner) throw reject("The paired delivery account changed", 409);
    if (expires > Date.now() / 1000) {
      db.prepare(`INSERT OR IGNORE INTO personal_gmail_deliveries(turn,session,request,binding,expires,channel)
        VALUES(?,?,?,?,?,?)`).run(turn, session, request, owner, expires, channel);
    }
    const saved = find.get(turn);
    if (!saved) return { delivery: "failed" };
    if (saved.binding !== owner || saved.channel !== channel || saved.session !== session ||
        saved.request !== request || saved.expires !== expires) {
      throw reject("Gmail delivery does not match the original request", 409);
    }
    if (["pending", "failed"].includes(saved.state)) return { delivery: saved.state };
    const rows = deliveryRows(db, prefixes(turn)).map(row => row.state);
    if (rows.some(state => !finishedStates.has(state))) return { delivery: "pending" };
    if (rows.includes("uncertain")) return { delivery: "uncertain" };
    const sent = rows.filter(state => receiptStates.has(state));
    if (!sent.length) return { delivery: "failed" };
    if (saved.state === "incomplete" || sent.length !== rows.length) return { delivery: "partial" };
    return { delivery: sent.every(state => state !== "sent") ? "delivered" : "sent" };
  }

  let active = false;
  async function tick() {
    if (active) return;
    const now = Math.floor(Date.now() / 1000);
    db.prepare("UPDATE personal_gmail_deliveries SET state='failed' WHERE state='pending' AND expires<=?").run(now);
    const entry = db.prepare(`SELECT * FROM personal_gmail_deliveries WHERE state='pending' AND retry<=?
      ORDER BY retry,rowid LIMIT 1`).get(now);
    if (!entry) return;
    active = true;
    const { channel } = entry;
    const fail = () => db.prepare("UPDATE personal_gmail_deliveries SET state='failed' WHERE turn=?").run(entry.turn);
    try {
      if (entry.binding !== currentBinding(channel)) return fail();
      const page = await api(`/api/sessions/${entry.session}/events?turn_id=${entry.turn}&after_sequence=${entry.cursor}&limit=200&include_live=0`);
      const target = page.turn?.personal_delivery ?? {channel:"imessage",state:page.turn?.imessage_delivery};
      if (page.turn?.request_id !== entry.request || page.turn.turn_id !== entry.turn ||
          page.turn.native_status !== "completed" || target.channel !== channel || target.state !== "pending") {
        return fail();
      }
      const done = page.events.find(event => event.kind === "done" && event.turn_id === entry.turn);
      if (!done) {
        if (!page.has_more || page.next_after <= entry.cursor) return fail();
        db.prepare("UPDATE personal_gmail_deliveries SET cursor=? WHERE turn=?").run(page.next_after, entry.turn);
        return;
      }
      if (done.payload?.status !== "success") return fail();
      const summary = done.payload.message?.trim();
      const files = (await collectResults(api, entry.session, done.payload)).map(file =>
        file.error || done.payload.turn_artifact_hashes?.[file.ref] === file.hash ? file :
          { ref: file.ref, name: file.name, error: "changed after the task completed" });
      if (!summary && !files.some(file => !file.error)) return fail();
      atomic(db, () => {
        if (entry.binding !== currentBinding(channel) || entry.expires <= Date.now() / 1000) return fail();
        const [result, artifacts] = prefixes(entry.turn);
        if (summary) notice(db, result, channel, summary, { source: true });
        queueResults(db, `gmail-${entry.turn}`, channel, files, artifacts, cfg, notice);
        for (const prefix of prefixes(entry.turn)) protectScheduledOutput(db, prefix, entry.binding);
        db.prepare("UPDATE personal_gmail_deliveries SET state=? WHERE turn=?")
          .run(files.some(file => file.error) ? "incomplete" : "queued", entry.turn);
      });
    } catch {
      // The cursor still points at the result if the event or a file could not be fetched.
      db.prepare("UPDATE personal_gmail_deliveries SET retry=? WHERE turn=?")
        .run(Math.floor(Date.now() / 1000) + 5, entry.turn);
    } finally {
      active = false;
    }
  }
  return { track, tick };
}
