import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { journal, receive, requestId, runDue, watch } from "./assistant.mjs";
import { configureContinuity } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { scheduleInvitation } from "./invitation-message.mjs";
import { worker } from "./runtime.mjs";

const appointment = {
  id: "appointment-fixture", revision: 1, due: Date.parse("2099-11-21T10:00:00Z"), title: "Workshop",
};
const createsReminder = row => row.id.startsWith("watch:source:");
const gateway = db => hostedDesk(db, {
  ownerPhone: "+16045550100", timezone: "UTC",
  hosted: { origin: "https://desk.example.test", instance: "http://127.0.0.1:1", token: "fixture".repeat(8) },
}, () => assert.fail("No provider calls expected"));

test("a source reminder offered before a revision cannot reach the carrier afterwards", t => {
  const directory = mkdtempSync(join(tmpdir(), "source-reminder-test-"));
  const filename = join(directory, "journal.sqlite");
  let db = journal(filename);
  t.after(() => {
    db.close();
    rmSync(directory, { recursive: true, force: true });
  });
  let desk = gateway(db);
  scheduleInvitation(db, appointment, "UTC");
  runDue(db, appointment.due);
  const original = desk.outbox().messages.find(createsReminder);
  assert(original);
  assert.equal(desk.allowDelivery(original.id).allowed, true);

  const revised = { ...appointment, revision: 2, due: appointment.due + 30 * 60_000 };
  scheduleInvitation(db, revised, "UTC");
  assert.equal(original.monitored, 1);
  assert.equal(db.prepare("SELECT state FROM outbox WHERE id=?").get(original.id).state, "cancelled");
  assert.equal(desk.allowDelivery(original.id).allowed, false);
  db.close();
  db = journal(filename);
  desk = gateway(db);
  // A row queued by an older gateway still needs the current revision gate.
  db.prepare("UPDATE outbox SET state='pending' WHERE id=?").run(original.id);
  runDue(db, revised.due);
  runDue(db, revised.due);
  const recalculated = desk.outbox().messages.filter(createsReminder);
  assert.equal(recalculated.length, 1);
  assert(recalculated[0].id.endsWith(":" + revised.due));
  assert.equal(desk.allowDelivery(recalculated[0].id).allowed, true);
  assert.equal(desk.allowDelivery(original.id).allowed, false);
});

test("a source cancellation preserves claimed delivery evidence without repeating the reminder", t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  const desk = gateway(db);
  scheduleInvitation(db, appointment, "UTC");
  runDue(db, appointment.due);
  const original = desk.outbox().messages.find(createsReminder);
  assert(original);
  const insert = db.prepare("INSERT INTO outbox(id,channel,text,state,receipt) VALUES(?,'imessage','receipt fixture',?,?)");
  insert.run(original.id + ":1", "sending", null);
  insert.run(original.id + ":2", "uncertain", "uncertain-fixture");
  insert.run(original.id + ":3", "delivered", "delivered-fixture");
  scheduleInvitation(db, { ...appointment, revision: 2, cancelled: true, due: null }, "UTC");
  assert.equal(desk.allowDelivery(original.id).allowed, false);
  assert.deepEqual(db.prepare("SELECT state,receipt FROM outbox WHERE id GLOB ? ORDER BY id")
    .all(original.id + "*").map(row => [row.state,row.receipt]), [
    ["cancelled",null], ["sending",null], ["uncertain","uncertain-fixture"], ["delivered","delivered-fixture"],
  ]);

  const reinstated = { ...appointment, revision: 3, title: "Updated workshop" };
  scheduleInvitation(db, reinstated, "UTC");
  runDue(db, reinstated.due);
  assert.deepEqual(desk.outbox().messages.filter(createsReminder),[]);
});

test("a source reinstatement can queue a retired reminder whose delivery was never claimed", t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  const desk = gateway(db);
  scheduleInvitation(db, appointment, "UTC");
  runDue(db, appointment.due);
  const original = desk.outbox().messages.find(createsReminder);
  assert(original);
  scheduleInvitation(db, { ...appointment, revision: 2, cancelled: true, due: null }, "UTC");
  const reinstated = { ...appointment, revision: 3, title: "Updated workshop" };
  scheduleInvitation(db, reinstated, "UTC");
  runDue(db, reinstated.due);
  runDue(db, reinstated.due);
  assert.deepEqual(desk.outbox().messages.filter(createsReminder).map(row => [row.id,row.text]),
     [[original.id,"Reminder: Updated workshop starts now."]]);
});

test("a scheduled check admits in the originating session on its original backend", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  configureContinuity(db, "imessage");
  const originalId = "linq:prep-fixture";
  const originalRequest = "Prepare for my workshop using the attached document";
  receive(db, { id: originalId, channel: "imessage", text: originalRequest });
  const original = db.prepare("SELECT id FROM tasks WHERE request=?").get(requestId(originalId));
  const session = "workshop-with-uploaded-doc";
  db.prepare("UPDATE tasks SET state='success',session=?,turn='initial' WHERE id=?").run(session,original.id);
  db.prepare("INSERT INTO task_routes VALUES(?,'workspace')").run(original.id);
  watch(db, "task:" + original.id + ":prep", "Check my saved preparation document.", 20, 0, "imessage");
  runDue(db,20);
  const scheduled = db.prepare("SELECT id,session FROM tasks WHERE request LIKE 'watch-%'").get();
  assert.equal(scheduled.session,session);
  assert.equal(db.prepare("SELECT host FROM task_routes WHERE task=?").get(scheduled.id).host,"workspace");

  const calls = [];
  const workspace = async (route, body) => {
    calls.push(route);
    if (route.includes("/requests/")) throw Object.assign(Error("Not found"), { status: 404 });
    if (route === "/api/permissions") return {};
    if (route === "/api/chat/stream") {
      assert.equal(body.session_id,session);
      assert.equal(body.personal_context.objective,originalRequest);
      return { turn_id: "check-preparation-fixture" };
    }
    if (route.includes("/events?")) return { events: [] };
    assert.fail("Unexpected workspace route: " + route);
  };
  worker(db, () => assert.fail("Used the personal backend"), assert.fail, { messagingWorkspace: {} }, undefined, workspace)();
  for (let attempts = 0; attempts < 30 && !calls.some(route => route.includes("/events?")); attempts++) await pause(10);
  assert(calls.some(route => route.includes("/events?")));
  assert.equal(calls.filter(route => route === "/api/chat/stream").length,1);
  assert.equal(calls.includes("/api/sessions"),false);
  assert.equal(db.prepare("SELECT turn FROM tasks WHERE id=?").get(scheduled.id).turn,"check-preparation-fixture");
});
