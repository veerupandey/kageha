import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { journal, notice, requestId } from "./assistant.mjs";
import { bindVisualPlan, configureContinuity, linkTopicTurn, linkWork, recordFinal } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { queueResults } from "./results.mjs";
import { worker } from "./runtime.mjs";
import { recordTopic } from "./topic-routing.mjs";

const channel = "imessage";
const sender = "+16045550109";
const session = "matcha-session";
const cfg = {ownerPhone:sender,hosted:{instance:"http://127.0.0.1:9",origin:"https://desk.example.test",
  token:"test-token-never-used".repeat(3)}};
const unexpectedNative = () => assert.fail("A saved carousel needs no native turn or fetch");

function fixture(t) {
  const db = journal(":memory:");
  t.after(() => db.close());
  configureContinuity(db,channel);
  const desk = hostedDesk(db,cfg,unexpectedNative);
  const add = (key,text,{state = "success",progress = "",decision = null} = {}) => Number(db.prepare(
    "INSERT INTO tasks(request,text,channel,session,turn,state,progress,decision,retry) VALUES(?,?,?,?,?,?,?,?,?)")
    .run(requestId(key),text,channel,session,key+"-turn",state,progress,decision && JSON.stringify(decision),
      Date.now()+60_000).lastInsertRowid);
  const save = (key,text,progress,work,positions) => {
    const task = add(key,text,{progress});
    if (work) linkTopicTurn(db,task,work,text);
    else linkWork(db,task,"Holiday matcha carousel");
    recordTopic(db,{id:key,channel},task,work ?? task,{label:"Holiday matcha",reason:"named"},session);
    const files = positions.map(position => {
      const name = key+"-slide-"+position+".png", bytes = Buffer.from(key+" visual "+position);
      return {ref:"artifacts/"+name,name,mime:"image/png",bytes,hash:createHash("sha256").update(bytes).digest("hex")};
    });
    recordFinal(db,task,{files,caption:"Approved caption for "+key,evidence:[]},"verified");
    queueResults(db,task,channel,files,"file:"+task,cfg,notice);
    notice(db,"result:"+task,channel,progress);
    db.prepare("UPDATE outbox SET state='delivered',receipt=id WHERE id=? OR id GLOB ?")
      .run("result:"+task,"file:"+task+":*");
    return {task,files,receipt:"result:"+task};
  };
  const original = save("original","Create five slides for our matcha carousel.","Here are the final slides.",null,[1,2,3,4,5]);
  const final = save("burgundy","Can we use burgundy this time?",
    "I tried burgundy. [Slide 1 — Cover](artifacts/burgundy-slide-1.png)",original.task,[2,1,3,5,4]);
  const preview = save("preview","Send me a preview for the carousel.","Here’s a preview.",original.task,[1]);
  const addFollowup = (key,text,state = "waiting",question = "Could you send the image needed for that step?") => {
    const decision = state === "waiting" ? {action:"ask_human",approval_id:key,question} : null;
    const task = add(key,text,{state,decision});
    linkTopicTurn(db,task,original.task,text);
    if (decision) {
      const questionId = "decision:"+task+":"+key;
      notice(db,questionId,channel,question);
      db.prepare("UPDATE outbox SET state='delivered',receipt=id WHERE id=?").run(questionId);
    }
    return task;
  };
  const send = async (id,reply) =>
    (await desk.inbox({id,sender,text:"Give me the final slides",reply,files:[]})).reply;
  const request = key => db.prepare(`SELECT r.task,r.state,s.kind FROM result_requests r
    JOIN result_request_scopes s ON s.request=r.id WHERE r.id=?`).get("linq:"+key);
  const snapshot = () => ["tasks","commands"].map(table=>db.prepare("SELECT * FROM "+table+" ORDER BY id").all());
  return {db, desk, original, final, preview, addFollowup, send, request, snapshot};
}

test("final-slide follow-ups use the ready carousel while preserving independent work and real visual blocks", async t => {
  await t.test("quoted and active-project requests deliver the newest five frozen slides", async t => {
    const f = fixture(t);
    f.addFollowup("research","Use two subagents to research why the carousel works.","working");
    f.addFollowup("caption","Update the caption under the slides.");
    f.addFollowup("comments","Change the comments under the carousel.");
    f.addFollowup("appointment","Update the appointment for reviewing the slides.");
    f.addFollowup("publish","We will post now.","waiting","Please send the earlier Reel before I publish.");
    const before = f.snapshot();
    const tick = worker(f.db,unexpectedNative,assert.fail,cfg);
    for (const [key,receipt] of [["quoted",f.final.receipt],["active",undefined]]) {
      assert.match(await f.send(key,receipt),/send the saved final slides/i);
      assert.deepEqual({...f.request(key)},{task:f.final.task,state:"pending",kind:"final-slides"});
      tick();
      for (let i=0;i<50 && f.request(key)?.state!=="done";i++) await delay(10);
      assert.equal(f.request(key)?.state,"done");
      const delivered = f.desk.outbox().messages.filter(row=>row.id.startsWith("resend:linq:"+key+":"));
      assert.deepEqual(delivered.map(row=>row.id),f.final.files.map(file=>"resend:linq:"+key+":"+file.ref));
      const hashes = f.db.prepare(`SELECT file.hash FROM result_delivery d JOIN result_files file ON file.id=d.file
        WHERE d.id GLOB ? ORDER BY d.rowid`).all("resend:linq:"+key+":*");
      assert.deepEqual(hashes.map(file=>file.hash),f.final.files.map(file=>file.hash));
    }
    assert.deepEqual(f.snapshot(),before);
  });

  for (const deferred of [false,true]) await t.test(deferred ? "a bound slide plan" : "a running slide edit",async t => {
    const f=fixture(t);
    const plan = deferred && f.addFollowup("plan",
      "When I say Go, remake the final slides with the Signature Ceremonial tin. For now, confirm the plan and wait.","success");
    const visual = f.addFollowup("visual",deferred ? "Go ahead and carry out the plan we just agreed on." :
      "Replace the tin on the final slides.",deferred ? "waiting" : "working","Please send the original Signature Ceremonial tin photo.");
    if (plan) bindVisualPlan(f.db,visual,plan);
    f.addFollowup("publish","We will post now.");
    const before = f.snapshot();
    assert.match(await f.send("resend",f.final.receipt),deferred ? /once the reference requested above arrives/ : /already working/);
    assert.equal(f.request("resend"),undefined);
    assert.deepEqual(f.snapshot(),before);
  });

  await t.test("an incomplete newer manifest never falls back to an earlier carousel",async t => {
    const f=fixture(t);
    f.db.prepare("DELETE FROM result_bytes WHERE hash=?").run(f.final.files[2].hash);
    f.addFollowup("publish","We will post now.");
    assert.match(await f.send("missing",f.final.receipt),/some of the files are missing/);
    assert.equal(f.request("missing"),undefined);
  });

  await t.test("product cutout feedback keeps a final-slide request on the running visual correction",async t => {
    const f=fixture(t);
    f.addFollowup("cutout-feedback","No, product images look so bad, looks like you have added them on top","working");
    assert.match(await f.send("current-after-feedback",f.final.receipt),/already working/);
    assert.equal(f.request("current-after-feedback"),undefined);
  });
});
