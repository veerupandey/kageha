import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, notice } from "./assistant.mjs";
import { configureContinuity } from "./continuity.mjs";
import { collectResults, ownerFileId, queueResults } from "./results.mjs";
import { worker } from "./runtime.mjs";
import { initScheduledJobs, scheduledJob } from "./scheduled-jobs.mjs";

const digest = value => createHash("sha256").update(value).digest("hex").slice(0, 32);
const cfg = {
  toolToken: "test-tool-token".repeat(4),
  ownerPhone: "+12025550125",
  backend: "http://127.0.0.1:4311",
  emailCommandWorkspace: { origin: "http://127.0.0.1:4312" },
  hosted: { origin: "https://schedule.example.test", token: "test-host-token".repeat(4) },
};
const name = "Scheduled result from verified private workspace";
const result = "The scheduled calculation is complete.";
const firstCursor = 210;
const finalCursor = 224;

function open(t, file = ":memory:", profile = cfg) {
  const db = journal(file);
  t.after(() => { if (db.isOpen) db.close(); });
  initActions(db);
  configureContinuity(db, "imessage");
  initScheduledJobs(db, profile);
  return db;
}

function track(db, profile = cfg) {
  const session = "scheduled-" + digest("scheduled-workspace-test");
  const request = session;
  const turn = digest(`${session}:${request}`);
  const { binding } = scheduledJob(db, profile, { op: "binding", channel: "imessage" });
  const command = { op: "track", binding, channel: "imessage", request, session, turn, name };
  assert.deepEqual(scheduledJob(db, profile, command), { delivery: "pending" });
  const row = db.prepare("SELECT id FROM tasks WHERE request=?").get(request);
  assert.ok(row);
  return { id: row.id, request, session, turn, command };
}

function inspect(db, occurrence) {
  const task = () => db.prepare("SELECT state,cursor,progress,retry FROM tasks WHERE id=?").get(occurrence.id);
  const route = () => db.prepare("SELECT host,origin,late FROM personal_scheduled_routes WHERE task=?").get(occurrence.id);
  const outbox = () => db.prepare("SELECT id,text FROM outbox ORDER BY rowid").all().map(row => ({ ...row }));
  return { task, route, outbox };
}

const statusError = status => Object.assign(Error("Native fixture error"), { status });

function backend(occurrence, { presence = "exact", pageMode = "complete" } = {}) {
  const calls = [];
  const root = `/api/sessions/${occurrence.session}`;
  const exact = { turn_id: occurrence.turn, request_id: occurrence.request, status: "success" };
  const finalized = () => ({ kind: "done", turn_id: occurrence.turn, sequence: finalCursor, payload: {
    status: "success", message: result, turn_artifacts: [],
  } });
  const api = async (path, data, method) => {
    calls.push(path);
    assert.equal(data, undefined, `A tracked occurrence only reads native routes: ${path}`);
    assert.ok(method === undefined || method === "GET");
    if (path === `${root}/requests/${occurrence.request}`) {
      if (presence === "absent") throw statusError(404);
      if (presence === "unknown") throw statusError(503);
      if (presence === "wrong-turn") return { receipt: { state: "finished", turn_id: "another-turn" }, turn: { turn_id: "another-turn" } };
      return { receipt: { state: "finished", turn_id: occurrence.turn, result_status: "success" },
        turn: { turn_id: occurrence.turn, status: "success", phase: "completed" } };
    }
    const url = new URL(path, "http://127.0.0.1");
    assert.equal(url.pathname, `${root}/events`);
    assert.equal(url.searchParams.get("turn_id"), occurrence.turn);
    assert.equal(presence, "exact");
    const cursor = Number(url.searchParams.get("after_sequence"));
    if (pageMode === "paged" && !cursor) return { turn: exact, next_after: firstCursor, has_more: true,
      events: [{ kind: "assistant_progress", turn_id: occurrence.turn, sequence: firstCursor, payload: { text: "Progress" } }] };
    if (pageMode === "paged") assert.equal(cursor, firstCursor);
    if (["foreign-request", "foreign-event", "foreign-payload"].includes(pageMode)) return {
      turn: pageMode === "foreign-request" ? { ...exact, request_id: "unrelated" } : exact, next_after: finalCursor,
      events: [{ ...finalized(), turn_id: pageMode === "foreign-event" ? "unrelated" : occurrence.turn,
        payload: { status: "success", message: "Foreign screenshot", scheduled_capture: true,
          ...(pageMode === "foreign-payload" && { turn_id: "unrelated" }), turn_artifacts: ["artifacts/unrelated.jpg"] } }] };
    return { turn: exact, next_after: finalCursor, events: [finalized()] };
  };
  api.file = async path => {
    calls.push(path);
    assert.fail(`This tracked occurrence must not read an artifact: ${path}`);
  };
  return { api, calls };
}

const tick = (db, primary, email, profile = cfg) =>
  worker(db, primary.api, assert.fail, profile, undefined, undefined, email.api)();

async function until(check, description) {
  for (let index = 0; index < 120; index++) {
    if (check()) return;
    await delay(10);
  }
  assert.fail(description);
}

const receiptCalls = source => source.calls.filter(path => path.includes("/requests/"));
const eventCalls = source => source.calls.filter(path => path.includes("/events?"));

test("scheduled receipts expose only the paired run's frozen PDF", t => {
  const db = open(t);
  const occurrence = track(db);
  const path = "workspace/outputs/release.pdf";
  const ref = { ref: path, name: "release.pdf", mime: "application/pdf" };
  const original = Buffer.from("%PDF-1.4\nOriginal report\n%%EOF");
  const revision = Buffer.from("%PDF-1.4\nLater revision\n%%EOF");
  const sha = bytes => createHash("sha256").update(bytes).digest("hex");
  for (const bytes of [original, revision]) {
    queueResults(db, occurrence.id, "imessage", [{ ...ref, bytes, hash: sha(bytes) }],
      "file:" + occurrence.id, cfg, notice);
  }
  db.prepare("UPDATE outbox SET state='delivered'").run();

  const { binding, session, turn } = occurrence.command;
  const receipts = runs => scheduledJob(db, cfg, { op: "receipts", runs });
  const before = inspect(db, occurrence).outbox();
  assert.deepEqual(receipts([{ binding: "OTHER_OWNER", session, turn },
    { binding, session, turn: "0".repeat(32) },
    { binding, session: "scheduled-" + "0".repeat(32), turn }]), { deliveries: {}, reports: {} });
  const { deliveries, reports } = receipts([{ binding, session, turn }]);
  assert.deepEqual(deliveries, { [turn]: "delivered" });
  assert.equal(reports[turn].path, path);
  assert.equal(reports[turn].sha256, sha(original));
  assert.match(reports[turn].href, /^\/api\/personal\/files\//);
  const id = ownerFileId(reports[turn].href.split("/").at(-1), cfg.hosted.token);
  assert.equal(id, occurrence.id + ":" + path);
  assert.deepEqual(inspect(db, occurrence).outbox(), before);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM tasks").get().n, 1);
});

test("reading a scheduled artifact after an overwrite never queues the replacement", async t => {
  const db = open(t);
  const occurrence = track(db);
  const ref = "workspace/outputs/release.pdf";
  const original = Buffer.from("%PDF-1.4\nOriginal report\n%%EOF");
  const expected = createHash("sha256").update(original).digest("hex");
  const replacement = Buffer.from("%PDF-1.4\nReplacement report\n%%EOF");
  const api = { file: async () => replacement };
  const files = await collectResults(api, occurrence.session, {
    turn_artifacts: [ref],
    turn_artifact_hashes: { [ref]: expected },
  });
  assert.deepEqual(files, [{ ref, name: "release.pdf", error: "no longer matches the saved version" }]);
  queueResults(db, occurrence.id, "imessage", files, "file:" + occurrence.id, cfg, notice);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM result_files").get().n, 0);
  assert.deepEqual(inspect(db, occurrence).outbox(), [
    { id: "file:" + occurrence.id + ":" + ref, text: "release.pdf no longer matches the saved version." },
  ]);
});

test("a sole exact email workspace owns every scheduled event page after the gateway restarts", async t => {
  const dir = mkdtempSync(join(tmpdir(), "kageha-schedule-workspace-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const path = join(dir, "journal.sqlite");
  const before = open(t, path);
  const occurrence = track(before);
  const initial = inspect(before, occurrence);
  const primary = backend(occurrence, { presence: "absent" });
  const email = backend(occurrence, { pageMode: "paged" });
  tick(before, primary, email);
  await until(() => initial.task().cursor === firstCursor, "first event page never advanced");
  assert.equal(initial.task().state, "working");
  const pin = initial.route();
  assert.equal(pin.host, "email");
  assert.equal(pin.origin, cfg.emailCommandWorkspace.origin);
  assert.equal(pin.late, 0);
  assert.equal(receiptCalls(primary).length, 1);
  assert.equal(receiptCalls(email).length, 1);
  assert.equal(eventCalls(primary).length, 0);
  assert.equal(eventCalls(email).length, 1);
  assert.deepEqual(initial.outbox(), []);
  before.close();

  const after = open(t, path);
  const restored = inspect(after, occurrence);
  const reloadedPrimary = backend(occurrence);
  const reloadedEmail = backend(occurrence, { pageMode: "paged" });
  assert.deepEqual(scheduledJob(after, cfg, occurrence.command), { delivery: "pending" });
  tick(after, reloadedPrimary, reloadedEmail);
  await until(() => restored.task().state === "success", "pinned workspace never delivered its terminal page");
  assert.deepEqual(restored.route(), pin);
  assert.equal(restored.task().cursor, finalCursor);
  assert.deepEqual(reloadedPrimary.calls, []);
  assert.equal(receiptCalls(reloadedEmail).length, 1);
  assert.equal(eventCalls(reloadedEmail).length, 1);
  assert.deepEqual(restored.outbox(), [{ id: `result:${occurrence.id}`, text: `${name}\n\n${result}` }]);
  assert.deepEqual(scheduledJob(after, cfg, occurrence.command), { delivery: "pending" });
  assert.equal(after.prepare("SELECT count(*) AS n FROM tasks WHERE request=?").get(occurrence.request).n, 1);
  assert.equal(restored.outbox().length, 1);
});

test("duplicate, absent or inconclusive backend receipts cannot claim a tracked occurrence", async t => {
  for (const [label, primaryPresence, emailPresence] of [
    ["both claim it", "exact", "exact"], ["a competing host is unavailable", "unknown", "exact"],
    ["a receipt points to another turn", "wrong-turn", "exact"], ["both lack the run", "absent", "absent"],
  ]) await t.test(label, async t => {
    const db = open(t);
    const occurrence = track(db);
    const observed = inspect(db, occurrence);
    const primary = backend(occurrence, { presence: primaryPresence });
    const email = backend(occurrence, { presence: emailPresence });
    tick(db, primary, email);
    await until(() => receiptCalls(primary).length === 1 && receiptCalls(email).length === 1, "both ownership probes did not run");
    await until(() => observed.task().retry > Date.now(), "unresolved route did not back off");
    assert.equal(observed.route(), undefined);
    assert.equal(observed.task().state, "working");
    assert.equal(observed.task().cursor, 0);
    assert.deepEqual(observed.outbox(), []);
    assert.equal(eventCalls(primary).length, 0);
    assert.equal(eventCalls(email).length, 0);
  });
});

test("a configured origin change cannot redirect a pinned scheduled occurrence", async t => {
  const db = open(t);
  const occurrence = track(db);
  const observed = inspect(db, occurrence);
  tick(db, backend(occurrence, { presence: "absent" }), backend(occurrence, { pageMode: "paged" }));
  await until(() => observed.task().cursor === firstCursor, "did not pin the original workspace");
  const pin = observed.route();
  const changed = { ...cfg, emailCommandWorkspace: { origin: "http://127.0.0.1:4313" } };
  const primary = backend(occurrence);
  const substitute = backend(occurrence);
  tick(db, primary, substitute, changed);
  await until(() => observed.task().retry > Date.now(), "moved workspace did not hold the old run");
  assert.deepEqual(observed.route(), pin);
  assert.equal(observed.task().cursor, firstCursor);
  assert.deepEqual(primary.calls, []);
  assert.deepEqual(substitute.calls, []);
  assert.deepEqual(observed.outbox(), []);
});

test("a terminal legacy registration beyond the delivery window retires without reading or sending the result", async t => {
  const db = open(t);
  const occurrence = track(db);
  db.prepare("UPDATE tasks SET created=? WHERE id=?").run(Date.now() - 31 * 60_000, occurrence.id);
  const observed = inspect(db, occurrence);
  const primary = backend(occurrence, { presence: "absent" });
  const email = backend(occurrence);
  tick(db, primary, email);
  await until(() => observed.task().state === "unverified", "late registration did not retire with a neutral state");
  assert.equal(observed.route().origin, cfg.emailCommandWorkspace.origin);
  assert.equal(observed.route().late, 1);
  assert.equal(observed.task().cursor, 0);
  assert.equal(receiptCalls(primary).length, 1);
  assert.equal(receiptCalls(email).length, 1);
  assert.equal(eventCalls(primary).length, 0);
  assert.equal(eventCalls(email).length, 0);
  assert.doesNotMatch(observed.task().progress, /scheduled calculation is complete/i);
  assert.deepEqual(observed.outbox(), []);
});

test("a conflicting native event envelope cannot fetch or deliver a screenshot", async t => {
  for (const pageMode of ["foreign-request", "foreign-event", "foreign-payload"]) await t.test(pageMode, async t => {
    const db = open(t);
    const occurrence = track(db);
    const observed = inspect(db, occurrence);
    const primary = backend(occurrence, { presence: "absent" });
    const email = backend(occurrence, { pageMode });
    tick(db, primary, email);
    await until(() => eventCalls(email).length === 1, "exact registered workspace was not read");
    await until(() => observed.task().retry > Date.now(), "foreign event did not hold the occurrence");
    assert.equal(observed.task().cursor, 0);
    assert.deepEqual(observed.outbox(), []);
    assert.ok(email.calls.every(path => !path.includes("/files/")));
  });
});
