import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity, draftMotionPin, finalVideoFollowup, linkTopicTurn, linkWork, recordFinal, workRun } from "./continuity.mjs";
import { queueResults } from "./results.mjs";
import { advance } from "./runtime.mjs";
import { recordTopic, topicReceiver, topicSession } from "./topic-routing.mjs";

const origin = "https://pilot.example";
const channel = "imessage";
const draftId = "11111111-1111-4111-8111-111111111111";
const request = "Make a four-second video from the fourth slide of my Matcha Debugger draft.";

function setup(t,{park=false}={}) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,channel);
  const add = db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,decision)
    VALUES(?,?,'imessage','same-topic',?,?,?)`);
  const source = Number(add.run("original","Make five matcha slides for the saved carousel.","first-turn","success",null).lastInsertRowid);
  const work = linkWork(db,source,"The matcha project");
  recordTopic(db,{id:"source",channel},source,work,{label:"Matcha",reason:"named"},"same-topic");
  const parked = {action:"ask_human",approval_id:"separate-question",question:"Which caption should this draft have?"};
  const newer = Number(add.run("newer","Prepare another creative direction.","newer-turn",park?"waiting":"success",
    park ? JSON.stringify(parked) : null).lastInsertRowid);
  linkTopicTurn(db,newer,work,"Another creative direction");
  db.prepare("INSERT INTO task_routes VALUES(?,'personal')").run(source);

  const draft = {id:draftId,version:"frozen-version",work,state:"draft",review:`${origin}/personal/#instagram=${draftId}`,
    sourceTask:source,sourceText:"Matcha Debugger",caption:"Let's debug your matcha.",count:5};
  const frames = Array.from({length:5},(_,index)=>{
    const bytes = Buffer.from(`exact original slide ${index + 1}`);
    return {name:`slide-${index + 1}.png`,mime:"image/png",bytes,sha256:createHash("sha256").update(bytes).digest("hex")};
  });
  const lookup = ({id}={}) => ({drafts:!id || id===draftId ? [draft] : [],total:!id || id===draftId ? 1 : 0});
  const motion = input => input.id===draftId && input.version===draft.version && input.channel===channel
    ? {draftId,version:draft.version,work,sourceTask:source,session:"same-topic",frames} : null;
  const route = topicReceiver(db,{personalContinuity:channel,personalTopicRouting:channel},
    async()=>assert.fail("The exact saved draft or duration should resolve before the classifier"),receive);
  const send = async (id,text,extra={})=>{
    await route({id:`linq:${id}`,channel,text,connectionOrigin:origin,instagramMotionLookup:lookup,
      instagramMotionSource:motion,instagramLookup:lookup,...extra});
    return db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId(`linq:${id}`));
  };
  const uploads = [], starts = [];
  let sessionCounter = 0;
  const api = async (url,data) => {
    if (url === "/api/sessions") return {session_id:`side-motion-${++sessionCounter}`};
    if (url === "/api/permissions") return {};
    if (url.includes("/requests/")) throw Object.assign(new Error("No receipt"),{status:404});
    if (url.includes("/upload?")) {
      const file = data.get("file");
      uploads.push(Buffer.from(await file.arrayBuffer()));
      return {path:`inputs/${file.name}`};
    }
    if (url === "/api/chat/stream") {
      starts.push(data);
      return {turn_id:`motion-turn-${starts.length}`};
    }
    assert.match(url,/\/events\?turn_id=motion-turn-/);
    return {events:[],live:{}};
  };
  const task = id=>db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
  return {db,work,newer,parked,source,frames,uploads,starts,send,task,api};
}

test("a duration or slide follow-up reuses the exact frozen draft and its native session",async t=>{
  const {db,work,source,frames,uploads,starts,send,api} = setup(t);
  const first = await send("initial",request);
  assert.equal(workRun(db,first.id).id,work);
  assert.equal(draftMotionPin(db,first.id).source,source);
  await advance(db,first,api);
  db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(first.id);

  const duration = await send("length","Make it 5 seconds.");
  assert.equal(draftMotionPin(db,duration.id).source,source);
  assert.match(draftMotionPin(db,duration.id).brief,/fourth slide[^\n]*\nMake it 5 seconds/);
  await advance(db,duration,api);
  db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(duration.id);

  const crop = await send("crop","Use a wider camera push-in.");
  await advance(db,crop,api);
  db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(crop.id);
  const exported = {name:"wider.mp4",ref:"artifacts/wider.mp4",mime:"video/mp4",hash:"wider-video",bytes:Buffer.from("verified rendition")};
  queueResults(db,crop.id,channel,[exported],"files:"+crop.id,{},notice);
  recordFinal(db,crop.id,{files:[exported],caption:null,evidence:[]},"verified");
  assert.equal(finalVideoFollowup(db,channel,{chosenWork:work}).task.id,crop.id);
  const fifth = await send("change-slide","Actually, switch to slide 5.");
  await advance(db,fifth,api);
  assert.deepEqual(uploads,[frames[3].bytes,frames[3].bytes,frames[3].bytes,frames[4].bytes]);
  assert.deepEqual(starts.map(run=>run.session_id),Array(4).fill("same-topic"));
  assert.match(starts[1].message,/Make it 5 seconds/);
  assert.equal(workRun(db,fifth.id).run_revision,workRun(db,first.id).run_revision);
});

test("a named render and its revision proceed around an unrelated parked native turn",async t=>{
  const {db,work,newer,parked,frames,uploads,starts,send,task,api} = setup(t,{park:true});
  const first = await send("around-wait",request);
  assert.equal(first.session,null);
  assert.equal(draftMotionPin(db,first.id).isolated,1);
  await advance(db,first,api);
  notice(db,"result:"+first.id,channel,"The selected slide is rendering.");
  db.prepare("UPDATE outbox SET state='delivered',receipt='render-receipt' WHERE id=?").run("result:"+first.id);
  const revised = await send("while-working","Make it 5 seconds.",{quotedReceipt:"render-receipt"});
  await advance(db,revised,api);
  assert.equal(task(first.id).state,"cancelled");
  assert.equal(task(newer).state,"waiting");
  assert.deepEqual(JSON.parse(task(newer).decision),parked);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE task=?").get(newer).n,0);
  assert.equal(topicSession(db,work),"same-topic");
  assert.deepEqual(starts.map(run=>run.session_id),["side-motion-1","side-motion-2"]);
  assert.deepEqual(uploads,[frames[3].bytes,frames[3].bytes]);
});
