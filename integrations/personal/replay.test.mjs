import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { createServer } from "node:http";
import { once } from "node:events";
import { initActions } from "./actions.mjs";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { topicReceiver } from "./topic-routing.mjs";

const monitor = JSON.parse(readFileSync(new URL("./fixtures/transcripts/cancel-monitoring.json", import.meta.url)));

test("a plain stop message reaches monitoring even when two phone tasks are waiting", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db, true);
  const fixture = createServer((request, response) => {
    request.resume();
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ errands: [] }));
  });
  fixture.listen(0, "127.0.0.1");
  await once(fixture, "listening");
  t.after(() => {
    fixture.closeAllConnections();
    return new Promise(resolve => fixture.close(resolve));
  });
  const cfg = { ownerPhone: "owner", personalContinuity: true, personalTopicRouting: true,
    hosted: { token: randomUUID(), origin: "https://desk.example", instance: "http://127.0.0.1:" + fixture.address().port } };
  const api = async () => ({ ok: true, value: { route: "new", work: null, label: "" } });
  const desk = hostedDesk(db, cfg, api, null, topicReceiver(db, cfg, api, receive));
  const tasks = new Map();
  for (const [index, step] of monitor.steps.entries()) {
    if (step.agent) {
      const { task, ask } = step.agent;
      const id = tasks.get(task);
      const approvalId = "question-" + index;
      db.prepare("UPDATE tasks SET state='waiting', decision=? WHERE id=?")
        .run(JSON.stringify({ action: "ask_human", approval_id: approvalId, question: ask }), id);
      const noticeId = "decision:" + id + ":" + approvalId;
      notice(db, noticeId, "imessage", ask);
      desk.messageReceipt({ id: noticeId, receipt: "receipt-" + index, state: "delivered" });
      continue;
    }

    const id = "replay-" + index;
    const message = { id, sender: "owner", text: step.owner, sentAt: new Date().toISOString() };
    await desk.inbox(message);
    if (step.creates) {
      const task = db.prepare("SELECT id FROM tasks WHERE request=?").get(requestId("linq:" + id));
      assert.ok(task, step.owner);
      tasks.set(step.creates, task.id);
      continue;
    }

    await desk.inbox(message);
    const replies = db.prepare("SELECT text FROM outbox WHERE id=?").all("ack:linq:" + id);
    assert.equal(replies.length, 1);
    assert.match(replies[0].text, /monitoring|monitor/i);
    assert.doesNotMatch(replies[0].text, /which conversation|#\d+|approval/i);
  }

  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n, monitor.maxNewTasks);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE kind='approval'").get().n, 0);
});
