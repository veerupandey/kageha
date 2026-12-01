import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { journal, receive } from "./assistant.mjs";
import { advance, worker } from "./runtime.mjs";

const checkout = "https://www.tbdine.com/book/restaurant/fixture-kitchen?date=2026-12-10&time=19:30&people=4";

async function until(predicate, label) {
  for (let i = 0; i < 200; i++) {
    const value = predicate();
    if (value) return value;
    await delay(10);
  }
  assert.fail(label);
}

function checkoutFixture(t, holdPreflight, persistent = false) {
  const scratch = persistent && mkdtempSync(path.join(tmpdir(), "checkout-stop-"));
  const journalPath = scratch ? path.join(scratch, "gateway.sqlite") : ":memory:";
  let db = journal(journalPath);
  const decisions = [];
  const cancellations = [];
  const pending = new Map();
  const preflights = [];
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  t.after(() => {
    release.resolve();
    db.close();
    if (scratch) rmSync(scratch, { recursive: true, force: true });
  });
  const backend = async (route, data) => {
    if (route === "/api/approvals") {
      decisions.push(data);
      return { approved: data.approved };
    }
    if (route === "/api/chat/cancel") {
      cancellations.push(data);
      pending.delete(data.session_id);
      return { cancelled: true };
    }
    if (route === "/api/chat/steer") return { ok: true };
    const session = /^\/api\/sessions\/([^/]+)\/events\?/.exec(route)?.[1];
    assert(session, "Unexpected native route " + route);
    return { events: [], live: { pending_approval: pending.get(session) } };
  };
  const config = {
    async hostedBrowserSubmission(task) {
      preflights.push(task.id);
      started.resolve(task.id);
      if (holdPreflight) await release.promise;
      return "a".repeat(64);
    },
  };
  let tick = worker(db, backend, null, config);

  async function approve(name) {
    const session = "session-" + name;
    const turn = "turn-" + name;
    const approval = { action: "browser_click", approval_id: randomUUID(),
      detail: "browser_click on " + checkout + " using observed control Complete reservation",
      personal_checkout_review: { url: checkout, digest: "f".repeat(64),
        document: "native-document-" + name, tab: "private-tab-" + name, checked: ["house-terms"] } };
    receive(db, { id: "linq:booking-" + name, channel: "imessage",
      text: "Book a table at Fixture Kitchen for four on December 10 at 7:30 PM" });
    const task = db.prepare("SELECT * FROM tasks ORDER BY id DESC LIMIT 1").get();
    db.prepare("UPDATE tasks SET session=?,turn=?,state='working' WHERE id=?").run(session, turn, task.id);
    pending.set(session, approval);
    await advance(db, db.prepare("SELECT * FROM tasks WHERE id=?").get(task.id), backend, null, config);
    const prompt = "decision:" + task.id + ":" + approval.approval_id;
    assert.equal(db.prepare("UPDATE outbox SET state='sent',receipt=? WHERE id=?").run("review-" + name, prompt).changes, 1);
    const decision = "linq:approve-" + name;
    receive(db, { id: decision, channel: "imessage", text: "Yes", quotedReceipt: "review-" + name });
    assert.equal(db.prepare("SELECT kind FROM commands WHERE id=? AND task=?").get(decision, task.id)?.kind, "approval");
    return { id: task.id, session, turn, approval: approval.approval_id, decision };
  }

  function stop(task) {
    const id = "linq:stop-" + task.id;
    receive(db, { id, channel: "imessage", text: "Stop #" + task.id });
    assert.equal(db.prepare("SELECT kind FROM commands WHERE id=? AND task=?").get(id, task.id)?.kind, "cancel");
    return id;
  }

  async function applied(stopId, decision) {
    await until(() => {
      tick();
      return db.prepare("SELECT count(*) n FROM commands WHERE id IN (?,?) AND state='done'").get(stopId, decision).n === 2;
    }, "Both the Stop and the superseded approval must be settled");
  }

  return {
    get db() { return db; },
    tick() { tick(); },
    restart() {
      assert(scratch);
      db.close();
      db = journal(journalPath);
      tick = worker(db, backend, null, config);
    },
    approve, stop, applied, decisions, cancellations, preflights, started, release,
  };
}

test("a recorded Stop suppresses the older queued checkout approval only on the stopped task", async t => {
  const fixture = checkoutFixture(t, false, true);
  const target = await fixture.approve("target");
  const other = await fixture.approve("independent");
  const stop = fixture.stop(target);
  fixture.restart();
  await fixture.applied(stop, target.decision);
  await until(() => {
    fixture.tick();
    return fixture.db.prepare("SELECT state FROM commands WHERE id=?").get(other.decision)?.state === "done";
  }, "The other task's approval should still reach native");
  assert.deepEqual(fixture.cancellations, [{ session_id: target.session, turn_id: target.turn }]);
  assert.deepEqual(fixture.preflights, [other.id]);
  assert.deepEqual(fixture.decisions.filter(decision => decision.approved).map(decision => decision.approval_id), [other.approval]);
  assert.equal(fixture.db.prepare("SELECT 1 FROM outbox WHERE id=?").get("applied:" + target.decision), undefined);
});

test("a Stop recorded while the gateway awaits checkout preflight still holds the native approval", async t => {
  const fixture = checkoutFixture(t, true);
  const task = await fixture.approve("in-flight");
  fixture.tick();
  const reviewing = await Promise.race([
    fixture.started.promise,
    delay(3000, undefined, { ref: false }).then(() => assert.fail("Checkout preflight did not start")),
  ]);
  assert.equal(reviewing, task.id);
  const stop = fixture.stop(task);
  fixture.release.resolve();
  await fixture.applied(stop, task.decision);
  assert.deepEqual(fixture.cancellations, [{ session_id: task.session, turn_id: task.turn }]);
  assert.equal(fixture.decisions.some(decision => decision.approved === true), false);
  assert.equal(fixture.db.prepare("SELECT 1 FROM outbox WHERE id=?").get("applied:" + task.decision), undefined);
});
