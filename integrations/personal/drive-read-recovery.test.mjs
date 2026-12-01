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
import { advance, worker } from "./runtime.mjs";

const connector = "google-drive";
const origin = "https://desk.example";
const cfg = { hosted: { origin } };
const account = connector + "-" + "d".repeat(32);
const provider = "/api/integrations/google-drive";
const scoped = provider + "/accounts/" + account;
const session = "work-drive-recovery";
const independent = "The Gmail thread confirms pickup on April 14.";
const resolved = independent + " The exact Work Drive folder lists the item specification PDF.";
const authorization = index => "fixture-authorization-work-drive-" + index;

function card(state, operation = "read") {
  return {
    kind: "tool_card",
    tool_card: {
      name: "integration_read",
      status: state === "ok" ? "done" : "blocked",
      ...(state === "ok" ? { result_preview: JSON.stringify({ files: [{ name: "Specification.pdf" }] }) }
        : { connectorOutcome: { connector, account, state, operation, recovery: "manage_access" } }),
      personal_connector_read: { key: (operation === "read_content" ? "b" : "a").repeat(64), connector, account },
    },
  };
}

const result = (message, ...cards) => ({
  events: [...cards, { kind: "done", payload: { message, status: "success" } }],
  next_after: cards.length + 1,
});

async function fixture(t, { contentSibling = false, completesSameRead = false } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "personal-drive-metadata-recovery-"));
  const filename = join(dir, "journal.sqlite");
  let db = journal(filename);
  t.after(() => {
    db.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const open = () => {
    initActions(db);
    configureContinuity(db, "imessage");
  };
  open();
  const states = ["a", "b"].map(nonce => account + "." + nonce.repeat(32));
  const admissions = [], oauthStarts = [], oauthCallbacks = [], unrelatedChecks = [];
  const api = async (route, body, method) => {
    assert.ok(method !== "PUT" && method !== "DELETE", "A read recovery must not write or disconnect");
    if (route === "/api/integrations/gmail") {
      unrelatedChecks.push("gmail");
      return { configured: true, connected: true };
    }
    if (route === provider) {
      unrelatedChecks.push("primary-drive");
      return {
        configured: true, connected: true, content_access: true, email: "primary@example.test",
        accounts: [{ id: account, connected: false }],
      };
    }
    if (route === scoped) return {
      configured: true, connected: oauthCallbacks.length > 0, content_access: false,
      email: "work@example.test", redirect_uri: origin + provider + "/callback",
    };
    if (route.endsWith("/connect")) {
      assert.equal(route, scoped + "/connect", "Only the exact Work Drive account can be connected");
      assert.deepEqual(body, {}, "This metadata read must not request file contents");
      const state = states[oauthStarts.length];
      assert.ok(state, "Unexpected extra sign-in");
      oauthStarts.push({ route, body });
      return { authorization_url: "https://accounts.google.com/o/oauth2/v2/auth?state=" + state };
    }
    if (route.startsWith(provider + "/callback?")) {
      const state = new URL(route, origin).searchParams.get("state");
      assert.equal(state, states[oauthCallbacks.length], "An old callback must not reach Google again");
      oauthCallbacks.push(state);
      return {};
    }
    if (route === scoped + "/callback-receipt") {
      const state = oauthCallbacks.at(-1);
      assert.ok(state);
      assert.deepEqual(body, { state_hash: createHash("sha256").update(state).digest("hex") });
      return { status: "committed", authorization_id: authorization(states.indexOf(state)), drive_content: false };
    }
    if (route === "/api/integrations/google-calendar" || route === "/api/extensions/settings/zoho-mail") return {};
    if (route === "/api/sessions") return { session_id: session };
    if (route === "/api/permissions") return {};
    if (route.includes("/requests/")) throw Object.assign(Error("not found"), { status: 404 });
    if (route === "/api/chat/stream" || route === "/api/chat/connector-recovery") {
      admissions.push({ route, body });
      return { turn_id: ["original", "first-resume", "second-resume"][admissions.length - 1] };
    }
    if (route.includes("turn_id=original")) return result(independent + " Work Drive is still unavailable.",
      ...(contentSibling ? [card("content_access_required", "read_content")] : []), card("disconnected"));
    if (route.includes("turn_id=first-resume")) {
      if (contentSibling) return result("I verified the list of Work Drive files.", card("ok"));
      if (completesSameRead) return result(resolved, card("needs_verification"), card("ok"));
      return result("The Work Drive list needs verification again.", card("needs_verification"));
    }
    if (route.includes("turn_id=second-resume")) return result(resolved, card("ok"));
    assert.fail("Unexpected request " + route);
  };
  const text = "Summarize the Gmail pickup thread and list the item specification PDFs in my Work Google Drive." +
    (contentSibling ? " Read the exact instructions in the current PDF as well." : "");
  receive(db, { id: "linq:work-drive", channel: "imessage", text,
    topicChoice: { work: null, label: "Work pickup", reason: "new" } });
  const task = id => db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
  const original = db.prepare("SELECT * FROM tasks").get();
  await advance(db, original, api, assert.fail, cfg);
  const message = id => db.prepare("SELECT text FROM outbox WHERE id=?").get("result:" + id)?.text;
  assert.ok(message(original.id).includes(independent));
  const links = message(original.id).split("\n").flatMap(line => {
    const url = line.match(/https:\/\/[^\s]+/)?.[0];
    if (!url) return [];
    return [{ url, token: new URLSearchParams(new URL(url).hash.slice(1)).get("recovery"), line }];
  });
  const metadata = links.find(link => /Connect Google Drive/.test(link.line));
  assert.ok(metadata, "A disconnected metadata read needs its own scoped Drive connection link");
  assert.match(metadata.token, /^[a-f0-9-]{36}$/);
  assert.equal(task(original.id).state, "unverified");
  assert.equal(links.length, contentSibling ? 2 : 1);
  const scope = { connection: connector, recovery: metadata.token };
  const openMetadataLink = async index => {
    const { url } = await deskConnections(api, { op: "connect", ...scope }, db);
    assert.equal(new URL(url).searchParams.get("state"), states[index]);
  };
  const callback = index => deskConnections(api, { op: "google_callback", connection: connector,
    state: states[index], code: "fixture" }, db);
  const settings = token => deskConnections(api, { op: "connections", connection: connector, recovery: token }, db)
    .then(result => result.connections.find(row => row.name === connector));
  let tick = worker(db, api, assert.fail, cfg);
  async function waitForTurn(turn) {
    for (let i = 0; i < 120; i++) {
      const row = db.prepare("SELECT * FROM tasks WHERE turn=?").get(turn);
      if (row && message(row.id)) return row;
      tick();
      await pause(10);
    }
    assert.fail("The scoped Drive attempt did not finish: " + turn);
  }
  return {
    admissions, oauthStarts, oauthCallbacks, unrelatedChecks, original, metadata, links, states,
    db: () => db, message, settings, openMetadataLink, callback, waitForTurn, api,
    restart() {
      db.close();
      db = journal(filename);
      open();
      tick = worker(db, api, assert.fail, cfg);
    },
    async idle() {
      for (let i = 0; i < 3; i++) {
        tick();
        await pause(10);
      }
    },
  };
}

test("an exact secondary Drive metadata read survives another sign-in without widening its grant", async t => {
  const f = await fixture(t);
  assert.equal((await f.settings(f.metadata.token)).accountEmail, "work@example.test");
  const checksBeforeRetry = f.unrelatedChecks.slice();
  await assert.rejects(deskConnections(f.api, { op: "connect", connection: connector,
    recovery: f.metadata.token, enable_drive_content: true }, f.db()), { status: 409 });
  assert.deepEqual(f.oauthStarts, []);
  const anotherOwner = journal(":memory:");
  try {
    await assert.rejects(deskConnections(f.api, { op: "connect", connection: connector,
      recovery: f.metadata.token }, anotherOwner), { status: 404 });
  } finally {
    anotherOwner.close();
  }
  await f.openMetadataLink(0);
  assert.equal((await f.callback(0)).resume_requested, true);
  const first = await f.waitForTurn("first-resume");
  assert.equal(first.state, "unverified");
  assert.ok(f.message(first.id).includes(f.metadata.url), "A trusted repeated 401 must reopen the same link");
  assert.equal(f.admissions.length, 2);

  f.restart();
  await f.idle();
  assert.equal(f.admissions.length, 2, "The old grant cannot automatically start another attempt");
  await f.openMetadataLink(1);
  assert.equal((await f.callback(0)).resume_requested, false);
  assert.deepEqual(f.oauthCallbacks, [f.states[0]]);
  assert.equal((await f.callback(1)).resume_requested, true);
  const second = await f.waitForTurn("second-resume");
  assert.equal(second.state, "success");
  assert.ok(f.message(second.id).includes(resolved));
  assert.ok(!f.message(second.id).includes(f.metadata.url));
  assert.equal((await f.callback(1)).resume_requested, false);
  await f.idle();

  assert.deepEqual(f.oauthStarts, Array(2).fill({ route: scoped + "/connect", body: {} }));
  assert.deepEqual(f.oauthCallbacks, f.states);
  assert.deepEqual(f.unrelatedChecks, checksBeforeRetry);
  assert.deepEqual(f.admissions.map(({ route }) => route),
    ["/api/chat/stream", "/api/chat/connector-recovery", "/api/chat/connector-recovery"]);
  assert.equal(new Set(f.admissions.map(({ body }) => body.client_request_id)).size, 3);
  for (const [index, { body }] of f.admissions.slice(1).entries()) {
    assert.equal(body.session_id, session);
    assert.equal(body.personal_connector_recovery, connector);
    assert.equal(body.personal_connector_account, account);
    assert.equal(body.personal_connector_authorization_id, authorization(index));
    assert.equal(body.personal_drive_recovery_mode, "metadata");
    assert.match(body.message, /Continue only the unfinished read.*Reuse findings already obtained/);
  }
  assert.equal(second.channel, f.original.channel);
  assert.equal(workRun(f.db(), second.id).id, workRun(f.db(), f.original.id).id);
  assert.equal(workRun(f.db(), second.id).run_revision, workRun(f.db(), f.original.id).run_revision);
  assert.equal(f.db().prepare("SELECT count(*) AS total FROM tasks").get().total, 3);
});

test("metadata reauthorization does not consume a same-account Drive content recovery", async t => {
  const f = await fixture(t, { contentSibling: true });
  const content = f.links.find(link => /Allow read-only file contents/.test(link.line));
  assert.ok(content);
  assert.notEqual(content.token, f.metadata.token);
  assert.equal((await f.settings(content.token)).contentRecovery, true);
  await assert.rejects(deskConnections(f.api, { op: "connect", connection: connector,
    recovery: content.token }, f.db()), { status: 409 });
  assert.deepEqual(f.oauthStarts, []);

  await f.openMetadataLink(0);
  assert.equal((await f.callback(0)).resume_requested, true);
  const metadata = await f.waitForTurn("first-resume");
  assert.match(f.message(metadata.id), /verified the list/);
  assert.equal(f.admissions[1].body.personal_connector_authorization_id, authorization(0));
  assert.match(f.message(metadata.id), /still need to check Google Drive/);
  const unchanged = await f.settings(content.token);
  assert.equal(unchanged.accountEmail, "work@example.test");
  assert.equal(unchanged.contentRecovery, true);
  assert.equal(unchanged.contentAccess, false);
  await assert.rejects(deskConnections(f.api, { op: "connect", connection: connector,
    recovery: content.token }, f.db()), { status: 409 });
  assert.deepEqual(f.oauthStarts, [{ route: scoped + "/connect", body: {} }]);
  await f.idle();
  assert.equal(f.admissions.length, 2);
});

test("a successful response for the same Drive metadata read consumes its preceding block", async t => {
  const f = await fixture(t, { completesSameRead: true });
  await f.openMetadataLink(0);
  assert.equal((await f.callback(0)).resume_requested, true);
  const metadata = await f.waitForTurn("first-resume");
  assert.equal(metadata.state, "success");
  assert.equal(f.admissions[1].body.personal_connector_authorization_id, authorization(0));
  assert.ok(f.message(metadata.id).includes(resolved));
  assert.ok(!f.message(metadata.id).includes(f.metadata.url));
  assert.equal((await f.callback(0)).resume_requested, false);
  await f.idle();
  assert.equal(f.admissions.length, 2);
});
