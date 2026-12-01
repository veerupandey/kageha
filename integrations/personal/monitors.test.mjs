import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setImmediate } from "node:timers/promises";
import test from "node:test";
import { flushDigest, journal, receive, runDue, watch } from "./assistant.mjs";
import { inboxMonitor, migrateMonitors, monitorNotice, monitorWorker, setMonitor } from "./monitors.mjs";

test("a plain reminder texts the owner once at its due time without starting another task", () => {
  const db = journal(":memory:");
  try {
    const due = Date.UTC(2099, 5, 4, 17);
    watch(db, "task:1:picnic", "Remind me to pack the picnic blanket.", due, 0, "imessage");
    runDue(db, due - 1);
    assert.equal(db.prepare("SELECT count(*) AS n FROM outbox").get().n, 0);
    runDue(db, due);
    runDue(db, due + 1);
    assert.deepEqual(db.prepare("SELECT channel,text FROM outbox").all().map(row => [row.channel,row.text]),
      [["imessage","Reminder to pack the picnic blanket."]]);
    assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n, 0);
    assert.equal(db.prepare("SELECT count(*) AS n FROM watches").get().n, 0);
  } finally {
    db.close();
  }
});

const start = Date.parse("2026-11-21T17:00:00Z");
const minute = 60000;
const recurring = (db, id, due, cutoff) => {
  watch(db, id, "Check connected mail and calendar", due, minute, "imessage");
  setMonitor(db, id, "inbox_calendar", cutoff);
};

test("a check that crosses its cutoff cannot queue a finding, including after restart", async () => {
  const dir = mkdtempSync(join(tmpdir(), "kageha-monitor-"));
  const file = join(dir, "profile.sqlite");
  let db = journal(file);
  let now = start;
  let calls = 0;
  let complete, signal;
  try {
    recurring(db, "limited", now, now + 30000);
    const tick = monitorWorker(db, async (_route, _data, _method, abort) => {
      calls++;
      signal = abort;
      return new Promise(resolve => { complete = resolve; });
    }, () => now);
    tick();
    tick();
    assert.equal(calls, 1);
    now += 30000;
    tick();
    assert.equal(signal.aborted, true);
    complete({items:[{id:"a", received:start, title:"Late mail"}]});
    await setImmediate();
    assert.equal(db.prepare("SELECT count(*) n FROM digest").get().n, 0);
    assert.equal(db.prepare("SELECT status FROM monitor_rules WHERE watch='limited'").get().status, "expired");
    db.close();
    db = journal(file);
    monitorWorker(db, async () => { calls++; }, () => now + minute)();
    assert.equal(calls, 1);
  } finally {
    db.close();
    rmSync(dir, {recursive:true,force:true});
  }
});

test("the inbox monitor records connection failures quietly and digests only connector findings", async () => {
  const db = journal(":memory:");
  let now = start;
  const calls = [];
  try {
    recurring(db, inboxMonitor, start, null);
    const tick = monitorWorker(db, async (route) => {
      calls.push(route);
      if (route.includes("google-calendar"))
        throw Object.assign(new Error("Install the inspected plugin package"), {status:409});
      return {items:[{id:"a", received:start, title:"A securely read subject"}]};
    }, () => now);
    tick();
    await setImmediate();
    now += minute;
    tick();
    await setImmediate();
    assert.deepEqual(calls, [
      "/api/integrations/gmail/monitor-read", "/api/integrations/google-calendar/monitor-read",
      "/api/integrations/gmail/monitor-read", "/api/integrations/google-calendar/monitor-read",
    ]);
    assert.equal(db.prepare("SELECT status FROM monitor_sources WHERE source='calendar'").get().status, "connection");
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 0);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n, 0);
    assert.deepEqual(db.prepare("SELECT note FROM digest").all().map(row => row.note), ["Important email: A securely read subject"]);
    flushDigest(db, "UTC", 0, new Date(now));
    flushDigest(db, "UTC", 0, new Date(now));
    assert.deepEqual(db.prepare("SELECT text FROM outbox").all().map(row => row.text), ["• Important email: A securely read subject"]);
  } finally { db.close(); }
});

test("plain-language cancellation stops all recurring watches before old questions and is replay safe", () => {
  const db = journal(":memory:");
  try {
    recurring(db, inboxMonitor, start, null);
    recurring(db, "second", start, start + minute);
    watch(db, "one-time", "One-time reminder", start, 0, "imessage");
    for (const request of ["a", "b"]) db.prepare(
      "INSERT INTO tasks(request,text,channel,state,decision) VALUES(?,'An old question','imessage','waiting',?)",
    ).run(request, JSON.stringify({action:"ask_human"}));
    monitorNotice(db, "pending-monitor", "imessage", "A pending update", "second", start + minute);
    const incoming = {id:"linq:cancel",channel:"imessage",text:"Please cancel monitoring"};
    assert.match(receive(db, incoming), /stopped background monitoring/);
    assert.match(receive(db, incoming), /stopped background monitoring/);
    const watches = db.prepare("SELECT id FROM watches").all();
    assert.deepEqual(watches.map(row => row.id), ["one-time"]);
    assert.equal(db.prepare("SELECT state FROM outbox WHERE id='pending-monitor'").get().state, "cancelled");
    assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id='ack:linq:cancel'").get().n, 1);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks WHERE state='waiting'").get().n, 2);
    runDue(db, start);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks WHERE text='One-time reminder'").get().n, 1);
  } finally { db.close(); }
});

test("migration removes legacy background approvals but preserves one-time reminders", () => {
  const db = journal(":memory:");
  try {
    watch(db, "task:1:legacy", "Recurring legacy monitor", start, minute, "imessage");
    watch(db, "source:keep", "Event reminder", start, 0, "imessage");
    const task = db.prepare("INSERT INTO tasks(request,text,channel,state,session,turn) VALUES('watch-old','Recurring legacy monitor','imessage','waiting','s','t')").run().lastInsertRowid;
    db.prepare("INSERT INTO outbox(id,channel,text) VALUES(?,'imessage','Legacy plugin approval')").run("decision:" + task + ":old");
    migrateMonitors(db);
    migrateMonitors(db);
    assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(task).state, "cancelled");
    assert.equal(db.prepare("SELECT task FROM monitor_cancellations").get().task, Number(task));
    assert.equal(db.prepare("SELECT state FROM outbox").get().state, "cancelled");
    assert.deepEqual(db.prepare("SELECT id FROM watches").all().map(row => row.id), ["source:keep"]);
  } finally { db.close(); }
});
