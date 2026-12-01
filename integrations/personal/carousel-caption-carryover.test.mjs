import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import sharp from "sharp";
import { initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { incompleteCarouselFiles } from "./carousel-revision.mjs";
import { configureContinuity, linkTopicTurn, linkWork, recordFinal } from "./continuity.mjs";
import { advance, worker } from "./runtime.mjs";

const channel = "imessage";
const session = "carousel-caption-session";
const objective = "Make a five-slide carousel for Kageha Matcha.";
const firstText = "Make the Gen Z matcha carousel.";
const revisionText = "Update the middle three slides with a modern bowl.";
const currentText = "Give me the final five slides.";
const captionPath = "workspace/outputs/carousel-caption-final.md";
const caption = "Clumps trying to ruin the plot? Save this for your next bowl. 🍵";
const newCaption = "Sift first for an easier whisk and a smoother bowl.";
const progressPath = "workspace/outputs/progress.md";
const cfg = { hosted: { origin: "https://desk.example.test", token: "fixture-only-token".repeat(3) } };
const hash = bytes => createHash("sha256").update(bytes).digest("hex");
const artifact = label => `artifacts/${hash(label).slice(0, 32)}-image.png`;
const originalRefs = [1, 2, 3, 4, 5].map(slot => artifact(`original-${slot}`));
const revisedRefs = [originalRefs[0], ...[2, 3, 4].map(slot => artifact(`revised-${slot}`)), originalRefs[4]];
const frameReplacement = artifact("single-replacement");

function finalMessage(refs, captionFile = captionPath) {
  const links = refs.map((ref, index) => `[Slide ${index + 1}](${ref})`).join("\n");
  return captionFile ? `${links}\n\nCaption: [Read caption](${captionFile})` : links;
}

async function fixture(t, options = {}) {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db, channel);
  const events = new Map();
  function insert(label, text, state, { artifacts, message, progress = "" }) {
    const request = requestId(`linq:${label}`);
    const turn = hash(`${session}:${request}`).slice(0, 32);
    const id = Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,cursor,progress)
      VALUES(?,?,?,?,?,?,0,?)`).run(request, text, channel, session, turn, state, progress).lastInsertRowid);
    db.prepare("INSERT INTO task_routes VALUES(?, 'personal')").run(id);
    events.set(turn, { id, page: {
      turn: { turn_id: turn, request_id: request, status: "success" }, next_after: 12,
      events: [{ kind: "done", turn_id: turn, payload: { status: "success", turn_artifacts: artifacts, message } }],
    } });
    return { id, request, turn };
  }
  const original = insert("original", firstText, "success", {
    artifacts: [...originalRefs, ...(options.verifiedSource ? [captionPath] : [])],
    message: finalMessage(originalRefs, options.verifiedSource ? captionPath : null),
  });
  linkWork(db, original.id, objective);
  recordFinal(db, original.id, {
    files: originalRefs.map(ref => ({ ref })), caption: options.verifiedSource ? caption : null, evidence: [],
  }, "verified");

  const legacy = insert("legacy", revisionText, "unverified", {
    artifacts: [...revisedRefs.slice(1, 4), ...(options.unregistered ? [] : [captionPath])],
    message: finalMessage(revisedRefs),
    progress: incompleteCarouselFiles,
  });
  linkWork(db, legacy.id, objective, original, revisionText);
  recordFinal(db, legacy.id, { files: [], caption: options.verifiedSource ? null : caption, evidence: [] }, "unverified");

  if (options.supersedingEdit || options.newerOwnedCaption) {
    const newerText = options.supersedingEdit
      ? "Rewrite the caption for the five-slide carousel." : "Prepare this five-slide carousel.";
    const newerRefs = options.newerOwnedCaption === "other-slides" ? originalRefs : revisedRefs;
    const newerPath = "workspace/outputs/carousel-caption-update.md";
    const intervening = insert("newer", newerText, "success", {
      artifacts: [newerPath],
      message: finalMessage(newerRefs, newerPath),
    });
    linkTopicTurn(db, intervening.id, original.id, newerText);
    recordFinal(db, intervening.id, {
      files: newerRefs.map(ref => ({ ref })), caption: newCaption, evidence: [],
    }, "verified");
  }

  const refs = options.changedFrame
    ? [revisedRefs[0], frameReplacement, ...revisedRefs.slice(2)] : revisedRefs;
  const text = options.text ?? currentText;
  const current = insert("current", text, "working", {
    artifacts: [progressPath, ...(options.changedFrame ? [frameReplacement] : [])],
    message: finalMessage(refs, options.omitReference ? null : captionPath),
  });
  if (options.newRevision) linkWork(db, current.id, objective, legacy, text);
  else linkTopicTurn(db, current.id, original.id, text);
  const task = () => db.prepare("SELECT * FROM tasks WHERE id=?").get(current.id);
  const output = () => db.prepare("SELECT refs,caption,verification FROM personal_final WHERE task=?").get(current.id);
  const messages = () => db.prepare("SELECT id,text FROM outbox ORDER BY rowid").all();
  const delivered = prefix => db.prepare(`SELECT f.id,f.hash FROM outbox o JOIN result_delivery d ON d.id=o.id
    JOIN result_files f ON f.id=d.file WHERE o.id GLOB ? ORDER BY o.rowid`).all(`${prefix}:*`);
  const eventReads = [];
  const fileReads = [];
  const frames = new Map(await Promise.all([...new Set([...originalRefs, ...revisedRefs, frameReplacement])]
    .map(async (ref, index) => [ref, await sharp({ create: {
      width: 18, height: 22, channels: 3, background: { r: index * 19, g: 90, b: 44 },
    } }).png().toBuffer()])));
  const api = async (route, body) => {
    assert.equal(body, undefined);
    const url = new URL(route, "http://127.0.0.1");
    assert.equal(url.pathname, `/api/sessions/${session}/events`);
    const event = events.get(url.searchParams.get("turn_id"));
    assert.ok(event, route);
    if (event.id !== current.id || task().state === "success") assert.equal(url.searchParams.get("include_live"), "0");
    eventReads.push(event.id);
    return event.page;
  };
  api.file = async route => {
    const prefix = `/api/sessions/${session}/files/`;
    assert.ok(route.startsWith(prefix), route);
    const ref = decodeURIComponent(route.slice(prefix.length));
    fileReads.push(ref);
    if (ref === progressPath) return Buffer.from("Slides assembled.");
    assert.ok(frames.has(ref), `Unexpected workspace or artifact read: ${ref}`);
    return frames.get(ref);
  };
  const expected = refs.map(ref => [`${current.id}:${ref}`, hash(frames.get(ref))]);
  function markVerifiedNullCaption() {
    db.prepare("UPDATE tasks SET state='success',cursor=12 WHERE id=?").run(current.id);
    recordFinal(db, current.id, { files: refs.map(ref => ({ ref })), caption: null, evidence: [] }, "verified");
    const bytes = db.prepare("INSERT INTO result_bytes VALUES(?,?)");
    const file = db.prepare("INSERT INTO result_files(id,task,name,mime,hash) VALUES(?,?,?,'image/png',?)");
    for (const [index, ref] of refs.entries()) {
      const [id,digest] = expected[index];
      bytes.run(digest, frames.get(ref));
      file.run(id, current.id, `slide-${index + 1}.png`, digest);
    }
  }
  async function resend(id) {
    db.prepare("INSERT INTO inbox VALUES(?,'imessage','Give me the final slides','')").run(id);
    db.prepare("INSERT INTO result_requests(id,task,channel) VALUES(?,?,'imessage')").run(id, current.id);
    db.prepare("INSERT INTO result_request_scopes VALUES(?,'final-slides',NULL)").run(id);
    const request = db.prepare("SELECT state FROM result_requests WHERE id=?");
    worker(db, api, assert.fail, cfg)();
    for (let i = 0; i < 100 && request.get(id).state !== "done"; i++) await delay(10);
    assert.equal(request.get(id).state, "done");
  }
  return {
    db, current, legacy, refs, expected, output, messages, delivered, eventReads, fileReads,
    markVerifiedNullCaption, resend, complete: () => advance(db, task(), api, assert.fail, cfg),
  };
}

function assertSlides(f, expectedCaption, prefix) {
  assert.deepEqual({ ...f.output() }, {
    refs: JSON.stringify(f.refs), caption: expectedCaption, verification: "verified",
  });
  assert.deepEqual(f.delivered(prefix).map(({ id, hash }) => [id, hash]), f.expected);
  assert.equal(f.fileReads.includes(captionPath), false);
}

test("completion restores the captured caption for the exact ordered saved carousel", async t => {
  const f = await fixture(t);
  await f.complete();
  assertSlides(f, caption, `file:${f.current.id}`);
  const response = f.messages().find(message => message.id === `result:${f.current.id}`).text;
  assert.equal(response.split(caption).length, 2);
  assert.equal(response.includes(captionPath), false);
});

test("final-slides resend repairs the missing caption on a verified historical carousel once", async t => {
  const f = await fixture(t);
  f.markVerifiedNullCaption();
  await f.resend("linq:repair-caption");
  assertSlides(f, caption, "resend:linq:repair-caption");
  assert.equal(f.messages().find(message => message.id === "caption:linq:repair-caption").text, caption);
  assert.deepEqual(f.fileReads, []);
  assert.deepEqual(f.eventReads, [f.current.id, f.legacy.id]);

  await f.resend("linq:repeat");
  assertSlides(f, caption, "resend:linq:repeat");
  assert.equal(f.messages().find(message => message.id === "caption:linq:repeat").text, caption);
  assert.deepEqual(f.fileReads, []);
  assert.deepEqual(f.eventReads, [f.current.id, f.legacy.id]);
});

test("registered caption from a verified carousel can carry to explicitly updated frames", async t => {
  const f = await fixture(t, { changedFrame: true, verifiedSource: true, unregistered: true });
  await f.complete();
  assertSlides(f, caption, `file:${f.current.id}`);
});

test("a newer owned caption for a different deck does not invalidate the exact carousel caption", async t => {
  const f = await fixture(t, { newerOwnedCaption: "other-slides" });
  await f.complete();
  assertSlides(f, caption, `file:${f.current.id}`);
});

test("caption recovery leaves verified slides available when historical caption ownership does not match", async t => {
  for (const [name, options] of [
    ["changed frame", { changedFrame: true }],
    ["unregistered caption path", { unregistered: true }],
    ["new carousel revision", { newRevision: true }],
    ["completed caption edit", { supersedingEdit: true }],
    ["newer different caption on the same slides", { newerOwnedCaption: "same-slides" }],
    ["current caption edit", { text: "Rewrite the caption for the five-slide carousel." }],
    ["current caption omission", { text: "Send the final five slides without a caption." }],
    ["missing current caption reference", { omitReference: true }],
  ]) await t.test(name, async t => {
    const f = await fixture(t, options);
    await f.complete();
    assertSlides(f, null, `file:${f.current.id}`);
    assert.ok(f.messages().every(message => !message.text.includes(caption)));
  });
});
