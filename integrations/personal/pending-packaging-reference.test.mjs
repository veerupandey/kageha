import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { setTimeout as pause } from "node:timers/promises";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { worker } from "./runtime.mjs";
import { bindTopicSession, topicReceiver } from "./topic-routing.mjs";

const owner = "+16045550118";
const session = "fixture-matcha-project";
const sourceTurn = "storefront-image-turn";
const activeTurn = "active-motion-turn";
const page = "https://kageha.ca/products/signature-ceremonial";
const image = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aD4sAAAAASUVORK5CYII=", "base64");
const hash = createHash("sha256").update(image).digest("hex");
const artifact = `workspace/outputs/official-product-${hash}.png`;
const uploadPath = "inputs/verified-signature-tin.png";
const decision = {
  action: "ask_human",
  approval_id: "tin-photo",
  question: "Could you send the original Signature Ceremonial tin photo? I’ll keep the saved matcha preview.",
};

const scenarios = [
  {reply:"Kageha.ca", quoted:true, product:"Signature Ceremonial", matches:true},
  {reply:"Kageha.ca", quoted:false, product:"Signature Ceremonial", matches:true},
  {reply:"Use the tin photo you already have", quoted:false, product:"Signature Ceremonial", matches:true},
  {reply:"Use the tin photo you already have", quoted:false, product:"Everyday Culinary", matches:false},
];
for (const {reply, quoted, product, matches} of scenarios) {
  test(`pending matcha photo after ${quoted ? "quoted" : "standalone"} “${reply}” with verified ${product} reference`, async t => {
    const db = journal(":memory:");
    const productPage = matches ? page : "https://kageha.ca/products/everyday-culinary";
    t.after(() => db.close());
    initActions(db);
    configureContinuity(db, "imessage");
    const cfg = {
      ownerPhone: owner,
      personalContinuity: "imessage",
      personalTopicRouting: "imessage",
      hosted: {origin: "https://fixture.example.test", instance: "http://127.0.0.1:9", token: "p".repeat(32)},
    };
    const calls = [];
    let sourceTask;
    async function native(route, body) {
      if (route === "/api/decide" && body.purpose === "route") {
        if (body.input.message === reply) return {ok:true, value:{route:"new"}};
        return {ok:true, value:{route:"continue", work:sourceTask.id}};
      }
      if (route === `/api/sessions/${session}/upload?sha256=${hash}`) {
        const file = body.get("file");
        calls.push({type:"upload", mime:file.type, bytes:Buffer.from(await file.arrayBuffer())});
        return {path:uploadPath};
      }
      if (route === `/api/sessions/${session}/questions/${decision.approval_id}`) {
        calls.push({type:"answer", body});
        return {ok:true};
      }
      if (route.startsWith(`/api/sessions/${session}/events?`)) {
        const turn = new URL(route, "http://fixture").searchParams.get("turn_id");
        if (turn === sourceTurn) return {events:[{kind:"tool_card", turn_id:sourceTurn, sequence:1, tool_card:{
          name:"retrieve_storefront_image", status:"done", result_preview:JSON.stringify({
            artifact_path:artifact, sha256:hash,
            provenance:{image_subject:"tin", product_name:product, product_page:productPage, sha256:hash},
          }),
        }}], next_after:1};
        if (turn === activeTurn) return {events:[], next_after:0, live:{pending_approval:decision}};
      }
      calls.push({type:"unexpected", route});
      throw Error(`Unexpected fixture route ${route}`);
    }

    const phone = hostedDesk(db,cfg,native,null,topicReceiver(db,cfg,native,receive));
    const lookup = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:" + id));
    const inbox = (id,text,quote) => phone.inbox({id,text,sender:owner,files:[], ...(quote && {reply:quote})});
    await inbox("photo", "/new Find the official Signature Ceremonial tin photo for the holiday matcha project.");
    sourceTask = lookup("photo");
    bindTopicSession(db,sourceTask.id,session);
    db.prepare("UPDATE tasks SET session=?,turn=?,state='success',cursor=1 WHERE id=?").run(session,sourceTurn,sourceTask.id);
    db.prepare("INSERT INTO result_bytes VALUES(?,?)").run(hash,image);
    db.prepare("INSERT INTO result_files VALUES(?,?,?,?,?,NULL)").run(`${sourceTask.id}:${artifact}`,sourceTask.id,artifact.split("/").at(-1),"image/png",hash);
    const preview = "artifacts/approved-matcha-preview.png";
    const refs = JSON.stringify([preview,artifact]);
    const previewBytes = Buffer.from("saved preview fixture");
    const previewHash = createHash("sha256").update(previewBytes).digest("hex");
    db.prepare("INSERT INTO result_bytes VALUES(?,?)").run(previewHash,previewBytes);
    db.prepare("INSERT INTO result_files VALUES(?,?,?,?,?,NULL)").run(`${sourceTask.id}:${preview}`,sourceTask.id,preview.split("/").at(-1),"image/png",previewHash);
    db.prepare("INSERT INTO personal_final VALUES(?,?,NULL,'verified','[]')").run(sourceTask.id,refs);

    await inbox("motion", "Animate the approved matcha preview into a four-second video. Keep its exact bowl and the official Signature Ceremonial tin.");
    const active = lookup("motion");
    assert.equal(workRun(db,active.id).id,sourceTask.id);
    assert.equal(active.session,session);
    db.prepare("UPDATE tasks SET state='waiting',turn=?,decision=? WHERE id=?").run(activeTurn,JSON.stringify(decision),active.id);
    const question = `decision:${active.id}:${decision.approval_id}`;
    notice(db,question,"imessage",decision.question);
    db.prepare("UPDATE outbox SET state='delivered',receipt='fixture-tin-question' WHERE id=?").run(question);

    await inbox("answer",reply,quoted ? "fixture-tin-question" : null);
    await inbox("answer",reply,quoted ? "fixture-tin-question" : null);
    const command = () => db.prepare("SELECT * FROM commands WHERE id='linq:answer'").get();
    assert.equal(command()?.task,active.id);
    assert.equal(command().kind,"answer");
    assert.equal(JSON.parse(command().decision).approval_id,decision.approval_id);
    assert.equal(lookup("answer"),undefined);

    const tick = worker(db,native,assert.fail,cfg);
    for (let i = 0; i < 100 && command().state === "pending"; i++) {
      tick();
      await pause(10);
    }
    assert.notEqual(command().state,"pending");
    assert.equal(lookup("motion").session,session);
    assert.equal(lookup("motion").turn,activeTurn);
    assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,2);
    assert.equal(db.prepare("SELECT refs FROM personal_final WHERE task=?").get(sourceTask.id).refs,refs);
    if (!matches) {
      assert.deepEqual(calls,[]);
      assert.equal(JSON.parse(lookup("motion").decision).approval_id,decision.approval_id);
      const clarifications = db.prepare("SELECT text FROM outbox WHERE text LIKE 'Which product photo should I use?%'").all();
      assert.equal(clarifications.length,1);
      return;
    }
    assert.equal(command().state,"done");
    assert.deepEqual(calls.map(call => call.type),["upload","answer"]);
    assert.equal(calls[0].mime,"image/png");
    assert.deepEqual(calls[0].bytes,image);
    assert.ok(calls[1].body.answer.includes(uploadPath));
    assert.ok(calls[1].body.answer.includes(page));
    assert.match(calls[1].body.answer, /(?:keep|preserve)\b[^\n]{0,100}\bpreview/i);
  });
}
