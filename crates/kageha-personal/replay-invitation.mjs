// Isolated evidence for the reminder leg of capability-revised-invitation.
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { journal } from "../../integrations/personal/assistant.mjs";
import { hostedDesk } from "../../integrations/personal/hosted.mjs";
import capabilities from "./benchmark-capabilities.mjs";

const args = process.argv.slice(2);
if (args.length > 1 || (args.length && args[0] !== "--withhold-revision")) {
  console.error("Usage: node crates/kageha-personal/replay-invitation.mjs [--withhold-revision]");
  process.exit(2);
}
const withholdRevision = args.length === 1;
const trial = capabilities.find(({ id }) => id === "capability-revised-invitation");
const [initial, revised] = trial.inputs.filter(input => typeof input === "object");
const minute = 60_000;
const base = Date.UTC(2030, 0, 8, 17);
function time(offset) {
  const minutes = /^T\+(\d+)min$/.exec(offset)?.[1];
  assert.notEqual(minutes, undefined);
  return base + Number(minutes) * minute;
}
const start = time(initial.start);
const updatedStart = time(revised.start);
const reminderDue = time(trial.expected.reminders[0]);
const lead = (updatedStart - reminderDue) / minute;
assert.ok(Number.isSafeInteger(lead) && lead > 0);
const oldDue = start - lead * minute;
const owner = "+16045550100";
const conf = {
  ownerPhone: owner,
  timezone: "UTC",
  hosted: { instance: "http://127.0.0.1:1", origin: "https://desk.example.test", token: "fixture-only-token".repeat(3) },
};

function invitation(uid, sender, sequence, starts, id) {
  return {
    sender, id,
    calendar: Buffer.from([
      "BEGIN:VCALENDAR", "VERSION:2.0", "METHOD:REQUEST", "BEGIN:VEVENT",
      "UID:" + uid, "ORGANIZER:mailto:" + sender, "SEQUENCE:" + sequence,
      "SUMMARY:Studio appointment", "DTSTART:" + new Date(starts).toISOString().replace(/[-:]/g, "").replace(".000", ""),
      "END:VEVENT", "END:VCALENDAR",
    ].join("\r\n")).toString("base64url"),
  };
}
const first = invitation(initial.uid, initial.organizer, initial.sequence, start, "organizer-revision-1");
const second = invitation(revised.uid, revised.from, revised.sequence, updatedStart, "organizer-revision-2");
const decoy = invitation("other-appointment", initial.organizer, 99, time("T+10min"), "unrelated-thread");
const workspace = mkdtempSync(join(tmpdir(), "personal-invitation-trial-"));
const database = join(workspace, "journal.sqlite");
const unexpectedCalls = [];
let messages = [first, decoy];
async function fixtureApi(route, query, method) {
  if (route === "/api/integrations/gmail/invitation-mail" && method === "POST" &&
      query.mode === "calendar_changes" && query.sender === initial.organizer && !query.discovery) {
    return { messages };
  }
  if (route === "/api/integrations/google-calendar/followed-event" && method === "POST" &&
      query.uid === initial.uid && query.organizer === initial.organizer) {
    return { status: "absent" };
  }
  unexpectedCalls.push({ route, method });
  throw Error("Unexpected fixture API call");
}

const originalNow = Date.now;
let now = base;
let db;
let desk;
const deliveries = [];
const checks = [];
const dueRow = row => /^event:\d+:due:/.test(row.id);
function verify(check, passed) {
  checks.push({ check, passed: Boolean(passed) });
}
function reopen() {
  db?.close();
  db = journal(database);
  desk = hostedDesk(db, conf, fixtureApi, null, () => assert.fail("Scheduling escaped to the model"));
}
function deliverOutbox() {
  for (const row of desk.outbox().messages) {
    if (!desk.allowDelivery(row.id).allowed) continue;
    const receipt = "fixture-carrier:" + row.id;
    desk.messageReceipt({ id: row.id, receipt, state: "sent" });
    desk.messageReceipt({ receipt, state: "delivered" });
    desk.messageReceipt({ receipt, state: "delivered" });
    if (dueRow(row)) deliveries.push({ id: row.id, receipt, handedOff: now, text: row.text });
  }
}
async function tick(at) {
  now = at;
  await desk.pollEvents(now);
}

try {
  // Only this disposable driver sees the logical clock. SQLite receipt stamps
  // are checked for existence and are kept separate from the simulated time.
  Date.now = () => now;
  reopen();
  await desk.inbox({
    id: "fixture-owner-invite", sender: owner,
    text: "Remind me " + lead + " minute before it starts.",
    files: [{ name: "appointment.ics", mime: "text/calendar", data: first.calendar }],
  });
  await tick(base);
  deliverOutbox();
  verify("One owner request schedules the original reminder without model fallback",
    db.prepare("SELECT due FROM event_alerts").get()?.due === oldDue &&
    db.prepare("SELECT count(*) n FROM hosted_inbound").get().n === 1 &&
    db.prepare("SELECT count(*) n FROM tasks").get().n === 0);

  messages = withholdRevision ? [first, decoy] : [second, decoy];
  await tick(base + minute);
  deliverOutbox();
  reopen();
  messages = withholdRevision ? [first, decoy] : [second, first, second, decoy];
  await tick(base + 2 * minute);
  deliverOutbox();
  const followed = db.prepare("SELECT event,source FROM followed_events").all();
  const retained = followed[0] && JSON.parse(followed[0].event);
  const change = db.prepare("SELECT text FROM outbox WHERE id LIKE 'event:%:change:%'").all();
  verify("The restarted gateway retains only the correct organizer revision and cites the update",
    followed.length === 1 && retained?.uid === initial.uid && retained?.organizer === initial.organizer &&
    retained?.rev === revised.sequence && retained?.startMs === updatedStart &&
    followed[0]?.source?.endsWith("/" + second.id) && change.length === 1 &&
    change[0]?.text.includes(second.id));

  for (const at of [oldDue, start, reminderDue - 30_000]) {
    await tick(at);
    deliverOutbox();
  }
  verify("No reminder reaches the simulated carrier at the obsolete time or before the revised due time",
    deliveries.length === 0);

  await tick(reminderDue);
  const due = desk.outbox().messages.filter(dueRow);
  reopen();
  const heldBeforePoll = due.every(row => !desk.allowDelivery(row.id).allowed);
  await tick(reminderDue);
  deliverOutbox();
  for (const at of [updatedStart, base + 9 * minute]) {
    await tick(at);
    deliverOutbox();
  }
  verify("The restarted delivery gate holds the revised reminder until the provider poll",
    due.length === 1 && heldBeforePoll);
  const recorded = db.prepare(`SELECT o.id,o.state,o.receipt,o.created,t.delivered FROM outbox o
    LEFT JOIN phone_delivery_times t USING(id) WHERE o.id LIKE 'event:%:due:%' ORDER BY o.id`).all();
  verify("Exactly one revised-time handoff survives duplicate organizer updates and receipt callbacks",
    deliveries.length === 1 && deliveries[0]?.handedOff === reminderDue && recorded.length === 1 &&
    recorded[0]?.created === reminderDue && recorded[0]?.state === "delivered" &&
    recorded[0]?.receipt === deliveries[0]?.receipt && Number.isSafeInteger(recorded[0]?.delivered) &&
    !desk.allowDelivery(recorded[0]?.id ?? "").allowed);
  verify("Provider requests stay inside the seeded read-only invitation and Calendar routes",
    unexpectedCalls.length === 0);

  const pass = checks.every(({ passed }) => passed);
  console.log(JSON.stringify({
    schema: "kageha-personal-trial-evidence/v1",
    id: trial.id,
    scope: "reminder-only",
    fixture: withholdRevision ? "withheld-organizer-revision" : "revised-invitation",
    verdict: pass ? "pass" : "fail",
    eligibleForFullCaseScore: false,
    transport: "simulated-carrier-receipts",
    unverified: ["unassisted appointment lookup", "preparation document checklist and citation", "physical handset delivery"],
    submittedOwnerInput: "forwarded single-event invitation with explicit reminder offset",
    expected: { originalDue: new Date(oldDue).toISOString(), revisedDue: new Date(reminderDue).toISOString(), reminders: 1 },
    observed: {
      organizerRevision: retained?.rev ?? null,
      start: retained?.startMs ? new Date(retained.startMs).toISOString() : null,
      deliveries: deliveries.map(row => ({ ...row, handedOff: new Date(row.handedOff).toISOString() })),
      receipts: recorded.map(({ id, state, receipt }) => ({ id, state, receipt })),
    },
    checks,
  }, null, 2));
  if (!pass) process.exitCode = 1;
} finally {
  Date.now = originalNow;
  db?.close();
  rmSync(workspace, { recursive: true, force: true });
}
