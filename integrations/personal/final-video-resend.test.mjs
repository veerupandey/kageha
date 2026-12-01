import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, recordFinal, savedFinalVideo, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { queueResults } from "./results.mjs";
import { conversationFollowupIntent, topicReceiver } from "./topic-routing.mjs";

const sender = "+16045550109";
const cfg = {ownerPhone:sender,personalContinuity:"imessage",personalTopicRouting:"imessage",
  hosted:{origin:"https://phone.example.test",token:"fixture-owner-token".repeat(4),instance:"http://127.0.0.1:9"}};

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(),"final-video-resend-"));
  const database = join(root,"journal.sqlite");
  let db, desk;
  const restart = () => {
    db?.close();
    db = journal(database);
    initActions(db);
    configureContinuity(db,"imessage");
    const api = async () => assert.fail("A saved video route should not call the native model");
    desk = hostedDesk(db,cfg,api,null,topicReceiver(db,cfg,api,receive));
  };
  restart();
  t.after(() => { db.close(); rmSync(root,{recursive:true,force:true}); });
  const get = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const send = async (id,text,reply) => (await desk.inbox({id,sender,text,reply,files:[]})).reply;
  const freeze = (id, assets) => {
    const task = get(id);
    assert(task);
    const session = workRun(db,task.id)?.id ?? task.id;
    db.prepare("UPDATE tasks SET state='success',session=?,turn=? WHERE id=?").run("fixture-session-"+session,"fixture-turn-"+task.id,task.id);
    const files = assets.map(([name,mime])=>{
      const bytes = Buffer.from(`frozen-${id}-${name}`);
      return {name,mime,bytes,hash:createHash("sha256").update(bytes).digest("hex"),ref:"artifacts/"+name};
    });
    recordFinal(db,task.id,{files,caption:null,evidence:[]},"verified");
    queueResults(db,task.id,"imessage",files,"file:"+task.id,cfg,notice);
    db.prepare("UPDATE outbox SET state='delivered',receipt=id WHERE id GLOB ?").run("file:"+task.id+":*");
    return {task:get(id),files};
  };
  const scope = id => db.prepare(`SELECT r.task,s.kind,s.file FROM result_requests r
    JOIN result_request_scopes s ON s.request=r.id WHERE r.id=?`).get("linq:"+id);
  return {get db() { return db; },get desk() { return desk; },restart,get,send,freeze,scope};
}

test("final video chooses the exact project after an interruption and persists the choice across restart", async t=>{
  const f=fixture(t);
  await f.send("cedar","/new Create a video called Cedar Lantern.");
  const cedar=f.freeze("cedar",[["cedar.mp4","video/mp4"],["cedar-preview.png","image/png"]]);
  await f.send("spruce","/new Create a video called Spruce Sunrise.");
  const spruce=f.freeze("spruce",[["spruce.mp4","video/mp4"]]);
  await f.send("slides","/new Create two slides called Juniper Field Notes.");
  f.freeze("slides",[["slides.png","image/png"],["source-reference.mp4","video/mp4"]]);
  await f.send("unrelated","/new Explain why fresh snow can seem quiet.");
  const count=()=>f.db.prepare("SELECT count(*) AS n FROM tasks").get().n;
  const before=count();
  const prompt=await f.send("ambiguous","Give me the final video");
  assert.match(prompt,/Which video should I send\?/);
  assert.match(prompt,/Spruce Sunrise/);
  assert.match(prompt,/Cedar Lantern/);
  assert.doesNotMatch(prompt,/Juniper Field Notes/);
  assert.equal(f.scope("ambiguous"),undefined);

  f.desk.messageReceipt({id:"ack:linq:ambiguous",receipt:"fixture-video-choice",state:"sent"});
  f.restart();
  const answer=await f.send("picked","Second one","fixture-video-choice");
  assert.match(answer,/saved final video/i);
  assert.equal(await f.send("picked","Second one","fixture-video-choice"),answer);
  assert.deepEqual({...f.scope("picked")},{task:cedar.task.id,kind:"final-video",file:`${cedar.task.id}:artifacts/cedar.mp4`});
  assert.equal(count(),before);
  assert.match(await f.send("named","Send the finished clip from Spruce Sunrise."),/saved final video/i);
  assert.equal(f.scope("named")?.task,spruce.task.id);
  assert.equal(count(),before);
  assert.match(await f.send("not-a-video","Back to Juniper Field Notes. Send the finished clip."),/don’t have a verified final video/i);
  assert.equal(f.scope("not-a-video"),undefined);
});

test("final-video wording recognizes a resend while preserving new production and slide commands",()=>{
  assert.equal(conversationFollowupIntent("Can you send that final video here again, please?")?.execution,"final-video");
  assert.deepEqual(conversationFollowupIntent("Back to Willow Crossing. Resend the completed movie."),{
    action:"Resend the completed movie.",execution:"final-video",topic:"Willow Crossing",
  });
  assert.equal(conversationFollowupIntent("Send the final slides for Willow Crossing.")?.execution,"final-slides");
  assert.equal(conversationFollowupIntent("Create the final video for Willow Crossing."),null);
  assert.equal(conversationFollowupIntent("Send two finished clips."),null);
});

test("several finished clips from one project keep the request unscoped until the owner quotes a clip",async t=>{
  const f=fixture(t);
  await f.send("crossroads","/new Create two videos called Crossroads Edition.");
  const project=f.freeze("crossroads",[["sun.mp4","video/mp4"],["moon.mp4","video/mp4"],["cover.png","image/png"]]);
  const prompt=await f.send("ask","Can you send that final video again, please?");
  assert.match(prompt,/several finished clips/i);
  assert.equal(f.scope("ask"),undefined);
  assert.equal(f.get("ask"),undefined);
  assert.match(await f.send("look","Give me the final video",`file:${project.task.id}:artifacts/cover.png`),/several finished clips/i);
  assert.equal(f.scope("look"),undefined);
  assert.match(await f.send("after-quote","Send the finished clip",`file:${project.task.id}:artifacts/moon.mp4`),/saved final video/i);
  assert.deepEqual({...f.scope("after-quote")},{task:project.task.id,kind:"final-video",file:`${project.task.id}:artifacts/moon.mp4`});
});

test("a newer video revision retires an offered resend and a quote cannot reopen the older file", async t=>{
  const f=fixture(t);
  await f.send("first","/new Create a video called Willow Crossing.");
  const first=f.freeze("first",[["version-one.mp4","video/mp4"]]);
  const firstResult=`file:${first.task.id}:artifacts/version-one.mp4`;
  assert.match(await f.send("queued-resend","Send the finished clip",firstResult),/saved final video/i);
  const resend="resend:linq:queued-resend:artifacts/version-one.mp4";
  queueResults(f.db,first.task.id,"imessage",first.files,"resend:linq:queued-resend",cfg,notice);
  assert.ok((await f.desk.outbox()).messages.some(message=>message.id===resend));
  assert.deepEqual(f.desk.allowDelivery(resend),{allowed:true});

  await f.send("revise","Trim the clip to two seconds.",firstResult);
  const replacement=f.get("revise");
  assert.equal(workRun(f.db,replacement.id).id,first.task.id);
  assert.equal(workRun(f.db,replacement.id).revision,2);
  assert.deepEqual(f.desk.allowDelivery(resend),{allowed:false});
  assert.equal(f.db.prepare("SELECT state FROM outbox WHERE id=?").get(resend).state,"cancelled");
  assert.equal(f.db.prepare("SELECT state FROM outbox WHERE id=?").get(firstResult).state,"delivered");
  assert.match(await f.send("pending","Give me the final video",firstResult),/already working on that video/i);
  assert.equal(f.scope("pending"),undefined);

  const second=f.freeze("revise",[["version-two.mp4","video/mp4"]]);
  assert.match(await f.send("current","Give me the final video",firstResult),/saved final video/i);
  assert.deepEqual({...f.scope("current")},{task:replacement.id,kind:"final-video",file:`${replacement.id}:artifacts/version-two.mp4`});
  const stale=f.get("first");
  assert.equal(savedFinalVideo(f.db,"imessage",stale)?.task.id,replacement.id);

  const latestResend="resend:linq:current:artifacts/version-two.mp4";
  queueResults(f.db,replacement.id,"imessage",second.files,"resend:linq:current",cfg,notice);
  assert.ok((await f.desk.outbox()).messages.some(message=>message.id===latestResend));
  const next=Number(f.db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,'imessage',?)")
    .run("direct-new-take","Create an updated video using the same scene.",replacement.session).lastInsertRowid);
  linkTopicTurn(f.db,next,first.task.id,"Create an updated video using the same scene.");
  assert.equal(savedFinalVideo(f.db,"imessage",stale)?.task.id,next);
  assert.deepEqual(savedFinalVideo(f.db,"imessage",stale)?.files,[]);
  assert.deepEqual(f.desk.allowDelivery(latestResend),{allowed:false});
});
