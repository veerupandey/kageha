import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, receive, requestId } from "./assistant.mjs";
import { configureContinuity } from "./continuity.mjs";
import { instagramFiles } from "./instagram-assets.mjs";
import { advance, worker } from "./runtime.mjs";

const session = "matcha-caption-session";
const slideRefs = [4, 1, 5, 2, 3].map(number => `artifacts/slide-${number}.png`);
const slideListing = slideRefs.map((ref, index) => `[Slide ${index + 1}](${ref})`).join("  \n");
const captionRef = "workspace/outputs/gen-z-carousel-caption.md";
const captionLink = `[Download caption](${captionRef})`;
const caption = "Your matcha called. It wants a plot twist.\n\nSift, whisk, and add ice.\n\n#Matcha #Kageha";
const captionBytes = Buffer.from(`# Caption\r\n\r\n${caption.replaceAll("\n", "\r\n")}\r\n`);
const captionWithNotes = Buffer.concat([captionBytes, Buffer.from(
  "\r\n## Alt text\r\n\r\nA matcha bowl and bamboo whisk on a cream counter.\r\n" +
  "\r\n## Sources\r\n\r\nPreparation reference: https://kageha.ca/brewing-guide\r\n",
)]);
const refBytes = ref => Buffer.from(`Frozen deliverable ${ref}`);
const sha256 = bytes => createHash("sha256").update(bytes).digest("hex");

function openJournal(t, path = ":memory:") {
  const db = journal(path);
  t.after(() => { if (db.isOpen) db.close(); });
  initActions(db);
  configureContinuity(db, "imessage");
  return db;
}

const inbound = (db, id, text) => receive(db, { id: `linq:${id}`, channel: "imessage", text });
const taskFor = (db, id) => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId(`linq:${id}`));
const final = (db, task) => db.prepare("SELECT refs,caption,verification FROM personal_final WHERE task=?").get(task);
const resultText = (db, task) => db.prepare("SELECT text FROM outbox WHERE id=? OR id GLOB ? ORDER BY rowid")
  .all(`result:${task}`, `result:${task}:*`).map(({ text }) => text).join("");

function fileDeliveries(db, key) {
  return db.prepare(`SELECT f.id,f.hash FROM outbox o JOIN result_delivery d ON d.id=o.id
    JOIN result_files f ON f.id=d.file WHERE o.id GLOB ? ORDER BY o.rowid`).all(`${key}:*`)
    .map(({ id, hash }) => [id, hash]);
}

async function complete(db, request, message, artifacts) {
  inbound(db, "carousel", request);
  const { id } = taskFor(db, "carousel");
  const turn = `caption-turn-${id}`;
  db.prepare("UPDATE tasks SET state='working',session=?,turn=? WHERE id=?").run(session, turn, id);
  const api = async route => {
    assert.ok(route.startsWith(`/api/sessions/${session}/events?turn_id=${turn}&`), route);
    return { events: [{ kind: "done", payload: {
      status: "success", message, turn_artifacts: [...artifacts.keys()],
    } }], next_after: 11 };
  };
  api.file = async route => {
    const prefix = `/api/sessions/${session}/files/`;
    assert.ok(route.startsWith(prefix), route);
    const ref = decodeURIComponent(route.slice(prefix.length));
    assert.ok(artifacts.has(ref), ref);
    const bytes = artifacts.get(ref);
    if (!bytes) throw Object.assign(Error("Artifact not found"), { status: 404 });
    return bytes;
  };
  await advance(db, taskFor(db, "carousel"), api, assert.fail);
  return id;
}

const visualArtifacts = () => new Map(slideRefs.toSorted().map(ref => [ref, refBytes(ref)]));
const expectedSlides = (id, refs = slideRefs) => refs.map(ref => [`${id}:${ref}`, sha256(refBytes(ref))]);

async function resend(db, task, api = () => assert.fail("Frozen carousel resend must not call native")) {
  const prefix = `file:${task}:*`;
  db.prepare("UPDATE outbox SET state='delivered' WHERE id GLOB ? OR id=?").run(prefix, `result:${task}`);
  assert.match(inbound(db, "resend", "Give me the final slides"), /saved final slides/i);
  const request = db.prepare("SELECT task,state FROM result_requests WHERE id='linq:resend'");
  assert.equal(request.get()?.task, task);
  worker(db, api, assert.fail, {})();
  for (let attempt = 0; attempt < 100 && request.get()?.state !== "done"; attempt++) await delay(10);
  assert.equal(request.get()?.state, "done");
  assert.equal(db.prepare("SELECT count(*) AS count FROM tasks").get().count, 1);
  assert.deepEqual(fileDeliveries(db, "resend:linq:resend"), expectedSlides(task));
  assert.deepEqual(db.prepare("SELECT text FROM outbox WHERE id GLOB 'caption:linq:resend*' ORDER BY rowid").all()
    .map(({ text }) => text), [caption]);
}

for (const [format, request, companion] of [
  ["five-count", "Create five slides for the matcha carousel.", captionWithNotes],
  ["no count", "Slides you have create are so basics, you can create Gen Z focus multi color images man \nResearchers -> idea s -> creative team -> imagineer -> create", captionBytes],
]) test(`the ${format} carousel sends its linked caption once and freezes only the ordered slides`, async t => {
  const dir = mkdtempSync(join(tmpdir(), "kageha-carousel-caption-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const path = join(dir, "journal.sqlite");
  const db = openJournal(t, path);
  const artifacts = new Map([[captionRef, companion], ...visualArtifacts()]);
  const task = await complete(db, request, `${slideListing}\n\nCaption:  \n\n${captionLink}`, artifacts);

  assert.equal(taskFor(db, "carousel").state, "success");
  assert.deepEqual({ ...final(db, task) }, { refs: JSON.stringify(slideRefs), caption, verification: "verified" });
  assert.deepEqual(fileDeliveries(db, `file:${task}`), expectedSlides(task));
  assert.equal(resultText(db, task), `Slide 1\nSlide 2\nSlide 3\nSlide 4\nSlide 5\n\nCaption:\n\n${caption}`);
  assert.equal(db.prepare("SELECT count(*) AS count FROM outbox WHERE id LIKE 'caption:%'").get().count, 0);
  const staged = instagramFiles(db, task);
  assert.equal(staged.caption, caption);
  assert.deepEqual(staged.files.map(({ hash }) => hash), expectedSlides(task).map(([, hash]) => hash));

  db.close();
  await resend(openJournal(t, path), task);
});

test("an unregistered or unavailable optional linked caption does not block the final slides", async t => {
  for (const [name, companion] of [["unregistered", undefined], ["unavailable", null], ["invalid UTF-8", Buffer.from([0xff])]]) {
    await t.test(name, async t => {
      const db = openJournal(t);
      const artifacts = visualArtifacts();
      if (companion !== undefined) artifacts.set(captionRef, companion);
      const task = await complete(db, "Create five slides for the matcha carousel.", `${slideListing}\n\nCaption: ${captionLink}`, artifacts);
      assert.equal(taskFor(db, "carousel").state, "success");
      assert.deepEqual({ ...final(db, task) }, { refs: JSON.stringify(slideRefs), caption: null, verification: "verified" });
      assert.deepEqual(fileDeliveries(db, `file:${task}`), expectedSlides(task));
      assert.match(resultText(db, task), /couldn’t verify a readable caption/i);
      assert.doesNotMatch(resultText(db, task), /download caption/i);
    });
  }
});

test("an existing inline caption and a separately linked document keep their roles", async t => {
  const db = openJournal(t);
  const research = "workspace/outputs/research-notes.md";
  const plain = "A new ritual starts here.";
  const artifacts = visualArtifacts();
  artifacts.set(research, refBytes(research));
  const task = await complete(db, "Create the matcha carousel and attach the research notes.",
    `${slideListing}\n\n**Caption:** ${plain}\n\n[Research notes](${research})`, artifacts);
  assert.deepEqual({ ...final(db, task) }, { refs: JSON.stringify([...slideRefs, research]), caption: plain, verification: "verified" });
  assert.deepEqual(fileDeliveries(db, `file:${task}`), expectedSlides(task, [...slideRefs, research]));
  assert.equal(resultText(db, task).split(plain).length - 1, 1);
  assert.match(resultText(db, task), /Research notes/);
});

test("a new inline caption keeps its paragraphs and ends before research notes", async t => {
  const db = openJournal(t);
  const task = await complete(db, "Create five slides for the matcha carousel.",
    `${slideListing}\n\nCaption:\n\n${caption}\n\n**Sources:**\nhttps://example.test/tea`, visualArtifacts());
  assert.equal(final(db, task).caption, caption);
  assert.equal(instagramFiles(db, task).caption, caption);
});

test("a legacy saved carousel repairs its exact frozen caption without fetching or changing image hashes", async t => {
  const db = openJournal(t);
  const task = await complete(db, "Create the matcha carousel.", slideListing, visualArtifacts());
  const hash = sha256(captionBytes);
  db.prepare("INSERT INTO result_bytes VALUES(?,?)").run(hash, captionBytes);
  db.prepare("INSERT INTO result_files(id,task,name,mime,hash) VALUES(?,?,?,?,?)")
    .run(`${task}:${captionRef}`, task, "gen-z-carousel-caption.md", "text/markdown", hash);
  db.prepare("UPDATE personal_final SET refs=?,caption=? WHERE task=?").run(JSON.stringify([...slideRefs, captionRef]), captionLink, task);

  await resend(db, task);
  assert.deepEqual({ ...final(db, task) }, { refs: JSON.stringify(slideRefs), caption, verification: "verified" });
  assert.equal(db.prepare("SELECT count(*) AS count FROM result_files WHERE id=?").get(`${task}:${captionRef}`).count, 1);
});

test("legacy recovery without frozen caption bytes reads only its original registered artifact", async t => {
  const db = openJournal(t);
  const task = await complete(db, "Create five slides for the matcha carousel.", slideListing, visualArtifacts());
  const immutable = `artifacts/${"a123".repeat(8)}-carousel-caption.md`;
  const savedLink = `[Download caption](${immutable})`;
  db.prepare("UPDATE personal_final SET caption=? WHERE task=?").run(savedLink, task);

  const queries = [];
  const api = async route => {
    assert.ok(route.startsWith(`/api/sessions/${session}/events?turn_id=caption-turn-${task}&`), route);
    queries.push("original turn");
    return { events: [{ kind: "done", payload: {
      status: "success", message: `${slideListing}\n\nCaption: ${savedLink}`, turn_artifacts: [...slideRefs, immutable],
    } }] };
  };
  api.file = async route => {
    assert.equal(route, `/api/sessions/${session}/files/${immutable}`);
    queries.push("registered caption");
    return captionBytes;
  };

  await resend(db, task, api);
  assert.deepEqual(queries, ["original turn", "registered caption"]);
  assert.deepEqual({ ...final(db, task) }, { refs: JSON.stringify(slideRefs), caption, verification: "verified" });
});
