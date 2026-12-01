import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { incompleteCarouselFiles } from "./carousel-revision.mjs";
import { configureContinuity, linkTopicTurn, linkWork, recordFinal } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { queueResults } from "./results.mjs";
import { recordTopic } from "./topic-routing.mjs";

const channel = "imessage";
const session = "carousel-session";
const sender = "+16045550109";
const objective = "Create five carousel slides for Bare & Fair skincare.";
const finish = "Give me the final slides";
const cfg = {ownerPhone:sender,hosted:{instance:"http://127.0.0.1:9",origin:"https://desk.example.test",
  token:"test-token-never-used".repeat(3)}};

function fixture(t) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,channel);
  const desk = hostedDesk(db,cfg,()=>assert.fail("Admission should only use saved task metadata"));
  function add(key,text,{work,state="success",progress="Here are the final slides.",sessionId=session,
    cursor=250,decision=null,signed=true,focus=true,revisionOf}={}) {
    const message = "linq:" + key, request = requestId(message);
    const task = Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,cursor,state,progress,decision)
      VALUES(?,?,?,?,?,?,?,?,?)`).run(request,text,channel,sessionId,key+"-turn",cursor,state,progress,
      decision && JSON.stringify(decision)).lastInsertRowid);
    if (revisionOf) linkWork(db,task,text,{id:revisionOf},text);
    else if (work) linkTopicTurn(db,task,work,text);
    else linkWork(db,task,text);
    if (signed) {
      db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run(key,request);
      db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(message,channel,text,"I’m on it.");
    }
    if (focus) recordTopic(db,{id:message,channel},task,work ?? task,{label:"Bare & Fair",reason:"named"},sessionId);
    const out = decision ? `decision:${task}:${decision.approval_id}` : `result:${task}`;
    notice(db,out,channel,decision?.question ?? progress);
    db.prepare("UPDATE outbox SET state='delivered',receipt=id WHERE id=?").run(out);
    return task;
  }
  function save(task) {
    const name = "slide-01.png", bytes = Buffer.from("saved slide");
    const files = [{ref:"artifacts/"+name,name,mime:"image/png",bytes,
      hash:createHash("sha256").update(bytes).digest("hex")}];
    recordFinal(db,task,{files,caption:"Approved caption.",evidence:[]},"verified");
    queueResults(db,task,channel,files,"file:"+task,cfg,notice);
  }
  function fail(key,work,options={}) {
    const task = add(key,options.text ?? "Blend in the product with the rest of the image.",{
      work,state:"unverified",progress:incompleteCarouselFiles,...options,
    });
    recordFinal(db,task,{files:[],caption:"Caption available.",evidence:[]},"unverified");
    return task;
  }
  const send = async (id,reply) => (await desk.inbox({id,sender,text:finish,reply,files:[]})).reply;
  const request = id => db.prepare(`SELECT r.task,r.state,s.kind FROM result_requests r JOIN result_request_scopes s
    ON r.id=s.request WHERE r.id=?`).get("linq:"+id);
  return {db,add,save,fail,send,request};
}

test("an authenticated final-slides follow-up queues the latest carousel repair in the current work", async t => {
  const f = fixture(t);
  const work = f.add("original",objective);
  f.save(work);
  f.fail("prior-attempt",work);
  const current = f.fail("latest-attempt",work);
  for (const [id,receipt] of [["focused",undefined],["quoted","result:"+work]]) {
    const reply = await f.send(id,receipt);
    assert.match(reply,/check the saved carousel files/i);
    assert.equal(await f.send(id,receipt),reply);
    assert.deepEqual({...f.request(id)},{task:current,state:"pending",kind:"final-slides"});
  }
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM tasks").get().n,3);
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
  assert.deepEqual({...f.db.prepare("SELECT refs,verification FROM personal_final WHERE task=?").get(current)},
    {refs:"[]",verification:"unverified"});
});

test("a current slide revision with no verified set can recover without queuing new generation", async t => {
  const f = fixture(t);
  const work = f.add("original",objective);
  f.save(work);
  const current = f.fail("revised-set",work,{revisionOf:work});
  assert.match(await f.send("resend"),/check the saved carousel files/i);
  assert.equal(f.request("resend").task,current);
  assert.equal(f.db.prepare("SELECT count(*) AS n FROM tasks").get().n,2);
});

test("final-slide recovery preserves pending revisions and exact project boundaries", async t => {
  await t.test("an active visual correction takes precedence",async t => {
    const f = fixture(t);
    const work = f.add("original",objective);
    f.fail("attempt",work);
    f.add("correction","Replace the product on the final slides.",{work,state:"waiting",
      decision:{action:"ask_human",approval_id:"new-photo",question:"Could you send the new product photo?"}});
    assert.match(await f.send("resend"),/once the reference requested above arrives/i);
    assert.equal(f.request("resend"),undefined);
  });
  await t.test("unsigned inbound text cannot queue a recovery",t => {
    const f = fixture(t);
    const work = f.add("original",objective);
    f.save(work);
    f.fail("attempt",work);
    assert.match(receive(f.db,{id:"linq:unregistered",channel,text:finish}),/send the saved final slides/i);
    assert.equal(f.request("unregistered").task,work);
  });
  await t.test("a different focused project cannot use an unverified carousel from another work",async t => {
    const f = fixture(t);
    const work = f.add("original",objective);
    f.fail("attempt",work);
    f.add("other-project","Research unroasted tea.");
    assert.doesNotMatch(await f.send("resend"),/check the saved carousel files/i);
    assert.equal(f.request("resend"),undefined);
  });
  for (const [name,options] of [
    ["different terminal result",{progress:"I couldn’t verify the appointment."}],
    ["missing owner origin",{signed:false}],
    ["missing native completion cursor",{cursor:0}],
    ["a different session",{sessionId:"other-session"}],
  ]) await t.test(name,async t => {
    const f = fixture(t);
    const work = f.add("original",objective);
    f.save(work);
    f.fail("attempt",work,options);
    assert.match(await f.send("resend","result:"+work),/send the saved final slides/i);
    assert.equal(f.request("resend").task,work);
  });
});
