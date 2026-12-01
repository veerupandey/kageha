import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import sharp from "sharp";
import { initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, linkWork, recordFinal } from "./continuity.mjs";
import { advance, worker } from "./runtime.mjs";

const channel = "imessage";
const session = "carousel-work-session";
const objective = "Design a five-slide carousel for Bare & Fair.";
const previousRequest = "Use Indian girl face for above carousel for barehand fair I loved it";
const revisionRequest = "But ask it to blend in the product with the rest of image's vibe no";
const incomplete = "I couldn’t verify the complete set of final files for this request.";
const cfg = { hosted: { origin: "https://desk.example.test", token: "fixture-only-token".repeat(3) } };
const hash = bytes => createHash("sha256").update(bytes).digest("hex");
const artifact = (label, name = "image.png") => `artifacts/${hash(label).slice(0, 32)}-${name}`;
const oldOne = artifact("prior-slide-1");
const oldFive = artifact("prior-slide-5");
const oldDecoy = artifact("prior-decoy");
const olderUnrelated = ["earlier-2", "earlier-3", "earlier-4"].map(name => artifact(name));
const newRefs = [2, 3, 4].map(slot => artifact(`current-${slot}`, "composed-image.png"));
const selectSlides = refs => refs.map((ref, index) => `[Slide ${index + 1}](${ref})`).join("  \n");

function fixture(t, options = {}) {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db, channel);
  function insert(label, text, { taskChannel = channel, nativeSession = session, host = "personal", state = "working" } = {}) {
    const request = requestId(`linq:${label}`);
    const turn = hash(`${nativeSession}:${request}`).slice(0, 32);
    const id = Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,cursor)
      VALUES(?,?,?,?,?,?,0)`).run(request, text, taskChannel, nativeSession, turn, state).lastInsertRowid);
    db.prepare("INSERT INTO task_routes VALUES(?,?)").run(id, host);
    return { id, request, turn, session: nativeSession };
  }
  const prior = insert("prior", previousRequest, {
    state: "unverified", taskChannel: options.priorChannel, nativeSession: options.priorSession, host: options.priorHost,
  });
  linkWork(db, prior.id, objective);
  recordFinal(db, prior.id, { files: [], caption: null, evidence: [] }, "unverified");
  let predecessor = prior;
  if (options.intervening) {
    predecessor = insert("intervening", "Was the carousel sent?", { state: "success" });
    linkTopicTurn(db, predecessor.id, prior.id, "Was the carousel sent?");
    recordFinal(db, predecessor.id, { files: [], caption: null, evidence: [] }, "verified");
  }
  const current = insert("current", revisionRequest);
  if (options.otherWork) linkWork(db, current.id, objective);
  else if (options.sameRevision) linkTopicTurn(db, current.id, prior.id, revisionRequest);
  else linkWork(db, current.id, objective, predecessor, revisionRequest);

  const first = options.mutable ? "workspace/outputs/slide-1.png" : oldOne;
  const oldManifest = [first, ...olderUnrelated, oldFive];
  const selected = options.reordered ? [oldFive, ...newRefs, first] : [first, ...newRefs, oldFive];
  function envelope(task, paths, message, { status = "success", identity = task.request } = {}) {
    return { turn: { turn_id: task.turn, request_id: identity, status }, next_after: 12,
      events: [{ kind: "done", turn_id: task.turn, payload: { status, turn_artifacts: paths, message } }] };
  }
  const oldMessage = selectSlides(options.wrongPriorFinal ? [oldDecoy, ...olderUnrelated, oldFive] : oldManifest);
  const oldRegistration = options.unregistered ? [oldDecoy, oldFive] : [first, oldDecoy, oldFive];
  const priorPage = envelope(prior, oldRegistration, oldMessage, { status: options.nativeStatus, identity: options.identity });
  const middlePage = envelope(predecessor, [], "The earlier slides have been saved.");
  const newPage = envelope(current, newRefs, selectSlides(selected) + "\n\nCaption: A balanced new routine.");
  const task = () => db.prepare("SELECT * FROM tasks WHERE id=?").get(current.id);
  const output = () => db.prepare("SELECT refs,caption,verification FROM personal_final WHERE task=?").get(current.id);
  const delivered = (key = `file:${current.id}`) => db.prepare(`SELECT f.id,f.hash FROM outbox o JOIN result_delivery d ON d.id=o.id
    JOIN result_files f ON f.id=d.file WHERE o.id GLOB ? ORDER BY o.rowid`).all(`${key}:*`);
  const fileReads = [];
  const eventReads = [];

  async function run({ resend } = {}) {
    const frames = new Map(await Promise.all([...new Set([...selected, oldDecoy, ...olderUnrelated])].map(async (ref, index) => [ref,
      await sharp({ create: { width: 18, height: 22, channels: 3, background: { r: index * 17, g: 90, b: 44 } } }).png().toBuffer(),
    ])));
    const api = async (route, body) => {
      assert.equal(body, undefined);
      const url = new URL(route, "http://127.0.0.1");
      const turn = url.searchParams.get("turn_id");
      const requested = [current, prior, predecessor].find(item => turn === item.turn);
      assert.ok(requested, route);
      assert.equal(url.pathname, `/api/sessions/${requested.session}/events`);
      if (resend || requested.id !== current.id) assert.equal(url.searchParams.get("include_live"), "0");
      eventReads.push(requested.id);
      return requested.id === current.id ? newPage : requested.id === prior.id ? priorPage : middlePage;
    };
    api.file = async route => {
      const prefix = `/api/sessions/${session}/files/`;
      assert.ok(route.startsWith(prefix), route);
      const ref = decodeURIComponent(route.slice(prefix.length));
      fileReads.push(ref);
      assert.ok(frames.has(ref), ref);
      if (options.missing === ref) throw Object.assign(Error("Registered artifact no longer found"), { status: 404 });
      return frames.get(ref);
    };
    if (resend) {
      db.prepare("INSERT INTO inbox VALUES(?,'imessage','Give me the final slides','')").run(resend);
      db.prepare("INSERT INTO result_requests(id,task,channel) VALUES(?,?,'imessage')").run(resend, current.id);
      db.prepare("INSERT INTO result_request_scopes VALUES(?,'final-slides',NULL)").run(resend);
      const request = db.prepare("SELECT state FROM result_requests WHERE id=?");
      worker(db, api, assert.fail, cfg)();
      for (let i = 0; i < 100 && request.get(resend).state !== "done"; i++) await delay(10);
      assert.equal(request.get(resend).state, "done");
    } else await advance(db, task(), api, assert.fail, cfg);
    return frames;
  }
  function markIncomplete() {
    db.prepare("UPDATE tasks SET state='unverified',progress=? WHERE id=?").run(incomplete, current.id);
    recordFinal(db, current.id, { files: [], caption: null, evidence: [] }, "unverified");
  }
  return { db, current, prior, predecessor, task, output, delivered, selected, fileReads, eventReads, run, markIncomplete };
}

for (const [variant, options] of [["prior revision", {}], ["same revision", { sameRevision: true }],
  ["explicitly reordered old slide positions", { reordered: true }], ["intervening side answer", { intervening: true }]])
  test(`a carousel completion combines new files with the exact preceding native selection (${variant})`, async t => {
    const f = fixture(t, options);
    const frames = await f.run();
    assert.equal(f.task().state, "success");
    assert.deepEqual({ ...f.output() }, { refs: JSON.stringify(f.selected), caption: "A balanced new routine.", verification: "verified" });
    assert.deepEqual(f.delivered().map(({ id, hash }) => [id, hash]),
      f.selected.map(ref => [`${f.current.id}:${ref}`, hash(frames.get(ref))]));
    assert.deepEqual(new Set(f.fileReads), new Set(f.selected));
    assert.equal(f.fileReads.length, 5);
    const history = options.intervening ? [f.predecessor.id, f.prior.id] : [f.prior.id];
    assert.deepEqual(f.eventReads, [f.current.id, ...history]);
    assert.equal(f.db.prepare("SELECT count(*) AS n FROM result_files WHERE task=?").get(f.prior.id).n, 0);
  });

test("a missing or unauthorized earlier carousel reference withholds the entire completion", async t => {
  for (const [name, options, forbiddenOld] of [
    ["different work", { otherWork: true }, [oldOne, oldFive]],
    ["different session", { priorSession: "other-session" }, [oldOne, oldFive]],
    ["different channel", { priorChannel: "whatsapp" }, [oldOne, oldFive]],
    ["different backend", { priorHost: "workspace" }, [oldOne, oldFive]],
    ["native predecessor failed", { nativeStatus: "failed" }, [oldOne, oldFive]],
    ["mismatched native turn owner", { identity: "foreign-request-id" }, [oldOne, oldFive]],
    ["unselected earlier artifact", { wrongPriorFinal: true }, [oldOne, oldDecoy]],
    ["unregistered earlier artifact", { unregistered: true }, [oldOne, oldDecoy]],
    ["mutable old workspace path", { mutable: true }, ["workspace/outputs/slide-1.png"]],
    ["a registered earlier image returns 404", { missing: oldOne }, []],
  ]) await t.test(name, async t => {
    const f = fixture(t, options);
    await f.run();
    assert.equal(f.task().state, "unverified");
    assert.equal(f.output().verification, "unverified");
    assert.deepEqual(f.delivered(), []);
    assert.match(f.task().progress, /couldn’t verify the complete set of final files/i);
    assert.ok(forbiddenOld.every(ref => !f.fileReads.includes(ref)));
    if (options.otherWork || options.priorSession || options.priorChannel || options.priorHost)
      assert.deepEqual(f.eventReads, [f.current.id]);
    if (options.missing) assert.ok(f.fileReads.includes(options.missing));
  });
});

test("a targeted historical resend repairs the frozen manifest once and then resends without native reads", async t => {
  const f = fixture(t);
  f.markIncomplete();
  const frames = await f.run({ resend: "linq:repair" });
  assert.equal(f.task().state, "success");
  assert.deepEqual({ ...f.output() }, { refs: JSON.stringify(f.selected), caption: "A balanced new routine.", verification: "verified" });
  const expected = f.selected.map(ref => [`${f.current.id}:${ref}`, hash(frames.get(ref))]);
  assert.deepEqual(f.delivered("resend:linq:repair").map(({ id, hash }) => [id, hash]), expected);
  assert.equal(f.db.prepare("SELECT text FROM outbox WHERE id='caption:linq:repair'").get().text, "A balanced new routine.");
  assert.deepEqual(f.eventReads, [f.current.id, f.prior.id]);
  assert.equal(f.fileReads.length, 5);

  await f.run({ resend: "linq:again" });
  assert.deepEqual(f.delivered("resend:linq:again").map(({ id, hash }) => [id, hash]), expected);
  assert.deepEqual(f.eventReads, [f.current.id, f.prior.id]);
  assert.equal(f.fileReads.length, 5);
});

test("a targeted historical resend preserves the earlier incomplete receipt if a selected PNG is gone", async t => {
  const f = fixture(t, { missing: oldOne });
  f.markIncomplete();
  await f.run({ resend: "linq:repair" });
  assert.ok(f.fileReads.includes(oldOne));
  assert.equal(f.task().state, "unverified");
  assert.deepEqual({ ...f.output() }, { refs: "[]", caption: null, verification: "unverified" });
  assert.deepEqual(f.delivered("resend:linq:repair"), []);
  assert.match(f.db.prepare("SELECT text FROM outbox WHERE id='files:linq:repair'").get().text,
    /don’t have the complete set/i);
});
