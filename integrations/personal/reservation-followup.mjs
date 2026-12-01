import { createHash } from "node:crypto";
import { continuityEnabled } from "./continuity.mjs";
import moment from "moment-timezone";
import { setTimeout as sleep } from "node:timers/promises";
import { atomic, cancelAck, notice } from "./assistant.mjs";
import {
  clean,
  matchesOriginal,
  reservationIntent,
  reservationMail,
  redactChatLinks,
} from "./reservation-mail.mjs";
import { addedPosts, sameName, withVendorChat } from "./reservation-chat.mjs";
import { monitorNotice } from "./monitors.mjs";

const past = (p) => p.cancelled || p.incomplete || !p.reference;
const unique = (xs) => [...new Set(xs)];

export function reservationFollowup(db, cfg, api, desk, options = {}) {
  db.exec(`CREATE TABLE IF NOT EXISTS reservation_contacts(
    reference TEXT NOT NULL, mail TEXT NOT NULL, task INTEGER NOT NULL, channel TEXT NOT NULL,
    baseline TEXT NOT NULL, message TEXT NOT NULL, phase TEXT NOT NULL, proof TEXT,
    until_ms INTEGER NOT NULL, next_ms INTEGER NOT NULL, reply TEXT,
    PRIMARY KEY(reference,mail))`);
  const columns = db.prepare("PRAGMA table_info(reservation_contacts)").all();
  if (!columns.some(c => c.name === "monitor_stopped"))
    db.exec("ALTER TABLE reservation_contacts ADD COLUMN monitor_stopped INTEGER NOT NULL DEFAULT 0");
  if (!columns.some(c => c.name === "monitor_until"))
    db.exec("ALTER TABLE reservation_contacts ADD COLUMN monitor_until INTEGER");
  const clock = options.now || Date.now;
  const zone = cfg.timezone || "America/Vancouver";
  const browser = options.browser || ((url, op, signal) => withVendorChat(url, cfg, op, signal));
  const readMail = async (signal) => {
    const messages = new Map();
    const seen = new Set();
    let page;
    do {
      signal?.throwIfAborted();
      const result = await api("/api/integrations/gmail/reservation-mail", page ? { page } : {}, "POST", signal);
      for (const raw of result.messages) {
        const item = reservationMail(raw);
        if (item) messages.set(item.id, item);
      }
      page = result.nextPage;
      if (result.more || (page && seen.has(page))) throw Error("Mailbox search incomplete");
      seen.add(page);
    } while (page);
    return [...messages.values()];
  };

  async function match(task, messages) {
    const requestedRef =
      /\b(?:confirmation|reservation)\s*(?:number|no\.)?\s*#\s*([a-z0-9-]+)/i.exec(task.text)?.[1];
    const candidates = [];
    const records = desk
      ? (await desk({ op: "list" })).errands.filter(
          (e) => e.kind === "dinner" && e.state === "confirmed",
        )
      : [];
    const originals = messages.filter(
      (m) => m.original && !past(m) && (!requestedRef || requestedRef === m.reference),
    );
    const named = originals.filter((m) => task.text.toLowerCase().includes(m.vendor.toLowerCase()));
    for (const record of records) {
      const { events } = await desk({ op: "history", errand: record.id });
      for (const m of named.length ? named : originals)
        if (matchesOriginal(m, record, events, zone)) candidates.push({ m, record });
    }
    if (!desk) for (const m of named) candidates.push({ m, record: null });
    const refs = unique(candidates.map((c) => c.m.reference));
    const recordsMatched = unique(candidates.map((c) => c.record?.id));
    if (refs.length !== 1 || recordsMatched.length !== 1) return null;
    const { m, record } = candidates[0];
    // A named recipient must belong to this reservation even when the desk has only one.
    const addressed = /\b(?:with|contact|message|ask|text)\s+(?:(?:the|our)\s+)?([\p{L}’'-]+)/giu;
    if (
      reservationIntent(task.text) === "contact" &&
      ![...task.text.matchAll(addressed)].some(
        ([, who]) =>
          /^(?:restaurant|staff|team)$/i.test(who) ||
          m.vendor.toLowerCase().split(/\s+/).includes(who.toLowerCase()),
      )
    )
      return null;
    const otherRecipient =
      /\b(?:confirm with|verify with|contact|ask)\s+(?:the\s+)?([\p{L}’'-]+)/giu;
    if (
      [...task.text.matchAll(otherRecipient)].some(
        ([, who]) =>
          !["restaurant", "staff", "team", ...m.vendor.toLowerCase().split(/\s+/)].includes(
            who.toLowerCase(),
          ),
      )
    )
      return null;
    const related = messages
      .filter((x) => x.vendor === m.vendor && (x.reference === m.reference || !x.reference))
      .sort((a, b) => b.received - a.received);
    if (
      !related.length ||
      !related[0].reference ||
      (related[1]?.received === related[0].received && related[1].id !== related[0].id)
    )
      return null;
    return { mail: related[0], record };
  }

  const saved = (m) =>
    db
      .prepare("SELECT * FROM reservation_contacts WHERE reference=? AND mail=?")
      .get(m.reference, m.id);
  function result(task, text, state = "success", session = null) {
    atomic(db, () => {
      cancelAck(db, task.id);
      db.prepare("UPDATE tasks SET state=?,progress=?,session=COALESCE(?,session) WHERE id=?").run(
        state,
        text,
        session,
        task.id,
      );
      notice(db, "result:" + task.id, task.channel, text);
    });
  }
  function inspect(view, mail) {
    const date = moment.tz(view.date, "dddd, MMMM D, YYYY", "en", true, zone);
    if (
      clean(view.vendor).toLowerCase() !== mail.vendor.toLowerCase() ||
      !date.isValid() ||
      !view.posts.some((p) => sameName(p.author, mail.name))
    )
      throw Error("Reservation identity mismatch");
    const day = date.format("ddd, MMM D");
    const when = moment
      .tz(view.date + " " + view.clock, "dddd, MMMM D, YYYY h:mm A", "en", true, zone)
      .valueOf();
    const agrees = day === mail.date && view.clock === mail.clock && view.guests === mail.guests;
    const owner = view.posts.find((p) => sameName(p.author, mail.name)).author;
    return {
      agrees,
      when,
      owner,
      summary: agrees
        ? `${mail.vendor}’s email and booking page show ${view.clock} on ${day} for ${view.guests}. Confirmation #${mail.reference}.`
        : `The email shows ${mail.date} at ${mail.clock} for ${mail.guests}. The booking page shows ${day} at ${view.clock} for ${view.guests}.`,
    };
  }

  function reconcile(mail, row, view) {
    const delta = addedPosts(JSON.parse(row.baseline), view.posts);
    if (!delta) return null;
    const outgoing = delta.filter((p) => sameName(p.author, mail.name) && p.text === row.message);
    if (outgoing.length !== 1) return null;
    // Only a restaurant-authored entry is a staff reply. System and diner entries have their own author.
    const staff = delta.find(
      (p) =>
        sameName(p.author, mail.vendor) &&
        !sameName(p.author, mail.name) &&
        view.posts.indexOf(p) > view.posts.indexOf(outgoing[0]),
    );
    db.prepare(
      "UPDATE reservation_contacts SET phase='posted',proof=? WHERE reference=? AND mail=?",
    ).run(JSON.stringify(outgoing[0]), mail.reference, mail.id);
    return { post: outgoing[0], staff };
  }

  async function handle(task) {
    const intent = db
      .prepare("SELECT mode FROM reservation_requests WHERE task=?")
      .get(task.id)?.mode;
    if (
      !intent ||
      !["imessage", "whatsapp", "sms"].includes(task.channel) ||
      task.turn ||
      task.media
    )
      return false;
    let mail,
      record,
      summary = "";
    try {
      const candidate = await match(task, await readMail());
      if (!candidate) {
        result(
          task,
          "I couldn’t match one current email to your original reservation. Which restaurant and confirmation number should I check?",
          "unverified",
        );
        return true;
      }
      ({ mail, record } = candidate);
      if (past(mail)) {
        result(
          task,
          mail.cancelled
            ? mail.vendor + " sent a cancellation notice for this reservation."
            : "I found the email, but couldn’t verify its reservation details or chat link.",
          "unverified",
        );
        return true;
      }
      summary = `${mail.vendor}’s email lists ${mail.date} at ${mail.clock} for ${mail.guests}. Confirmation #${mail.reference}.`;
      await browser(mail.link, async (page) => {
        const view = await page.read();
        const details = inspect(view, mail);
        summary = details.summary;
        if (details.agrees && record) {
          const note = `${mail.vendor} — ${view.date} at ${view.clock} for ${view.guests} guests. Confirmation #${mail.reference}.`;
          if (record.confirmation !== note)
            await desk({
              op: "verify_existing",
              owner: true,
              errand: record.id,
              revision: record.revision,
              key: "verified-mail:" + record.id + ":" + mail.id,
              source: "gmail:" + mail.id,
              note,
              quote: note,
            });
        }
        const requested =
          /(?:moved|rescheduled|changed)(?:\s+[^.!?]{0,90}?)?\s+to\s+(\d{1,2})(?::(\d{2}))?\s*([ap]\.?m\.?)?\b/i.exec(
            task.text,
          );
        const expected =
          requested &&
          Number(requested[1]) +
            ":" +
            (requested[2] || "00") +
            (requested[3] ? " " + requested[3].toUpperCase().replaceAll(".", "") : "");
        const differs =
          expected && expected !== mail.clock && expected !== mail.clock.split(" ")[0];
        if (differs) summary += " You mentioned " + expected + ".";
        if (intent === "inspect") {
          result(task, summary, "success", record?.session);
          return;
        }
        if (details.when <= clock()) {
          result(task, summary + " The reservation time has passed.", "success", record?.session);
          return;
        }
        let row = saved(mail);
        const message =
          details.agrees && !differs
            ? `Hello, could you please confirm the existing table for ${mail.guests} under ${details.owner} on ${mail.date} at ${mail.clock}? Thank you.`
            : `Hello, could you clarify the current date, time and party size for the existing reservation under ${details.owner}? ${differs ? "We expected " + expected + "." : "The email and booking page differ."} Thank you.`;
        if (!row && db.prepare("SELECT 1 FROM reservation_contacts WHERE task=?").get(task.id))
          throw Error("The original contact attempt belongs to a different revision");

        const requiresApproval = continuityEnabled(db, task.channel) ||
          !!db.prepare("SELECT 1 FROM personal_contact_decisions WHERE task=?").get(task.id);
        const proposal = "R-" + createHash("sha256")
          .update(JSON.stringify([mail.reference,mail.id,message,details.when])).digest("hex").slice(0,24);
        const approved = () => db.prepare("SELECT 1 FROM personal_contact_decisions WHERE task=? AND proposal=? AND state='approved'")
          .get(task.id,proposal);
        if (!row && requiresApproval && !approved()) {
          atomic(db, () => {
            const previous = db.prepare("SELECT proposal,state FROM personal_contact_decisions WHERE task=?").get(task.id);
            if (previous?.proposal === proposal && previous.state === "denied") return;
            if (previous && previous.proposal !== proposal) {
              db.prepare("UPDATE outbox SET state='cancelled' WHERE id=? AND state IN ('pending','scheduled')")
                .run("decision:"+task.id+":"+previous.proposal);
            }
            cancelAck(db,task.id);
            db.prepare("INSERT OR REPLACE INTO personal_contact_decisions VALUES(?,?,'pending')").run(task.id,proposal);
            db.prepare("UPDATE tasks SET state='waiting',progress=?,decision=? WHERE id=?")
              .run("Waiting for approval to contact " + mail.vendor,
                JSON.stringify({action:"reservation_contact",approval_id:proposal,detail:message}),task.id);
            notice(db,"decision:"+task.id+":"+proposal,task.channel,
              summary + "\nMay I send this in the restaurant’s chat?\n“" + message + "”\nReply approve #" + task.id + " " + proposal + " or deny #" + task.id + " " + proposal + ".");
          });
          return;
        }
        if (!row) {
          await page.send(message, async () => {
            const current = await page.read();
            const fresh = inspect(current, mail);
            if (requiresApproval && (!approved() || !db.prepare("SELECT 1 FROM tasks WHERE id=? AND state IN ('queued','working')").get(task.id)))
              throw Error("Contact approval is no longer current");
            if (fresh.when <= clock()) throw Error("Reservation time has passed");
            if (
              current.date !== view.date ||
              fresh.summary !== details.summary ||
              fresh.owner !== details.owner
            )
              throw Error("Reservation changed");
            return !!db
              .prepare(
                `INSERT OR IGNORE INTO reservation_contacts(reference,mail,task,channel,baseline,message,phase,until_ms,next_ms,monitor_stopped)
              VALUES(?,?,?,?,?,?,'dispatching',?,?,EXISTS(SELECT 1 FROM meta WHERE id='monitor-stop-task'))`,
              )
              .run(
                mail.reference,
                mail.id,
                task.id,
                task.channel,
                JSON.stringify(current.posts),
                message,
                details.when,
                clock() + 60000,
              ).changes;
          });
          db.prepare(
            "UPDATE reservation_contacts SET phase='returned' WHERE reference=? AND mail=? AND task=? AND phase='dispatching'",
          ).run(mail.reference, mail.id, task.id);
          row = saved(mail);
        }
        if (!row) throw Error("Send was not reserved");
        let evidence;
        for (let i = 0; i < 6; i++) {
          evidence = reconcile(mail, row, await page.read());
          if (evidence) break;
          if (i < 5) await sleep(options.recheckMs ?? 500);
        }
        if (!evidence) throw Error("Chat outcome uncertain");
        const staff = evidence.staff;
        const status = staff
          ? " " + mail.vendor + " replied: “" + redactChatLinks(staff.text.slice(0, 600)) + "”"
          : " Your question is in the restaurant chat. No staff reply yet.";
        if (staff)
          db.prepare("UPDATE reservation_contacts SET reply=? WHERE mail=? AND reference=?").run(
            JSON.stringify(staff),
            mail.id,
            mail.reference,
          );
        result(task, summary + status, "success", record?.session);
      });
    } catch {
      const row =
        (mail && saved(mail)) ||
        db.prepare("SELECT * FROM reservation_contacts WHERE task=?").get(task.id);
      const reason = row
        ? "I can’t verify the message in the chat yet. I’ll check again without sending another."
        : mail
          ? "I couldn’t verify the restaurant chat. I haven’t sent a message."
          : "I couldn’t verify the latest reservation email. I haven’t contacted the restaurant.";
      result(task, [summary, reason].filter(Boolean).join(" "), "unverified", record?.session);
    }
    return true;
  }

  let running;
  function eligible(row) {
    return db.prepare(`SELECT 1 FROM reservation_contacts WHERE reference=? AND mail=?
      AND monitor_stopped=0 AND reply IS NULL AND MIN(until_ms,COALESCE(monitor_until,until_ms))>?`)
      .get(row.reference, row.mail, clock());
  }
  async function poll() {
    if (running) {
      if (!eligible(running.row)) running.controller.abort();
      return;
    }
    const row = db
      .prepare(
        `SELECT *, MIN(until_ms,COALESCE(monitor_until,until_ms)) AS cutoff FROM reservation_contacts
          WHERE reply IS NULL AND monitor_stopped=0 AND cutoff>? AND next_ms<=? ORDER BY next_ms LIMIT 1`,
      )
      .get(clock(), clock());
    if (!row) return;
    const controller = new AbortController();
    running = {row,controller};
    try {
      db.prepare("UPDATE reservation_contacts SET next_ms=? WHERE reference=? AND mail=?").run(
        clock() + 120000,
        row.reference,
        row.mail,
      );
      const all = await readMail(controller.signal);
      const mail = all.find((m) => m.id === row.mail && m.reference === row.reference);
      if (
        !eligible(row) ||
        !mail ||
        past(mail) ||
        all.some((m) => m.reference === row.reference && m.received > mail.received)
      )
        return;
      await browser(mail.link, async (page) => {
        const view = await page.read();
        const details = inspect(view, mail);
        if (details.when <= clock() || !details.agrees) return;
        atomic(db, () => {
          if (!eligible(row) || controller.signal.aborted) return;
          const proof = reconcile(mail, row, view);
          if (!proof) return;
          if (row.phase !== "posted") {
            const text = "Your message is visible in the " + mail.vendor + " chat.";
            db.prepare(
              "UPDATE tasks SET state='success',progress=? WHERE id=? AND state='unverified'",
            ).run(text, row.task);
          }
          if (proof.staff) {
            db.prepare("UPDATE reservation_contacts SET reply=? WHERE reference=? AND mail=?").run(
              JSON.stringify(proof.staff),
              row.reference,
              row.mail,
            );
            monitorNotice(
              db,
              "vendor-reply:" + row.task,
              row.channel,
              mail.vendor + " replied: “" + redactChatLinks(proof.staff.text.slice(0, 600)) + "”",
              "reservation:" + row.task,
              row.cutoff,
            );
          } else if (row.phase !== "posted")
            monitorNotice(
              db,
              "vendor-post:" + row.task,
              row.channel,
              "Your message is visible in the " + mail.vendor + " chat. No staff reply yet.",
              "reservation:" + row.task,
              row.cutoff,
            );
        });
      }, controller.signal);
    } catch {
      /* Next poll is read-only and retains the original deadline. */
    } finally {
      running = undefined;
    }
  }
  return { handle, poll };
}
