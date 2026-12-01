import assert from "node:assert/strict";
import test from "node:test";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { initActions } from "./actions.mjs";
import { configureContinuity, linkTopicTurn, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance } from "./runtime.mjs";
import { bindTopicSession, delegatedResearchFollowup, recordTopic, topicReceiver } from "./topic-routing.mjs";

const guide = "https://kageha.ca/brewing-guide";
const collection = "https://kageha.ca/collection/matcha";
const store = "https://publictea.example.com/ceremonial-guide";
const followup = "This is good, make it Gen Z let insta expert agents do all kind of research";
const cfg = {personalContinuity:true,personalTopicRouting:true};

async function fixture(t) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,true);
  initActions(db);
  const input = (id,text)=>({id:"linq:"+id,channel:"imessage",text});
  const inbound = topicReceiver(db,cfg,()=>assert.fail("The project is already identified"),receive);
  const task = id=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const finish = (id,session,answer)=>{
    bindTopicSession(db,id,session);
    db.prepare("UPDATE tasks SET state='success',session=?,turn=?,progress=? WHERE id=?").run(session,`turn-${id}`,answer,id);
    notice(db,`result:${id}`,"imessage",answer);
    db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run(`result:${id}`);
  };
  await inbound(input("seed",`/new Plan the Kageha matcha carousel. Use the official brewing guide at ${guide}.`));
  const seed = task("seed");
  finish(seed.id,"matcha",`Here is the carousel preview. A shopping reference is ${collection}.`);
  const side = Number(db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES('unrelated-in-topic',?,'imessage','matcha')")
    .run("Does this draft need another frame?").lastInsertRowid);
  linkTopicTurn(db,side,seed.id,"Does this draft need another frame?");
  finish(side,"matcha","It has enough frames. The Kageha FAQ is at https://kageha.ca/faq.");
  recordTopic(db,input("focused",""),side,seed.id,{label:"Matcha carousel",reason:"named"},"matcha");
  return async (text)=>{
    await inbound(input("research",text));
    const research = task("research");
    assert.equal(research.session,"matcha");
    assert.equal(workRun(db,research.id).id,seed.id);
    let admitted;
    await advance(db,research,async (route,body)=>{
      if (route.includes("/requests/")) throw Object.assign(Error("New turn"),{status:404});
      if (route === "/api/chat/stream") {admitted=body; return {turn_id:"working-research"};}
      if (route.includes("/events?")) return {events:[{kind:"done",payload:{status:"success",message:"Research draft."}}],next_after:1};
      assert.equal(route,"/api/permissions");
      return {};
    },assert.fail,cfg);
    assert.equal(admitted.personal_context.read_only_research,true);
    assert.equal(admitted.personal_context.research_worker_limit,2);
    return admitted.message;
  };
}

test("a Gen Z follow-up gives the saved owner source priority over incidental links from earlier results", async t=>{
  const run = await fixture(t);
  const message = await run(followup);
  assert.match(message,/open the saved official source https:\/\/kageha\.ca\/brewing-guide directly with web_fetch/);
  assert.doesNotMatch(message,/kageha\.ca\/(?:faq|collection)/);
});

test("an explicit public source in the same Gen Z follow-up supersedes the earlier source", async t=>{
  const run = await fixture(t);
  const message = await run(`${followup}. Read the official brewing guide at ${store}.`);
  assert.ok(message.includes(`open the saved official source ${store} directly with web_fetch`));
  assert.doesNotMatch(message,/open the saved official source https:\/\/kageha\.ca/);
});

test("the exact public-source syntax does not change unrelated or unsafe research admissions",()=>{
  assert.deepEqual(delegatedResearchFollowup(followup),{workerLimit:2,draftStyle:"Gen Z"});
  assert.equal(delegatedResearchFollowup(`${followup}. Read the official guide at https://127.0.0.1/guide.`),null);
  assert.equal(delegatedResearchFollowup(`${followup}. Read the official guide at https://user@kageha.ca/private.`),null);
  assert.equal(delegatedResearchFollowup(`${followup}. Read the official guide at https://kageha.ca/draft?token=test.`),null);
  assert.equal(delegatedResearchFollowup(`${followup}. Read the official guide at ${store} and publish it.`),null);
});

test("a social draft follow-up uses the owner’s delivered product source and skips matching browser script approval",async t=>{
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,true);
  initActions(db);
  const ownerPhone = "+16045550112";
  const settings = {...cfg,ownerPhone,hosted:{origin:"https://desk.example.test",instance:"http://127.0.0.1:9",token:"fixture-desk-token".repeat(2)}};
  const seedTable = hostedDesk(db,settings,assert.fail);
  const inbound = topicReceiver(db,settings,()=>assert.fail("The active project is already identified"),receive);
  const input = (id,text)=>({id:"linq:"+id,channel:"imessage",text});
  const task = id=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const receipt = (key,answer)=>{
    const saved = task(key);
    db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run(key,saved.request);
    bindTopicSession(db,saved.id,"matcha-research");
    db.prepare("UPDATE tasks SET state='success',session='matcha-research',turn=?,progress=? WHERE id=?")
      .run("done-"+key,answer,saved.id);
    notice(db,`result:${saved.id}`,"imessage",answer);
    seedTable.messageReceipt({id:`result:${saved.id}`,receipt:"receipt-"+key,state:"delivered"});
    return saved;
  };
  await inbound(input("seed","/new Draft a Kageha matcha carousel."));
  const seed = receipt("seed","Here is the original carousel concept.");
  const source = input("photo","Use the tin photo from Kageha.ca.");
  db.prepare("INSERT INTO inbox(id,channel,text) VALUES(?,?,?)").run(source.id,source.channel,source.text);
  const photo = db.prepare("INSERT INTO tasks(request,text,channel) VALUES(?,?,?)")
    .run(requestId(source.id),source.text,source.channel).lastInsertRowid;
  linkTopicTurn(db,photo,seed.id,source.text);
  const prior = receipt("photo","I verified the product photo.");
  recordTopic(db,input("focus",""),prior.id,seed.id,{label:"Matcha carousel",reason:"named"},"matcha-research");
  await inbound(input("research",followup));
  const current = task("research");
  const calls = [];
  const pending = {approval_id:"public-product-read",action:"browser_script",
    detail:"Run browser script on https://kageha.ca/products/signature-ceremonial-matcha",session_id:"matcha-research",turn_id:"worker-turn"};
  await advance(db,current,async (route,body)=>{
    if (route.includes("/requests/")) throw Object.assign(Error("New turn"),{status:404});
    if (route === "/api/permissions") return {};
    if (route === "/api/chat/stream") {
      assert.equal(body.personal_context.read_only_research,true);
      assert.equal(body.personal_context.research_worker_limit,2);
      assert.match(body.message,/Read https:\/\/kageha\.ca\/ with web_fetch/);
      assert.match(body.message,/finish the slide-by-slide text draft and caption/);
      return {turn_id:"research-turn"};
    }
    if (route.includes("/events?")) return {events:[],next_after:0,live:{pending_approval:pending}};
    calls.push({route,body});
    return {};
  },assert.fail,settings);
  assert.equal(task("research").state,"working");
  assert.deepEqual(calls.map(call=>call.route),["/api/chat/steer","/api/approvals"]);
  assert.deepEqual(calls[1].body,{approval_id:pending.approval_id,approved:false,scope:"once"});
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id GLOB ?").get(`decision:${current.id}:*`).n,0);
});
