import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:http";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import sharp from "sharp";
import { journal, notice, requestId } from "./assistant.mjs";
import { linkTopicTurn, linkWork, recordFinal } from "./continuity.mjs";
import { instagramDesk } from "./instagram.mjs";
import { queueResults } from "./results.mjs";
import { createService } from "./server.mjs";
import { recordTopic } from "./topic-routing.mjs";

const owner = "+12025550125";
const channel = "imessage";
const origin = "https://desk.example.test";
const post = "Let’s post this";
const captionOpening = "The everyday matcha ritual, in five bright little moments. 🍵";
const caption = captionOpening + "\n\nSift first, whisk in a zigzag, and take a slow sip.\n\nSave the steps for tomorrow morning. #Matcha";
const digest = data => createHash("sha256").update(data).digest("hex");
const request = carrier => requestId("linq:" + carrier);

async function images(label, tone) {
  return Promise.all([3, 1, 5, 2, 4].map(async number => {
    const name = digest(`${label}-${number}`).slice(0, 32) + "-image.png";
    const bytes = await sharp({ create: {
      width: 15, height: 20, channels: 3, background: { r: number * 30, g: tone, b: 45 },
    } }).png().toBuffer();
    return { ref: "artifacts/" + name, name, mime: "image/png", bytes, hash: digest(bytes) };
  }));
}

async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return `http://127.0.0.1:${server.address().port}`;
}

async function close(server) {
  server.closeAllConnections();
  await new Promise(resolve => server.close(resolve));
}

async function fixture(t) {
  const db = journal(":memory:");
  const key = Buffer.alloc(32, 69);
  const now = Date.now();
  const desk = createServer(async (req, res) => {
    let raw = "";
    for await (const data of req) raw += data;
    assert.equal(req.url, "/desk");
    const { op } = JSON.parse(raw);
    assert.ok(["list", "notifications"].includes(op), `Unexpected desk operation ${op}`);
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify(op === "notifications" ? { events: [], unresolved: [] } : { errands: [] }));
  });
  const cfg = {
    ownerPhone: owner,
    defaultChannel: channel,
    personalContinuity: channel,
    personalTopicRouting: channel,
    hosted: { origin, token: randomUUID(), instance: await listen(desk) },
  };
  const graphCalls = [];
  const graph = async (url, options) => {
    const endpoint = new URL(url).pathname.replace(/^\/v\d+\.\d+\//, "");
    graphCalls.push({ endpoint, method: options.method || "GET" });
    const data = {
      "oauth/access_token": { access_token: "isolated-test-token" },
      debug_token: { data: { is_valid: true, app_id: "123", scopes: ["instagram_basic", "instagram_content_publish"] } },
      me: { client_business_id: "42" },
      "me/assigned_instagram_accounts": { data: [{ id: "16", username: "testbrand" }] },
      "16": { username: "testbrand", media_count: 0 },
    };
    assert.equal(options.method || "GET", "GET");
    assert.ok(Object.hasOwn(data, endpoint), `Unexpected Graph endpoint ${endpoint}`);
    return Response.json(data[endpoint]);
  };
  const ig = instagramDesk(db, origin, key, { request: graph });
  await ig({ op: "instagram_setup", appId: "123", configId: "789", appSecret: "fixtureOnlySecret123456", version: "v27.0", username: "testbrand" });
  const { state } = await ig({ op: "instagram_connect" });
  assert.equal((await ig({ op: "instagram_callback", state, code: "fixture-code" })).canPublish, true);
  const connectionCalls = [...graphCalls];

  const nativeCalls = [];
  const api = async (route, input, method) => {
    if (["/api/integrations/gmail/invitation-mail", "/api/integrations/google-calendar/followed-event"].includes(route))
      throw Object.assign(Error("No background connector fixtures"), { status: 404 });
    nativeCalls.push({ route, method });
    throw Error("Posting the selected carousel for review must use its frozen files directly");
  };
  const server = createService(cfg, db, { api, instagramKey: key, instagramRequest: graph });
  const endpoint = await listen(server);
  t.after(async () => {
    await close(server);
    await close(desk);
    db.close();
    assert.deepEqual(graphCalls, connectionCalls);
  });

  function add(carrier, text, { root, revision = false, focus = false, decision, created = now - 60_000 } = {}) {
    const session = root?.session || "session-" + carrier;
    const turn = digest(carrier).slice(0, 32);
    const id = Number(db.prepare(`INSERT INTO tasks(request,text,channel,created,session,turn,state,cursor,decision,retry)
      VALUES(?,?,?,?,?,?,?,15,?,?)`).run(request(carrier), text, channel, created, session, turn,
      decision ? "waiting" : "success", decision ? JSON.stringify(decision) : null, decision ? now + 60_000 : 0).lastInsertRowid);
    const task = { id, session, carrier };
    const work = root ? revision ? linkWork(db, id, text, root, text) : linkTopicTurn(db, id, root.id, text) : linkWork(db, id, text);
    db.prepare("INSERT INTO task_routes VALUES(?,'personal')").run(id);
    db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run(carrier, request(carrier));
    db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run("linq:" + carrier, channel, text, "Received.");
    if (focus) recordTopic(db, { id: "linq:" + carrier, channel }, id, work, { label: text, reason: "named" }, session);
    return task;
  }
  function deliver(id, receipt, time) {
    assert.equal(db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(receipt, id).changes, 1);
    db.prepare("INSERT INTO hosted_receipts VALUES(?,'delivered')").run(receipt);
    db.prepare(`INSERT INTO phone_delivery_times VALUES(?,?,?,?)
      ON CONFLICT(id) DO UPDATE SET offered=excluded.offered,accepted=excluded.accepted,delivered=excluded.delivered`)
      .run(id, time - 500, time - 100, time);
  }
  function publishToChat(task, files, when) {
    recordFinal(db, task.id, { files, caption: captionOpening, evidence: [] }, "verified");
    notice(db, "result:" + task.id, channel, "Here are your final carousel slides.\n\nCaption:\n\n" + caption);
    deliver("result:" + task.id, "caption-" + task.carrier, when);
    queueResults(db, task.id, channel, files, "file:" + task.id, cfg, notice);
    files.forEach((file,index) => deliver(`file:${task.id}:${file.ref}`, `slide-${task.carrier}-${index + 1}`, when + index + 1));
  }
  async function send(carrier, reply, sentAt = now - 1000) {
    const response = await fetch(endpoint + "/hosted/inbox", {
      method: "POST",
      headers: { authorization: "Bearer " + cfg.hosted.token, "x-personal-owner": owner, "content-type": "application/json" },
      body: JSON.stringify({ id: carrier, sender: owner, text: post, reply, files: [], sentAt: new Date(sentAt).toISOString() }),
    });
    const result = await response.json();
    assert.equal(response.status, 200, JSON.stringify(result));
    return result.reply;
  }
  const queued = carrier => db.prepare(`SELECT t.*,request.source FROM tasks t
    LEFT JOIN instagram_requests request ON request.task=t.id WHERE t.request=?`).get(request(carrier));
  async function done(carrier) {
    for (let i = 0; i < 200; i++) {
      const task = queued(carrier);
      if (task && !["queued", "working", "waiting"].includes(task.state)) return task;
      await delay(10);
    }
    assert.fail("The Instagram review did not complete");
  }
  async function board() {
    const root = add("creation-request", "Create a five-slide matcha carousel for Instagram.", { focus: true });
    const source = add("final-slides", "Give me the final slides.", { root, focus: true });
    const files = await images("intended", 150);
    publishToChat(source, files, now - 10_000);
    return { root, source, files };
  }
  function noExternalEffects(existingQuestions = 0) {
    assert.deepEqual(nativeCalls, []);
    assert.equal(db.prepare("SELECT count(*) AS count FROM commands").get().count, 0);
    assert.equal(db.prepare("SELECT count(*) AS count FROM outbox WHERE id GLOB 'decision:*'").get().count, existingQuestions);
  }
  return { add, board, db, deliver, done, ig, noExternalEffects, now, publishToChat, queued, send };
}

for (const [label, target] of [
  ["the authenticated creation message returned as the carrier thread root", "creation-request"],
  ["the individual delivered slide", "slide-final-slides-2"],
  ["the delivered result caption", "caption-final-slides"],
]) {
  test(`“Let’s post this” stages the exact saved carousel when replying to ${label}`, async t => {
    const f = await fixture(t);
    const { source, files } = await f.board();
    const other = f.add("another-project", "Create a separate Instagram carousel for cold brew.", { focus: true });
    f.publishToChat(other, await images("other", 91), f.now - 5000);

    const ack = await f.send("post-reply", target);
    assert.match(ack, /(?:draft|review)/i);
    assert.equal(await f.send("post-reply", target), ack);

    const task = await f.done("post-reply");
    assert.equal(task.source, source.id);
    assert.equal(task.turn, null);
    const review = /#instagram=([\da-f-]{36})/i.exec(task.progress);
    assert.ok(review, "The owner needs the private review link");
    assert.equal(f.ig.lookup().total, 1);
    const [draft] = f.ig.lookup({ id: review[1] }).drafts;
    assert.equal(draft.state, "draft");
    assert.equal(draft.caption, caption);
    assert.equal(draft.count, 5);
    const saved = f.ig.motionSource({ id: draft.id, version: draft.version, channel });
    assert.deepEqual(saved.frames.map(frame => frame.sha256), files.map(file => file.hash));
    assert.deepEqual(saved.frames.map(frame => digest(frame.bytes)), files.map(file => file.hash));
    f.noExternalEffects();
  });
}

test("a short post request with an unknown quote cannot silently stage a nearby carousel", async t => {
  const f = await fixture(t);
  await f.board();
  const reply = await f.send("unknown-post-target", "carrier-id-not-in-this-conversation");
  assert.match(reply, /(?:reply|which).*(?:carousel|slides)/i);
  assert.equal(f.queued("unknown-post-target"), undefined);
  assert.equal(f.ig.lookup().total, 0);
  f.noExternalEffects();
});

test("a flattened creation quote cannot silently stage a delivery superseded by a correction", async t => {
  const f = await fixture(t);
  const { root, source } = await f.board();
  f.add("later-correction", "Change the middle slides before this is ready to post.", { root, revision: true, focus: true });
  for (const [carrier, quote] of [["stale-root", root.carrier], ["stale-owner", source.carrier], ["stale-output", "caption-final-slides"]]) {
    const reply = await f.send(carrier, quote);
    assert.match(reply, /(?:carousel|slides|revision|version)/i);
    assert.equal(f.queued(carrier), undefined);
  }
  assert.equal(f.ig.lookup().total, 0);
  f.noExternalEffects();
});

test("an exact owner quote can recover the carousel after a mistaken project-photos question", async t => {
  const f = await fixture(t);
  const { source, files } = await f.board();
  const decision = {
    action: "ask_human", approval_id: "project-photos",
    question: "Could you add the five slide images to your project photos?",
  };
  const mistaken = f.add("prior-post-request", post, { root: source, revision: true, focus: true, decision, created: f.now - 8000 });
  const key = `decision:${mistaken.id}:${decision.approval_id}`;
  notice(f.db, key, channel, decision.question);
  f.deliver(key, "old-question-receipt", f.now - 4000);

  const reply = await f.send("recover-staged-carousel", source.carrier);
  assert.match(reply, /(?:draft|review)/i);
  const task = await f.done("recover-staged-carousel");
  assert.equal(task.source, source.id);
  assert.equal(task.turn, null);
  const [draft] = f.ig.lookup().drafts;
  assert.equal(draft.state, "draft");
  assert.equal(draft.stale, false);
  assert.ok(task.progress.includes(draft.review));
  assert.equal(draft.caption, caption);
  const saved = f.ig.motionSource({ id: draft.id, version: draft.version, channel });
  assert.deepEqual(saved.frames.map(frame => frame.sha256), files.map(file => file.hash));
  f.noExternalEffects(1);
});

test("a flattened creation quote cannot choose between two verified carousel outputs in the same revision", async t => {
  const f = await fixture(t);
  const { root } = await f.board();
  const other = f.add("alternate-final-slides", "Send the alternate final carousel for review.", { root, focus: true });
  f.publishToChat(other, await images("alternate", 90), f.now - 5000);

  const reply = await f.send("ambiguous-post-target", root.carrier);
  assert.match(reply, /(?:carousel|slides)/i);
  assert.equal(f.queued("ambiguous-post-target"), undefined);
  assert.equal(f.ig.lookup().total, 0);
  f.noExternalEffects();
});

test("a flattened reply cannot approve an output that had not arrived when the owner replied", async t => {
  const f = await fixture(t);
  const { root } = await f.board();
  const reply = await f.send("early-post", root.carrier, f.now - 11_000);
  assert.match(reply, /which carousel/i);
  assert.equal(f.queued("early-post"), undefined);
  assert.equal(f.ig.lookup().total, 0);
  f.noExternalEffects();
});
