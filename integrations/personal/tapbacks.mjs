import { readPreferences } from "./continuity.mjs";

const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/i;
const ackId = /^task-ack:(\d+)$/;
const serious = /\b(?:emergency|urgent|hurt|injur(?:y|ed)|hospital|died|death|funeral|grief|scam|fraud|stolen|lawsuit|diagnos\w*|medication|lost my job|bad news)\b/i;
const decision = /^(?:please[ ,]+)?(?:yes|no|approve|deny|confirm|cancel|stop|go ahead|do it|proceed)(?:\b|$)/i;
const ambiguous = /^(?:actually[ ,]+)?(?:that|this|it|can you do (?:that|this|it)|what about (?:that|this|it))[.!?]*$/i;
const withoutEmoji = /\b(?:no|without|don[’']t use) emojis?\b/i;
const investigate = /\b(?:look (?:at|up|into|for)|check|research|investigate|compare|find|search|review|verify|see if)\b/i;
const surprise = /\b(?:guess what|can you believe it|you won.t believe|we unexpectedly won)\b/i;
const warmth = /\b(?:good news|we did it|we got it|it worked|i got the job|thank you|so happy|i.m proud)\b/i;

export function chooseTapback(text) {
  const line = text.trim();
  if (!line || serious.test(line) || decision.test(line) || ambiguous.test(line) || withoutEmoji.test(line) || /^\//.test(line)) return null;
  if (surprise.test(line)) return {type:"custom",custom_emoji:"😮"};
  if (warmth.test(line)) return {type:"love"};
  if (investigate.test(line)) return {type:"custom",custom_emoji:"👀"};
  return {type:"like"};
}

export function initTapbacks(db) {
  db.exec(`CREATE TABLE IF NOT EXISTS imessage_tapbacks(
    ack TEXT PRIMARY KEY, message TEXT NOT NULL UNIQUE, type TEXT NOT NULL, emoji TEXT,
    claimed INTEGER NOT NULL, outcome TEXT NOT NULL
  )`);
}

function pendingContext(db, id, now) {
  const task = ackId.exec(id)?.[1];
  if (!task) return null;
  return db.prepare(`SELECT i.id AS message,b.text AS original FROM tasks t
    JOIN hosted_inbound i ON i.request=t.request JOIN inbox b ON b.id='linq:'||i.id
    JOIN outbox o ON o.id=? AND o.channel='imessage' AND o.state='pending' AND o.retry<=?
    WHERE t.id=? AND t.channel='imessage' AND t.state IN ('queued','working') AND t.decision IS NULL
    AND NOT EXISTS(SELECT 1 FROM outbox r WHERE r.id='result:'||t.id OR r.id GLOB ('decision:'||t.id||':*'))`)
    .get(id,now,Number(task));
}

function finalOnly(db) {
  return readPreferences(db).some(pref => pref.key==="updates" && pref.value==="final only");
}

function acknowledgmentsDisabled(db) {
  return finalOnly(db) || db.prepare("SELECT 1 FROM meta WHERE id='phone-emoji:imessage'").get();
}

export function tapbackFallback(db, id) {
  if (!ackId.test(id) || !db.prepare("SELECT 1 FROM imessage_tapbacks WHERE ack=? AND outcome='rejected'").get(id)) return null;
  return !!pendingContext(db,id,Date.now()) && !acknowledgmentsDisabled(db);
}

export function tapbackOffer(db, id, now = Date.now()) {
  if (!ackId.test(id) || db.prepare("SELECT 1 FROM phone_delivery_times WHERE id=? AND offered IS NOT NULL").get(id)) return {};
  if (acknowledgmentsDisabled(db)) return {cancel:true};
  const incoming = pendingContext(db,id,now);
  if (!incoming) return {cancel:true};
  const reaction = chooseTapback(incoming.original);
  if (!reaction) return {cancel:true};
  if (!uuid.test(incoming.message) || db.prepare("SELECT 1 FROM meta WHERE id='phone-emoji:imessage'").get()) return {};
  const previous = db.prepare("SELECT ack,outcome FROM imessage_tapbacks WHERE message=?").get(incoming.message);
  if (previous) return previous.ack === id && previous.outcome === "rejected" ? {} : {cancel:true};
  return {reaction:{message:incoming.message,...reaction}};
}

export function reconcilingTapback(db, id, now = Date.now()) {
  const row = db.prepare("SELECT message,type,emoji,claimed FROM imessage_tapbacks WHERE ack=? AND outcome='pending'").get(id);
  if (!row) return null;
  if (now - row.claimed >= 30_000) {
    db.prepare("UPDATE imessage_tapbacks SET outcome='uncertain' WHERE ack=?").run(id);
    db.prepare("UPDATE outbox SET state='uncertain' WHERE id=? AND state='reacting'").run(id);
    return null;
  }
  return {message:row.message,type:row.type,...(row.emoji && {custom_emoji:row.emoji}),reconcile:true};
}

// Called by the authenticated hub inside the same transaction as the claim.
export function applyTapback(db, enabled, {id,op}, now = Date.now()) {
  if (typeof id !== "string" || !ackId.test(id)) return {ok:false};
  if (op==="claim") {
    const reaction = enabled && tapbackOffer(db,id,now).reaction;
    if (!reaction) return {claimed:false};
    db.prepare("INSERT INTO imessage_tapbacks VALUES(?,?,?,?,?,'pending')")
      .run(id,reaction.message,reaction.type,reaction.custom_emoji ?? null,now);
    db.prepare("UPDATE outbox SET state='reacting',retry=? WHERE id=?").run(now+5000,id);
    db.prepare("INSERT OR IGNORE INTO phone_delivery_times(id,offered) VALUES(?,?)").run(id,now);
    return {claimed:true,reaction};
  }
  const row = db.prepare("SELECT 1 FROM imessage_tapbacks WHERE ack=? AND outcome='pending'").get(id);
  if (!row) return {ok:true};
  if (op==="recheck") {
    db.prepare("UPDATE outbox SET retry=? WHERE id=?").run(now+4000,id);
    return {ok:true};
  }
  if (!["accepted","rejected","uncertain"].includes(op)) return {ok:false};
  db.prepare("UPDATE imessage_tapbacks SET outcome=? WHERE ack=?").run(op,id);
  if (op==="rejected") {
    db.prepare("DELETE FROM phone_delivery_times WHERE id=?").run(id);
    db.prepare("UPDATE outbox SET state='pending',retry=0,text='I’ll take a look.' WHERE id=?").run(id);
    if (tapbackFallback(db,id) !== true)
      db.prepare("UPDATE outbox SET state='cancelled' WHERE id=?").run(id);
  } else {
    db.prepare("UPDATE outbox SET state=? WHERE id=?").run(op==="accepted" ? "sent" : "uncertain",id);
  }
  return {ok:true};
}
