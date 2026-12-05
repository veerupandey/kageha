import { isTaskHandoffDelivery } from "./task-handoff.mjs";
import { connectionLabel, connectionLink, connectionRecovery, deskConnections, initConnectionRecovery, requestedConnectionRetry, retrySavedConnection } from "./connections.mjs";
import { applyTapback, initTapbacks, reconcilingTapback, tapbackFallback, tapbackOffer } from "./tapbacks.mjs";
import { continuityEnabled, eventPreparation, finalSlideResendAllowed, preferenceSignal, quotedTask, readPreferences, removePreference, savedFinalVideo, setPreference, workRun } from "./continuity.mjs";
import { reservationIntent } from "./reservation-mail.mjs";
import { projectFocus } from "./topic-routing.mjs";
import { closedCreativeBrowserReply as closedBrowserStatus } from "./public-creative.mjs";
// Private tenant gateway. Public routing and phone verification live in the Rust hub.
import { appointmentPreparationIntent, eventFollows } from "./event-follows.mjs";
import { ownerFileLink } from "./results.mjs";
import { holdVideoReference, quotedVideoReference, submitVideoReference, videoReferenceStatus } from "./media-recovery.mjs";
import { decodeFiles } from "./message-media.mjs";
import { isSearchControl, searchClickUrl } from "./booking-search.mjs";
import { checkoutAuthorization, checkoutReview, checkoutUrl, checkoutObservation, proposalMatches, proposalNarrative, sameCheckout, contactMatches, requiredConsent, checkoutStopReply, checkoutStopRequested, isCheckoutApproval } from "./booking-checkout.mjs";
import { bookingEvidenceNamesVendor, bookingScript, matchesApprovedCheckout, matchesBookingDetails, matchesBookingTime, matchesSubmittedBooking } from "./booking-terms.mjs";
import { matchesBookingOutcome } from "./booking-outcome.mjs";
import { matchBookingReceiptMail } from "./booking-receipt-mail.mjs";
import {
  invitationMessage,
  scheduleInvitation,
} from "./invitation-message.mjs";
import { action, activeTaskForTurn } from "./actions.mjs";
import { initSourceReminders } from "./source-reminders.mjs";
import path from "node:path";
import mimeTypes from "mime-types";
import { atomic, markOffered, notice, receive, referenceAffirmative, requestId, reservationRequest, watch } from "./assistant.mjs";
import { expireMonitors, inboxMonitor, monitorHealth, retireMonitor, setMonitor, stopMonitoring } from "./monitors.mjs";
import { formatZonedInstant } from "./zoned-time.mjs";

const fail = (message, status = 400) =>
  Object.assign(Error(message), { status });
const controlOps = new Set(["pause", "resume", "change", "cancel"]);
const stateOps = new Set([
  "open",
  "observe",
  "decision",
  "submit",
  "confirm",
  "cancelled",
  "unavailable",
]);
const reconciliationRetryDelays = [120000,300000];
const reconciliationOutcomes = new Set(["confirm","cancelled","unavailable"]);

// A clock answer can be shorter than a complete booking instruction.
const timeOfDay = "(?:[01]?\\d|2[0-3]):[0-5]\\d(?:\\s*[ap]\\.?m\\.?)?";
const timePreference = new RegExp(
  "^(?:please |at )?(" + timeOfDay + "|(?:1[0-2]|[1-9])(?:\\s*[ap]m|(?= or )))" +
  "(?: or (" + timeOfDay + "|(?:1[0-2]|[1-9])\\s*[ap]m))?" +
  "(?:[, ]+(?:please|both are fine(?:,? choose whichever is available(?: and book)?)?))?[.!]?$", "i",
);

const bookingDate = "(?:today|tomorrow|tonight|(?:(?:this|next) )?(?:Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday|weekend)|" +
  "(?:January|February|March|April|May|June|July|August|September|October|November|December) [0-3]?\\d(?:st|nd|rd|th)?(?:,? \\d{4})?|\\d{4}-\\d{2}-\\d{2})";
const exactClock = `(?:${timeOfDay}|(?:1[0-2]|[1-9])\\s*[ap]\\.?m\\.?|noon|midnight)`;
const bookingClock = `(?:${exactClock}|(?:at|after|before|around|by) (?:${exactClock}|[01]?\\d|2[0-3]))`;
const bookingWindow = new RegExp(`^(?:(?:on )?${bookingDate}(?: (?:${bookingClock}|morning|afternoon|evening))?|${bookingClock}(?: (?:on )?${bookingDate})?)$`,"i");
const guestCount = "(?:[1-9]\\d?|one|two|three|four|five|six|seven|eight|nine|ten)";
const bookingParty = new RegExp(`^(?:(?:party of |party size (?:is |to )?)${guestCount}|(?:for )?${guestCount} (?:guests?|people|of us))$`,"i");
const bookingBudget = /^(?:(?:(?:keep|set|change|lower|raise) (?:the )?)?budget (?:(?:is|of|to|under|at most|up to|no more than) )?|(?:under|at most|up to|no more than) )(?:(?:CAD\s*\$?|\$)\d+(?:\.\d{2})?|\d+(?:\.\d{2})? CAD)$/i;

function bareBookingCorrection(text) {
  const detail = text.replace(/^(?:actually[, ]+|(?:can|could|would) you (?:please )?|please )*/i,"")
    .replace(/^(?:(?:make|move|reschedule|change) (?:it|that)(?: to)?|I can only (?:do|go|come|make it|be there)) +/i,"")
    .replace(/[, ]+please[.!?]*$/i,"")
    .replace(/[,.; ]+(?:and )?keep (?:everything else|the rest|the same budget)(?: unchanged)?[.!?]*$/i,"")
    .replace(/[.!?]+$/,"").trim();
  return detail.split(/\s+and\s+|[,;](?!\s*\d{4}\b)\s*/i).every(part =>
    bookingWindow.test(part) || bookingParty.test(part) || bookingBudget.test(part));
}

const bookingContext = /\b(?:book|restaurant|reservation|appointment|table|reschedule)\b/i;

function claimsVendorOutcome(message) {
  const outcome = /\b(?:you(?:['’]re| are) all set|(?:your|the) table is yours|secured (?:you |your |the |a )+(?:table|reservation)|booked|confirmed|cancelled|canceled|reserved|rescheduled|(?:moved|changed|updated)\s+(?:(?:the|your|my)\s+)?(?:it|appointment|reservation|booking|table|haircut|time slot)|(?:appointment|reservation|booking|table|haircut|time slot)\s+(?:(?:has been|was|is)\s+)?(?:moved|changed|updated))\b/gi;
  const negated = /\b(?:not|never|if|haven['’]t|hasn['’]t|hadn['’]t|didn['’]t|wasn['’]t|isn['’]t|aren['’]t|couldn['’]t)(?:\s+(?:been|yet|actually|been officially|officially|successfully|booked or|reserved or))*\s*$/i;
  for (const match of message.matchAll(outcome)) {
    const before = message.slice(Math.max(0, match.index - 96), match.index);
    if (match[0].toLowerCase() === "booked" && /\bfully\s+$/i.test(before)) continue;
    if (!negated.test(before)) return true;
  }
  return false;
}

export function hostedDesk(db, cfg, api, instagram = null, receivePhone = input => receive(db,input), emailApi = api, handoff = null) {
  initConnectionRecovery(db);
  const h = cfg.hosted;
  const endpoint = new URL(h.instance);
  if (
    endpoint.protocol !== "http:" ||
    endpoint.hostname !== "127.0.0.1" ||
    h.token?.length < 32 ||
    !h.token ||
    [cfg.toolToken, cfg.backendToken, cfg.bridgeToken].includes(h.token) ||
    !/^https:\/\/[^/?#]+$/.test(h.origin) ||
    cfg.sharePort ||
    cfg.shareOrigin ||
    cfg.quickShareTunnel ||
    cfg.agentBackend
  )
    throw Error(
      "Hosted profiles require a private instance, distinct credential, HTTPS owner origin and private artifacts",
    );
  db.exec(`CREATE TABLE IF NOT EXISTS hosted_receipts(receipt TEXT PRIMARY KEY, state TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS hosted_inbound(id TEXT PRIMARY KEY,request TEXT NOT NULL UNIQUE);
    CREATE TABLE IF NOT EXISTS hosted_owner_requests(request TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS hosted_errand_channels(errand INTEGER PRIMARY KEY, channel TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS hosted_reconciliation_tasks(task INTEGER PRIMARY KEY, errand INTEGER NOT NULL,
      revision INTEGER NOT NULL, session TEXT NOT NULL, attempt INTEGER NOT NULL, created INTEGER NOT NULL,
      UNIQUE(errand,revision,attempt));
    CREATE TABLE IF NOT EXISTS hosted_browser_submissions(errand INTEGER,revision INTEGER,approval TEXT NOT NULL,PRIMARY KEY(errand,revision));
    CREATE TABLE IF NOT EXISTS hosted_checkout_stops(errand INTEGER,revision INTEGER,approval TEXT NOT NULL,PRIMARY KEY(errand,revision));
    CREATE TABLE IF NOT EXISTS hosted_checkout_dispatches(approval TEXT PRIMARY KEY,task INTEGER NOT NULL,turn TEXT NOT NULL,target TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS hosted_checkout_mail(errand INTEGER NOT NULL,revision INTEGER NOT NULL,approval TEXT NOT NULL,
      reference TEXT NOT NULL COLLATE NOCASE,valid INTEGER NOT NULL DEFAULT 1,next_check INTEGER NOT NULL DEFAULT 0,
      authorization TEXT,PRIMARY KEY(errand,revision));
    CREATE INDEX IF NOT EXISTS hosted_checkout_mail_reference ON hosted_checkout_mail(reference);
    CREATE TABLE IF NOT EXISTS hosted_calls(call TEXT PRIMARY KEY,errand INTEGER NOT NULL,revision INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS hosted_usage(turn TEXT PRIMARY KEY,model_calls INT,input_tokens INT,output_tokens INT);
    CREATE TABLE IF NOT EXISTS hosted_call_usage(call TEXT PRIMARY KEY,seconds INTEGER);
    CREATE TABLE IF NOT EXISTS hosted_confirmations(outbox TEXT PRIMARY KEY,vendor_at INTEGER,delivered_at INTEGER);
    CREATE TABLE IF NOT EXISTS hosted_outcomes(turn TEXT PRIMARY KEY,note TEXT NOT NULL,queued INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS hosted_prompts(outbox TEXT PRIMARY KEY,errand INTEGER,revision INTEGER,note TEXT);
    CREATE TABLE IF NOT EXISTS hosted_errand_replies(outbox TEXT PRIMARY KEY,errand INTEGER NOT NULL,revision INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS hosted_checkout_offers(errand INTEGER,revision INTEGER,form TEXT NOT NULL,PRIMARY KEY(errand,revision));
    CREATE TABLE IF NOT EXISTS hosted_checkout_consents(errand INTEGER,revision INTEGER,control TEXT,PRIMARY KEY(errand,revision,control));
    CREATE TABLE IF NOT EXISTS hosted_controls(key TEXT PRIMARY KEY, reply TEXT NOT NULL)`);
  db.prepare("INSERT OR IGNORE INTO meta VALUES('meter-start',?)").run(
    String(Date.now()),
  );
  initTapbacks(db);
  const reactionsEnabled = cfg.imessageTapbacks === true;
  const follows = eventFollows(db, cfg, api);
  const referenceApproval = db.prepare(`SELECT original.receipt FROM personal_reference_approval_status s
    JOIN outbox status ON status.id=s.outbox AND status.channel='imessage'
    JOIN tasks t ON t.id=s.task AND t.channel='imessage' AND t.state='waiting'
    JOIN outbox original ON original.id='decision:'||s.task||':'||s.approval AND original.channel='imessage'
    WHERE ((? IS NOT NULL AND status.id=?) OR (? IS NOT NULL AND status.receipt=?))
    AND status.state IN ('delivered','read') AND original.state IN ('delivered','read')
    AND original.receipt IS NOT NULL AND json_extract(t.decision,'$.action')='attach_past_files'
    AND json_extract(t.decision,'$.approval_id')=s.approval`);
  const deliveredReferenceApproval = db.prepare(`SELECT prompt.receipt FROM outbox shown
    LEFT JOIN personal_reference_approval_status status ON status.outbox=shown.id
    JOIN outbox prompt ON prompt.channel=shown.channel
      AND prompt.id=COALESCE('decision:'||status.task||':'||status.approval,shown.id)
    JOIN hosted_receipts shown_receipt ON shown_receipt.receipt=shown.receipt AND shown_receipt.state='delivered'
    JOIN hosted_receipts prompt_receipt ON prompt_receipt.receipt=prompt.receipt AND prompt_receipt.state='delivered'
    JOIN phone_delivery_times shown_time ON shown_time.id=shown.id
    JOIN phone_delivery_times prompt_time ON prompt_time.id=prompt.id
    JOIN tasks t ON t.channel=prompt.channel AND t.state='waiting' AND t.session IS NOT NULL AND t.turn IS NOT NULL
      AND json_extract(t.decision,'$.action')='attach_past_files'
      AND (prompt.id='decision:'||t.id||':'||json_extract(t.decision,'$.approval_id')
        OR prompt.id GLOB 'decision:'||t.id||':'||json_extract(t.decision,'$.approval_id')||':confirm-*')
    WHERE shown.channel='imessage' AND shown.receipt=?
      AND shown.state IN ('delivered','read') AND prompt.state IN ('delivered','read')
      AND shown_time.delivered<=? AND prompt_time.delivered<=?
      AND NOT EXISTS (SELECT 1 FROM personal_work_runs r JOIN personal_work w ON w.id=r.work
        WHERE r.task=t.id AND r.revision<>w.revision)`);
  const pendingReferenceApproval = db.prepare(`SELECT 1 FROM tasks t
    WHERE t.channel='imessage' AND t.state='waiting' AND json_extract(t.decision,'$.action')='attach_past_files'
      AND (? IS NULL OR EXISTS (
        SELECT 1 FROM outbox o LEFT JOIN personal_reference_approval_status s ON s.outbox=o.id
        WHERE o.channel=t.channel AND o.receipt=? AND (
          o.id='decision:'||t.id||':'||json_extract(t.decision,'$.approval_id')
          OR s.task=t.id AND s.approval=json_extract(t.decision,'$.approval_id')))) LIMIT 1`);
  const appointmentOptionTime = instant => formatZonedInstant(instant,cfg.timezone || "UTC",{
    weekday:"short",month:"short",day:"numeric",
    hour:"numeric",minute:"2-digit",timeZoneName:"short",
  });
  initSourceReminders(db);
  const sourceDeliveryGate = `(o.id NOT GLOB 'watch:source:${"?".repeat(64)}:*' OR EXISTS(
    SELECT 1 FROM source_reminders r
    WHERE r.id=substr(o.id,length('watch:')+1,length('source:')+64) AND coalesce(r.cancelled,0)=0 AND
    (o.id='watch:'||r.id||':'||r.due OR o.id GLOB 'watch:'||r.id||':'||r.due||':*')))`;
  const eventDeliveryGate = `(o.id NOT LIKE 'event:%:due:%' OR EXISTS(
    SELECT 1 FROM event_notices n JOIN followed_events e ON e.id=n.event
    LEFT JOIN event_calendar_bindings c ON c.event=e.id WHERE n.outbox=o.id AND e.state='following'
    AND ((e.source IS NULL AND c.event IS NULL) OR e.id IN (SELECT value FROM json_each(?)))))`;
  const downloadDeliveryGate = `(o.id NOT GLOB 'download:file:*' OR EXISTS(
    SELECT 1 FROM result_delivery delivery JOIN result_files file ON file.id=delivery.file
    LEFT JOIN personal_work_runs run ON run.task=file.task LEFT JOIN personal_work work ON work.id=run.work
    WHERE delivery.id=substr(o.id,length('download:')+1)
      AND (run.task IS NULL OR run.revision=work.revision)))`;
  const readyEventIds = () => JSON.stringify(follows.readyReminderEvents());
  async function desk(payload) {
    const r = await fetch(new URL("/desk", endpoint), {
      method: "POST",
      redirect: "error",
      headers: {
        authorization: "Bearer " + h.token,
        "content-type": "application/json",
      },
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(4000),
    });
    if (!r.ok) throw fail((await r.json()).error, r.status);
    return r.json();
  }
  function finalVideoDeliveryAllowed(id) {
    const original = id.startsWith("download:") ? id.slice("download:".length) : id;
    if (!original.startsWith("resend:")) return true;
    const scoped = db.prepare(`SELECT r.task,s.file FROM result_request_scopes s JOIN result_requests r ON r.id=s.request
      WHERE s.kind='final-video' AND r.channel='imessage'
      AND ?='resend:'||s.request||':'||substr(s.file,instr(s.file,':')+1)`).get(original);
    if (!scoped) return true;
    const result = savedFinalVideo(db,"imessage",{id:scoped.task});
    return result?.task.id === scoped.task && result.files.includes(scoped.file);
  }
  function messageReceipt({ id, receipt, state }) {
    if (!["sent", "failed", "delivered", "uncertain"].includes(state))
      throw fail("Invalid receipt");
    return atomic(db, () => {
      if (receipt && state !== "sent") {
        db.prepare(
          "INSERT INTO hosted_receipts VALUES(?,?) ON CONFLICT(receipt) DO UPDATE SET state=CASE WHEN state='delivered' THEN state ELSE excluded.state END",
        ).run(receipt, state);
      }
      if (id)
        db.prepare(
          "UPDATE outbox SET state=?,receipt=? WHERE id=? AND channel='imessage' AND state='pending'",
        ).run(state, receipt ?? null, id);
      if (receipt)
        db.prepare(
          "UPDATE outbox SET state=COALESCE((SELECT state FROM hosted_receipts WHERE receipt=?),state) WHERE channel='imessage' AND receipt=?",
        ).run(receipt, receipt);
      if (id || receipt) {
        const file = db.prepare(`SELECT o.id,f.id AS file,f.name,f.task FROM outbox o JOIN result_delivery d ON d.id=o.id
          JOIN result_files f ON f.id=d.file WHERE o.channel='imessage' AND o.state='failed' AND (o.id=? OR o.receipt=?)`).get(id ?? null, receipt ?? null);
        // A failed automatic attachment may arrive after a correction. An
        // explicitly requested resend already names the version to deliver.
        const work = file?.id.startsWith("file:") && workRun(db,file.task);
        if (file && (!work || work.revision===work.run_revision) && finalVideoDeliveryAllowed(file.id) &&
            finalSlideResendAllowed(db,"imessage",file.id)) notice(db, "download:" + file.id,"imessage","Messages couldn’t deliver " + file.name +
          " as an attachment. You can open it here: " + h.origin + "/api/personal/files/" + ownerFileLink(file.file,h.token));
      }
      if (receipt)
        db.prepare(
          "UPDATE hosted_confirmations SET delivered_at=COALESCE(delivered_at,unixepoch()) WHERE outbox IN (SELECT id FROM outbox WHERE receipt=? AND state='delivered')",
        ).run(receipt);
      return { ok: true };
    });
  }
  async function controls(v, key, viaChat = false, bookingUpdate = null, replyChannel = bookingUpdate?.channel || "imessage") {
    if (
      !controlOps.has(v.op) &&
      !(viaChat && v.op === "approve") &&
      !["remember", "forget", "mute"].includes(v.op)
    )
      throw fail("Unknown owner command");
    const updatesErrand = controlOps.has(v.op) || v.op === "approve";
    const prior = db
      .prepare("SELECT reply FROM hosted_controls WHERE key=?")
      .get(key);
    if (prior) return JSON.parse(prior.reply);
    const payload = {
      op: v.op,
      errand: v.errand,
      revision: v.revision,
      note: v.note || v.op,
      preference: v.preference,
      muted: v.muted,
      key,
      owner: true,
    };
    if (v.op === "change" && (!v.note?.trim() || v.note.length > 1000))
      throw fail("Describe the change");
    const result = await desk(payload);
    const response = result;
    if (v.op === "mute")
      db.prepare("INSERT OR REPLACE INTO meta VALUES('mute-digest',?)").run(
        v.muted ? "1" : "0",
      );
    if (updatesErrand) {
      const record = (await desk({ op: "list", errand: v.errand })).errands[0];
      atomic(db, () => {
        const task = db
          .prepare(
            "SELECT * FROM tasks WHERE session=? AND state IN ('working','queued','waiting') ORDER BY id DESC LIMIT 1",
          )
          .get(record.session);
        const msg =
          "Owner request for " +
          record.kind +
          " errand " +
          v.errand +
          " (" +
          v.op +
          "): " +
          payload.note + (v.op === "approve"
            ? "\nProceed with exactly these terms. Use this same errand and proposal when recording the submission. Ask again only if the terms change. Report success only after matching vendor confirmation."
            : "") + (bookingUpdate
            ? "\nContinue in this errand’s existing restaurant booking tab. Keep the original booking details unless changed by this owner update: " +
              record.request + ". Set and verify the guest count on the booking form before checking the requested time. " +
              "A time selector is a search filter. Report availability only after seeing a matching slot. " +
              "Ask for approval of the exact final terms before submission. Report a booking only with vendor confirmation."
            : "");
        if (task && (v.op === "pause" || result.state === "cancelled")) {
          db.prepare(
            "INSERT OR IGNORE INTO commands(id,task,kind,text,state) VALUES(?,?,'cancel',?,'pending')",
          ).run(key, task.id, msg);
          if (!task.turn && task.state === "queued")
            db.prepare(
              "UPDATE tasks SET state='cancelled' WHERE id=? AND state='queued'",
            ).run(task.id);
        } else if (v.op !== "pause" && result.state !== "cancelled") {
          const channel = bookingUpdate?.channel || "imessage";
          if (bookingUpdate?.channel)
            db.prepare("INSERT OR REPLACE INTO hosted_errand_channels VALUES(?,?)").run(record.id, channel);
          if (task) {
            db.prepare(
              "INSERT OR IGNORE INTO commands(id,task,kind,text,decision) VALUES(?,?,?,?,?)",
            ).run(key, task.id, bookingUpdate?.time ? "booking_time" : "steer", msg, bookingUpdate?.time ? task.decision : null);
          }
          else
            db.prepare(
              "INSERT OR IGNORE INTO tasks(request,text,channel,session) VALUES(?,?,?,?)",
            ).run(requestId(key), msg, channel, record.session);
        }
      });
    }
    atomic(db, () => {
      db.prepare("INSERT OR IGNORE INTO hosted_controls VALUES(?,?)").run(
        key,
        JSON.stringify(response),
      );
      if (viaChat && v.op !== "approve")
        notice(
          db,
          key,
          replyChannel,
          bookingUpdate ? bookingUpdate.ack : updatesErrand
            ? "Updated errand " +
                v.errand +
                ". Its status is " +
                result.state.replaceAll("_", " ") +
                "."
            : "Saved.",
        );
    });
    return response;
  }
  function focusedBookingCandidates(channel, rows) {
    if (channel !== "imessage" || !continuityEnabled(db,channel)) return rows;
    const focus = db.prepare(`SELECT coalesce(p.session,t.session) AS session FROM personal_topic_focus f
      JOIN personal_work w ON w.id=f.work JOIN tasks t ON t.id=w.current_task
      LEFT JOIN personal_topics p ON p.work=f.work WHERE f.channel=?`).get(channel);
    return focus ? rows.filter(row=>focus.session && row.session === focus.session) : rows;
  }
  async function bookingChange(id, channel, text, quotedReceipt) {
    const time = timePreference.exec(text);
    const guests = /^(?:for )?([1-9]\d?) (?:guests?|people|of us)(?:,? please)?[.!]?$/i.exec(text);
    if (time || guests) {
      const rows = (await desk({ op: "list" })).errands.filter(e =>
        !["paused", "cancelled", "confirmed"].includes(e.state));
      let candidates = quotedReceipt ? rows : focusedBookingCandidates(channel, rows);
      if (quotedReceipt) {
        const ref = db.prepare("SELECT id FROM outbox WHERE channel=? AND receipt=?").get(channel,quotedReceipt);
        const linked = ref && db.prepare("SELECT errand FROM hosted_errand_replies WHERE outbox=?").get(ref.id);
        const taskId = /^(?:decision|result|task-ack):(\d+):?/.exec(ref?.id || "")?.[1];
        const session = taskId && db.prepare("SELECT session FROM tasks WHERE id=?").get(taskId)?.session;
        candidates = rows.filter(e => e.id === linked?.errand || (session && e.session === session));
      }
      const dinner = candidates.filter(e => e.kind === "dinner");
      if (dinner.length && candidates.length > 1) {
        notice(db,"choice:" + id,channel,"Which booking should I update? Reply to its message with the change.");
        return {ok:true};
      }
      if (dinner.length === 1) {
        const record = dinner[0];
        if (record.state === "reconciling" || record.state === "cancel_requested" || record.confirmation) {
          notice(db,"progress:" + id,channel,"I’ll keep the existing reservation request in place while its status is checked.");
          return {ok:true};
        }
        const preferred = time ? time.slice(1).filter(Boolean).join(" or ") : guests[1];
        const note = time ? "Preferred time: " + preferred : "Party size: " + preferred + " guests";
        const ack = time ? "I’ll check " + preferred + " for the same table." : "I’ll check the same table for " + preferred + ".";
        return controls({op:"change",errand:record.id,revision:record.revision,note}, "chat:" + id,true,{time:!!time,ack,channel});
      }
    }
    return null;
  }
  async function quotedBookingStop(id, text, receipt) {
    if (typeof receipt !== "string" || !/^(?:cancel|stop)(?:\s+(?:it|that|task))?[.!]?$/i.test(text)) return null;
    const linked = db.prepare(`SELECT DISTINCT p.errand FROM hosted_errand_replies p JOIN outbox o ON o.id=p.outbox
      JOIN hosted_confirmations confirmation ON confirmation.outbox=p.outbox
      WHERE o.channel='imessage' AND o.receipt=? AND o.state IN ('delivered','read') LIMIT 2`).all(receipt);
    if (linked.length !== 1) return null;
    const [{errand}] = linked;
    let reply = "I couldn’t verify the status of errand #" + errand + ".";
    try {
      const [record] = (await desk({op:"list",errand})).errands;
      const cancel = "To request cancellation, reply “Cancel errand #" + errand + "”.";
      if (record?.id === errand) {
        if (record.state === "confirmed" && record.confirmation) reply = checkoutStopReply({state:"confirmed",errand});
        else if (record.state === "reconciling")
          reply = "I’m still checking whether the vendor accepted this request. If it’s confirmed, reply “Cancel errand #" + errand + "” to request cancellation.";
        else if (record.state === "cancelled") reply = "Errand #" + errand + " is already cancelled.";
        else reply = cancel;
      }
    } catch {}
    return atomic(db,()=>{
      const result = {reply};
      db.prepare("INSERT OR IGNORE INTO hosted_controls VALUES(?,?)").run("chat:"+id,JSON.stringify(result));
      notice(db,"ack:"+id,"imessage",reply);
      return result;
    });
  }
  async function proposalReply(id, channel, text, receipt) {
    if (!receipt || !/^(?:yes(?: please)?|no(?: thanks)?)[.!]?$/i.test(text)) return null;
    const prompt = db.prepare(`SELECT p.* FROM hosted_prompts p
      JOIN outbox o ON p.outbox=o.id WHERE o.channel=? AND o.receipt=?
      AND o.state IN ('sent','delivered','read')`).get(channel,receipt);
    if (!prompt) return null;
    const key = "chat:" + id;
    const handled = db.prepare("SELECT reply FROM hosted_controls WHERE key=?").get(key);
    if (handled) return JSON.parse(handled.reply);
    const row = (await desk({op:"list",errand:prompt.errand})).errands[0];
    if (row?.revision !== prompt.revision || row.state !== "needs_decision") {
      notice(db,"expired:" + id,channel,"That proposal has changed. Reply to the latest proposal.");
      return {ok:true};
    }
    const yes = /^yes/i.test(text);
    return controls({
      op: yes ? "approve" : "pause",
      errand: row.id,
      revision: row.revision,
      note: (yes ? "Owner approved: " : "Owner declined: ") + prompt.note,
    }, key, true, null, channel);
  }
  function connectionRetry(id, channel, text, receipt, latestReceipt) {
    const retry = requestedConnectionRetry(text,!!receipt);
    if (!retry) return null;
    if (retry.latest) receipt = latestReceipt;
    const quoted = receipt && quotedTask(db,channel,receipt,requestId("linq:"+receipt));
    if ((receipt || retry.requireNotice) && !quoted) return null;
    const key = "chat:" + id;
    return atomic(db,()=>{
      const handled = db.prepare("SELECT reply FROM hosted_controls WHERE key=?").get(key);
      if (handled) return JSON.parse(handled.reply);
      if (db.prepare("SELECT 1 FROM inbox WHERE id=?").get(id)) return null;
      let noticeEvidence = null;
      if (retry.requireNotice) {
        const result = "result:"+quoted.id;
        const matched = db.prepare(`SELECT text FROM outbox WHERE channel=? AND receipt=? AND state IN ('delivered','read')
          AND (id=? OR instr(id,?)=1)`).get(channel,receipt,result,result+":");
        if (!matched) return null;
        const activeWork = retry.latest ? projectFocus(db,channel) : null;
        if (retry.latest && !activeWork) return null;
        noticeEvidence = {text:matched.text,origin:h.origin,activeWork};
      }
      const saved = retrySavedConnection(db,channel,retry.connector,quoted?.id,noticeEvidence);
      if (!saved) return null;
      const reply = saved.multipleScopes
        ? "This lookup uses more than one connection. Open the link for the one you want to continue."
        : saved.ambiguous
        ? "I have more than one saved lookup. Reply directly to the connection message for the one you want to continue."
        : saved.running ? "I’m already continuing that saved request."
          : saved.checkingCalendar ? "I’ll check Google Calendar access now. If it’s available, I’ll continue the saved lookup here."
          : "I’ll check " + new Intl.ListFormat("en").format(saved.connectors.map(connectionLabel)) +
            " and continue the saved request when access is ready.";
      const result = {ok:true};
      db.prepare("INSERT INTO hosted_controls VALUES(?,?)").run(key,JSON.stringify(result));
      db.prepare("INSERT OR IGNORE INTO inbox VALUES(?,?,?,?)").run(id,channel,text,reply);
      notice(db,"ack:"+id,channel,reply);
      return result;
    });
  }
  async function whatsappInbox(input) {
    if (input.document || input.media || !continuityEnabled(db,"whatsapp")) return null;
    db.prepare("INSERT OR IGNORE INTO hosted_owner_requests VALUES(?)").run(requestId(input.id));
    const text = input.text.trim();
    let receipt = input.quotedReceipt;
    if (!receipt && /^(?:yes(?: please)?|no(?: thanks)?)[.!]?$/i.test(text)) {
      const last = db.prepare(`SELECT o.receipt,t.delivered FROM outbox o
        LEFT JOIN phone_delivery_times t ON t.id=o.id WHERE o.channel='whatsapp'
        AND o.state NOT IN ('cancelled','failed') ORDER BY o.rowid DESC LIMIT 1`).get();
      if (last?.delivered && input.messageTime + 999 >= last.delivered &&
          input.messageTime <= Date.now() + 5000) receipt = last.receipt;
    }
    const handled = connectionRetry(input.id,"whatsapp",text,input.quotedReceipt) ||
      await proposalReply(input.id,"whatsapp",text,receipt) ||
      await bookingChange(input.id,"whatsapp",text,input.quotedReceipt);
    if (handled)
      db.prepare("INSERT OR IGNORE INTO inbox VALUES(?,'whatsapp',?,?)").run(input.id,text,"Handled");
    return handled;
  }
  async function prepareInboxAppointment(task, authorization) {
    const pending = db.prepare("SELECT * FROM personal_event_discovery WHERE request=?").get(task.request);
    if (!pending || eventPreparation(db,task)) return null;
    const identity = pending.selection && JSON.parse(pending.selection);
    if (identity && !identity.authorizationId)
      return {reply:"That appointment search is out of date. Ask me to find the invitation again so I can verify the current Gmail sign-in."};
    if (authorization && identity?.authorizationId && identity.authorizationId !== authorization)
      return {authorizationChanged:true,selectionChanged:true};
    const stillCurrent = () => {
      const match = db.prepare("SELECT state,turn FROM tasks WHERE id=?").get(task.id);
      const work = workRun(db,task.id);
      return ["queued","working"].includes(match?.state) && !match.turn &&
        (!work || work.revision === work.run_revision);
    };
    let candidates;
    try {
      ({candidates} = await follows.discoverPreparation({text:task.text,eventId:pending.quoted_event,identity,authorization}));
    } catch (error) {
      if (!stillCurrent()) return {stale:true};
      if (![401,403,409].includes(error.status)) throw error;
      if (authorization) return {authorizationChanged:true,selectionChanged:error.appointmentSelectionChanged === true};
      if (error.status===409 && identity?.authorizationId)
        return {reply:"The Gmail sign-in changed since I showed those appointments. Ask me to find the current invitation again."};
      const recovery = connectionRecovery(db,task.id,"gmail");
      return {reply:"Connect Gmail here so I can find the invitation and finish this request. " +
        connectionLink(h.origin,"gmail",recovery.token)};
    }
    return atomic(db, () => {
      if (!stillCurrent()) return {stale:true};
      if (eventPreparation(db,task)) return null;
      if (!candidates.length) return {reply:identity || pending.quoted_event
        ? "I couldn’t verify that appointment in Gmail. Forward its latest invitation and any prep document here."
        : "I couldn’t verify an upcoming appointment in recent Gmail invitations. Forward the invitation and any prep document here."};
      if (candidates.length > 1) {
        const choices = candidates.slice(0,5).map(({event,authorizationId})=>({organizer:event.organizer,uid:event.uid,authorizationId}));
        db.prepare("UPDATE personal_event_discovery SET choices=? WHERE request=?").run(JSON.stringify(choices),task.request);
        const labels = candidates.slice(0,choices.length).map(({event},index)=>
          "Appointment #" + task.id + "-" + (index+1) + " — " + event.title + " · " +
          (Number.isFinite(event.startMs) && !event.ambiguity ? appointmentOptionTime(event.startMs) : "time needs confirmation"));
        return {noticeId:"appointment-choice:"+task.id,reply:"Which appointment should I use? Reply with its appointment number.\n" + labels.join("\n") +
          (candidates.length > choices.length ? "\nIf yours isn’t listed, forward its invitation here." : "")};
      }
      const [selected] = candidates;
      const now = Date.now();
      if (selected.event.cancelled) return {reply:"The organizer cancelled " + selected.event.title + ".\n" + selected.source};
      if (selected.event.ambiguity) return {reply:selected.event.ambiguity + "\n" + selected.source};
      if (selected.event.startMs <= now) return {reply:"That invitation is for an appointment that has already passed. Forward the current one here.\n" + selected.source};
      const accepted = follows.prepareInbox(selected,task.text,now);
      if (!accepted) return {reply:"The appointment changed while I was checking it. Forward the latest organizer invitation so I can verify it."};
      db.prepare("INSERT INTO personal_event_preparations VALUES(?,?,?)").run(task.request,accepted.event,accepted.invitation);
      db.prepare("INSERT INTO personal_event_preparation_mail VALUES(?,?)").run(task.request,JSON.stringify(accepted.gmailMessages));
      if (accepted.preparationSource?.id) db.prepare(`INSERT INTO personal_event_preparation_attempts
        (request,message,revision) VALUES(?,?,?)`).run(task.request,accepted.preparationSource.id,accepted.preparationSource.revision);
      return null;
    });
  }
  function appointmentChoice(text,id) {
    const match = /^appointment\s+#(\d{1,12})-([1-5])[.!]?$/i.exec(text);
    if (!match) return null;
    return atomic(db, () => {
      const taskId = Number(match[1]);
      const candidate = db.prepare(`SELECT d.request,d.choices FROM personal_event_discovery d JOIN tasks t ON t.request=d.request
        WHERE t.id=? AND t.channel='imessage' AND t.state='unverified' AND t.turn IS NULL
        AND d.selection IS NULL AND d.choices IS NOT NULL`).get(taskId);
      const work = workRun(db,taskId);
      const selected = candidate && JSON.parse(candidate.choices)[Number(match[2])-1];
      const available = selected && (!work || work.revision === work.run_revision);
      if (available) {
        db.prepare("UPDATE personal_event_discovery SET selection=?,choices=NULL WHERE request=?").run(JSON.stringify(selected),candidate.request);
        db.prepare("UPDATE tasks SET state='queued',retry=0,attempts=0,progress=NULL WHERE id=?").run(taskId);
        db.prepare("DELETE FROM outbox WHERE id=? AND state='pending'").run("appointment-choice:"+taskId);
      } else notice(db,"ack:"+id,"imessage","That appointment choice is no longer available. Forward the current invitation here.");
      db.prepare("INSERT OR IGNORE INTO hosted_controls VALUES(?,?)").run("chat:"+id,'{"ok":true}');
      return {ok:true};
    });
  }
  async function inbox(v) {
    if (
      v.sender !== cfg.ownerPhone ||
      typeof v.id !== "string" ||
      v.id.length > 100
    )
      throw fail("Unknown sender", 403);
    const id = "linq:" + v.id;
    const continued = await handoff?.reply({
      id,channel:"imessage",text:v.text,quotedReceipt:v.reply,files:v.files,
    },suspended());
    if (continued != null) return {reply:continued};
    if (typeof v.text === "string" && !v.files?.length && stopMonitoring(v.text))
      return {reply:receive(db,{id,channel:"imessage",text:v.text})};
    const binaryApproval = typeof v.text === "string" && !v.files?.length &&
      /^(?:yes(?: please)?|approve|no(?: thanks)?|deny)[.!]?$/i.test(v.text.trim());
    const referenceYes = typeof v.text === "string" && !v.files?.length && referenceAffirmative.test(v.text.trim());
    const latestConnectorRetry = !v.reply && !v.files?.length && typeof v.text === "string" &&
      requestedConnectionRetry(v.text.trim(),false)?.latest;
    let retryReceipt;
    // A free-standing answer belongs only to the last message on this owner's
    // private line. Persist its binding so a webhook retry cannot change it.
    const bindingKey = "imessage-reply:" + v.id;
    const retryBinding = "imessage-connector-retry:" + v.id;
    const impliedReceipt = atomic(db, () => {
      const firstArrival = db.prepare("INSERT OR IGNORE INTO hosted_inbound VALUES(?,?)").run(v.id, requestId(id));
      if (!firstArrival.changes) {
        const binding = db.prepare("SELECT value FROM meta WHERE id=?");
        if (latestConnectorRetry) retryReceipt = binding.get(retryBinding)?.value;
        return binding.get(bindingKey)?.value;
      }
      const latest = db.prepare(`SELECT o.rowid AS seq,o.id,o.receipt,o.state,o.text,t.delivered FROM outbox o
        LEFT JOIN phone_delivery_times t ON t.id=o.id WHERE o.channel='imessage'
        AND o.state NOT IN ('cancelled','failed') AND NOT EXISTS(
          SELECT 1 FROM imessage_tapbacks a WHERE a.ack=o.id AND a.outcome!='rejected')
        ORDER BY o.rowid DESC LIMIT 1`).get();
      if (!latest) return;
      const previous = db.prepare("SELECT value FROM meta WHERE id='imessage-consumed-seq'").get();
      db.prepare("INSERT OR REPLACE INTO meta VALUES('imessage-consumed-seq',?)").run(String(Math.max(latest.seq, Number(previous?.value || 0))));
      const sent = Date.parse(v.sentAt);
      const repeated = /^(decision:\d+:[^:]+):confirm-[\w-]+$/.exec(latest.id);
      if (repeated && !v.reply && !v.files?.length && /^(yes|approve|no|deny)[.!]?$/i.test(v.text.trim()) &&
          Number.isFinite(sent) && sent <= Date.now()+5000) {
        // A reply can cross a repeat of the exact same question in transit.
        // An intervening message (including a later delivery of an older prompt) breaks this binding.
        const receipt = db.prepare(`SELECT o.receipt FROM outbox o JOIN phone_delivery_times d ON d.id=o.id
          WHERE o.channel='imessage' AND (o.id=? OR instr(o.id,?)=1) AND o.receipt IS NOT NULL AND d.delivered<=?
          AND NOT EXISTS (SELECT 1 FROM outbox other LEFT JOIN phone_delivery_times x ON x.id=other.id
            WHERE other.channel=o.channel AND other.state NOT IN ('failed','cancelled')
            AND NOT EXISTS(SELECT 1 FROM imessage_tapbacks a WHERE a.ack=other.id AND a.outcome!='rejected')
            AND (other.rowid>o.rowid OR x.delivered>=d.delivered)
            AND other.id!=? AND instr(other.id,?)!=1)
          ORDER BY d.delivered DESC LIMIT 1`).get(repeated[1],repeated[1]+":confirm-",sent,repeated[1],repeated[1]+":confirm-");
        if (receipt) {
          db.prepare("INSERT INTO meta VALUES(?,?)").run(bindingKey,receipt.receipt);
          return receipt.receipt;
        }
      }
      const text = typeof v.text === "string" ? v.text.trim() : "";
      const deliveredQuestionTask = ["delivered", "read"].includes(latest.state) && /^decision:(\d+):[^:]+$/.exec(latest.id);
      const plainQuestionAnswer = deliveredQuestionTask && !v.reply && !v.files?.length && text.length > 0 && text.length <= 500 &&
        !/[\r\n?]/.test(text) && !/^(?:\/|#\d|(?:new|next|another)\s+(?:topic|task)\b)/i.test(text) &&
        !/^(?:(?:can|could|would|will) you\s+|please\s+)*(?:approve|deny|stop|cancel|remember|forget|research|create|write|make|find|prepare|plan|compare|book|schedule|reserve|send|email|submit|upload|download|delete|post|publish|open|show|check)\b/i.test(text) &&
        !!db.prepare(`SELECT 1 FROM tasks
          WHERE id=? AND channel='imessage' AND state='waiting' AND session IS NOT NULL AND turn IS NOT NULL
          AND json_extract(decision,'$.action')='ask_human'
          AND 'decision:'||id||':'||json_extract(decision,'$.approval_id')=?`).get(Number(deliveredQuestionTask[1]),latest.id);
      const adjacent = !v.reply && (binaryApproval || referenceYes || latestConnectorRetry || plainQuestionAnswer) && latest.seq > Number(previous?.value || 0) &&
          latest.receipt && latest.delivered && sent >= latest.delivered && sent <= Date.now() + 5000 &&
          !db.prepare(`SELECT 1 FROM outbox o JOIN phone_delivery_times t ON t.id=o.id
            WHERE o.channel='imessage' AND o.rowid < ? AND t.delivered >= ? LIMIT 1`).get(latest.seq, latest.delivered);
      if (referenceYes) {
        const shown = v.reply || (adjacent && latest.receipt);
        if (typeof shown !== "string" || !Number.isFinite(sent) || sent > Date.now()+5000) return;
        const receipt = deliveredReferenceApproval.get(shown,sent,sent)?.receipt;
        if (receipt) db.prepare("INSERT INTO meta VALUES(?,?)").run(bindingKey,receipt);
        return receipt;
      }
      if (adjacent) {
        if (plainQuestionAnswer && !binaryApproval) {
          db.prepare("INSERT INTO meta VALUES(?,?)").run(bindingKey,latest.receipt);
          return latest.receipt;
        }
        const recoveryTask = latestConnectorRetry && /^result:(\d+)(?::|$)/.exec(latest.id)?.[1];
        if (recoveryTask && workRun(db,Number(recoveryTask))?.id === projectFocus(db,"imessage")) {
          retryReceipt = latest.receipt;
          db.prepare("INSERT INTO meta VALUES(?,?)").run(retryBinding,retryReceipt);
        }
        if (!binaryApproval) return;
        if (/^yes[.!]?$/i.test(v.text.trim()) && latest.id.startsWith("ack:linq:") && latest.text === closedBrowserStatus &&
            ["delivered","read"].includes(latest.state) && db.prepare(`SELECT 1 FROM inbox prior
              JOIN hosted_inbound arrival ON prior.id='linq:'||arrival.id
              JOIN hosted_receipts receipt ON receipt.receipt=? AND receipt.state='delivered'
              WHERE prior.channel='imessage' AND prior.id=? AND prior.reply=?`)
              .get(latest.receipt,latest.id.slice(4),closedBrowserStatus)) {
          // Acknowledging the closed status needs no decision binding or second outbound message.
          db.prepare("INSERT OR IGNORE INTO inbox VALUES(?,'imessage',?,?)").run(id,v.text,closedBrowserStatus);
          db.prepare("INSERT OR IGNORE INTO hosted_controls VALUES(?,?)")
            .run("chat:"+id,JSON.stringify({reply:closedBrowserStatus}));
          return;
        }
        const receipt = latest.id.startsWith("decision:") || db.prepare("SELECT 1 FROM hosted_prompts WHERE outbox=?").get(latest.id)
          ? latest.receipt : referenceApproval.get(latest.id,latest.id,null,null)?.receipt;
        if (receipt) {
          db.prepare("INSERT INTO meta VALUES(?,?)").run(bindingKey, receipt);
          return receipt;
        }
      }
    });
    if (referenceYes && (impliedReceipt || pendingReferenceApproval.get(v.reply ?? null,v.reply ?? null)))
      return {reply:receive(db,{id,channel:"imessage",text:v.text,quotedReceipt:impliedReceipt,
        referenceConsent:impliedReceipt ? "bound" : "unbound",connectionOrigin:cfg.hosted.origin})};
    const answerReceipt = impliedReceipt || (binaryApproval && v.reply && referenceApproval.get(null,null,v.reply,v.reply)?.receipt);
    if (answerReceipt) {
      if (db.prepare("SELECT 1 FROM outbox WHERE channel='imessage' AND receipt=? AND id LIKE 'decision:%'").get(answerReceipt))
        return {reply:receive(db,{id,channel:"imessage",text:v.text,quotedReceipt:answerReceipt,connectionOrigin:cfg.hosted.origin})};
      v = {...v,reply:answerReceipt};
    }
    const handled = db
      .prepare("SELECT reply FROM hosted_controls WHERE key=?")
      .get("chat:" + id);
    if (handled) return JSON.parse(handled.reply);
    const files = (v.files || []).map((f) => {
      const supplied = String(f.mime || "").split(";")[0].trim().toLowerCase();
      const mime = !supplied || supplied === "application/octet-stream"
        ? mimeTypes.lookup(String(f.name)) || "application/octet-stream"
        : supplied;
      let name = path.basename(String(f.name || "attachment")).slice(0, 240);
      const extension = {"video/quicktime":"mov","audio/mp4":"m4a","audio/x-wav":"wav"}[mime] || mimeTypes.extension(mime);
      if (!path.extname(name) && extension) name += "." + extension;
      return {name, mime, bytes:Buffer.from(f.data, "base64")};
    });
    const text = v.text.trim();
    const dispatch = async (standaloneMemory = false) => ({
      reply: await receivePhone({
        id,
        channel: "imessage",
        text,
        documents: files,
        document: files[0],
        quotedReceipt: v.reply,
        messageTime: Date.parse(v.sentAt),
        ...(standaloneMemory && {standaloneMemory:true}),
      }),
    });
    if (!files.length) {
      const memoryPrefix = /^(?:(?:can|could|would) you\s+)?(?:please\s+)?remember(?:\s+that)?\s+(.+)$/is.exec(text);
      const forget = /^(?:(?:can|could|would) you\s+)?(?:please\s+)?forget\s+(.+)$/is.exec(text);
      const note = (forget?.[1] || "").trim().replace(/[.!?]+$/,"").replace(/\s+/g," ").toLowerCase();
      const setting = /^(?:my )?(?:communication )?(format|tone|updates) preference$/.exec(note);
      const preference = memoryPrefix && continuityEnabled(db,"imessage") && preferenceSignal(memoryPrefix[1]);
      const memoryReply = (reply, change) => atomic(db, () => {
        const key = "chat:"+id;
        const saved = db.prepare("SELECT reply FROM hosted_controls WHERE key=?").get(key);
        if (saved) return JSON.parse(saved.reply);
        change?.();
        const result = {reply};
        db.prepare("INSERT INTO hosted_controls VALUES(?,?)").run(key,JSON.stringify(result));
        notice(db,"ack:"+id,"imessage",reply);
        return result;
      });
      if (preference) return memoryReply("Got it. I’ll use that as your default.",
        ()=>setPreference(db,...preference,{kind:"message",id}));
      if (/^(?:it|this|that|about it|about this|about that|the whole thing)(?:[, ]+please)?$/.test(note))
        return memoryReply("Okay.");
      if (setting && continuityEnabled(db,"imessage"))
        return memoryReply("I’ve cleared that communication preference.",()=>removePreference(db,setting[1]));
      const bookingPreference = memoryPrefix &&
        /^(?:(?:a |my )?booking preference\s*[:—]\s*|for (?:my |our )?(?:bookings|reservations)[,:]?\s+(?:that\s+)?)(.+)$/is.exec(memoryPrefix[1]);
      if (bookingPreference) return controls({op:"remember",note:bookingPreference[1].trim()},"chat:"+id,true);
      const listPreferences = /^(?:show (?:me )?)?my preferences[?.!]*$/i.test(text);
      if (forget || listPreferences) {
        const legacy = await desk({op:"list"}).catch(() => null);
        const prefs = legacy?.preferences || [];
        const match = forget && prefs.find(p => note === String(p.id) || note === "#" + p.id ||
          note === p.value.trim().replace(/[.!?]+$/,"").replace(/\s+/g," ").toLowerCase());
        if (match) return controls({op:"forget",preference:match.id},"chat:"+id,true);
        if (listPreferences) {
          const local = readPreferences(db).map(p=>p.key + " — " + p.value);
          const values = [...local,...prefs.map(p=>p.id + ". " + p.value)];
          return memoryReply(values.join("\n") || (legacy ? "You haven’t saved any preferences yet." : "I couldn’t load your Desk preferences."));
        }
      }
      const readsMemory = /^(?:(?:please|(?:can|could|would) you)\s+)*(?:what (?:do|did|can) you (?:remember|save|recall)\b|(?:recall|check|find|look up|show me|list|summari[sz]e) (?:the |my |our |that )?(?:saved |private )+(?:notes?|memor(?:y|ies))\b)/i.test(text);
      const revisesMemory = /\b(?:correction (?:for|to)|update|correct|change) (?:the |my |our |that )?(?:same )?(?:saved |private )+(?:notes?|memor(?:y|ies))\b/i.test(text) ||
        /\b(?:saved|private) (?:[\w-]+ ){0,3}(?:note|memory)\b/i.test(text) && /\b(?:update|correct|revise) (?:it|the note|that note)\b/i.test(text);
      const standingPreference = /^(?:my|our) standing (?:preference|rule)\b/i.test(text) ||
        /^that standing (?:preference|rule)\b[^.!?]*\bchanged\b/i.test(text);
      if (memoryPrefix || forget || readsMemory || revisesMemory || standingPreference) {
        const quotedQuestion = v.reply && db.prepare(`SELECT 1 FROM tasks t JOIN outbox o
          ON o.id='decision:'||t.id||':'||json_extract(t.decision,'$.approval_id')
          WHERE t.channel='imessage' AND t.state='waiting' AND json_extract(t.decision,'$.action')='ask_human'
            AND o.channel=t.channel AND o.state IN ('sent','delivered','read') AND o.receipt=?`).get(v.reply);
        return dispatch(!quotedQuestion);
      }
    }
    const retry = !files.length && connectionRetry(id,"imessage",text,v.reply,retryReceipt);
    if (retry) return retry;
    const bookingStop = !files.length && v.reply && await quotedBookingStop(id,text,v.reply);
    if (bookingStop) return bookingStop;
    const reference = quotedVideoReference(db,v.reply);
    if (reference && (!text || /^(?:here (?:it|you) (?:is|are|go)|there you go|as requested|(?:this|that) is (?:the |my )?(?:video|clip)|send it|go|continue)[.!]?$/i.test(text))) {
      let reply = "I’m still waiting for the clip. Use the upload link above or send the video as a reply here.";
      if (files.length) {
        try {
          if (files.length !== 1) throw fail("Reply with the one clip you want me to use.");
          await submitVideoReference(db,reference,files[0]);
          reply = "I’ve received the clip and will continue your saved request.";
        } catch (failure) {
          if (![400,404,409,413].includes(failure.status)) throw failure;
          reply = failure.message;
        }
      } else {
        try {
          if (videoReferenceStatus(db,reference).state === "received") reply = "I’ve received the clip and will continue your saved request.";
        } catch (failure) {
          if (![404,409].includes(failure.status)) throw failure;
          reply = failure.message;
        }
      }
      return atomic(db, () => {
        const result = {reply};
        db.prepare("INSERT OR IGNORE INTO hosted_controls VALUES(?,?)").run("chat:"+id,JSON.stringify(result));
        notice(db,"ack:"+id,"imessage",reply);
        return result;
      });
    }
    if (!files.length && reservationIntent(text)) return {reply:receive(db,{id,channel:"imessage",text})};
    if (!files.length && /^(?:\/(?:setup|connections|models)|connect (?:a model|model|image provider))[.!]?$/i.test(text)) {
      notice(db, "ack:" + id, "imessage",
        "Open your private settings to manage connections and check which models are ready.\n" +
        h.origin + "/personal/#settings");
      return { ok: true };
    }
    // A second bubble can complete the contact answer while the browser is already running.
    // Bind it only to the immediately preceding owner answer and its delivered question.
    if (!files.length && !v.reply && /^(?:[A-Z]\p{Ll}+(?:[-’'][A-Z]?\p{Ll}+)?(?: [A-Z]\p{Ll}+){0,2}|[^\s@]+@[^\s@]+\.[^\s@]+|\+?[\d() .-]{7,22})$/u.test(text) &&
        !/^(?:Yes|No|Thanks|Hello|Hey|Hi|Okay|Ok|Stop|Cancel|Approve|Deny|Status|Help)$/i.test(text)) {
      const prior = db.prepare(`SELECT t.id,t.text,c.decision,o.created FROM hosted_inbound h
        JOIN commands c ON c.id='linq:'||h.id AND c.kind='answer' AND c.state IN ('pending','done')
        JOIN tasks t ON t.id=c.task AND t.channel='imessage' AND t.state IN ('working','waiting')
        JOIN outbox o ON o.id='decision:'||t.id||':'||json_extract(c.decision,'$.approval_id')
        WHERE h.rowid=(SELECT max(rowid) FROM hosted_inbound WHERE rowid < (SELECT rowid FROM hosted_inbound WHERE id=?))
        AND o.state='delivered' AND o.created>=?`).get(v.id,Date.now()-15*60_000);
      if (prior && /\b(?:name|phone|email)\b/i.test(JSON.parse(prior.decision).question || "") && reservationRequest.test(prior.text)) {
        return atomic(db, () => {
          db.prepare("INSERT OR IGNORE INTO commands(id,task,kind,text) VALUES(?,?,'steer',?)")
            .run(id,prior.id,"Additional contact detail from the owner for the same reservation: " + text);
          db.prepare("INSERT OR IGNORE INTO hosted_controls VALUES(?,?)").run("chat:"+id,'{"ok":true}');
          return {ok:true};
        });
      }
    }
    if (h.workspaceEnabled && !files.length && /^\/workspace$/i.test(text)) {
      const latest = db.prepare("SELECT session FROM tasks WHERE channel='imessage' AND session IS NOT NULL AND request NOT LIKE 'watch-%' ORDER BY id DESC LIMIT 1").get();
      const href = h.origin + "/personal/#workspace" + (latest ? "&session=" + encodeURIComponent(latest.session) : "");
      return atomic(db, () => {
        const result = {ok: true};
        db.prepare("INSERT OR IGNORE INTO hosted_controls VALUES(?,?)").run("chat:" + id, JSON.stringify(result));
        notice(db, "workspace:" + id, "imessage", "Open your Kageha workspace on this device.\n" + href);
        return result;
      });
    }
    // Commit the exact event before admitting the preparation turn. A failed
    // admission can retry by carrier ID without moving the reminder again.
    if (files.length) {
      const request = requestId(id);
      const preparation = atomic(db, () => {
        if (db.prepare("SELECT 1 FROM personal_event_preparations WHERE request=?").get(request)) return true;
        const accepted = follows.prepareForwarded(text,files,Date.now(),"ack:"+id);
        if (!accepted) return false;
        db.prepare("INSERT INTO personal_event_preparations VALUES(?,?,?)")
          .run(request,accepted.event,accepted.invitation);
        return true;
      });
      if (preparation) return dispatch();
    }
    if (!files.length) {
      const choice = appointmentChoice(text,id);
      if (choice) return choice;
      if (appointmentPreparationIntent(text)) {
        const quotedEvent = v.reply && db.prepare(`SELECT n.event FROM event_notices n JOIN outbox o ON o.id=n.outbox
          WHERE o.channel='imessage' AND o.receipt=?`).get(v.reply)?.event;
        const prior = !quotedEvent && v.reply && quotedTask(db,"imessage",v.reply,requestId("linq:"+v.reply));
        const event = quotedEvent || (prior && eventPreparation(db,prior,true)?.event) || null;
        db.prepare("INSERT OR IGNORE INTO personal_event_discovery(request,quoted_event) VALUES(?,?)").run(requestId(id),event);
        return dispatch();
      }
    }
    const followReply = atomic(db, () => {
      const reply = follows.control(text, files, v.reply, Date.now(), "ack:" + id);
      if (reply === null) return null;
      db.prepare("INSERT INTO hosted_controls VALUES(?,?)").run("chat:" + id, JSON.stringify({ok:true}));
      notice(db, "ack:" + id, "imessage", reply);
      return reply;
    });
    if (followReply !== null) return {ok:true};
    const invitation = invitationMessage(
      text,
      files,
      (source) =>
        !!db
          .prepare(
            "SELECT 1 FROM source_reminders s JOIN watches w ON w.id=s.id WHERE s.source=? AND s.slot='day_of' AND s.notification_text IS NOT NULL AND s.cancelled=0",
          )
          .get(source),
    );
    if (invitation) {
      return atomic(db, () => {
        const reply = scheduleInvitation(
          db,
          invitation,
          cfg.timezone || "America/Vancouver",
        );
        const result = { ok: true };
        db.prepare("INSERT INTO hosted_controls VALUES(?,?)").run(
          "chat:" + id,
          JSON.stringify(result),
        );
        db.prepare("INSERT OR IGNORE INTO inbox VALUES(?,?,?,?)").run(
          id,
          "imessage",
          text,
          reply,
        );
        notice(db, "ack:" + id, "imessage", reply);
        return result;
      });
    }
    if (
      !files.length &&
      /^(?:hey|hello|hi)[ ,!]*kageha[!. ]*$/i.test(text) &&
      !db.prepare("SELECT 1 FROM meta WHERE id='hosted-intro'").get()
    ) {
      atomic(db, () => {
        db.prepare("INSERT INTO meta VALUES('hosted-intro','1')").run();
        db.prepare("INSERT OR IGNORE INTO inbox VALUES(?,?,?,?)").run(
          id,
          "imessage",
          text,
          "Welcome",
        );
        notice(
          db,
          "ack:" + id,
          "imessage",
          "Hi! What’s one thing you’d like me to take off your plate this week?",
        );
      });
      return { ok: true };
    }
    if (
      !files.length &&
      /^(?:yes(?: please)?|no(?: thanks)?)[.!]?$/i.test(text)
    ) {
      const reply = await proposalReply(id,"imessage",text,v.reply);
      if (reply) return reply;
      if (!v.reply) {
        const pending = (await desk({ op: "list" })).errands.filter(
          e => e.state === "needs_decision" && errandChannel(e.id) === "imessage",
        );
        if (pending.length) {
          if (pending.length === 1) {
            const errand = pending[0];
            const prompt = db.prepare("SELECT note FROM hosted_prompts WHERE errand=? AND revision=? LIMIT 1").get(errand.id,errand.revision);
            if (prompt) {
              const out = "proposal:" + id;
              atomic(db, () => {
                db.prepare("INSERT OR IGNORE INTO hosted_prompts VALUES(?,?,?,?)").run(out,errand.id,errand.revision,prompt.note);
                notice(db,out,"imessage",prompt.note + "\nReply yes or no.");
              });
              return {ok:true};
            }
          }
          notice(db,"choose:" + id,"imessage","Which proposal do you mean? " + pending.map(e=>e.request.slice(0,80)).join(" or "));
          return { ok: true };
        }
      }
    }
    const update = !files.length && await bookingChange(id, "imessage", text, v.reply);
    if (update) return update;
    const explicit =
      /^(pause|resume|cancel|change|reschedule|move) (?:errand|appointment) #?(\d+)(?:\s*[:,-]?\s+(.*))?$/is.exec(
        text,
      );
    const appointmentChange =
      /^(?:(?:can|could|would) you (?:please )?|please )?(?:move|reschedule|change) my (appointment|haircut|oil change|tire rotation|bike tune-up|grooming appointment)\b/i.exec(
        text,
      );
    const correction =
      /^(?:actually\b|(?:(?:can|could|would) you (?:please )?|please )?(?:make|move|reschedule|change) (?:it|that)\b)/i.test(
        text,
      );
    const reply = v.reply && (correction || appointmentChange) && db.prepare(
      "SELECT p.errand,p.revision FROM hosted_errand_replies p JOIN outbox o ON p.outbox=o.id WHERE o.channel='imessage' AND o.receipt=?",
    ).get(v.reply);
    if (!files.length && (explicit || appointmentChange || reply || !v.reply && correction && bareBookingCorrection(text))) {
      const rows = (await desk({ op: "list" })).errands;
      const service = appointmentChange?.[1].toLowerCase();
      const eligible = rows.filter(
        (e) =>
          e.state !== "cancelled" &&
          (!service ||
            (e.kind === "appointment" &&
              (service === "appointment" || e.request.toLowerCase().includes(service)))),
      );
      const candidates = explicit || appointmentChange || reply ? eligible : focusedBookingCandidates("imessage",eligible);
      const record = explicit
        ? rows.find((e) => e.id === Number(explicit[2]))
        : v.reply
          ? candidates.find((e) => e.id === reply?.errand && e.revision === reply.revision)
          : candidates.length === 1
          ? candidates[0]
          : null;
      if (record) {
        const command = explicit?.[1].toLowerCase();
        const op = !command || ["reschedule", "move"].includes(command) ? "change" : command;
        if (record.state === "reconciling") {
          notice(db, "progress:" + id, "imessage",
            "I’m still checking the vendor’s answer for errand #" + record.id +
            ". Its current request is on record. Once I know the outcome, you can request another change.");
          return { ok: true };
        }
        return controls(
          {
            op,
            errand: record.id,
            revision: record.revision,
            note: text,
          },
          "chat:" + id,
          true,
        );
      }
      if (explicit || v.reply || appointmentChange || candidates.length > 1) {
        notice(
          db,
          "choice:" + id,
          "imessage",
          (candidates.length
            ? "Which errand should I change? Text “Change errand #ID” followed by the new details.\n"
            : "I couldn’t find a matching errand. Send the appointment details or its Kageha errand number.") +
            candidates
              .slice(0, 5)
              .map((e) => "Errand " + e.id + " — " + e.request.slice(0, 75))
              .join("\n"),
        );
        return { ok: true };
      }
    }
    return dispatch();
  }
  async function browserToolCard(data, source, names) {
    let cursor = 0;
    for (let page = 0; page < 25; page++) {
      const r = await api(
        "/api/sessions/" +
          encodeURIComponent(data.session) +
          "/events?turn_id=" +
          encodeURIComponent(data.turn) +
          "&after_sequence=" +
          cursor +
          "&limit=200&include_live=0",
      );
      const card = r.events.map(e=>e.tool_card).find(c=>
        c?.id === source && c.status === "done" && names.includes(c.name));
      if (card) return card;
      if (!r.events.length || !(r.next_after > cursor)) break;
      cursor = r.next_after;
    }
  }
  async function browserEvidence(data, source) {
    const card = await browserToolCard(data,source,["browser_snapshot","browser_inspect","browser_reconcile"]);
    if (!card) return;
    try {
      const page = JSON.parse(card.result_preview);
      if (page.matches?.items) return page.matches.items
        .filter(i=>i.visible && typeof i.text === "string").map(i=>i.text).join("\n");
    } catch {}
    return card.result_preview;
  }
  async function bookingTrace(task, readEvents, approval) {
    let cursor = 0, observation, checkout, questionUrl, currentUrl;
    for (let page = 0; page < 25; page++) {
      const r = await readEvents("/api/sessions/" + encodeURIComponent(task.session) +
        "/events?turn_id=" + encodeURIComponent(task.turn) + "&after_sequence=" + cursor + "&limit=200&include_live=0");
      for (const e of r.events) {
        const card = e.tool_card;
        if (card?.status === "done" && card.name.startsWith("browser_")) {
          observation = null;
          if (["browser_snapshot","browser_inspect"].includes(card.name)) {
            try { observation = JSON.parse(card.result_preview); } catch {}
            const o = observation?.observation || observation;
            currentUrl = o?.url;
            if (checkout && (o?.url !== checkout.url || o?.document_id !== checkout.document)) checkout=null;
            checkout = checkoutObservation(observation) || checkout;
          } else if (!["browser_check","browser_fill","browser_press"].includes(card.name)) {
            checkout = null;
            currentUrl = null;
          }
        }
        if (e.kind === "approval_required" && e.payload?.action === "ask_human")
          questionUrl = {id:e.payload.approval_id,url:checkout?.url};
        if (approval && e.kind === "approval_required" && e.payload?.approval_id === approval)
          return {observation,checkout,questionUrl,prompt:e.payload};
      }
      if (!r.events.length || !(r.next_after > cursor)) break;
      cursor = r.next_after;
    }
    return approval ? {} : {checkout,currentUrl};
  }

  async function availabilityStep(task, pending, readEvents = api, reviewForDispatch = false) {
    const url = checkoutUrl(pending.detail);
    if (!searchClickUrl(pending) && !url) return null;
    const records = (await desk({op:"list"})).errands.filter(e => e.session === task.session &&
      e.kind === "dinner" && !e.confirmation && ["researching","amending","needs_decision","reconciling"].includes(e.state));
    if (records.length !== 1) return null;
    const record = records[0];
    const prefix = "availability:" + record.id + ":" + record.revision + ":";
    const key = prefix + pending.approval_id;
    if (db.prepare("SELECT count(*) AS n FROM commands WHERE id LIKE ? AND id!=?").get(prefix + "%",key).n >= 24) return null;
    const {observation,checkout,questionUrl,prompt} = await bookingTrace(task,readEvents,pending.approval_id);
    if (!url) return record.state !== "reconciling" && isSearchControl(pending,observation) ? key : null;
    if (!prompt) return null;
    const label = pending.detail.split(" using observed control ").at(-1);
    const submit = pending.action === "browser_click" && label === "Complete reservation" && record.state === "reconciling" && record.submission_kind === "book";
    if (!submit && checkout?.url !== url) return null;
    if (pending.action === "browser_press" && prompt.page_scroll === true) return key;
    if (pending.action === "browser_fill" && questionUrl?.url === url) {
      const answer = db.prepare(`SELECT c.text AS answer, json_extract(c.decision,'$.question') AS question,
        (SELECT s.text FROM commands s WHERE s.task=c.task AND s.rowid>c.rowid AND s.kind='steer'
         AND s.text LIKE 'Additional contact detail from the owner for the same reservation: %' ORDER BY s.rowid DESC LIMIT 1) AS extra
        FROM commands c JOIN hosted_inbound h ON c.id='linq:'||h.id
        WHERE c.task=? AND c.kind='answer' AND c.state='done' AND json_extract(c.decision,'$.approval_id')=?`).get(task.id,questionUrl.id);
      if (answer) {
        answer.extra = answer.extra?.slice("Additional contact detail from the owner for the same reservation: ".length);
        if (contactMatches(answer,prompt.personal_contact_field || label,prompt.personal_contact_tag,cfg.toolToken,task.turn,url)) return key;
      }
    }
    const consent = pending.action === "browser_check" && prompt.checking_on === true && record.state === "amending"
      ? requiredConsent(observation,label) : null;
    if (!submit && !consent) return null;
    const history = (await desk({op:"history",errand:record.id})).events;
    const ownerRevision = submit ? record.submission_revision - 1 : record.revision;
    const owner = history.find(e=>e.kind==="approve" && e.revision===ownerRevision);
    const proposal = history.find(e=>e.kind==="decision" && e.revision===ownerRevision-1);
    if (!proposal || owner?.note !== "Owner approved: " + proposal.note) return null;
    const saved = db.prepare("SELECT form FROM hosted_checkout_offers WHERE errand=? AND revision=?").get(record.id,proposal.revision);
    if (!saved) return null;
    const form = JSON.parse(saved.form);
    if (submit) {
      const review = checkoutReview(prompt.personal_checkout_review,url);
      if (!review || !cfg.toolToken) return null;
      if (!reviewForDispatch) return key;
      const authorized = db.prepare("SELECT control FROM hosted_checkout_consents WHERE errand=? AND revision=? ORDER BY control")
        .all(record.id,proposal.revision).map(row => row.control);
      return {review,errand:record.id,revision:record.submission_revision,matches:sameCheckout(form,review) && proposalMatches(form,proposal.note) &&
        authorized.length > 0 && authorized.length === review.checked.length &&
        authorized.every((box,i)=>box === review.checked[i])};
    }
    if (!sameCheckout(form,checkout)) return null;
    if (consent) {
      if (!/\b(?:consent|terms|privacy)\b/i.test(proposal.note)) return null;
      db.prepare("INSERT OR IGNORE INTO hosted_checkout_consents VALUES(?,?,?)")
        .run(record.id,proposal.revision,consent);
    }
    return key;
  }
  function vendorAttemptExists(record) {
    return !!db.prepare(`SELECT 1 FROM hosted_browser_submissions WHERE errand=? AND revision=?
      UNION ALL SELECT 1 FROM hosted_calls WHERE errand=? AND revision=? LIMIT 1`)
      .get(record.id,record.submission_revision,record.id,record.submission_revision);
  }
  const pendingVendorReceipt = () => fail("I need to check the vendor’s receipt before trying that booking again.",409);
  function checkoutAttempt(record) {
    const revision = record.submission_revision;
    if (record.submission_kind !== "book" || !Number.isSafeInteger(revision)) return null;
    const saved = db.prepare("SELECT form FROM hosted_checkout_offers WHERE errand=? AND revision=?")
      .get(record.id,revision-2);
    const dispatch = db.prepare(`SELECT d.* FROM hosted_browser_submissions s JOIN hosted_checkout_dispatches d ON d.approval=s.approval
      WHERE s.errand=? AND s.revision=?`).get(record.id,revision);
    if (!saved && !dispatch) return null;
    return {form:saved && JSON.parse(saved.form),dispatch};
  }
  function checkoutReceiptRequest(record,task,turn,attempt = checkoutAttempt(record)) {
    const dispatch = attempt?.dispatch;
    if (!dispatch) return;
    const marker = reconciliationMarker(task);
    const original = dispatch.task === task.id && dispatch.turn === turn;
    const recovery = marker?.errand === record.id && marker.revision === record.submission_revision && marker.session === record.session;
    if (original || recovery) return "personal-checkout:" + dispatch.approval;
  }
  async function checkoutCancellationStatus(task) {
    if (!Number.isSafeInteger(task?.id) || typeof task.turn !== "string" || !task.turn ||
        typeof task.session !== "string" || !task.session) return null;
    const marker = reconciliationMarker(task);
    const recovery = marker?.session === task.session ? marker : null;
    const attempts = db.prepare(`SELECT s.errand,s.revision FROM hosted_browser_submissions s
      JOIN hosted_checkout_dispatches d ON d.approval=s.approval
      JOIN tasks original ON original.id=d.task
      WHERE original.session=? AND ((d.task=? AND d.turn=?) OR (s.errand=? AND s.revision=?))
      AND NOT EXISTS(SELECT 1 FROM hosted_checkout_stops stop
        WHERE stop.errand=s.errand AND stop.revision=s.revision AND stop.approval=s.approval)`)
      .all(task.session,task.id,task.turn,recovery?.errand ?? null,recovery?.revision ?? null);
    if (!attempts.length) return null;
    const [{errand}] = attempts;
    if (attempts.some(attempt=>attempt.errand !== errand)) return {state:"pending"};
    const pending = {state:"pending",errand};
    try {
      const [record] = (await desk({op:"list",errand})).errands;
      if (record?.id === errand && record.session === task.session && record.state === "confirmed" &&
          record.submission_kind === "book" && record.revision > record.submission_revision &&
          typeof record.confirmation === "string" && record.confirmation.trim() &&
          attempts.some(attempt=>attempt.revision === record.submission_revision))
        return {state:"confirmed",errand};
    } catch {
      // The saved dispatch remains possibly submitted if the Desk cannot verify it.
    }
    return pending;
  }
  async function checkoutReceipt(record,task,data,attempt,source) {
    const request = checkoutReceiptRequest(record,task,data.turn,attempt);
    const {form,dispatch} = attempt;
    if (!request || !form || dispatch.target !== form.tab) return null;
    const card = await browserToolCard(data,source,["browser_reconcile"]);
    if (typeof card?.result_preview !== "string" || card.result_preview.length > 18000) return null;
    let receipt, url;
    try {
      receipt = JSON.parse(card.result_preview).personal_checkout_receipt;
      url = new URL(receipt.url);
    } catch { return null; }
    const checkout = new URL(form.url);
    const witness = receipt.witness;
    if (receipt.verification !== "tbdine_direct_submission_confirmation" ||
        witness?.kind !== "direct_form_post_redirect_v1" || witness.url !== receipt.url ||
        witness.document_id !== receipt.document_id || typeof witness.reservation_id !== "string" ||
        !/^[a-z0-9_-]{1,128}$/i.test(witness.reservation_id) || receipt.approval_id !== dispatch.approval ||
        receipt.request_id !== request || receipt.target_id !== dispatch.target || receipt.source_document_id !== form.document ||
        receipt.source_url !== form.url || receipt.source_digest !== form.digest ||
        receipt.origin !== checkout.origin || url.origin !== checkout.origin || url.username || url.password || url.hash ||
        ![receipt.browser_id,receipt.document_id,receipt.observation_id].every(id=>typeof id === "string" && id.length > 0 && id.length <= 220))
      return null;
    const path = url.pathname.replace(/\/$/,"");
    const confirmationPath = base=>path === base || path.startsWith(base + "/") && /^[a-z0-9_-]{1,128}$/i.test(path.slice(base.length+1));
    if (path !== checkout.pathname && ![checkout.pathname + "/confirmation","/book/confirmation","/book/reservation/confirmation"].some(confirmationPath)) return null;
    return matchesApprovedCheckout(form,receipt.visible_text) ? receipt : null;
  }
  async function recordCheckoutStop(task, approval, record, {receipt,
    note = "The checkout changed after you approved it. I stopped before submitting. I’ll review the current terms for a new decision.",
  } = {}) {
    const args = [record.id,record.submission_revision];
    const stopped = atomic(db,()=>{
      if (receipt) {
        const reserved = db.prepare("SELECT approval FROM hosted_browser_submissions WHERE errand=? AND revision=?").get(...args);
        if (reserved?.approval !== approval || db.prepare("SELECT 1 FROM hosted_calls WHERE errand=? AND revision=?").get(...args))
          return false;
      } else if (vendorAttemptExists(record)) {
        return false;
      }
      db.prepare("INSERT OR IGNORE INTO hosted_checkout_stops VALUES(?,?,?)").run(...args,approval);
      return db.prepare("SELECT approval FROM hosted_checkout_stops WHERE errand=? AND revision=?").get(...args)?.approval === approval;
    });
    if (!stopped) throw pendingVendorReceipt();
    await desk({op:"checkout_changed",errand:record.id,revision:record.submission_revision,session:task.session,
      key:"checkout-changed:" + record.id + ":" + record.submission_revision,
      note,source:receipt ? "browser-receipt:" + receipt : "browser-review:" + approval});
    db.prepare("INSERT OR REPLACE INTO hosted_outcomes VALUES(?,?,1)").run(task.turn,note);
    return note;
  }
  async function stopCheckoutBeforeRelease(task) {
    const savedDecision = () => JSON.parse(db.prepare("SELECT decision FROM tasks WHERE id=? AND session=? AND turn=?")
      .get(task.id,task.session,task.turn)?.decision || "null");
    try {
      const pending = savedDecision();
      if (!isCheckoutApproval(pending) || !checkoutStopRequested(db,task.id)) return false;
      const gate = await availabilityStep(task,pending,api,true);
      if (!gate?.review) return false;
      const [record] = (await desk({op:"list",errand:gate.errand})).errands;
      const current = savedDecision();
      if (record?.id !== gate.errand || record.session !== task.session || record.state !== "reconciling" ||
          record.submission_kind !== "book" || record.submission_revision !== gate.revision || record.revision !== gate.revision ||
          current?.approval_id !== pending.approval_id || current.action !== pending.action || current.detail !== pending.detail ||
          !checkoutStopRequested(db,task.id)) return false;
      await recordCheckoutStop(task,pending.approval_id,record,{note:"I stopped before sending the booking to the vendor."});
      return true;
    } catch {
      return false;
    }
  }
  async function browserSubmission(task, decision, readEvents = api) {
    if (!isCheckoutApproval(decision)) return;
    const stoppedByOwner = () => checkoutStopRequested(db,task.id);
    const ownerStop = () => Object.assign(fail("The owner requested a stop before checkout approval was released.",409),{ownerCheckoutStopped:true});
    if (stoppedByOwner()) throw ownerStop();
    const record = (await desk({op:"list"})).errands.find(e=>e.session === task.session);
    if (!record && !reservationRequest.test(task.text)) return;
    if (record?.state !== "reconciling" || !record.submission_revision)
      throw fail("I need the final booking details confirmed before submitting.",409);
    let review, authorization;
    if (checkoutUrl(decision.detail)) {
      const gate = await availabilityStep(task,decision,readEvents,true);
      if (stoppedByOwner()) throw ownerStop();
      if (!gate || gate.errand !== record.id || gate.revision !== record.submission_revision)
        throw fail("I need the current vendor checkout and a matching approved proposal before submitting.",409);
      if (!gate.matches) {
        const note = await recordCheckoutStop(task,decision.approval_id,record);
        throw Object.assign(fail(note + " Inspect the full checkout and record a new proposal for the owner.",409),{checkoutStopped:true});
      }
      review = gate.review;
      authorization = checkoutAuthorization(cfg.toolToken,task,decision.approval_id,review);
    }
    // Reserve this attempt before calling the browser. A lost reply must lead
    // to checking the vendor receipt, even if the browser offers a new button.
    atomic(db,()=>{
      if (stoppedByOwner()) throw ownerStop();
      if (vendorAttemptExists(record) ||
          db.prepare("SELECT 1 FROM hosted_checkout_stops WHERE errand=? AND revision=?").get(record.id,record.submission_revision))
        throw pendingVendorReceipt();
      db.prepare("INSERT INTO hosted_browser_submissions VALUES(?,?,?)")
        .run(record.id,record.submission_revision,decision.approval_id);
      if (review) db.prepare("INSERT INTO hosted_checkout_dispatches VALUES(?,?,?,?)")
        .run(decision.approval_id,task.id,task.turn,review.tab);
    });
    return authorization;
  }
  async function checkoutResult(task, events) {
    for (const event of events) {
      const card = event.tool_card;
      if (event.kind === "tool_card" && card?.status === "done" && ["browser_click","browser_receipts"].includes(card.name)) {
        rememberCheckoutMailReference(task,card);
        continue;
      }
      if (event.kind !== "tool_card" || card?.name !== "browser_click" || card.status !== "failed" ||
          typeof card.result_preview !== "string" || !card.result_preview.startsWith("Tool failed: ")) continue;
      let result;
      try { result = JSON.parse(card.result_preview.slice("Tool failed: ".length)); } catch { continue; }
      if (result?.error_code !== "personal_checkout_changed" || result.execution_phase !== "not_dispatched" ||
          typeof result.personal_checkout_approval_id !== "string" || typeof result.target_id !== "string" ||
          typeof result.request_id !== "string" || !/^[\w:./-]{1,220}$/.test(result.request_id)) continue;
      const approval = result.personal_checkout_approval_id;
      const reserved = db.prepare(`SELECT s.errand,s.revision FROM hosted_checkout_dispatches d
        JOIN hosted_browser_submissions s ON s.approval=d.approval
        WHERE d.approval=? AND d.task=? AND d.turn=? AND d.target=?`)
        .get(approval,task.id,task.turn,result.target_id);
      if (!reserved) continue;
      const record = (await desk({op:"list",errand:reserved.errand})).errands[0];
      if (record?.session !== task.session || record.submission_revision !== reserved.revision ||
          record.revision !== reserved.revision || record.state !== "reconciling") continue;
      await recordCheckoutStop(task,approval,record,{receipt:result.request_id});
    }
  }
  function rememberCheckoutMailReference(task,card) {
    if (typeof card.result_preview !== "string" || card.result_preview.length > 18000) return;
    let result;
    try { result = JSON.parse(card.result_preview); } catch { return; }
    const receipt = result?.receipt;
    const provenance = receipt?.personal_checkout;
    const witness = provenance?.confirmation;
    const reference = witness?.reservation_id;
    if ((card.name === "browser_click" && result?.input_sent !== true) ||
        receipt?.state !== "returned" || receipt.action !== "click" || receipt.frame_id ||
        witness?.kind !== "direct_form_post_redirect_v1" || typeof reference !== "string" ||
        !/^[a-z0-9_-]{8,128}$/i.test(reference) || typeof witness.document_id !== "string" ||
        !witness.document_id || witness.document_id === receipt.document_id ||
        receipt.request_id !== "personal-checkout:" + provenance.approval_id) return;
    const dispatched = db.prepare(`SELECT s.errand,s.revision,d.approval,d.task,d.turn,d.target,t.session,o.form
      FROM hosted_browser_submissions s JOIN hosted_checkout_dispatches d ON d.approval=s.approval
      JOIN tasks t ON t.id=d.task JOIN hosted_checkout_offers o ON o.errand=s.errand AND o.revision=s.revision-2
      WHERE s.approval=?`).get(provenance.approval_id);
    if (!dispatched || dispatched.session !== task.session) return;
    const recovery = reconciliationMarker(task);
    if (!(dispatched.task === task.id && dispatched.turn === task.turn) &&
        !(card.name === "browser_receipts" && recovery?.session === task.session &&
          recovery.errand === dispatched.errand && recovery.revision === dispatched.revision)) return;
    const form = JSON.parse(dispatched.form);
    if (receipt.target_id !== dispatched.target || dispatched.target !== form.tab || receipt.document_id !== form.document ||
        provenance.source_url !== form.url || provenance.source_digest !== form.digest) return;
    try {
      const destination = new URL(witness.url);
      const source = new URL(form.url);
      if (destination.origin !== source.origin || destination.username || destination.password || destination.hash ||
          destination.search || destination.pathname !== source.pathname + "/confirmation/" + reference) return;
    } catch { return; }
    db.prepare(`INSERT INTO hosted_checkout_mail(errand,revision,approval,reference) VALUES(?,?,?,?)
      ON CONFLICT(errand,revision) DO UPDATE SET valid=0
        WHERE hosted_checkout_mail.approval<>excluded.approval OR hosted_checkout_mail.reference<>excluded.reference`)
      .run(dispatched.errand,dispatched.revision,dispatched.approval,reference);
  }

  function checkoutMailCandidate(pending) {
    if (!Number.isSafeInteger(pending?.errand) || !Number.isSafeInteger(pending.revision)) return null;
    return db.prepare(`SELECT m.* FROM hosted_checkout_mail m WHERE m.errand=? AND m.revision=? AND m.valid=1
      AND (SELECT count(*) FROM hosted_checkout_mail other WHERE other.reference=m.reference)=1
      AND NOT EXISTS(SELECT 1 FROM hosted_checkout_stops s WHERE s.errand=m.errand AND s.revision=m.revision)`)
      .get(pending.errand,pending.revision);
  }

  async function reconcileCheckoutMail(pending, now) {
    const startedAt = performance.now();
    const anchor = checkoutMailCandidate(pending);
    if (!anchor || anchor.next_check > now) return false;
    const interval = pending.age < 900 ? 60000 : pending.age < 3600 ? 300000 : 1800000;
    if (!db.prepare("UPDATE hosted_checkout_mail SET next_check=? WHERE errand=? AND revision=? AND next_check<=?")
      .run(now+interval,anchor.errand,anchor.revision,now).changes) return false;
    try {
      const record = (await desk({op:"list",errand:anchor.errand})).errands[0];
      if (record?.state !== "reconciling" || record.submission_kind !== "book" || record.session !== pending.session ||
          record.submission_revision !== anchor.revision) return false;
      const attempt = checkoutAttempt(record);
      if (!attempt?.form || attempt.dispatch?.approval !== anchor.approval) return false;
      const {events} = await desk({op:"history",errand:anchor.errand});
      const submitted = events.find(event=>event.kind === "submit" && event.revision === anchor.revision);
      const cutoff = Math.floor(now/1000);
      if (!Number.isSafeInteger(submitted?.at) || submitted.at > cutoff || !proposalMatches(attempt.form,submitted.note)) return false;
      const answer = await api("/api/integrations/gmail/reservation-receipt",{
        reference:anchor.reference,after:submitted.at,...(anchor.authorization && {authorizationId:anchor.authorization}),
      },"POST",AbortSignal.timeout(7000));
      if (!/^[a-z0-9_:-]{1,128}$/i.test(answer?.authorizationId ?? "") ||
          anchor.authorization && anchor.authorization !== answer.authorizationId) return false;
      const current = checkoutMailCandidate(pending);
      if (!current || current.approval !== anchor.approval || current.reference !== anchor.reference) return false;
      if (!db.prepare(`UPDATE hosted_checkout_mail SET authorization=? WHERE errand=? AND revision=? AND valid=1
        AND (authorization IS NULL OR authorization=?)`)
        .run(answer.authorizationId,anchor.errand,anchor.revision,answer.authorizationId).changes) return false;
      const checkedAt = Math.floor((now + performance.now() - startedAt)/1000);
      const verified = matchBookingReceiptMail({form:attempt.form,reference:anchor.reference,after:submitted.at,now:checkedAt,reply:answer});
      if (!verified) return false;
      const committed = await desk({op:"confirm",errand:anchor.errand,revision:record.revision,session:record.session,
        key:"booking-mail:" + anchor.errand + ":" + anchor.revision + ":" + verified.id,
        source:"gmail:" + verified.id,note:verified.quote,quote:verified.quote,evidence:verified.quote});
      if (committed.state !== "confirmed") return false;
      db.prepare("UPDATE outbox SET state='cancelled' WHERE id=? AND state IN ('pending','scheduled')")
        .run("reconcile:" + anchor.errand + ":" + anchor.revision + ":delay");
      return true;
    } catch {
      // A read failure leaves the original attempt fenced for its next check.
      return false;
    }
  }
  async function vendorCall(data) {
    const a = data.arguments;
    if (!Number.isSafeInteger(a.errand) || !Number.isSafeInteger(a.revision))
      throw fail(
        "Supply the current errand ID and revision before placing a vendor call",
      );
    const record = (await desk({ op: "list", errand: a.errand })).errands[0];
    if (
      !record ||
      record.session !== data.session ||
      record.revision !== a.revision ||
      record.state !== "reconciling"
    )
      throw fail("Record the authorized submission and refresh its revision before calling", 409);
    // Explicitly dictated calls can use the exact grant the owner just gave.
    // All other scripts retain the gateway's existing exact-action approval.
    const dictated =
      /^call (\+[1-9]\d{6,14}) and (?:say|ask) ["“]([^"”]+)["”][.!]?$/i.exec(
        record.request,
      );
    let authorized =
      record.state === "reconciling" &&
      !!dictated &&
      dictated[1] === a.phone &&
      dictated[2] === a.message &&
      !Object.keys(a.facts || {}).length;
    if (a.use_booking_terms) {
      const terms = bookingScript(record.kind, record.request);
      const observation =
        typeof a.source === "string" && (await browserEvidence(data, a.source));
      // apply this permission only to the original request, once; amended terms
      // always use a fresh approval. Match the full phone number on the vendor page.
      const history = (await desk({ op: "history", errand: record.id })).events;
      const original = history.every(
        (e) =>
          !["change", "cancel", "unavailable", "confirm"].includes(
            e.kind,
          ),
      );
      const phones =
        typeof observation === "string"
          ? observation.match(
              /\+?1[ .()-]*[2-9]\d{2}[ .()-]*\d{3}[ .-]*\d{4}|\(?[2-9]\d{2}\)?[ .-]+\d{3}[ .-]+\d{4}/g,
            ) || []
          : [];
      const sameNumber = phones.some((p) => {
        const n = p.replace(/\D/g, "");
        return (n.length === 10 ? "+1" : "+") + n === a.phone;
      });
      if (
        record.state !== "reconciling" ||
        !original ||
        !terms ||
        history.filter(e => e.kind === "submit").at(-1)?.note !== terms.script ||
        !sameNumber ||
        !observation.toLowerCase().includes(terms.business.toLowerCase())
      )
        throw fail("Use an exact-script approval for these terms");
      data = { ...data, arguments: { ...a, message: terms.script, facts: {} } };
      authorized = true;
    }
    const revision = record.submission_revision;
    if (db.prepare("SELECT 1 FROM hosted_checkout_stops WHERE errand=? AND revision=?").get(record.id,revision) ||
        db.prepare("SELECT 1 FROM hosted_browser_submissions WHERE errand=? AND revision=?").get(record.id,revision))
      throw pendingVendorReceipt();
    const result = action(db, cfg, data, {
      errand: record.id,
      revision,
      authorized,
    });
    db.prepare("INSERT OR IGNORE INTO hosted_calls VALUES(?,?,?)").run(
      result.id,
      record.id,
      revision,
    );
    return result;
  }
  async function agent(data) {
    const task = activeTaskForTurn(db, data.session, data.turn);
    if (!task || !data.id) throw fail("Unknown active turn", 403);
    const a = data.arguments;
    if (a.op === "list") {
      const result = await desk({op:"list"});
      const record = result.errands.find(e=>e.session === data.session && e.state === "reconciling");
      const request = record && checkoutReceiptRequest(record,task,data.turn);
      return request ? {...result, browser_checkout_request:request} : result;
    }
    if (a.op === "history") return desk({ op: "history", errand: a.errand });
    if (!stateOps.has(a.op))
      throw fail("This action needs an owner instruction");
    const v = {
      op: a.op,
      errand: a.errand,
      revision: a.revision,
      note: a.note,
      kind: a.kind,
      task: task.id,
      session: data.session,
      key: "agent:" + data.turn + ":" + data.id,
    };
    if (a.op === "open") {
      if (
        !db
          .prepare("SELECT 1 FROM hosted_inbound WHERE request=? UNION ALL SELECT 1 FROM hosted_owner_requests WHERE request=?")
          .get(task.request,task.request)
      )
        throw fail("An errand must start with an owner request");
      v.key = "open:" + task.request;
      v.note = task.text;
      v.source = "request:" + task.request;
    }
    if (a.op === "observe" && claimsVendorOutcome(a.note || ""))
      throw fail("Record a completed reservation with the vendor’s quote and source before reporting it to the owner.", 409);
    if (a.op === "submit") {
      const record = (await desk({ op: "list", errand: a.errand })).errands[0];
      if (!record || record.session !== task.session)
        throw fail("Unknown errand");
      if (record.state !== "cancel_requested") {
        if (record.state !== "amending") throw fail("Show the exact table, date, local time, party size and fees and ask for final confirmation first",409);
        // The desk atomically checks this revision and the verbatim proposal.
      }

    }
    if (a.op === "decision") {
      const { events } = await desk({op:"history",errand:a.errand});
      const latestChange = events.findLast(event => event.kind === "change");
      if (latestChange && !matchesBookingTime(latestChange.note, a.note || ""))
        throw fail("The proposal needs to match the owner’s latest requested time.",409);
    }
    if (["confirm", "cancelled", "unavailable"].includes(a.op)) {
      if (typeof a.quote !== "string" || !a.quote || Buffer.byteLength(a.quote) > 1000 ||
          typeof a.source !== "string" || !a.source || a.source.length > 220)
        throw fail("Provide the vendor’s exact confirmation and source");
      const record = (await desk({ op: "list", errand: a.errand })).errands[0];
      if (!record || record.session !== data.session)
        throw fail("Refresh the errand before recording the vendor outcome", 409);
      const phoneReceipt = a.source.startsWith("P-");
      const attempt = phoneReceipt ? null : checkoutAttempt(record);
      if (attempt) {
        const receipt = a.op === "confirm" && await checkoutReceipt(record,task,data,attempt,a.source);
        if (!receipt || !receipt.visible_text.includes(a.quote) || !matchesApprovedCheckout(attempt.form,a.quote))
          throw fail("I need the receipt from that exact checkout with the approved venue, date, time, and guest count.",409);
        v.evidence = receipt.visible_text;
        v.source = "browser-receipt:" + receipt.request_id;
      } else {
        if (phoneReceipt) {
          const call = db.prepare(
            "SELECT answer FROM calls JOIN tasks ON tasks.id=calls.task JOIN hosted_calls h ON h.call=calls.id WHERE calls.id=? AND tasks.session=? AND h.errand=? AND h.revision=?",
          ).get(a.source,data.session,a.errand,record.submission_revision ?? 0);
          v.evidence = call?.answer;
        } else {
          v.evidence = await browserEvidence(data,a.source);
        }
        if (typeof v.evidence !== "string" || !v.evidence.includes(a.quote))
          throw fail("No matching vendor evidence on this task");
        const affirmative =
          a.op === "unavailable"
            ? /\b(unavailable|fully booked|no availability|no reservation|declined|rejected|not accepted|no appointments|could not|couldn't|cannot|can't|unable)\b/i
            : a.op === "confirm"
              ? record.submission_kind === "reschedule"
                ? /\b(?:rescheduled|(?:appointment|booking|reservation) (?:has been |was |is )?(?:moved|changed|updated)|(?:moved|changed|updated) (?:your |the )?(?:appointment|booking|reservation))\b/i
                : /\b(booked|confirmed|reserved|confirmation (?:number|code)|reservation (?:number|code))\b/i
              : /\b(cancelled|canceled|cancellation (?:number|code))\b/i;
        const offset = v.evidence.indexOf(a.quote);
        const prefix = v.evidence.slice(Math.max(0,offset-80),offset).split(/[.!?\n"<>]/).at(-1);
        const suffix = v.evidence.slice(offset+a.quote.length,offset+a.quote.length+80).split(/[.!\n"<>]/)[0];
        if (!affirmative.test(a.quote) || (a.op !== "unavailable" &&
            /\b(not|never|haven.t|isn.t|unconfirmed|pending|unavailable|tentative|if|awaiting|fully booked|already reserved by|cannot|could not|sold out)\b|\?/i.test(prefix+a.quote+suffix)))
          throw fail("The vendor response does not establish the requested outcome");
        const {events} = await desk({op:"history",errand:record.id});
        const submission = events.find(event=>event.kind === "submit" && event.revision === record.submission_revision);
        const change = record.submission_kind === "reschedule" && submission &&
          events.findLast(event=>event.kind === "change" && event.revision < submission.revision)?.note;
        const matchesDetails = (expected,evidence) => matchesSubmittedBooking(expected,evidence,{change:change || ""});
        if (a.op === "confirm") {
          const business = bookingScript(record.kind,record.request)?.business;
          if (!submission || !matchesDetails(submission.note,a.quote) ||
              business && !phoneReceipt && !bookingEvidenceNamesVendor(v.evidence,business))
            throw fail("The vendor confirmation needs to match the currently submitted booking.",409);
        } else {
          if (!matchesBookingOutcome({op:a.op,record,submission:submission?.note,quote:a.quote,evidence:v.evidence,matchesDetails}))
            throw fail("The vendor response needs to identify the currently submitted booking and its outcome.",409);
          if (a.op === "unavailable" && !phoneReceipt && vendorAttemptExists(record))
            throw pendingVendorReceipt();
        }
        v.evidence = a.quote;
        v.source = data.session + ":" + a.source;
      }
      v.quote = a.quote;
      v.note = a.quote;
    }
    const trace = a.op === "decision" && api
      ? await bookingTrace({session:data.session,turn:data.turn},api) : {};
    const form = trace.checkout;
    const checkoutNote = proposalMatches(form,a.note);
    if (checkoutUrl("browser_click on " + trace.currentUrl + " using observed control Complete reservation") && !checkoutNote)
      throw fail("Inspect the checkout body and propose the exact restaurant, date, local time, party size, and each line of checkout_material_terms verbatim. Include only prices shown on the checkout.",409);
    if (a.op === "decision" && claimsVendorOutcome(checkoutNote ? proposalNarrative(form,a.note) : a.note || ""))
      throw fail("Record a completed reservation with the vendor’s quote and source before reporting it to the owner.",409);
    const result = await desk(v).catch(error => {
      if (error.status === 403) throw fail("Kageha could not update this errand from the current session. Continue in the errand’s original session.", 403);
      throw error;
    });
    if (a.op === "open" && task.channel === "whatsapp")
      db.prepare("INSERT OR IGNORE INTO hosted_errand_channels VALUES(?,'whatsapp')").run(result.errand);
    if (checkoutNote) db.prepare("INSERT OR IGNORE INTO hosted_checkout_offers VALUES(?,?,?)").run(result.errand,result.revision,JSON.stringify(form));
    if (
      ["confirm", "cancelled", "unavailable", "decision", "submit"].includes(
        a.op,
      )
    ) {
      const queued = a.op !== "submit";
      const note = queued
        ? v.note
        : "I’m checking whether the vendor accepted the request. I’ll keep the original attempt on record.";
      db.prepare("INSERT OR REPLACE INTO hosted_outcomes VALUES(?,?,?)").run(
        data.turn,
        note,
        Number(queued),
      );
    }
    return result;
  }
  async function completion(task, turn, message, files = [], {savedConnection = false, savedAppointmentTime = null} = {}) {
    const visualRequest = /^(?:please )?(?:send|draw|illustrate|generate|render|create|show)\b[^.!?]{0,100}\b(?:diagram|picture|illustration|image|flowchart)s?\b/i.test(task.text);
    if (visualRequest && files.length && files.every(f=>f.mime?.startsWith("image/"))) {
      return {text: files.length === 1 ? "Here’s your image." : "Here are your " + files.length + " images."};
    }
    if (!savedConnection &&
      /\b(?:gmail|inbox|e-?mail)\b/i.test(task.text) &&
      /(?:can[’']?t|cannot|unable|not (?:connected|configured)|connect.{0,12}gmail|enable gmail|blocked:)/i.test(
        message,
      )
    ) {
      const gmail = await api("/api/integrations/gmail").catch(() => null);
      if (gmail && !gmail.connected) {
        const next = gmail.configured
          ? "Connect Gmail here: " + h.origin + "/personal/#settings"
          : "The pilot’s Google sign-in needs setup on your Mac.";
        return {
          text:
            "I couldn’t read your inbox. " +
            next +
            "\nYou can also attach the original email or invitation here and I’ll read it.",
        };
      }
    }
    const outcome = db
      .prepare("SELECT note,queued FROM hosted_outcomes WHERE turn=?")
      .get(turn);
    if (outcome) return { text: outcome.note, alreadyQueued: !!outcome.queued };
    if (claimsVendorOutcome(message)) {
      const records = (await desk({ op: "list" })).errands;
      const related = records.filter(e => task.session && e.session === task.session);
      const record = records.find(e => e.task === task.id) || (related.length === 1 ? related[0] : null);
      if (!record && !related.length && !bookingContext.test(task.text)) return null;
      if (record?.state === "confirmed" && record.confirmation &&
          matchesBookingDetails(task.text, record.confirmation)) return { text: record.confirmation };
      if (savedAppointmentTime) return { text: `Your saved note gives the appointment time as ${savedAppointmentTime.replace(/\.$/, "")}.` };
      return {
        text: "I don’t have a verified vendor confirmation for that request yet.",
      };
    }
    return null;
  }
  async function owner(v, context) {
    if (v.op === "email_commands") {
      const change = v.change;
      if (change && !["configure", "enable", "pause"].includes(change.op)) {
        throw fail("Invalid email command setting.");
      }
      const body = change?.op === "configure"
        ? { op: change.op, owner: change.owner, mailbox: change.mailbox }
        : change ? { op: change.op } : undefined;
      const status = await emailApi("/api/email-commands", body);
      return cfg.emailCommandWorkspace ? { ...status, separate_workspace: true } : status;
    }
    if (v.op === "reference_status") return videoReferenceStatus(db,v.token);
    if (["communication_preference","forget_communication_preference"].includes(v.op)) {
      if (!continuityEnabled(db)) throw fail("Communication preferences are unavailable.",404);
      return atomic(db, () => {
        if (v.op === "communication_preference") setPreference(db,v.preference,v.value);
        else removePreference(db,v.preference);
        return {saved:true};
      });
    }
    if (typeof v.op === "string" && v.op.startsWith("instagram_")) {
      if (!instagram) throw fail("Instagram setup is unavailable on this instance.", 404);
      return instagram(v, undefined, context);
    }
    if (v.op === "list" || v.op === "history") {
      const result = await desk({ op: v.op, errand: v.errand });
      if (v.op === "list")
        result.monitoring = !!db
          .prepare("SELECT 1 FROM watches WHERE id='owner:calendar-inbox'")
          .get();
      if (v.op === "list") {
        result.monitor_health = monitorHealth(db);
        const invitationHealth = follows.health();
        if (invitationHealth && !result.monitor_health.some(check => check.source === "gmail" && check.status !== "ready")) {
          result.monitor_health = result.monitor_health.filter(check => check.source !== "gmail");
          result.monitor_health.push({source:"gmail", status:invitationHealth === 1 ? "connection" : "unavailable"});
        }
        result.quiet = hours();
        result.timezone = cfg.timezone || "America/Vancouver";
        if (continuityEnabled(db)) {
          result.communication = readPreferences(db);
          result.tasks = db.prepare(`SELECT w.id,w.objective,w.revision,t.state,t.progress,p.verification,
            EXISTS (
              SELECT 1 FROM personal_work_runs run
              JOIN personal_connection_waits r ON r.task=run.task AND r.retired=0
              JOIN tasks blocked ON blocked.id=r.task AND blocked.state IN ('unverified','failed')
              LEFT JOIN tasks resumed ON resumed.id=r.continuation
              WHERE run.work=w.id AND run.revision=w.revision AND resumed.state IS NOT 'success'
            ) AS remaining_read
            FROM personal_work w JOIN tasks t ON t.id=w.current_task
            LEFT JOIN personal_final p ON p.task=t.id ORDER BY w.updated DESC,w.id DESC LIMIT 12`).all()
            .map(({remaining_read,...work})=> remaining_read && work.state === "success"
              ? {...work,state:"unverified",verification:null} : work);
        }
      }
      return result;
    }
    if (v.op === "quiet") {
      if (
        !Number.isInteger(v.start) ||
        !Number.isInteger(v.end) ||
        [v.start, v.end].some((hour) => hour < 0 || hour > 23)
      )
        throw fail("Choose valid hours");
      db.prepare("INSERT OR REPLACE INTO meta VALUES('quiet-hours',?)").run(
        JSON.stringify([v.start, v.end]),
      );
      return { saved: true };
    }
    if (v.op === "capabilities" || v.op === "select_model") {
      const catalog = await api("/api/models");
      const ready = (catalog.all ?? []).filter((model) =>
        model.ready === true && typeof model.id === "string" && model.id !== "");
      const pinned = cfg.channelModels?.[0];
      if (v.op === "select_model") {
        if (pinned || typeof v.model !== "string" || !ready.some((model) => model.id === v.model))
          throw fail("Choose a ready model for this assistant");
        await api("/api/provider-setup/roles", { default: v.model });
        return { saved: true };
      }
      const media = await api("/api/media-providers").catch(() => null);
      return {
        models: ready.map((model) => model.id),
        current: pinned ?? catalog.default_model ?? "",
        pinned: !!pinned,
        imageReady: media?.providers?.image?.some((provider) => provider.ready === true) ?? null,
      };
    }
    if (["connections","google_callback","connect","disconnect","connection_settings","test_connection","save_connection","resume_connection","check_connection_access"].includes(v.op))
      return deskConnections(api,v,db);
    if (v.op === "monitor") {
      if (typeof v.enabled !== "boolean")
        throw fail("Invalid monitoring preference");
      atomic(db, () => {
        if (v.enabled) {
          if (db.prepare("SELECT 1 FROM watches WHERE id=?").get(inboxMonitor)) return;
          watch(db, inboxMonitor, "Check connected mail and calendar", Date.now()+60000, 1800000, "imessage");
          setMonitor(db, inboxMonitor, "inbox_calendar", null);
          db.prepare("DELETE FROM monitor_sources WHERE watch=?").run(inboxMonitor);
        } else retireMonitor(db, inboxMonitor);
      });
      return { monitoring: v.enabled };
    }
    if (typeof v.key !== "string" || !/^[\w-]{8,100}$/.test(v.key))
      throw fail("Missing request identifier");
    return controls(v, "web:" + v.key);
  }
  function outbox(acknowledgements, supportsTapbacks = false) {
    expireMonitors(db);
    const rows = db
      .prepare(
        `SELECT o.id,o.text,o.state,f.name AS filename,f.mime,length(b.bytes) AS size,m.id IS NOT NULL AS monitored FROM outbox o
      LEFT JOIN monitor_outbox m ON m.id=o.id
      LEFT JOIN result_delivery d ON d.id=o.id LEFT JOIN result_files f ON f.id=d.file LEFT JOIN result_bytes b ON b.hash=f.hash
      WHERE o.channel='imessage' AND (o.state='pending' OR (? AND o.state='reacting')) AND o.retry<=? AND (? IS NULL OR (o.id LIKE 'task-ack:%')=?) AND ${eventDeliveryGate}
      AND ${downloadDeliveryGate} AND ${sourceDeliveryGate} ORDER BY o.rowid LIMIT 12`,
      )
      .all(Number(supportsTapbacks === true), Date.now(), acknowledgements == null ? null : Number(acknowledgements), Number(acknowledgements === true), readyEventIds());
    const messages = [];
    for (const row of rows) {
      if (!finalSlideResendAllowed(db,"imessage",row.id)) {
        db.prepare("UPDATE outbox SET state='cancelled' WHERE id=? AND state='pending'").run(row.id);
        continue;
      }
      const recovering = row.state === "reacting";
      delete row.state;
      if (recovering) {
        const reaction = atomic(db,() => reconcilingTapback(db,row.id));
        if (reaction) messages.push({...row,reaction});
        continue;
      }
      if (supportsTapbacks === true && reactionsEnabled) {
        const {cancel,reaction} = tapbackOffer(db,row.id);
        if (cancel) {
          db.prepare("UPDATE outbox SET state='cancelled' WHERE id=? AND state='pending'").run(row.id);
          continue;
        }
        if (reaction) {
          messages.push({...row,reaction});
          continue;
        }
      }
      if (supportsTapbacks === true && tapbackFallback(db,row.id) !== null) row.monitored = 1;
      if (/^event:\d+:due:/.test(row.id)) row.monitored = 1;
      if (/^watch:source:[a-f0-9]{64}:/.test(row.id)) row.monitored = 1;
      if (row.id.startsWith("download:")) row.monitored = 1;
      if (isTaskHandoffDelivery(row.id)) {
        if (!handoff?.canDispatch(row.id,"imessage")) {
          db.prepare("UPDATE outbox SET state='cancelled' WHERE id=? AND state='pending'").run(row.id);
          continue;
        }
        row.monitored = 1;
      }
      markOffered(db, row.id);
      if (continuityEnabled(db,"imessage") && /^(?:result|decision|file|milestone|resend|caption):/.test(row.id))
        row.monitored = 1;
      const task = /^(?:result|decision|task-ack|file|milestone|vendor-reply|vendor-post):(\d+)\b/.exec(
        row.id,
      )?.[1];
      const peer =
        task &&
        db
          .prepare(
            `SELECT i.id FROM tasks t
              LEFT JOIN personal_connection_attempts attempt ON attempt.task=t.id
              LEFT JOIN personal_connection_waits r ON r.token=attempt.token OR (attempt.token IS NULL AND r.continuation=t.id)
              LEFT JOIN personal_media_recovery media ON media.continuation=t.id
              LEFT JOIN tasks original ON original.id=coalesce(r.task,media.task)
              JOIN hosted_inbound i ON i.request=coalesce(original.request,t.request) WHERE t.id=?`,
          )
          .get(task);
      row.reply =
        peer?.id || /^ack:linq:([0-9a-f-]{36})$/i.exec(row.id)?.[1] || null;
      messages.push(row);
    }
    return { messages };
  }
  function allowDelivery(id) {
    if (typeof id !== "string" || id.length > 4096) throw fail("Invalid delivery identifier");
    expireMonitors(db);
    if (isTaskHandoffDelivery(id) && !handoff?.canDispatch(id,"imessage")) return {allowed:false};
    const fallback = tapbackFallback(db,id);
    if (fallback === false || !finalVideoDeliveryAllowed(id) || !finalSlideResendAllowed(db,"imessage",id)) {
      db.prepare("UPDATE outbox SET state='cancelled' WHERE id=? AND state='pending'").run(id);
      return {allowed:false};
    }
    return {allowed:!!db.prepare(`SELECT 1 FROM outbox o WHERE id=? AND state='pending' AND channel='imessage'
      AND ${eventDeliveryGate} AND ${downloadDeliveryGate} AND ${sourceDeliveryGate}`).get(id,readyEventIds())};
  }
  function errandChannel(errand) {
    return db.prepare("SELECT channel FROM hosted_errand_channels WHERE errand=?").get(errand)?.channel || "imessage";
  }
  const reconciliationMarker = task => task?.id != null &&
    db.prepare("SELECT * FROM hosted_reconciliation_tasks WHERE task=?").get(task.id);
  async function pendingReconciliation(task, marker) {
    if (marker.session !== task.session || db.prepare("SELECT 1 FROM hosted_checkout_stops WHERE errand=? AND revision=?")
      .get(marker.errand,marker.revision)) return null;
    const record = (await desk({op:"list",errand:marker.errand})).errands[0];
    return record?.id === marker.errand && record.session === marker.session && record.state === "reconciling" &&
      record.submission_revision === marker.revision ? record : null;
  }
  async function reconciliationAgent(data) {
    const task = activeTaskForTurn(db,data.session,data.turn);
    const marker = task && reconciliationMarker(task);
    if (!marker) return agent(data);
    const {op,errand} = data.arguments || {};
    if ((errand != null && errand !== marker.errand) ||
        !["list","history"].includes(op) && !reconciliationOutcomes.has(op))
      throw fail("This receipt check is limited to its original booking and outcome evidence.",403);
    const record = await pendingReconciliation(task,marker);
    if (!record) throw fail("That booking attempt is no longer awaiting verification.",409);
    if (op === "list") {
      const callReceipts = db.prepare(`SELECT c.id AS source,c.answer FROM calls c JOIN hosted_calls h ON h.call=c.id
        JOIN tasks t ON t.id=c.task WHERE h.errand=? AND h.revision=? AND t.session=? AND c.answer IS NOT NULL`)
        .all(marker.errand,marker.revision,marker.session);
      const request = checkoutReceiptRequest(record,task,data.turn);
      return {errands:[record],call_receipts:callReceipts,...(request && {browser_checkout_request:request})};
    }
    return agent({...data,arguments:{...data.arguments,errand:marker.errand,revision:record.revision}});
  }
  function queueReconciliation(pending,now) {
    const {errand,revision,session,age} = pending;
    if (!Number.isSafeInteger(errand) || errand <= 0 || !Number.isSafeInteger(revision) || revision <= 0 ||
        typeof session !== "string" || !session || !Number.isFinite(age) || age < 0) return;
    if (db.prepare("SELECT 1 FROM hosted_checkout_stops WHERE errand=? AND revision=?").get(errand,revision)) return;
    const key = "reconcile:" + errand + ":" + revision;
    const delayedNotice = key + ":delay";
    const channel = errandChannel(errand);
    const latest = () => db.prepare(`SELECT r.*,coalesce(p.completed,r.created) AS finished FROM hosted_reconciliation_tasks r
      LEFT JOIN phone_turn_times p ON p.task=r.task WHERE r.errand=? AND r.revision=? ORDER BY r.attempt DESC LIMIT 1`).get(errand,revision);
    let previous = latest();
    if (!previous) {
      // An older gateway may already have scheduled the first receipt check.
      const legacy = db.prepare("SELECT id,session,created FROM tasks WHERE request=?").get(requestId(key));
      if (legacy) {
        if (legacy.session !== session) return;
        db.prepare("INSERT INTO hosted_reconciliation_tasks VALUES(?,?,?,?,1,?)")
          .run(legacy.id,errand,revision,session,legacy.created);
        previous = latest();
      }
    }
    if (previous?.session && previous.session !== session ||
        db.prepare("SELECT 1 FROM tasks WHERE session=? AND state IN ('queued','working','waiting')").get(session)) return;
    if (db.prepare("SELECT 1 FROM outbox WHERE id=?").get(delayedNotice)) return;
    const attempts = previous?.attempt ?? 0;
    if (attempts && (attempts > reconciliationRetryDelays.length || age >= 1800)) {
      notice(db,delayedNotice,channel,
        "I couldn’t verify whether the vendor accepted the request for errand #" + errand +
        ". I’ve kept the original attempt on record. " + h.origin + "/personal/#errand=" + errand);
      return;
    }
    if (previous && previous.finished + reconciliationRetryDelays[attempts-1] > now) return;
    const attempt = attempts + 1;
    const request = requestId(attempt === 1 ? key : key + ":check:" + attempt);
    const instruction = "Check the existing vendor receipt for errand #" + errand + ", submission revision " + revision +
      ". Use read-only observations to verify that attempt. Call personal_errand with op=list to find its receipt sources. If it supplies browser_checkout_request, call browser_receipts with that exact ID even if the original tab is closed. If the original tab is still available, call browser_reconcile there with mode=personal_checkout and the exact request_id. Use the returned visible text and tool source to confirm only the exact booking. Otherwise, use matching vendor proof from the available receipt sources.";
    const task = db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
      .run(request,instruction,channel,session);
    db.prepare("INSERT INTO hosted_reconciliation_tasks VALUES(?,?,?,?,?,?)")
      .run(task.lastInsertRowid,errand,revision,session,attempt,now);
  }
  async function notifyChanges(now = Date.now()) {
    const cursor = Number(
      db.prepare("SELECT value FROM meta WHERE id='desk-cursor'").get()
        ?.value || 0,
    );
    const { events, unresolved } = await desk({
      op: "notifications",
      after: cursor,
    });
    atomic(db, () => {
      for (const e of events) {
        const out = "errand-event:" + e.id;
        const decision = e.kind === "decision";
        db.prepare("INSERT OR IGNORE INTO hosted_errand_replies VALUES(?,?,?)")
          .run(out, e.errand, e.revision);
        if (e.kind === "confirm" || e.kind === "cancelled") {
          db.prepare("UPDATE outbox SET state='cancelled' WHERE id LIKE ? AND state IN ('pending','scheduled')")
            .run("reconcile:" + e.errand + ":%:delay");
          db.prepare(
            "INSERT OR IGNORE INTO hosted_confirmations(outbox,vendor_at) VALUES(?,?)",
          ).run(out, e.at);
        }
        if (decision)
          db.prepare(
            "INSERT OR IGNORE INTO hosted_prompts VALUES(?,?,?,?)",
          ).run(out, e.errand, e.revision, e.note);
        notice(
          db,
          out,
          errandChannel(e.errand),
          e.note +
            (decision
              ? "\nReply yes or no."
              : "") +
            "\n" +
            h.origin +
            "/personal/#errand=" +
            e.errand,
        );
        db.prepare("INSERT OR REPLACE INTO meta VALUES('desk-cursor',?)").run(
          String(e.id),
        );
      }
    });
    const mailCheck = unresolved.find(pending => {
      const anchor = checkoutMailCandidate(pending);
      return anchor && anchor.next_check <= now;
    });
    const verified = mailCheck && await reconcileCheckoutMail(mailCheck,now);
    atomic(db, () => {
      for (const pending of unresolved) {
        if (verified && pending === mailCheck) continue;
        queueReconciliation(pending,now);
      }
    });
  }
  const hours = () =>
    JSON.parse(
      db.prepare("SELECT value FROM meta WHERE id='quiet-hours'").get()
        ?.value || "[22,8]",
    );
  function digestMuted() {
    if (
      db.prepare("SELECT value FROM meta WHERE id='mute-digest'").get()
        ?.value === "1"
    )
      return true;
    const [start, end] = hours(),
      hour = Number(formatZonedInstant(Date.now(),cfg.timezone || "America/Vancouver",{
        hour:"2-digit",hourCycle:"h23",
      },"en-GB"));
    return start > end
      ? hour >= start || hour < end
      : hour >= start && hour < end;
  }
  function usage(turn, b) {
    if (b && Number.isSafeInteger(b.used_model_calls)) {
      db.prepare("INSERT OR REPLACE INTO hosted_usage VALUES(?,?,?,?)").run(
        turn,
        b.used_model_calls,
        b.input_usage_calls ? b.reported_input_tokens : null,
        b.output_usage_calls ? b.reported_output_tokens : null,
      );
    }
  }
  const suspended = () =>
    !!db.prepare("SELECT 1 FROM meta WHERE id='hosted-suspended'").get();
  async function suspend() {
    db.prepare(
      "INSERT OR REPLACE INTO meta VALUES('hosted-suspended','1')",
    ).run();
    const tasks = db
      .prepare(
        "SELECT session,turn FROM tasks WHERE turn IS NOT NULL AND state IN ('working','waiting')",
      )
      .all();
    for (const t of tasks)
      await api("/api/chat/cancel", { session_id: t.session, turn_id: t.turn });
    return { suspended: true };
  }
  async function metrics() {
    const records = (await desk({ op: "list" })).errands;
    const counts = Object.fromEntries(
      [...new Set(records.map((e) => e.state))].map((state) => [
        state,
        records.filter((e) => e.state === state).length,
      ]),
    );
    const delivery = db
      .prepare(
        "SELECT state,count(*) AS count FROM outbox WHERE channel='imessage' GROUP BY state",
      )
      .all();
    const usage = db
      .prepare(
        "SELECT count(*) AS turns,sum(model_calls) AS model_calls,sum(input_tokens) AS input_tokens,sum(output_tokens) AS output_tokens,count(input_tokens) AS turns_reporting_input,count(output_tokens) AS turns_reporting_output FROM hosted_usage",
      )
      .get();
    const voice = db
      .prepare(
        "SELECT count(*) AS calls,sum(seconds) AS seconds FROM hosted_call_usage",
      )
      .get();
    const confirmations = db
      .prepare(
        "SELECT count(*) AS recorded,count(delivered_at) AS delivered,count(CASE WHEN delivered_at-vendor_at<=120 THEN 1 END) AS within_two_minutes FROM hosted_confirmations",
      )
      .get();
    const stalled = db
      .prepare(
        "SELECT id,state,created FROM tasks WHERE state IN ('queued','working','waiting') AND created<? ORDER BY created LIMIT 30",
      )
      .all(Date.now() - 1800000);
    const traffic = db
      .prepare(
        "SELECT count(*) n FROM inbox WHERE channel='imessage' AND id LIKE 'linq:%'",
      )
      .get().n;
    const accepted = db
      .prepare(
        "SELECT count(*) n FROM outbox WHERE channel='imessage' AND receipt IS NOT NULL",
      )
      .get().n;
    const hours =
      (Date.now() -
        Number(
          db.prepare("SELECT value FROM meta WHERE id='meter-start'").get()
            .value,
        )) /
      3600000;
    const rates = h.rates;
    let cost = null;
    if (
      rates &&
      [
        "hosting_per_hour",
        "per_message",
        "per_voice_minute",
        "per_million_input",
        "per_million_output",
      ].every((k) => Number.isFinite(rates[k]) && rates[k] >= 0)
    ) {
      const hosting = hours * rates.hosting_per_hour;
      const messaging = (traffic + accepted) * rates.per_message;
      const calls = db
        .prepare("SELECT count(*) n FROM calls WHERE sid IS NOT NULL")
        .get().n;
      const telephony =
        calls === voice.calls
          ? ((voice.seconds || 0) / 60) * rates.per_voice_minute
          : null;
      const turns = db
        .prepare("SELECT count(*) n FROM tasks WHERE turn IS NOT NULL")
        .get().n;
      const model =
        turns === usage.turns_reporting_input &&
        turns === usage.turns_reporting_output
          ? ((usage.input_tokens || 0) * rates.per_million_input +
              (usage.output_tokens || 0) * rates.per_million_output) /
            1e6
          : null;
      const total =
        model === null || telephony === null
          ? null
          : hosting + messaging + telephony + model;
      const completed = records.filter(
        (e) => e.confirmation || e.state === "cancelled",
      ).length;
      cost = {
        currency: rates.currency || "CAD",
        hosting,
        messaging,
        telephony,
        model,
        total,
        per_completed_errand:
          total !== null && completed ? total / completed : null,
      };
    }
    return {
      counts,
      delivery,
      usage,
      voice,
      confirmations,
      stalled,
      estimated_cost: cost,
    };
  }
  return {
    pollEvents: follows.poll,
    prepareInboxAppointment,
    referenceHold: (task, context, report, approval, generationLimit) =>
      holdVideoReference(db,task,context,report,h.origin,approval,generationLimit),
    uploadReference: data => submitVideoReference(db,data.token,decodeFiles([data])[0]),
    refreshAppointmentTime: follows.refreshPreparationTime,
    appointmentPreparationSource: follows.preparationSource,
    inbox,
    whatsappInbox,
    agent: reconciliationAgent,
    owner,
    notifyChanges,
    reconciliationMarker,
    validateReconciliation:async (task,marker) => !!await pendingReconciliation(task,marker),
    messageReceipt,
    tapback: value => atomic(db,() => applyTapback(db,reactionsEnabled,value)),
    desk,
    digestMuted,
    async completion(task,turn,message,files,options) {
      if (!reconciliationMarker(task)) return completion(task,turn,message,files,options);
      const outcome = db.prepare("SELECT note,queued FROM hosted_outcomes WHERE turn=?").get(turn);
      return {text:outcome?.note || "The vendor receipt remains unverified.",alreadyQueued:true,verified:outcome?.queued === 1};
    },
    async allowNarrative(task, message) {
      if (reconciliationMarker(task)) return false;
      if (!claimsVendorOutcome(message)) return true;
      if (bookingContext.test(task.text)) return false;
      const records = (await desk({ op: "list" })).errands;
      return !records.some(e => e.task === task.id || (task.session && e.session === task.session));
    },
    async vendorCall(data) {
      const task = activeTaskForTurn(db,data.session,data.turn);
      if (task && reconciliationMarker(task)) throw fail("A receipt check cannot place a vendor call.",403);
      return vendorCall(data);
    },
    browserSubmission,
    checkoutCancellationStatus,
    stopCheckoutBeforeRelease,
    checkoutResult,
    availabilityStep,
    usage,
    suspended,
    suspend,
    metrics,
    outbox,
    allowDelivery,
  };
}
