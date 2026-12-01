import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { journal } from "./assistant.mjs";
import * as schedules from "./scheduled-jobs.mjs";

const { deliveryBinding, initScheduledJobs, scheduledJobReply } = schedules;

const cfg = {
  toolToken: "test-tool-token".repeat(4),
  ownerPhone: "+12025550125",
  backend: "http://127.0.0.1:4311",
  hosted: { origin: "https://schedule.example.test", token: "test-host-token".repeat(4) },
};
const emailOrigin = "http://127.0.0.1:4312";
const workspaceOrigin = "http://127.0.0.1:4313";
const command = (id, text) => ({ id: `linq:${id}`, text, channel: "imessage" });
const commandKey = ({ id }) => `schedule-${createHash("sha256").update(id).digest("hex").slice(0, 32)}`;
const job = (id, name, extras = {}) => ({ id, name, active: true, revision: 3, delivery: "imessage",
  next_run: "2026-12-01T10:00:00Z", timing: { timezone: "UTC", time: "10:00" }, ...extras });

function open(t, file = ":memory:") {
  const db = journal(file);
  t.after(() => { if (db.isOpen) db.close(); });
  initScheduledJobs(db, cfg);
  return db;
}

function native(initial, { unavailable = false, loseFirstResponse = false, holdFirstResponse, replyWith } = {}) {
  const jobs = new Map(initial.map(item => [item.id, structuredClone(item)]));
  const calls = [];
  const receipts = new Map();
  let applied = 0;
  const api = async (path, args, method) => {
    assert.equal(path, "/api/schedules");
    assert.equal(method ?? (args ? "POST" : "GET"), args ? "POST" : "GET");
    calls.push(args ? structuredClone(args) : "list");
    if (unavailable) throw Object.assign(Error("This workspace is unavailable"), { status: 503 });
    if (!args) return { jobs: [...jobs.values()].map(item => structuredClone(item)) };
    const receipt = receipts.get(args.client_request_id);
    if (receipt) {
      assert.deepEqual(args, receipt.args, "a replay changes the operation attached to its idempotency key");
      return structuredClone(receipt.result);
    }
    const current = jobs.get(args.id);
    assert.ok(current, `unexpected scheduled job ${args.id}`);
    assert.equal(args.expected_revision, current.revision);
    assert.ok(["status", "update", "cancel"].includes(args.op));
    if (args.op === "status") return { job: structuredClone(current), runs: [{ state: "completed", delivery_state: "delivered" }] };
    const changed = { ...current, revision: current.revision + 1 };
    if (args.op === "cancel") Object.assign(changed, { active: false, next_run: null });
    else changed.timing = { ...current.timing, time: args.job.timing.time };
    jobs.set(args.id, changed);
    applied++;
    const result = { job: { ...structuredClone(changed), ...replyWith } };
    receipts.set(args.client_request_id, { args: structuredClone(args), result });
    if (loseFirstResponse && applied === 1) throw Object.assign(Error("Lost committed response"), { status: 503 });
    if (holdFirstResponse && applied === 1) await holdFirstResponse;
    return structuredClone(result);
  };
  return { api, calls, jobs, applied: () => applied };
}

const target = (host, origin, backend) => ({ host, origin, api: backend.api });
const writes = backend => backend.calls.filter(call => call !== "list" && call.op !== "status");
const invoke = (db, primary, request, alternates = []) => scheduledJobReply(db, cfg, primary.api, request, alternates);

async function until(predicate, message) {
  for (let index = 0; index < 100; index++) {
    if (predicate()) return;
    await delay(10);
  }
  assert.fail(message);
}

test("listing combines available workspaces once and mentions a partial outage", async t => {
  const db = open(t);
  const primary = native([job("home", "Primary briefing"), job("disabled", "Paused job", { active: false })]);
  const email = native([job("mail", "Email workspace briefing")]);
  const offline = native([job("offline", "Unavailable project")], { unavailable: true });
  const alternates = [target("email", emailOrigin, email), target("workspace", `${emailOrigin}/`, email),
    target("shared", workspaceOrigin, offline)];
  const request = command("workspace-list", "List scheduled jobs");
  const reply = await invoke(db, primary, request, alternates);
  assert.match(reply, /Primary briefing/);
  assert.match(reply, /Email workspace briefing/);
  assert.match(reply, /(?:unavailable|couldn.t|could not|partial)/i);
  assert.doesNotMatch(reply, /Paused job|Unavailable project/);
  assert.deepEqual(primary.calls, ["list"]);
  assert.deepEqual(email.calls, ["list"]);
  assert.deepEqual(offline.calls, ["list"]);
  assert.equal(await invoke(db, primary, request, alternates), reply);
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox").get().n, 1);
  assert.equal(db.prepare("SELECT count(*) AS n FROM personal_scheduled_outbox").get().n, 1);
});

test("an entirely unavailable catalog reports the outage instead of claiming there are no jobs", async t => {
  const db = open(t);
  const primary = native([], { unavailable: true });
  const email = native([], { unavailable: true });
  const reply = await invoke(db, primary, command("list-outage", "List scheduled jobs"), [target("email", emailOrigin, email)]);
  assert.match(reply, /(?:unavailable|couldn.t|could not)/i);
  assert.doesNotMatch(reply, /no active scheduled jobs/i);
  assert.deepEqual(primary.calls, ["list"]);
  assert.deepEqual(email.calls, ["list"]);
});

test("management by exact ID or unique name addresses only the job’s verified workspace", async t => {
  const db = open(t);
  const primary = native([job("home", "mail-brief")]);
  const email = native([job("mail-brief", "Team briefing")]);
  const alternate = [target("email", emailOrigin, email)];

  const status = command("show-owner", "Show scheduled job mail-brief");
  const details = await invoke(db, primary, status, alternate);
  assert.match(details, /Team briefing/);
  assert.match(details, /Latest run completed/i);

  const reschedule = command("reschedule-owner", "Reschedule scheduled job team briefing to 09:17");
  assert.match(await invoke(db, primary, reschedule, alternate), /Team briefing/);
  const cancel = command("cancel-owner", "Cancel scheduled job mail-brief");
  assert.match(await invoke(db, primary, cancel, alternate), /Cancelled/i);

  assert.ok(primary.calls.every(call => call === "list"));
  assert.deepEqual(email.calls.filter(call => call !== "list"), [
    { op: "status", id: "mail-brief", expected_revision: 3, client_request_id: commandKey(status) },
    { op: "update", id: "mail-brief", expected_revision: 3, client_request_id: commandKey(reschedule), job: { timing: { time: "09:17" } } },
    { op: "cancel", id: "mail-brief", expected_revision: 4, client_request_id: commandKey(cancel) },
  ]);
  assert.equal(email.jobs.get("mail-brief").timing.time, "09:17");
  assert.equal(email.jobs.get("mail-brief").active, false);
  assert.equal(email.applied(), 2);
});

test("ambiguous or incomplete lookup cannot mutate a scheduled job", async t => {
  for (const [label, query, local, remote, unavailable] of [
    ["duplicate name", "Daily digest", job("home", "Daily digest"), job("mail", "Daily digest"), false],
    ["duplicate ID on different origins", "copied", job("copied", "Primary digest"), job("copied", "Email digest"), false],
    ["an unavailable catalog", "Daily digest", job("home", "Daily digest"), job("mail", "Hidden digest"), true],
  ]) await t.test(label, async t => {
    const db = open(t);
    const primary = native([local]);
    const email = native([remote], { unavailable });
    const reply = await invoke(db, primary, command("ambiguous", `Cancel scheduled job ${query}`), [target("email", emailOrigin, email)]);
    assert.match(reply, /(?:more than one|couldn.t|could not|unavailable|multiple|which)/i);
    assert.deepEqual(writes(primary), []);
    assert.deepEqual(writes(email), []);
    assert.equal(primary.jobs.get(local.id).active, true);
    assert.equal(email.jobs.get(remote.id).active, true);
  });
});

test("an explicit Email workspace selector distinguishes identical IDs", async t => {
  const db = open(t);
  const primary = native([job("copied", "Daily digest")], { unavailable: true });
  const email = native([job("copied", "Daily digest")]);
  const request = command("explicit-email", "Cancel scheduled job copied in Email workspace");
  const reply = await invoke(db, primary, request, [target("email", emailOrigin, email)]);
  assert.match(reply, /Cancelled/i);
  assert.deepEqual(writes(primary), []);
  assert.deepEqual(writes(email), [{ op: "cancel", id: "copied", expected_revision: 3, client_request_id: commandKey(request) }]);
  assert.equal(email.jobs.get("copied").active, false);
  assert.equal(primary.jobs.get("copied").active, true);
});

test("a lost mutation response replays the identical request on the pinned origin after restart", async t => {
  const dir = mkdtempSync(join(tmpdir(), "kageha-scheduled-management-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const path = join(dir, "journal.sqlite");
  const before = open(t, path);
  const email = native([job("mail", "Daily digest")], { loseFirstResponse: true });
  const primary = native([job("home", "Unrelated job")]);
  const request = command("reschedule-lost", "Reschedule scheduled job Daily digest to 11:45");
  const alternate = [target("email", emailOrigin, email)];
  // Native commits the operation, but this gateway execution loses the response before saving its reply.
  const checking = await invoke(before, primary, request, alternate);
  assert.match(checking, /check|confirm/i);
  assert.equal(email.applied(), 1);
  assert.equal(before.prepare("SELECT reply FROM inbox WHERE id=?").get(request.id), undefined);
  const mutation = { op: "update", id: "mail", expected_revision: 3, client_request_id: commandKey(request),
    job: { timing: { time: "11:45" } } };
  const stored = before.prepare("SELECT args FROM personal_scheduled_commands WHERE id=?").get(commandKey(request));
  assert.deepEqual(JSON.parse(stored.args), { host: "email", origin: emailOrigin, binding: deliveryBinding(before, cfg),
    input: { id: request.id, text: request.text }, command: mutation });
  before.close();

  const after = open(t, path);
  const newConflict = native([job("mail", "Daily digest")]);
  const recovered = await invoke(after, newConflict, request, alternate);
  assert.match(recovered, /Daily digest/);
  assert.deepEqual(newConflict.calls, []);
  assert.equal(email.applied(), 1);
  assert.deepEqual(writes(email), [mutation, mutation]);
  assert.equal(await invoke(after, newConflict, request, alternate), recovered);
  assert.equal(writes(email).length, 2);
  assert.equal(after.prepare("SELECT count(*) AS n FROM outbox WHERE id=?").get(commandKey(request)).n, 1);
});

test("a duplicate webhook joins an intent saved while its inventory was still in flight", async t => {
  for (const change of ["outage", "changed inventory"]) await t.test(change, async t => {
    const db = open(t);
    const firstReply = Promise.withResolvers();
    const secondInventory = Promise.withResolvers();
    const home = native([job("home", "Unrelated job")]);
    let inventories = 0;
    const primary = { ...home, api: (...args) => {
      if (!args[1] && ++inventories === 2) return secondInventory.promise;
      return home.api(...args);
    } };
    const email = native([job("mail", "Daily digest")], { holdFirstResponse: firstReply.promise });
    const alternate = [target("email", emailOrigin, email)];
    const request = command("simultaneous-delivery", "Cancel scheduled job Daily digest");
    const first = invoke(db, primary, request, alternate);
    const second = invoke(db, primary, request, alternate);
    try {
      await until(() => inventories === 2 && email.applied() === 1, "independent inventories did not overlap the native mutation");
      assert.equal(db.prepare("SELECT reply FROM inbox WHERE id=?").get(request.id), undefined);
      if (change === "outage") secondInventory.reject(Object.assign(Error("Home workspace unavailable"), { status: 503 }));
      else secondInventory.resolve({ jobs: [job("mail", "Daily digest")] });
      // Let the stale inventory gather finish before the first native response becomes visible.
      await delay(0);
    } finally {
      firstReply.resolve();
    }
    const [reply, duplicate] = await Promise.all([first, second]);
    assert.match(reply, /Cancelled/i);
    assert.match(reply, /Email workspace/i);
    assert.equal(duplicate, reply);
    assert.deepEqual(db.prepare("SELECT text FROM outbox WHERE id=?").all(commandKey(request)).map(({ text }) => text), [reply]);
    assert.equal(email.applied(), 1);
    assert.deepEqual(writes(home), []);
    assert.ok(writes(email).every(operation => operation.client_request_id === commandKey(request)));
  });
});

test("the background reconciler replays only the already pinned workspace operation", async t => {
  const db = open(t);
  const primary = native([job("home", "Unrelated job")]);
  const email = native([job("mail", "Daily digest")], { loseFirstResponse: true });
  const alternate = [target("email", emailOrigin, email)];
  const request = command("background-cancel", "Cancel scheduled job Daily digest");
  assert.match(await invoke(db, primary, request, alternate), /check|confirm/i);
  assert.equal(email.applied(), 1);
  const substitute = native([job("mail", "Daily digest")]);
  const reconcile = schedules.scheduledCommandWorker(db, cfg, substitute.api, alternate);
  const pending = db.prepare("SELECT retry FROM personal_scheduled_commands WHERE id=?");
  assert.ok(pending.get(commandKey(request)).retry > Date.now());
  await reconcile();
  assert.equal(writes(email).length, 1);
  assert.match(await invoke(db, substitute, { ...request, text: "Reschedule scheduled job Daily digest to 13:00" }, alternate), /couldn.t confirm/i);
  assert.equal(writes(email).length, 1);
  db.prepare("UPDATE personal_scheduled_commands SET retry=0 WHERE id=?").run(commandKey(request));
  await reconcile();
  const saved = () => db.prepare("SELECT reply FROM inbox WHERE id=?").get(request.id)?.reply;
  await until(() => saved(), "pending schedule command was not reconciled");
  assert.match(saved(), /Cancelled/i);
  assert.equal(email.applied(), 1);
  assert.equal(writes(email).length, 2);
  assert.deepEqual(writes(email)[0], writes(email)[1]);
  assert.deepEqual(substitute.calls, []);
  await reconcile();
  assert.equal(writes(email).length, 2);
});

test("a replacement workspace cannot receive a command pinned before its origin changed", async t => {
  const db = open(t);
  const primary = native([job("home", "Unrelated job")]);
  const email = native([job("mail", "Daily digest")], { loseFirstResponse: true });
  const request = command("moved-host", "Cancel scheduled job Daily digest");
  await invoke(db, primary, request, [target("email", emailOrigin, email)]);
  assert.equal(email.applied(), 1);
  const saved = db.prepare("SELECT args FROM personal_scheduled_commands WHERE id=?");
  const original = saved.get(commandKey(request)).args;
  const substitute = native([job("mail", "Daily digest")]);
  const clonedPrimary = native([job("mail", "Daily digest")]);
  const moved = [target("email", workspaceOrigin, substitute)];
  const answer = await invoke(db, clonedPrimary, request, moved);
  assert.match(answer, /couldn.t confirm.*original workspace/i);
  await schedules.scheduledCommandWorker(db, cfg, clonedPrimary.api, moved)();
  assert.deepEqual(substitute.calls, []);
  assert.deepEqual(clonedPrimary.calls, []);
  assert.equal(saved.get(commandKey(request)).args, original);
  assert.equal(db.prepare("SELECT reply FROM inbox WHERE id=?").get(request.id)?.reply, answer);
});

test("an HTTP success alone cannot verify a mutation for the wrong job, revision or active state", async t => {
  for (const [label, text, replyWith] of [
    ["wrong job", "Cancel scheduled job Daily digest", { id: "some-other-job" }],
    ["wrong revision", "Cancel scheduled job Daily digest", { revision: 3 }],
    ["still active after cancel", "Cancel scheduled job Daily digest", { active: true }],
    ["inactive after an update", "Reschedule scheduled job Daily digest to 11:45", { active: false }],
  ]) await t.test(label, async t => {
    const db = open(t);
    const primary = native([job("home", "Unrelated job")]);
    const email = native([job("mail", "Daily digest")], { replyWith });
    const request = command("bad-receipt", text);
    const answer = await invoke(db, primary, request, [target("email", emailOrigin, email)]);
    assert.match(answer, /check|confirm/i);
    assert.doesNotMatch(answer, /cancelled|next run/i);
    assert.equal(writes(email).length, 1);
    assert.deepEqual(writes(primary), []);
  });
});

test("a pending command saved in the legacy raw format can only replay on primary", async t => {
  const db = open(t);
  const primary = native([job("legacy", "Existing digest")]);
  const email = native([job("legacy", "Existing digest")]);
  const request = command("legacy", "Cancel scheduled job legacy");
  const args = { op: "cancel", id: "legacy", expected_revision: 3, client_request_id: commandKey(request) };
  db.prepare("INSERT INTO personal_scheduled_commands(id,args) VALUES(?,?)").run(commandKey(request), JSON.stringify(args));
  const reply = await invoke(db, primary, request, [target("email", emailOrigin, email)]);
  assert.match(reply, /Cancelled/i);
  assert.deepEqual(primary.calls, [args]);
  assert.deepEqual(email.calls, []);
  assert.equal(primary.jobs.get("legacy").active, false);
  assert.equal(email.jobs.get("legacy").active, true);
});
