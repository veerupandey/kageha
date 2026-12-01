import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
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
const origin = "https://drafts.example.test";
const phrase = "Save these slides as a private Instagram draft and send me the review link.";
const hash = bytes => createHash("sha256").update(bytes).digest("hex");
const captionRef = "workspace/outputs/carousel-caption.md";
const captionLink = ref => `[Download caption](${ref})`;
const caption = "The quietest plot twist.\n\nA matcha ritual with a brighter ending. #Matcha";

function file(ref, mime, bytes) {
  return { ref, name: ref.split("/").at(-1), mime, bytes, hash: hash(bytes) };
}

async function slides(label, hue) {
  return Promise.all([3, 1, 5, 2, 4].map(async index => file(`artifacts/${label}-${index}.png`, "image/png",
    await sharp({ create: { width: 16, height: 20, channels: 3, background: { r: index * 37, g: hue, b: 42 } } }).png().toBuffer())));
}

async function fixture(t, api) {
  const db = journal(":memory:");
  t.after(() => db.close());
  const key = Buffer.alloc(32, 37);
  const metaCalls = [];
  const graph = async (url, options) => {
    const path = new URL(url).pathname.replace(/^\/v\d+\.\d+\//, "");
    metaCalls.push({ path, method: options.method || "GET" });
    assert.notEqual(options.method, "POST", "Private staging must not perform Meta writes");
    const fixtures = {
      "oauth/access_token": { access_token: "fixture-only-secret" },
      debug_token: { data: { is_valid: true, app_id: "123", scopes: ["instagram_basic", "instagram_content_publish"] } },
      me: { client_business_id: "42" },
      "me/assigned_instagram_accounts": { data: [{ id: "16", username: "testbrand" }] },
      "16": { username: "testbrand", media_count: 0 },
    };
    assert.ok(Object.hasOwn(fixtures, path), `Unexpected Meta request ${path}`);
    return Response.json(fixtures[path]);
  };
  const ig = instagramDesk(db, origin, key, { request: graph });
  await ig({ op: "instagram_setup", appId: "123", configId: "789", appSecret: "fixtureOnlySecret123456", version: "v27.0", username: "testbrand" });
  const { state } = await ig({ op: "instagram_connect" });
  assert.equal((await ig({ op: "instagram_callback", state, code: "fixture-code" })).canPublish, true);
  const authenticatedMetaCalls = [...metaCalls];

  const nativeCalls = [];
  const nativeApi = (route, ...args) => {
    nativeCalls.push(route);
    if (api) return api(route, ...args);
    assert.fail(`Private staging must not call native route ${route}`);
  };
  if (api?.file) nativeApi.file = api.file;
  const toolToken = randomUUID();
  const hostToken = randomUUID();
  const server = createService({ ownerPhone: owner, defaultChannel: "imessage", personalContinuity: "imessage", personalTopicRouting: "imessage",
    backendToken: randomUUID(), toolToken, bridgeToken: randomUUID(),
    hosted: { origin, token: hostToken, instance: "http://127.0.0.1:9" } }, db,
  { api: nativeApi, instagramKey: key, instagramRequest: graph });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(async () => {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    assert.deepEqual(metaCalls, authenticatedMetaCalls);
    if (!api) assert.deepEqual(nativeCalls, []);
  });
  const json = async (path, body, token = hostToken) => {
    const response = await fetch(`http://127.0.0.1:${server.address().port}${path}`, {
      method: "POST", headers: { authorization: `Bearer ${token}`, "x-personal-owner": owner, "content-type": "application/json" },
      body: JSON.stringify(body),
    });
    const result = await response.json();
    assert.equal(response.status, 200, JSON.stringify(result));
    return result;
  };
  const send = (id, reply, text = phrase) => json("/hosted/inbox", {
    id, sender: owner, text, reply, files: [], sentAt: new Date().toISOString(),
  });
  const stageTool = (session, turn) => json("/internal/action", {
    action: "personal_instagram", id: randomUUID(), session, turn, arguments: { op: "stage" },
  }, toolToken);
  const deliver = (key, receipt) => {
    assert.equal(db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(receipt, key).changes, 1);
  };
  function save(label, images, { work, caption = null, focus = false } = {}) {
    const session = `session-${label}`;
    const turn = hash(label).slice(0, 32);
    const id = Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,cursor) VALUES(?,?,'imessage',?,?,'success',24)`)
      .run(requestId(label), `Finished ${label} carousel`, session, turn).lastInsertRowid);
    if (work) linkTopicTurn(db, id, work, label);
    else linkWork(db, id, label);
    if (focus) recordTopic(db, { id: `topic-${label}`, channel: "imessage" }, id, work ?? id, { label, reason: "named" }, session);
    recordFinal(db, id, { files: images, caption, evidence: [] }, "verified");
    queueResults(db, id, "imessage", images, `file:${id}`, {}, notice);
    notice(db, `result:${id}`, "imessage", `Here are the final slides for ${label}.`);
    deliver(`result:${id}`, `result-${label}`);
    images.forEach((image, index) => deliver(`file:${id}:${image.ref}`, `file-${label}-${index}`));
    return { id, session, turn };
  }
  const taskFor = id => db.prepare("SELECT t.*,r.source FROM tasks t LEFT JOIN instagram_requests r ON r.task=t.id WHERE t.request=?")
    .get(requestId(`linq:${id}`));
  async function done(id) {
    for (let i = 0; i < 160; i++) {
      const row = taskFor(id);
      if (row && !["queued", "working", "waiting"].includes(row.state)) return row;
      await delay(10);
    }
    assert.fail(`${id} never completed`);
  }
  return { db, ig, send, stageTool, save, taskFor, done, deliver, nativeCalls };
}

const reviewId = progress => /#instagram=([a-f0-9-]{36})/.exec(progress)?.[1];

test("private staging uses the exact quoted frozen carousel and the newest eligible unquoted carousel", async t => {
  const f = await fixture(t);
  const older = await slides("older", 84);
  const companion = file(captionRef, "text/markdown", Buffer.from(`# Caption\n\n${caption}\n\n## Alt text\nDo not add this to the caption.`));
  const old = f.save("older", [...older, companion], { caption: captionLink(captionRef) });
  const recentCaption = "A brighter take on the daily matcha.";
  const recent = f.save("newer", await slides("newer", 190), { work: old.id, caption: recentCaption, focus: true });

  assert.match((await f.send("exact-old", "result-older")).reply, /prepare.*instagram draft/i);
  const first = await f.done("exact-old");
  assert.equal(first.source, old.id);
  assert.equal(first.state, "success");
  assert.match(first.progress, /review the private draft here/i);
  const oldId = reviewId(first.progress);
  const oldDraft = f.ig.lookup({ id: oldId }).drafts[0];
  assert.ok(oldId);
  assert.equal(oldDraft.state, "draft");
  assert.equal(oldDraft.caption, caption);
  assert.equal(oldDraft.count, 5);
  const originals = f.ig.motionSource({ id: oldId, version: oldDraft.version, channel: "imessage" });
  assert.deepEqual(originals.frames.map(({ sha256 }) => sha256), older.map(({ hash }) => hash));
  const previews = older.map((_, index) => hash(f.ig.file({ id: oldId, index })));

  const ownerCaption = "The owner’s updated caption stays with these slides.";
  const edited = await f.ig({ op: "instagram_edit", id: oldId, version: oldDraft.version, caption: ownerCaption }, undefined, { internal: true });
  await f.send("retry-old", "file-older-2");
  const retry = await f.done("retry-old");
  assert.equal(retry.source, old.id);
  assert.equal(reviewId(retry.progress), oldId);
  assert.deepEqual(f.ig.lookup({ id: oldId }).drafts, [edited]);
  assert.equal(edited.caption, ownerCaption);
  assert.deepEqual(older.map((_, index) => hash(f.ig.file({ id: oldId, index }))), previews);

  await f.send("implicit-newer");
  const newest = await f.done("implicit-newer");
  assert.equal(newest.source, recent.id);
  const newestId = reviewId(newest.progress);
  assert.notEqual(newestId, oldId);
  assert.equal(f.ig.lookup({ id: newestId }).drafts[0].caption, recentCaption);
  assert.equal(f.ig.lookup().total, 2);
  assert.equal((await f.ig({ op: "instagram_status" })).drafts.every(draft => draft.state === "draft"), true);
});

test("a missing quote or a quoted set containing an unrelated document cannot fall back to the focused images", async t => {
  const f = await fixture(t);
  const images = await slides("focused", 120);
  const focused = f.save("focused", images, { caption: "A valid saved caption.", focus: true });
  const notes = file("artifacts/research-notes.pdf", "application/pdf", Buffer.from("%PDF-1.7"));
  f.save("mixed", [...images, notes], { work: focused.id, caption: "Caption for the mixed result." });

  for (const [id, quote] of [["unknown", "receipt-does-not-exist"], ["mixed", "result-mixed"], ["pdf", "file-mixed-5"]]) {
    const response = await f.send(id, quote);
    assert.match(response.reply, /couldn’t (?:match|verify)/i);
    assert.equal(f.taskFor(id), undefined);
  }
  assert.equal(f.ig.lookup().total, 0);
});

test("a missing optional caption prepares the exact slides with an empty caption and tells the owner", async t => {
  const f = await fixture(t);
  const images = await slides("missing-caption", 145);
  const missing = f.save("missing-caption", images, { caption: captionLink(captionRef), focus: true });
  await f.send("without-caption", "result-missing-caption");
  const task = await f.done("without-caption");
  assert.equal(task.source, missing.id);
  assert.match(task.progress, /couldn’t recover its saved caption/i);
  const draft = f.ig.lookup({ id: reviewId(task.progress) }).drafts[0];
  assert.equal(draft.count, 5);
  assert.equal(draft.caption, "");
  assert.equal(draft.state, "draft");
});

test("the native staging tool reads only the source’s registered legacy caption before preparing the draft", async t => {
  const captionArtifact = `artifacts/${"a123".repeat(8)}-carousel-caption.md`;
  let source;
  const reads = [];
  const api = async route => {
    assert.equal(route, `/api/sessions/${source.session}/events?turn_id=${source.turn}&after_sequence=23&limit=200`);
    reads.push("same source turn");
    return { events: [{ kind: "done", payload: { status: "success", message: `Caption: ${captionLink(captionArtifact)}`,
      turn_artifacts: [captionArtifact] } }] };
  };
  api.file = async route => {
    assert.equal(route, `/api/sessions/${source.session}/files/${captionArtifact}`);
    reads.push("registered caption");
    return Buffer.from(`# Caption\n\n${caption}`);
  };
  const f = await fixture(t, api);
  source = f.save("native-legacy", await slides("native-legacy", 173), { caption: captionLink(captionArtifact), focus: true });
  const turn = hash(`${source.session}:native-stage`).slice(0, 32);
  const native = Number(f.db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,retry) VALUES(?,?,'imessage',?,?,'working',?)`)
    .run("native-stage", phrase, source.session, turn, Date.now() + 60_000).lastInsertRowid);
  linkTopicTurn(f.db, native, source.id, phrase);
  const staged = await f.stageTool(source.session, turn);
  assert.deepEqual(reads, ["same source turn", "registered caption"]);
  assert.equal(staged.state, "draft");
  assert.equal(staged.count, 5);
  assert.equal(f.ig.lookup({ id: staged.id }).drafts[0].caption, caption);
});

test("an immediate unquoted caption edit inherits the delivered stage result until another turn interrupts", async t => {
  for (const interruption of ["none", "owner", "delivery"])
    await t.test(interruption, async t => {
      // Only staging and ingress are exercised. Hold subsequent model work.
      const f = await fixture(t, route => route === "/api/decide" ? Promise.resolve({ ok: false }) : new Promise(() => {}));
      const images = await slides("adjacent", 70);
      const source = f.save("adjacent", images, { caption, focus: true });
      await f.send("stage-adjacent", "result-adjacent");
      const completed = await f.done("stage-adjacent");
      assert.equal(completed.source, source.id);
      const draft = f.ig.lookup({ id: reviewId(completed.progress) }).drafts[0];
      f.deliver(`result:${completed.id}`, "staged-review-receipt");
      if (interruption === "owner") await f.send("owner-interruption", undefined, "How’s life?");
      if (interruption === "delivery") {
        notice(f.db, "ack:background-update", "imessage", "A different task has an update.");
        f.deliver("ack:background-update", "background-update-receipt");
      }
      const classifierCalls = () => f.nativeCalls.filter(route => route === "/api/decide").length;
      const before = classifierCalls();
      const answer = await f.send("adjacent-caption", undefined, "Update the caption on that draft.");
      const task = f.taskFor("adjacent-caption");
      const pin = task && f.db.prepare("SELECT id,version FROM instagram_caption_targets WHERE task=?").get(task.id);
      if (interruption === "none") {
        assert.equal(classifierCalls() - before, 0);
        assert.match(answer.reply, /revise the caption on that saved draft/i);
        assert.deepEqual({ ...pin }, { id: draft.id, version: draft.version });
      } else {
        assert.ok(classifierCalls() - before <= 1);
        assert.doesNotMatch(answer.reply, /revise the caption on that saved draft/i);
        assert.equal(pin, undefined);
      }
      assert.equal(f.ig.lookup({ id: draft.id }).drafts[0].caption, caption);
    });
});
