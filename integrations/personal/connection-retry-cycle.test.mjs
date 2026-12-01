import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, receive } from "./assistant.mjs";
import { deskConnections } from "./connections.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";

async function exerciseRetryCycle(t, resolvesBlockedRead) {
  const dir = mkdtempSync(join(tmpdir(), "personal-gmail-read-cycle-"));
  const filename = join(dir, "journal.sqlite");
  let db = journal(filename);
  t.after(() => {
    db.close();
    rmSync(dir, { recursive: true, force: true });
  });
  initActions(db);
  configureContinuity(db, "imessage");

  const origin = "https://desk.example";
  const cfg = { hosted: { origin } };
  const gmail = "/api/integrations/gmail";
  const account = "gmail-" + "d".repeat(32);
  const mailbox = gmail + "/accounts/" + account;
  const drive = "/api/integrations/google-drive";
  const session = "mixed-sources";
  const request = "Find the receipt in Work Gmail and compare it with the quote in Google Drive.";
  const quote = "The saved Drive quote is CAD 72.";
  const matched = quote + " The Work Gmail receipt confirms CAD 72.";
  const states = ["a", "b"].map(nonce => account + "." + nonce.repeat(32));
  const authorization = index => "fixture-authorization-work-gmail-" + index;
  const connectRoutes = [], callbackStates = [], receipts = [], admissions = [], providerReads = [];
  let releaseFirstTerminal = false;
  let canReadWorkMailbox = false;
  let scopedStatusProbes = 0;
  const mailboxRead = { key: "1".repeat(64), connector: "gmail", account };
  const output = (message, cards = []) => ({
    events: [...cards, { kind: "done", payload: { message, status: "success" } }],
    next_after: cards.length + 1,
  });
  const gmailBlocked = {
    kind: "tool_card",
    tool_card: {
      name: "integration_read",
      status: "blocked",
      personal_connector_read: mailboxRead,
      connectorOutcome: {
        connector: "gmail", account, state: "needs_verification", operation: "search", recovery: "manage_access",
      },
    },
  };
  const gmailSucceeded = {
    kind: "tool_card",
    tool_card: {
      name: "integration_read",
      status: "done",
      personal_connector_read: { ...mailboxRead, key: resolvesBlockedRead ? mailboxRead.key : "2".repeat(64) },
      connectorOutcome: { connector: "gmail", account, state: "ok", operation: "search" },
    },
  };
  const api = async (route, body) => {
    if (route === drive) {
      providerReads.push("drive");
      return { configured: true, connected: true };
    }
    if (route === gmail) {
      providerReads.push("default-gmail");
      return { configured: true, connected: true, accounts: [{ id: account, connected: false }] };
    }
    if (route === mailbox) {
      scopedStatusProbes++;
      return { configured: true, connected: canReadWorkMailbox, needs_verification: !canReadWorkMailbox,
        email: "work@example.test" };
    }
    if (route.endsWith("/connect")) {
      connectRoutes.push(route);
      assert.equal(route, mailbox + "/connect");
      const state = states[connectRoutes.length - 1];
      assert.ok(state);
      return { authorization_url: "https://accounts.google.com/o/oauth2/v2/auth?state=" + state };
    }
    if (route.startsWith(gmail + "/callback?")) {
      const state = new URLSearchParams(route.split("?")[1]).get("state");
      assert.equal(state, states[callbackStates.length], "A redeemed Google callback must not be reused");
      callbackStates.push(state);
      canReadWorkMailbox = true;
      return {};
    }
    if (route === mailbox + "/callback-receipt") {
      const state = callbackStates.at(-1);
      assert.ok(state);
      assert.deepEqual(body, { state_hash: createHash("sha256").update(state).digest("hex") });
      const grant = authorization(states.indexOf(state));
      receipts.push(grant);
      return { status: "committed", authorization_id: grant, drive_content: false };
    }
    if (route === "/api/sessions") return { session_id: session };
    if (route === "/api/permissions") return {};
    if (route.includes("/requests/")) throw Object.assign(Error("not found"), { status: 404 });
    if (route === "/api/chat/stream" || route === "/api/chat/connector-recovery") {
      admissions.push({ route, body });
      return { turn_id: ["original", "first-resume", "second-resume"][admissions.length - 1] };
    }
    if (route.includes("turn_id=original")) {
      return output(quote + " The Work mailbox needs verification.", [
        { kind: "tool_card", tool_card: { name: "integration_read", status: "done",
          connectorOutcome: { connector: "google-drive", state: "ok", operation: "read" } } },
        gmailBlocked,
      ]);
    }
    if (route.includes("turn_id=first-resume")) {
      const after = new URL(route, origin).searchParams.get("after_sequence");
      if (after === "0") return { events: [gmailBlocked], next_after: 1 };
      assert.equal(after, "1");
      if (!releaseFirstTerminal) return { events: [], next_after: 1 };
      return { ...output(resolvesBlockedRead ? matched : "The Work mailbox still needs verification.",
        [gmailSucceeded]), next_after: 3 };
    }
    if (route.includes("turn_id=second-resume")) return output(matched,[{
      ...gmailSucceeded, tool_card:{...gmailSucceeded.tool_card, personal_connector_read:mailboxRead},
    }]);
    assert.fail("Unexpected request " + route);
  };

  receive(db, { id: "linq:compare-gmail-drive", channel: "imessage", text: request,
    topicChoice: { work: null, label: "Vendor receipt", reason: "new" } });
  const task = id => db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
  const original = db.prepare("SELECT * FROM tasks").get();
  await advance(db, original, api, assert.fail, cfg);
  assert.equal(task(original.id).state, "unverified");
  const saved = () => db.prepare("SELECT * FROM personal_connection_waits WHERE task=? AND connector='gmail'").get(original.id);
  const recovery = saved().token;
  assert.equal(saved().gmail_account, account);
  const originalLink = origin + "/personal/#connection=gmail&recovery=" + recovery;
  const result = id => db.prepare("SELECT text FROM outbox WHERE id=?").get("result:" + id)?.text;
  assert.ok(result(original.id).includes(quote));
  assert.ok(result(original.id).includes(originalLink));

  const signIn = { op: "connect", connection: "gmail", recovery };
  const callback = index => ({ op: "google_callback", connection: "gmail", state: states[index], code: "fixture" });
  async function beginSignIn(index) {
    const { url } = await deskConnections(api, signIn, db);
    assert.equal(new URL(url).searchParams.get("state"), states[index]);
  }
  const until = async (check, tick) => {
    for (let attempt = 0; attempt < 120; attempt++) {
      const value = check();
      if (value) return value;
      tick();
      await pause(10);
    }
    assert.fail("Recovery did not settle");
  };

  await beginSignIn(0);
  assert.equal((await deskConnections(api, callback(0), db)).resume_requested, true);
  let tick = worker(db, api, assert.fail, cfg);
  const first = await until(() => saved().continuation, tick);
  await until(() => task(first).cursor === 1, tick);
  assert.equal(task(first).state, "working");
  assert.equal(result(first), undefined);

  db.close();
  db = journal(filename);
  configureContinuity(db, "imessage");
  releaseFirstTerminal = true;
  tick = worker(db, api, assert.fail, cfg);
  await until(() => result(first), tick);
  assert.equal(task(first).channel, original.channel);
  if (resolvesBlockedRead) {
    assert.equal(task(first).state, "success");
    assert.ok(result(first).includes(matched));
    assert.ok(!result(first).includes(originalLink));
    assert.equal((await deskConnections(api, callback(0), db)).resume_requested, false);
    assert.equal(admissions.length, 2);
    assert.deepEqual(receipts, [authorization(0)]);
    assert.equal(admissions[1].body.personal_connector_account, account);
    assert.equal(admissions[1].body.personal_connector_authorization_id, authorization(0));
    assert.deepEqual(callbackStates, [states[0]]);
    assert.deepEqual(providerReads, ["drive", "default-gmail"]);
    return;
  }
  assert.ok(result(first).includes(originalLink), "A repeated access block must return the original scoped URL");
  assert.equal(task(first).state, "unverified");
  assert.doesNotMatch(result(first), /The Work Gmail receipt confirms/);
  assert.equal(admissions.length, 2);

  db.close();
  db = journal(filename);
  configureContinuity(db, "imessage");
  tick = worker(db, api, assert.fail, cfg);
  for (let i = 0; i < 3; i++) {
    tick();
    await pause(10);
  }
  assert.equal(admissions.length, 2, "An old ready status must not silently trigger another read");
  assert.equal(db.prepare("SELECT count(*) AS total FROM tasks").get().total, 2);

  canReadWorkMailbox = false;
  const carrier = hostedDesk(db, { ...cfg, ownerPhone: "owner", hosted: {
    ...cfg.hosted, token: "fixture-hosted-token-with-adequate-length", instance: "http://127.0.0.1:1",
  } }, api);
  carrier.messageReceipt({ id: "result:" + first, state: "delivered", receipt: "first-recovery-delivery" });
  const probesBeforeQuote = scopedStatusProbes;
  await carrier.inbox({ id: "try-archived", text: "Try again", reply: "first-recovery-delivery", sender: "owner" });
  assert.match(db.prepare("SELECT text FROM outbox WHERE id=?").get("ack:linq:try-archived").text,
    /check Gmail.*continue the saved request/);
  await until(() => scopedStatusProbes === probesBeforeQuote + 1, tick);
  assert.equal(admissions.length, 2, "The quoted retry can check the same account without starting a third task");

  await beginSignIn(1);
  assert.equal((await deskConnections(api, callback(0), db)).resume_requested, false);
  assert.deepEqual(callbackStates, [states[0]]);
  assert.equal((await deskConnections(api, callback(1), db)).resume_requested, true);
  const second = await until(() => {
    const id = saved().continuation;
    return id && id !== first && id;
  }, tick);
  await until(() => result(second), tick);
  assert.equal(task(second).state, "success");
  assert.ok(result(second).includes(matched));
  assert.ok(!result(second).includes(originalLink));
  assert.equal((await deskConnections(api, callback(1), db)).resume_requested, false);
  tick();

  assert.deepEqual(callbackStates, states);
  assert.deepEqual(receipts, [authorization(0), authorization(1)]);
  assert.deepEqual(connectRoutes, [mailbox + "/connect", mailbox + "/connect"]);
  assert.deepEqual(providerReads, ["drive", "default-gmail"]);
  assert.deepEqual(admissions.map(({ route, body }) => [route, body.session_id]), [
    ["/api/chat/stream", session], ["/api/chat/connector-recovery", session], ["/api/chat/connector-recovery", session],
  ]);
  assert.equal(new Set(admissions.map(({ body }) => body.client_request_id)).size, 3);
  for (const [index, { body }] of admissions.slice(1).entries()) {
    assert.equal(body.personal_connector_recovery, "gmail");
    assert.equal(body.personal_connector_account, account);
    assert.equal(body.personal_connector_authorization_id, authorization(index));
    assert.match(body.message, /Continue only the unfinished read.*Reuse findings already obtained/);
  }
  assert.equal(workRun(db, first).id, workRun(db, original.id).id);
  assert.equal(workRun(db, second).run_revision, workRun(db, original.id).run_revision);
  assert.equal(db.prepare("SELECT count(*) AS total FROM tasks").get().total, 3);
}

test("a Gmail read blocked again can use the original scoped link after restart",
  t => exerciseRetryCycle(t, false));
test("success for the same Gmail read clears a prior block across event pages", t => exerciseRetryCycle(t, true));
