import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, linkWork, recordFinal, videoContext } from "./continuity.mjs";
import { holdVideoReference, recordVideoGenerationLimit } from "./media-recovery.mjs";
import { queueResults } from "./results.mjs";
import { bindTopicSession, recordTopic, topicReceiver } from "./topic-routing.mjs";

const channel = "imessage";
const session = "matcha-session";
const objective = "Create a carousel for the matcha campaign.";
const oldMotion = "Animate the first saved final slide into one moving four-second MP4 video, using local FFmpeg.";
const stillPlan = "When I say Go, create three slides for the Matcha Paper Doll carousel. For now, confirm the plan and wait.";

function setup(t) {
  const db = journal(":memory:");
  configureContinuity(db,channel);
  t.after(()=>db.close());
  const inbound = topicReceiver(db,{personalContinuity:channel,personalTopicRouting:channel},
    ()=>assert.fail("The owner is continuing an established project."),receive);
  const get = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const send = (id,text,quotedReceipt) => inbound({id:"linq:"+id,channel,text,quotedReceipt});
  const add = (id,text,work,nativeSession = session) => {
    const task = Number(db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
      .run(requestId("linq:"+id),text,channel,nativeSession).lastInsertRowid);
    if (work) linkTopicTurn(db,task,work,text);
    else linkWork(db,task,text);
    return get(id);
  };
  const delivered = (task,text,receipt) => {
    notice(db,"result:"+task.id,channel,text);
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(receipt ?? "receipt-"+task.id,"result:"+task.id);
  };
  const finish = (task,text,files = []) => {
    db.prepare("UPDATE tasks SET state='success',turn=?,progress=? WHERE id=?").run("turn-"+task.id,text,task.id);
    recordFinal(db,task.id,{files,caption:null,evidence:[]},"verified");
    queueResults(db,task.id,channel,files,"file:"+task.id,{},notice);
    delivered(task,text);
  };
  const original = add("original",objective);
  recordTopic(db,{id:"linq:original",channel},original.id,original.id,{label:"Matcha campaign",reason:"new"},session);
  bindTopicSession(db,original.id,session);
  finish(original,"The matcha brief is on file.");
  return {db,work:original.id,get,send,add,delivered,finish};
}

function file(name,content,mime = "image/png") {
  const bytes = Buffer.from(content);
  return {name,ref:"artifacts/"+name,mime,bytes,hash:createHash("sha256").update(bytes).digest("hex")};
}

test("Go ahead stops inheriting a video after a verified still carousel and a newer creative offer", async t => {
  const {db,work,add,finish,send,get} = setup(t);
  add("older-motion",oldMotion,work);
  const photo = file("tin.jpg","verified packaging","image/jpeg");
  photo.name = `official-product-${photo.hash}.jpg`;
  photo.ref = "artifacts/"+photo.name;
  finish(add("tin","Get the official product packaging reference.",work),"Here is the packaging reference.",[photo]);
  const before = add("before-stills","Go ahead",work);
  assert.match(videoContext(db,before,objective).request,/four-second MP4/);

  const stills = Array.from({length:5},(_,index)=>file(`scene-${index+1}.png`,`scene ${index+1}`));
  finish(add("new-carousel","Let the imagineers create the post.",work),"Here are the five slides.",stills);
  finish(add("new-concept","This is good. Can we work on another concept? Ask the team.",work),
    "The Matcha Paper Doll carousel is the next concept. Want me to sketch the slides?");
  assert.match(await send("go","Go ahead"),/I’m on it/);
  const resumed = get("go");
  assert.equal(resumed.session,session);
  assert.equal(videoContext(db,resumed,objective).request,"");

  const explicit = "Animate the first saved final slide into one moving 6-second MP4.";
  add("new-motion",explicit,work);
  assert.equal(videoContext(db,add("go-motion","Go",work),objective).request,explicit);
});

test("an unquoted Go does not bring a cancelled video instruction back into scope", t => {
  const {db,work,add} = setup(t);
  const video = add("cancelled-motion",oldMotion,work);
  db.prepare("UPDATE tasks SET state='cancelled' WHERE id=?").run(video.id);
  assert.equal(videoContext(db,add("go-after-cancel","Go",work),objective).request,"");
});

test("an active project’s confirmed Go plan wins over a later reply from a sibling project", async t => {
  const {db,work,add,finish,send,get} = setup(t);
  const plan = add("still-plan",stillPlan,work);
  finish(plan,"I’ll create the three Matcha Paper Doll slides after you say Go.");
  const sibling = add("sibling","Prepare the separate packaging launch.",null,"sibling-session");
  finish(sibling,"The launch checklist is ready. Want me to open the launch checklist?");

  await send("execute","Go ahead");
  const execution = get("execute");
  assert.equal(execution.session,session);
  assert.equal(db.prepare("SELECT plan FROM personal_visual_plan_runs WHERE task=?").get(execution.id)?.plan,plan.id);
});

test("the newer confirmed carousel plan supersedes an unquoted Go for an earlier held video", async t => {
  const {db,work,add,delivered,finish,send,get} = setup(t);
  const video = add("held-motion",oldMotion,work);
  const turn = "video-turn";
  db.prepare("UPDATE tasks SET state='unverified',turn=? WHERE id=?").run(turn,video.id);
  const evidence = {turn_id:turn,kind:"tool_card",tool_card:{name:"generate_video",status:"done",
    result_preview:JSON.stringify({ok:false,status:429,arguments_sha256:"a".repeat(64),reference_sha256:["b".repeat(64)]})}};
  assert.equal(recordVideoGenerationLimit(db,video.id,turn,[evidence]),429);
  const hold = holdVideoReference(db,video,oldMotion,"Stopped","https://desk.example",undefined,429);
  delivered(video,hold,"hold-receipt");
  assert.match(await send("before-plan","Go"),/video request is still open/);

  const plan = add("newer-plan",stillPlan,work);
  finish(plan,"I’ll create the three Matcha Paper Doll slides after you say Go.");
  assert.match(await send("exact-quote","Go", "hold-receipt"),/video request is still open/);
  await send("after-plan","Go");
  const execution = get("after-plan");
  assert.equal(execution?.session,session);
  assert.equal(db.prepare("SELECT plan FROM personal_visual_plan_runs WHERE task=?").get(execution.id)?.plan,plan.id);
});
