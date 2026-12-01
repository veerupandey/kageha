import { continuityEnabled, eventPreparation } from "./continuity.mjs";
import { createHash } from "node:crypto";
import {initSourceReminders,retireSourceNotice,sourceReminder} from "./source-reminders.mjs";
import { initDialogue } from "./vendor-dialogue.mjs";
import { atomic, notice, watch } from "./assistant.mjs";
import { followReservationReply, retireMonitor, setMonitor } from "./monitors.mjs";

export function initActions(db) {
  initDialogue(db);
  initSourceReminders(db);
  db.exec(`CREATE TABLE IF NOT EXISTS calls(id TEXT PRIMARY KEY, task INTEGER, channel TEXT, phone TEXT,
    message TEXT, status TEXT, sid TEXT, answer TEXT);
    CREATE TABLE IF NOT EXISTS reveals(id TEXT PRIMARY KEY, task INTEGER, channel TEXT,path TEXT,status TEXT);
    CREATE TABLE IF NOT EXISTS action_receipts(id TEXT PRIMARY KEY, result TEXT);
    UPDATE calls SET status='uncertain' WHERE status='dispatching';`);
}

function key(...parts) {
  return createHash("sha256")
    .update(JSON.stringify(parts))
    .digest("hex")
    .slice(0, 24);
}
// The admitted turn can call its first tool before the gateway has persisted
// its turn ID. Derive the same ID from its request, including on recovery.
export function activeTaskForTurn(db,session,turn) {
  const rows=db.prepare("SELECT * FROM tasks WHERE session=? AND state IN ('working','waiting','queued')").all(session);
  return rows.find(t=>createHash("sha256").update(session+":"+t.request).digest("hex").slice(0,32)===turn);
}
export function action(db,cfg,{session,turn,id,action,arguments:args},booking=null) {
  const t=activeTaskForTurn(db,session,turn);
  if(!t || !id || !args) throw Error("Unknown personal task");
  const reference = "P-" + (booking ? key("vendor",booking.errand,booking.revision) : key(turn,id));
  if (action === "personal_status")
    return {
      calls: db
        .prepare("SELECT id,phone,status,answer FROM calls WHERE task=?")
        .all(t.id),
      files: db
        .prepare("SELECT id,path,status FROM reveals WHERE task=?")
        .all(t.id),
      watches: db
        .prepare(
          "SELECT w.id,w.instruction,w.due,w.interval_ms,r.stop_at FROM watches w LEFT JOIN monitor_rules r ON r.watch=w.id WHERE w.id LIKE ?",
        )
        .all("task:" + t.id + ":%"),
      mac_connected:
        Date.now() -
          Number(
            db.prepare("SELECT value FROM meta WHERE id='mac-seen'").get()
              ?.value || 0,
          ) <
        30000,
    };
  return atomic(db, () => {
    const prior = db
      .prepare("SELECT result FROM action_receipts WHERE id=?")
      .get(reference);
    if (prior) {
      if(booking){
        const call=db.prepare("SELECT phone,message,status FROM calls WHERE id=?").get(reference);
        if(call?.phone!==args.phone || call.message!==args.message)throw Error("An earlier vendor call needs reconciliation");
        return {id:reference,status:call.status};
      }
      return JSON.parse(prior.result);
    }
    let result;
    if (action === "personal_digest") {
      if (
        typeof args.note !== "string" ||
        !args.note.trim() ||
        args.note.length > 1500
      )
        throw Error("Provide a bounded digest item");
      db.prepare("INSERT OR IGNORE INTO digest VALUES(?,?,?,?)").run(
        key(t.channel, args.note.trim()),
        t.channel,
        args.note.trim(),
        Date.now(),
      );
      result = { queued: true };
    } else if (action === "personal_follow_up") {
      if (eventPreparation(db,t)) {
        result = { status: "managed", message: "The invitation already owns this appointment reminder." };
      } else if (args.cancel_id) {
        const ownSource=cfg.hosted && db.prepare("SELECT id FROM source_reminders WHERE id=? AND session=?").get(args.cancel_id,t.session);
        if (ownSource) {
          db.prepare("UPDATE source_reminders SET cancelled=1 WHERE id=?").run(args.cancel_id);
          retireSourceNotice(db,args.cancel_id);
        }
        if (!ownSource && !String(args.cancel_id).startsWith("task:" + t.id + ":"))
          throw Error("Unknown follow-up");
        const stored = db.prepare("SELECT interval_ms FROM watches WHERE id=?").get(args.cancel_id);
        if (stored?.interval_ms) retireMonitor(db, args.cancel_id);
        else db.prepare("DELETE FROM watches WHERE id=?").run(args.cancel_id);
        result = { cancelled: !!stored };
      } else {
        const stoppedThrough = Number(db.prepare("SELECT value FROM meta WHERE id='monitor-stop-task'").get()?.value || 0);
        if (t.id <= stoppedThrough && (args.monitor || args.interval_minutes))
          throw Error("Monitoring was stopped. A new owner request is needed to start a monitor.");
        const stopAt = args.stop_at == null ? null : Date.parse(args.stop_at);
        if (stopAt !== null && (!Number.isSafeInteger(stopAt) || stopAt <= Date.now() ||
            typeof args.stop_at !== "string" || !/(Z|[+-]\d\d:\d\d)$/i.test(args.stop_at)))
          throw Error("Provide a future monitoring cutoff with timezone");
        if (args.monitor === "reservation_reply") {
          if (args.source || args.reservation_ref != null && !/^[A-Za-z0-9-]{3,48}$/.test(args.reservation_ref))
            throw Error("Use the matching restaurant confirmation number");
          result = followReservationReply(db, args.reservation_ref, stopAt);
          if (!result) throw Error("Find the existing restaurant chat or ask which reservation to monitor");
          db.prepare("INSERT INTO action_receipts VALUES(?,?)").run(reference, JSON.stringify(result));
          return result;
        }
        const due = Date.parse(args.due),
          interval = (args.interval_minutes ?? 0) * 60000;
        if (
          typeof args.instruction !== "string" ||
          args.instruction.length > 8000 ||
          !Number.isSafeInteger(due) || due < Date.now() ||
          typeof args.due !== "string" ||
          !/(Z|[+-]\d\d:\d\d)$/i.test(args.due)
        )
          throw Error(
            "Provide a future time with timezone and a bounded instruction",
          );
        const wid = "task:" + t.id + ":" + reference;
        if (cfg.hosted && args.source) result=sourceReminder(db,t,args,due,interval);
        else {
          if (interval && (args.monitor !== "inbox_calendar" || stopAt === null || stopAt <= due))
            throw Error("Recurring checks require a supported monitor and a cutoff after the first check");
          if (!interval && (args.monitor || stopAt !== null))
            throw Error("Use a one-time due date or a recurring monitor with a cutoff");
          watch(db, wid, args.instruction, due, interval, t.channel);
          result = { watch_id: wid, due: new Date(due).toISOString() };
          if (interval) {
            setMonitor(db, wid, args.monitor, stopAt);
            result.stop_at = new Date(stopAt).toISOString();
          }
        }
      }
    } else {
      let detail;
      if (action === "personal_call") {
        if (
          !/^\+[1-9]\d{6,14}$/.test(args.phone) ||
          typeof args.message !== "string" ||
          !args.message.trim() ||
          args.message.length > 1500
        )
          throw Error(
            "An E.164 phone number and a question of at most 1500 characters are required",
          );
        const facts = args.facts ?? {};
        if(typeof facts !== "object" || Array.isArray(facts) || Object.entries(facts).some(([k,v])=>
          !["name","party","service"].includes(k) || typeof v!=="string" || !v.trim() || v.length>160)) throw Error("Invalid vendor call details");
        const authorized = booking?.authorized===true || !continuityEnabled(db,t.channel) && !Object.keys(facts).length && (cfg.callRules || []).some(
          (r) => r.phone === args.phone && r.message === args.message,
        );
        result = {
          id: reference,
          status: authorized ? "authorized" : "awaiting_owner",
        };
        db.prepare(
          "INSERT INTO calls(id,task,channel,phone,message,status) VALUES(?,?,?,?,?,?)",
        ).run(
          reference,
          t.id,
          t.channel,
          args.phone,
          args.message,
          result.status,
        );
        detail = "Call " + args.phone + " and say: " + args.message;
        if(cfg.hosted){
          db.prepare("INSERT INTO call_briefs VALUES(?,?)").run(reference,JSON.stringify(facts));
          for(const [k,v] of Object.entries(facts))detail+="\n"+k+": "+v;
          detail+="\nAsk for confirmation and bring changed terms back to me.";
        }
      } else if (action === "personal_reveal") {
        if (
          typeof args.path !== "string" ||
          !args.path.startsWith("/") ||
          /[\x00-\x1f]/.test(args.path) ||
          args.path.length > 4096
        )
          throw Error("Provide an absolute Mac path");
        result = { id: reference, status: "awaiting_owner" };
        db.prepare("INSERT INTO reveals VALUES(?,?,?,?,?)").run(
          reference,
          t.id,
          t.channel,
          args.path,
          result.status,
        );
        detail = "Reveal in Finder: " + args.path;
      } else throw Error("Unknown action");
      if (result.status === "awaiting_owner")
        notice(
          db,
          "pending:" + reference,
          t.channel,
          "#" +
            t.id +
            " " +
            detail +
            "\nReply approve #" +
            t.id +
            " " +
            reference +
            " or deny #" +
            t.id +
            " " +
            reference +
            ".",
        );
    }
    db.prepare("INSERT INTO action_receipts VALUES(?,?)").run(
      reference,
      JSON.stringify(result),
    );
    return result;
  });
}

export function decideAction(db, text) {
  const match = /^(approve|deny)\s+#(\d+)\s+(P-[a-f0-9]{24})[.!]?$/i.exec(
    text.trim(),
  );
  if (!match) return null;
  const [, op, task, id] = match;
  for (const table of ["calls", "reveals"]) {
    const r = db
      .prepare("SELECT status FROM " + table + " WHERE id=? AND task=?")
      .get(id, Number(task));
    if (!r) continue;
    const status = op.toLowerCase() === "approve" ? "authorized" : "denied";
    if (r.status === "awaiting_owner")
      db.prepare(
        "UPDATE " +
          table +
          " SET status=? WHERE id=? AND status='awaiting_owner'",
      ).run(status, id);
    return (
      "#" +
      task +
      " action " +
      (r.status === "awaiting_owner" ? status : r.status) +
      "."
    );
  }
  return "No matching personal action.";
}
