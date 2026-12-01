import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync, mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { journal, receive, notice, requestId } from "./assistant.mjs";
import { initActions } from "./actions.mjs";
import { configureContinuity, latestDeliverables, linkWork, pendingReferenceNarrowing, workContext, workRun } from "./continuity.mjs";
import { advance, worker } from "./runtime.mjs";
import { hostedDesk } from "./hosted.mjs";
import { holdVideoReference, recordVideoGenerationLimit } from "./media-recovery.mjs";
import { bindTopicSession, delegatedResearchFollowup, projectFocus, recordTopic, topicReceiver } from "./topic-routing.mjs";

const round = JSON.parse(readFileSync(new URL("./fixtures/topics/three-topics.json",import.meta.url)));
function open(path = ":memory:") {
  const db=journal(path);
  configureContinuity(db,true);
  initActions(db);
  return db;
}
const cfg={personalContinuity:true,personalTopicRouting:true};
const message=(id,text,channel="imessage")=>({id:"linq:"+id,text,channel});
const task=(db,id)=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));

test("a casual exchange has its own conversation and leaves a working project's focus and question intact", async t => {
  const path = mkdtempSync(join(tmpdir(),"personal-side-conversation-"));
  t.after(() => rmSync(path,{recursive:true,force:true}));
  let db = open(join(path,"journal.sqlite"));
  t.after(() => db.close());
  let casual;
  const decide = async (route,{input}) => {
    assert.equal(route,"/api/decide");
    assert.equal(input.active,project.id);
    if (input.message === "Tell me a fun weekend story.") return {ok:true,value:{route:"side",work:null,label:"Weekend story"}};
    assert.equal(input.topics.find(topic=>topic.work===casual.id)?.is_side,true);
    return {ok:true,value:{route:"continue",work:casual.id,label:"How’s life?"}};
  };
  let inbound = topicReceiver(db,cfg,decide,receive);
  await inbound(message("working","/new Create three slides for a holiday matcha carousel."));
  const project = task(db,"working");
  bindTopicSession(db,project.id,"holiday-matcha");
  const missing = {action:"ask_human",approval_id:"tin-photo",question:"Which matcha tin photo should I use?"};
  db.prepare("UPDATE tasks SET state='waiting',session='holiday-matcha',turn='matcha-turn',decision=? WHERE id=?")
    .run(JSON.stringify(missing),project.id);
  notice(db,`decision:${project.id}:tin-photo`,"imessage",missing.question);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run(`decision:${project.id}:tin-photo`);

  await inbound(message("casual","How’s life?"));
  casual = task(db,"casual");
  assert.notEqual(workRun(db,casual.id).id,project.id);
  assert.equal(workRun(db,casual.id).lane,"foreground");
  assert.equal(projectFocus(db,"imessage"),project.id);
  bindTopicSession(db,casual.id,"casual-session");
  db.prepare("UPDATE tasks SET session='casual-session',turn='casual-turn',state='success' WHERE id=?").run(casual.id);
  notice(db,`result:${casual.id}`,"imessage","Life is full of small curiosities. Want me to tell you one?");
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run(`result:${casual.id}`);
  await inbound(message("extend","Which curiosity surprised you most?"));
  const continued = task(db,"extend");
  assert.equal(continued.session,"casual-session");
  assert.equal(workRun(db,continued.id).id,casual.id);
  await inbound(message("additional-side","Tell me a fun weekend story."));
  assert.equal(workRun(db,task(db,"additional-side").id).lane,"foreground");

  db.close();
  db = open(join(path,"journal.sqlite"));
  inbound = topicReceiver(db,cfg,()=>assert.fail("Go uses the saved scope"),receive);
  assert.equal(projectFocus(db,"imessage"),project.id);
  assert.match(await inbound(message("go","Go")),/same task.*information requested above/);
  assert.match(await inbound(message("go-ahead","Go ahead")),/same task.*information requested above/);
  assert.equal(task(db,"go"),undefined);
  assert.equal(task(db,"go-ahead"),undefined);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
  assert.equal(task(db,"working").decision,JSON.stringify(missing));
});

test("Go executes the agreed slides once and final-slide nudges preserve its one missing-reference question", async t => {
  const db = open();
  t.after(() => db.close());
  const inbound = topicReceiver(db,cfg,() => assert.fail("Execution follow-ups should not call the topic classifier"),receive);
  const plan = "Implementation plan: create three Kageha slides with the same woman, cream bowl, and bamboo whisk.";
  await inbound(message("plan","/new Plan the three holiday matcha slides."));
  const original = task(db,"plan");
  bindTopicSession(db,original.id,"matcha-session");
  db.prepare("UPDATE tasks SET session='matcha-session',state='success',progress=? WHERE id=?").run(plan,original.id);
  notice(db,"result:"+original.id,"imessage",plan);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+original.id);

  const insert = db.prepare("INSERT INTO tasks(request,text,channel,session,state,decision) VALUES(?,?,'imessage',?,?,?)");
  const detached = Number(insert.run("detached","Go","detached-session","success",null).lastInsertRowid);
  linkWork(db,detached,"Go");
  notice(db,"result:"+detached,"imessage","What would you like me to get started on?");
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+detached);
  await inbound(message("start","Go"));
  const execution = task(db,"start");
  assert.equal(execution.session,"matcha-session");
  assert.match(execution.text,/carry out the plan.*work already saved/);
  assert.match(workContext(db,execution.id).next_step,/cream bowl, and bamboo whisk/);
  assert.match(await inbound(message("running","Give me the final slides")),/already working/);
  assert.equal(task(db,"running"),undefined);

  const pending = {action:"ask_human",approval_id:"tin-photo",question:"Could you send the original Signature Ceremonial tin photo?"};
  const storedDecision=JSON.stringify(pending);
  db.prepare("UPDATE tasks SET state='waiting',turn='preview-turn',decision=? WHERE id=?").run(storedDecision,execution.id);
  const question="decision:"+execution.id+":tin-photo";
  notice(db,question,"imessage",pending.question);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run(question);
  const duplicate = Number(insert.run("duplicate","Give me final slides please","wrong-session","waiting",
    JSON.stringify({action:"attach_past_file",approval_id:"old-slide"})).lastInsertRowid);
  linkWork(db,duplicate,"Give me final slides please");
  recordTopic(db,message("duplicate",""),duplicate,duplicate,{label:"Final slides",reason:"new"},"wrong-session");
  notice(db,"decision:"+duplicate+":old-slide","imessage","May I bring in the old slide?");
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("decision:"+duplicate+":old-slide");

  assert.match(await inbound(message("go-again","Go")),/same task.*progress is saved/);
  assert.match(await inbound(message("final","Give me the final slides")),/finish and send the slides here/);
  assert.equal(task(db,"go-again"),undefined);
  assert.equal(task(db,"final"),undefined);
  assert.equal(task(db,"start").turn,"preview-turn");
  assert.equal(task(db,"start").decision,storedDecision);
  assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id GLOB ?").get("decision:"+execution.id+":*").n,1);
  assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,0);
  assert.equal(db.prepare("SELECT work FROM personal_topic_focus WHERE channel='imessage'").get().work,original.id);

  assert.match(await inbound(message("already-have","H you already have")),/look for the reference in the same task/);
  const recall = db.prepare("SELECT task,kind,text,decision FROM commands WHERE id='linq:already-have'").get();
  assert.equal(recall.task,execution.id);
  assert.equal(recall.kind,"answer");
  assert.equal(recall.decision,storedDecision);
  assert.match(recall.text,/current|this conversation/);
  assert.match(recall.text,/approval once for the exact set/);
  assert.equal(task(db,"already-have"),undefined);
  assert.match(await inbound(message("already-sent","I already sent you the tin photo.")),/got your answer/);
  assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,1);

  db.prepare("UPDATE outbox SET receipt='older-approval' WHERE id=?").run("decision:"+duplicate+":old-slide");
  const quotedApproval = {...message("recall-approval","You already have it."),quotedReceipt:"older-approval"};
  assert.match(await inbound(quotedApproval),/Which reference should I look for/);
  assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,1);
});

test("one media approval survives Go and the next unquoted question stays with its approved files", async t => {
  const db=open();
  t.after(()=>db.close());
  const inbound=topicReceiver(db,cfg,()=>assert.fail("The approved reference set identifies the active topic"),receive);
  await inbound(message("motion-brief","/new Use the matcha bowl clip for motion and the signature tin photo for packaging."));
  const taskId=task(db,"motion-brief").id;
  bindTopicSession(db,taskId,"motion-session");
  const decision=JSON.stringify({action:"attach_past_files",approval_id:"motion-and-tin"});
  db.prepare("UPDATE tasks SET state='waiting',session='motion-session',turn='motion-turn',decision=? WHERE id=?").run(decision,taskId);
  const approval="decision:"+taskId+":motion-and-tin";
  notice(db,approval,"imessage","May I bring these two files into this chat?");
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run(approval);
  assert.match(await inbound(message("motion-go","Go")),/same task.*approval above is still pending/);
  assert.match(await inbound(message("motion-already","You already have it.")),/same task.*approval above is still pending/);
  assert.equal(task(db,"motion-go"),undefined);
  assert.equal(task(db,"motion-already"),undefined);
  assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id GLOB ?").get("decision:"+taskId+":*").n,1);
  assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,0);
  db.prepare("INSERT INTO commands(id,task,kind,text,decision,state) VALUES('approved-media',?,'approval','approve motion-and-tin',?,'done')").run(taskId,decision);
  db.prepare("UPDATE tasks SET state='success',decision=NULL WHERE id=?").run(taskId);
  await inbound(message("observe-media","Which direction does the mark travel, and what does the label say?"));
  const followup=task(db,"observe-media");
  assert.equal(followup.session,"motion-session");
  assert.equal(db.prepare("SELECT work,reason FROM personal_topic_routes WHERE task=?").get(followup.id).work,taskId);
  assert.equal(db.prepare("SELECT reason FROM personal_topic_routes WHERE task=?").get(followup.id).reason,"approved-media");
});

test("a clear unquoted subset replaces its focused batch before an old approval reply can run", async t => {
  const db=open();
  t.after(()=>db.close());
  const classifications=[];
  let original;
  const inbound=topicReceiver(db,cfg,async (_route,{input})=>{
    classifications.push(input.message);
    return {ok:true,value:input.message.includes("rooftop")
      ? {route:"new",work:null,label:"Rooftop photo"}
      : {route:"continue",work:original.id,label:"Matcha references"}};
  },receive);
  await inbound(message("batch","/new Bring in my matcha bowl video and Signature tin photo."));
  original=task(db,"batch");
  const proposed={action:"attach_past_files",approval_id:"old-media-batch",
    detail:"Copy these files from earlier chats into this chat\n- IMG_2334.mov\n- signature-tin.png"};
  db.prepare("UPDATE tasks SET state='waiting',session='original-session',turn='original-turn',decision=? WHERE id=?")
    .run(JSON.stringify(proposed),original.id);
  bindTopicSession(db,original.id,"original-session");
  const key="decision:"+original.id+":"+proposed.approval_id;
  notice(db,key,"imessage","May I bring both references into this chat?");
  db.prepare("UPDATE outbox SET state='delivered',receipt='old-prompt' WHERE id=?").run(key);

  for (const alternate of ["No, just the tin photo.", "Don’t copy the bowl video.", "Skip the video."])
    assert.equal(pendingReferenceNarrowing(db,"imessage",alternate)?.id,original.id);
  for (const unrelated of ["Skip the rooftop video.", "Don’t copy the video and the photo."])
    assert.equal(pendingReferenceNarrowing(db,"imessage",unrelated),null);
  const correction="Actually, bring in only the Signature tin photo. Do not copy the bowl video.";
  const change=inbound(message("narrow",correction));
  const stale=inbound({...message("stale-yes","Yes"),quotedReceipt:"old-prompt"});
  assert.match(await change,/shorter file list/);
  assert.match(await stale,/expired/);
  assert.deepEqual(classifications,[]);
  assert.equal(task(db,"batch").state,"cancelled");
  assert.equal(task(db,"batch").decision,null);
  assert.equal(task(db,"stale-yes"),undefined);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE kind='approval'").get().n,0);
  assert.equal(db.prepare("SELECT task FROM monitor_cancellations").get().task,original.id);
  const revised=task(db,"narrow");
  assert.equal(revised.text,correction);
  assert.equal(revised.session,"original-session");
  assert.equal(workRun(db,revised.id).id,original.id);
  assert.equal(workRun(db,revised.id).run_revision,2);

  const next={...proposed,approval_id:"new-media-batch"};
  db.prepare("UPDATE tasks SET state='waiting',turn='revised-turn',decision=? WHERE id=?")
    .run(JSON.stringify(next),revised.id);
  const nextKey="decision:"+revised.id+":"+next.approval_id;
  notice(db,nextKey,"imessage","May I bring these references into this chat?");
  db.prepare("UPDATE outbox SET state='delivered',receipt='new-prompt' WHERE id=?").run(nextKey);
  const completeSet="Bring in only IMG_2334.mov and signature-tin.png.";
  await inbound(message("complete-set",completeSet));
  assert.equal(task(db,"narrow").state,"waiting");
  const rooftop="Bring in only the rooftop photo.";
  await inbound(message("rooftop",rooftop));
  assert.deepEqual(classifications,[completeSet,rooftop]);
  assert.equal(task(db,"narrow").state,"waiting");
  assert.notEqual(workRun(db,task(db,"rooftop").id).id,original.id);
});

test("withdrawing cloud permission retires a paid video approval before a queued reply can accept it", async t => {
  const db=open();
  t.after(()=>db.close());
  const classifications=[];
  const inbound=topicReceiver(db,cfg,async (_route,{input})=>{
    classifications.push(input.message);
    return {ok:true,value:{route:"new",work:null,label:"Rooftop video"}};
  },receive);
  const brief="Make one four-second matcha video showing her whisking the matcha.";
  await inbound(message("scene-brief","/new "+brief));
  const original=task(db,"scene-brief");
  const proposed={action:"generate_video",approval_id:"paid-video",detail:"Generate with Google Gemini"};
  db.prepare("UPDATE tasks SET state='waiting',session='scene-session',turn='scene-turn',decision=? WHERE id=?")
    .run(JSON.stringify(proposed),original.id);
  bindTopicSession(db,original.id,"scene-session");
  const key="decision:"+original.id+":"+proposed.approval_id;
  notice(db,key,"imessage","Allow paid generation?");
  db.prepare("UPDATE outbox SET state='delivered',receipt='paid-prompt' WHERE id=?").run(key);

  const changed=inbound(message("scene-privacy","Don’t send my images to Google."));
  const stale=inbound({...message("paid-stale","Yes"),quotedReceipt:"paid-prompt"});
  assert.match(await changed,/close the earlier video approval/);
  assert.match(await stale,/expired/);
  assert.deepEqual(classifications,[]);
  assert.equal(task(db,"scene-brief").state,"cancelled");
  const revised=task(db,"scene-privacy");
  assert.equal(revised.session,"scene-session");
  assert.equal(workRun(db,revised.id).id,original.id);
  assert.equal(workRun(db,revised.id).run_revision,2);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE kind='approval'").get().n,0);
});

test("Go keeps a verified provider limit on the existing video upload request", async t => {
  const db=open();
  t.after(()=>db.close());
  const inbound=topicReceiver(db,cfg,async()=>assert.fail("The held video already has a topic"),receive);
  const text="Animate the saved preview into one 4-second MP4 showing her whisking the matcha.";
  await inbound(message("quota-video","/new "+text));
  const original=task(db,"quota-video");
  db.prepare("UPDATE tasks SET state='unverified',session='matcha-session',turn='video-turn' WHERE id=?").run(original.id);
  bindTopicSession(db,original.id,"matcha-session");
  const evidence={turn_id:"video-turn",kind:"tool_card",tool_card:{name:"generate_video",status:"done",
    result_preview:JSON.stringify({ok:false,status:429,arguments_sha256:"a".repeat(64),reference_sha256:["b".repeat(64)]})}};
  assert.equal(recordVideoGenerationLimit(db,original.id,"other-turn",[evidence]),undefined);
  assert.equal(recordVideoGenerationLimit(db,original.id,"video-turn",[evidence]),429);
  assert.equal(recordVideoGenerationLimit(db,original.id,"video-turn",[]),429);
  const held=holdVideoReference(db,{...original,session:"matcha-session"},text,"Stopped","https://desk.example",undefined,429);
  assert.match(held,/Gemini reported a quota or rate limit[\s\S]+#reference=/);
  const id="result:"+original.id;
  notice(db,id,"imessage",held);
  db.prepare("UPDATE outbox SET state='delivered',receipt='video-hold-receipt' WHERE id=?").run(id);

  assert.match(await inbound(message("quota-go","Go")),/video request is still open/);
  assert.match(await inbound({...message("quota-quoted-go","Go"),quotedReceipt:"video-hold-receipt"}),/video request is still open/);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,1);
  assert.equal(db.prepare("SELECT count(*) AS n FROM personal_media_recovery").get().n,1);
});

test("a delivered media status preserves one approval across restart and does not authorize an intervening chat", async t => {
  const localDesk=createServer((_request,response)=>{
    response.writeHead(200,{"content-type":"application/json"});
    response.end('{"errands":[]}');
  });
  await new Promise(resolve=>localDesk.listen(0,"127.0.0.1",resolve));
  t.after(()=>new Promise(resolve=>localDesk.close(resolve)));
  for (const mode of ["plain", "quoted", "intervening", "natural-direct", "natural-status", "natural-quoted",
    "natural-intervening", "natural-predelivery", "natural-missing-receipt", "natural-obsolete",
    "natural-browser", "natural-send", "compound"]) {
    await t.test(mode, async () => {
      const directory = mkdtempSync(join(tmpdir(),"kageha-reference-approval-"));
      const database = join(directory,"owner.sqlite");
      let db=open(database);
      const ownerPhone="+16045550100";
      const settings={ownerPhone,hosted:{instance:"http://127.0.0.1:"+localDesk.address().port,origin:"https://desk.example.test",token:"fixture-host-key".repeat(3)}};
      const arrival = (id,text,reply,sentAt=Date.now()) => ({id,text,sender:ownerPhone,reply,sentAt:new Date(sentAt).toISOString()});
      const service = () => hostedDesk(db,settings,()=>assert.fail("Approving a saved media set uses the local journal."),null,
        topicReceiver(db,cfg,()=>assert.fail("The media reply has a known task."),receive));
      try {
        let desk=service();
        await desk.inbox(arrival("set","/new Use my bowl clip and tin photo."));
        const {id}=task(db,"set");
        const approval = "motion-tin-files";
        const otherAction = { "natural-browser":"browser_script", "natural-send":"gmail_send" }[mode];
        const decision = JSON.stringify({action:otherAction || "attach_past_files",approval_id:approval,
          detail:"Copy these files from earlier chats into this chat\n- bowl.mp4 (version 123456789abc)\n- tin.png (version abcdef123456)"});
        const key = "decision:"+id+":"+approval;
        bindTopicSession(db,id,"motion-session");
        db.prepare("UPDATE tasks SET session='motion-session',turn='motion-turn',state='waiting',decision=? WHERE id=?").run(decision,id);
        notice(db,key,"imessage","May I bring both references into this chat?\nReply yes or no.");
        desk.messageReceipt({id:key,receipt:"one-approval",state:"sent"});
        if (mode !== "natural-missing-receipt") desk.messageReceipt({receipt:"one-approval",state:"delivered"});
        const status="ack:linq:go";
        const hasStatus = !otherAction && !["natural-direct","natural-predelivery","natural-missing-receipt","natural-obsolete","compound"].includes(mode);
        if (hasStatus) {
          await desk.inbox(arrival("go","Go"));
          assert.match(db.prepare("SELECT text FROM outbox WHERE id=?").get(status).text,/approval above is still pending/);
          desk.messageReceipt({id:status,receipt:"pending-status",state:"sent"});
          desk.messageReceipt({receipt:"pending-status",state:"delivered"});
        }
        const now=Date.now();
        db.prepare("UPDATE phone_delivery_times SET delivered=? WHERE id=? AND delivered IS NOT NULL").run(now-20,key);
        if(mode.endsWith("intervening")) {
          notice(db,"unrelated","imessage","I found a restaurant for tonight.");
          desk.messageReceipt({id:"unrelated",receipt:"unrelated-receipt",state:"sent"});
          desk.messageReceipt({receipt:"unrelated-receipt",state:"delivered"});
        }
        if (mode === "natural-obsolete") db.prepare("UPDATE tasks SET decision=json_set(decision,'$.approval_id','replacement-files') WHERE id=?").run(id);
        db.close();
        db=open(database);
        desk=service();
        const natural = mode.startsWith("natural-");
        const quotedControl = otherAction || ["natural-missing-receipt","natural-obsolete","compound"].includes(mode);
        const quote = mode.endsWith("quoted") ? "pending-status" : quotedControl ? "one-approval" : undefined;
        const text = mode === "natural-quoted" ? "Yes, babe!" : mode === "compound" ? "Yes babes, only copy the tin." : natural ? "Yes babes" : "Yes";
        const yes=arrival("consent",text,quote,mode === "natural-predelivery" ? now-21 : Date.now());
        const reply=await desk.inbox(yes);
        assert.deepEqual(await desk.inbox(yes),reply);
        const commands=db.prepare("SELECT task,decision FROM commands WHERE kind='approval'").all();
        const rejected = quotedControl || ["intervening","natural-intervening","natural-predelivery"].includes(mode);
        const positive = !rejected;
        assert.deepEqual(commands.map(row=>({...row})),rejected ? [] : [{task:id,decision}]);
        if (positive) assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id GLOB ?").get(key+"*").n,1);
        const handledNatural = natural && !otherAction && mode !== "natural-obsolete";
        if (handledNatural) {
          assert.equal(task(db,"consent"),undefined);
          assert.equal(db.prepare("SELECT text FROM inbox WHERE id='linq:consent'").get().text,text);
          if (rejected) {
            assert.match(reply.reply,/reply directly to the file approval/i);
            assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id GLOB ?").get(key+"*").n,1);
          }
        }
      } finally {
        db.close();
        rmSync(directory,{recursive:true,force:true});
      }
    });
  }
});

test("explicit delegated research keeps the brief and pins the read-only scope", async t => {
  const db = open();
  t.after(() => db.close());
  const inbound = topicReceiver(db,cfg,() => assert.fail("The existing task already identifies the topic"),receive);
  await inbound(message("brief","/new Compare modern bowl and whisk options for the holiday matcha shoot."));
  const original = task(db,"brief");
  bindTopicSession(db,original.id,"matcha-session");
  const plan = "The brief covers a modern cream bowl, bamboo whisk and the actual branded tin.";
  db.prepare("UPDATE tasks SET session='matcha-session',state='success',progress=? WHERE id=?").run(plan,original.id);
  notice(db,"result:"+original.id,"imessage",plan);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+original.id);

  assert.deepEqual(delegatedResearchFollowup("Use subagents to research"),{workerLimit:undefined});
  assert.deepEqual(delegatedResearchFollowup("Investigate that using 2 parallel agents."),{workerLimit:2});
  assert.equal(delegatedResearchFollowup("Use 3 agents to research and book a reservation."),null);
  assert.equal(delegatedResearchFollowup("Use subagents to research pottery in Japan."),null);
  await inbound(message("research","Please ask three real subagents to look into this."));
  const research = task(db,"research");
  assert.equal(research.session,"matcha-session");
  let admitted;
  const api = async (path, data) => {
    if (path.includes("/requests/")) throw Object.assign(Error("New turn"),{status:404});
    if (path === "/api/chat/stream") { admitted = data; return {turn_id:"research-turn"}; }
    if (path.includes("/events?")) return {events:[],next_after:0};
    assert.equal(path,"/api/permissions");
    return {};
  };
  await advance(db,research,api,assert.fail);
  assert.equal(admitted.personal_context.read_only_research,true);
  assert.equal(admitted.personal_context.research_worker_limit,3);
  assert.match(admitted.personal_context.objective,/modern bowl and whisk/);
  assert.match(admitted.message,/real subagents.*public web reads/);
});

test("an Instagram research and Gen Z draft follow-up keeps the current matcha concept and preview", async t => {
  const db = open();
  t.after(() => db.close());
  const inbound = topicReceiver(db,cfg,() => assert.fail("The focused concept already identifies the topic"),receive);
  const brief = "What should the holiday Instagram concept look like for Kageha Signature Ceremonial matcha with a cream bowl and bamboo whisk?";
  await inbound(message("matcha-concept","/new "+brief));
  await inbound(message("unrelated-draft","/new Plan a winter coffee carousel."));
  const concept = task(db,"matcha-concept");
  const unrelated = task(db,"unrelated-draft");
  assert.equal(workRun(db,concept.id).lane,"foreground");
  const conceptText = "Matcha concept: keep the woman, cream bowl, bamboo whisk, branded tin and saved preview.";
  const markDelivered = (task,session,text) => {
    bindTopicSession(db,task.id,session);
    db.prepare("UPDATE tasks SET session=?,turn=?,state='success',progress=? WHERE id=?")
      .run(session,"turn-"+task.id,text,task.id);
    notice(db,"result:"+task.id,"imessage",text);
    db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+task.id);
  };
  const official = "https://kageha.ca/brewing-guide";
  markDelivered(concept,"matcha-session",conceptText + " Existing design background.".repeat(65) + "\n" + official);
  markDelivered(unrelated,"coffee-session","Winter coffee carousel concept. https://kageha.ca/another-topic");
  recordTopic(db,message("back-to-matcha",""),concept.id,concept.id,{label:"Holiday matcha",reason:"named"},"matcha-session");
  const preview = "artifacts/approved-preview.png";
  const layout = "artifacts/preview-layout.html";
  const previews = [preview,layout];
  db.prepare("INSERT INTO personal_final(task,refs,verification) VALUES(?,?,'verified')").run(concept.id,JSON.stringify(previews));
  const addFile = db.prepare("INSERT INTO result_files(id,task,name,mime,hash) VALUES(?,?,?,?,?)");
  addFile.run(concept.id+":"+preview,concept.id,"approved-preview.png","image/png","a".repeat(64));
  addFile.run(concept.id+":"+layout,concept.id,"preview-layout.html","text/html","b".repeat(64));

  const text = "This is good, make it Gen Z let insta expert agents do all kind of research";
  await inbound(message("gen-z",text));
  await inbound(message("gen-z",text));
  const draft = task(db,"gen-z");
  assert.equal(draft.session,"matcha-session");
  assert.equal(draft.text,text);
  assert.equal(workRun(db,draft.id).id,concept.id);
  assert.equal(workContext(db,draft.id).revision,1);
  assert.deepEqual(workContext(db,draft.id).files,previews);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,3);

  let admitted;
  const result = "Slide 1. Slow mornings hit different.\nSlide 2. Whisk the matcha.\nSlide 3. Show the existing tin.\nCaption: A little matcha break.";
  const api = async (route,body) => {
    if (route.includes("/requests/")) throw Object.assign(Error("New turn"),{status:404});
    if (route === "/api/chat/stream") {admitted = body; return {turn_id:"gen-z-turn"};}
    if (route.includes("/events?")) return {events:[{kind:"done",payload:{status:"success",message:result}}],next_after:1};
    assert.equal(route,"/api/permissions");
    return {};
  };
  await advance(db,draft,api,assert.fail);
  assert.equal(admitted.personal_context.read_only_research,true);
  assert.equal(admitted.personal_context.research_worker_limit,2);
  assert.equal(admitted.personal_context.objective,brief);
  assert.match(admitted.message,/public.*web_fetch/i);
  assert.ok(admitted.message.includes(official));
  assert.doesNotMatch(admitted.message,/another-topic/);
  assert.doesNotMatch(admitted.message,/edit in this workspace|repair the existing HTML/);
  assert.match(admitted.message,/slide-by-slide.*caption/i);
  assert.equal(task(db,"gen-z").state,"success");
  assert.equal(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+draft.id).text,result);
  assert.deepEqual(JSON.parse(db.prepare("SELECT refs FROM personal_final WHERE task=?").get(concept.id).refs),previews);
  assert.equal(db.prepare("SELECT count(*) AS n FROM instagram_requests").get().n,0);
  assert.deepEqual(delegatedResearchFollowup("Make it Gen Z and have Instagram experts research it"),{workerLimit:2,draftStyle:"Gen Z"});
  assert.equal(delegatedResearchFollowup(text+" and publish it"),null);
  assert.equal(delegatedResearchFollowup("New topic. "+text),null);
});

test("the 19 messages use three conversations and keep topic evidence across restart", async t=>{
  const dir=mkdtempSync(join(tmpdir(),"kageha-topic-test-"));
  const path=join(dir,"state.sqlite");
  t.after(()=>rmSync(dir,{recursive:true,force:true}));
  let db=open(path);
  t.after(()=>{ if (db.isOpen) db.close(); });
  const works=new Map();
  let index=0;
  const api=async (path,{input})=>{
    assert.equal(path,"/api/decide");
    const label=round[index][0];
    const target=input.topics.find(candidate=>candidate.work===works.get(label));
    return {ok:true,value:target?{route:"continue",work:target.work,label:""}:{route:"new",work:null,label}};
  };
  let inbound=topicReceiver(db,cfg,api,receive);
  for (;index<round.length;index++) {
    if (index===11) {
      db.close();
      db=open(path);
      inbound=topicReceiver(db,cfg,api,receive);
    }
    const [label,text]=round[index];
    const input=message("topic-"+index,text);
    await inbound(input);
    await inbound(input);
    const row=task(db,"topic-"+index);
    assert.ok(row,text);
    const route=db.prepare("SELECT work FROM personal_topic_routes WHERE message=?").get(input.id);
    if (!works.has(label)) {
      works.set(label,row.id);
      db.prepare("UPDATE tasks SET session=? WHERE id=?").run("topic-"+row.id,row.id);
      bindTopicSession(db,row.id,"topic-"+row.id);
    } else {
      assert.equal(row.session,"topic-"+works.get(label),text);
    }
    assert.equal(route.work,works.get(label),text);
    const output=index===10 ? "Noor finds the brass key wedged in the bell gears." : "Reply for "+label;
    notice(db,"result:"+row.id,"imessage",output);
    db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+row.id);
    db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(row.id);
  }
  assert.equal(db.prepare("SELECT count(*),count(DISTINCT session) FROM tasks").get()["count(DISTINCT session)"],3);
  assert.equal(db.prepare("SELECT count(*) AS n FROM inbox").get().n,19);
  const finalStory=workContext(db,task(db,"topic-17").id);
  assert.match(JSON.stringify(finalStory.topic),/wedged in the bell gears/);
  assert.doesNotMatch(JSON.stringify(finalStory.topic),/Cedar picnic|Lantern Lab/);
  const finalPicnic=workContext(db,task(db,"topic-18").id);
  assert.match(finalPicnic.objective,/dairy-free and peanut-free/);
  assert.match(JSON.stringify(finalPicnic.topic),/Two more people/);
  assert.match(JSON.stringify(finalPicnic.topic),/\$18 toward drinks/);
});

test("an unavailable classifier respects names and the active topic, without cancelling an approval or hiding a file",async t=>{
  const db=open();
  t.after(()=>db.close());
  const api=async ()=>{ throw Error("simulated decision timeout"); };
  const inbound=topicReceiver(db,cfg,api,receive);
  await inbound(message("root","/new Create a storybook called Lighthouse."));
  const root=task(db,"root");
  bindTopicSession(db,root.id,"story");
  db.prepare("UPDATE tasks SET state='success',session='story',turn='first-turn' WHERE id=?").run(root.id);
  db.prepare("INSERT INTO personal_final(task,refs,verification) VALUES(?,?,'verified')").run(root.id,'["story.html"]');
  await inbound(message("follow","For Lighthouse, who is the lead?"));
  assert.equal(task(db,"follow").session,"story");
  assert.equal(latestDeliverables(db,"imessage",task(db,"follow")).id,root.id);
  await inbound(message("active","Can you make it shorter?", "imessage"));
  assert.equal(task(db,"active").session,"story");
  receive(db,message("booking","Book a table for four at Orto."));
  const booking=task(db,"booking");
  db.prepare("UPDATE tasks SET state='waiting',decision=? WHERE id=?")
    .run(JSON.stringify({approval_id:"approval",action:"browser_click"}),booking.id);
  await inbound(message("switch","New topic. Explain why the sky is blue."));
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(booking.id).state,"waiting");
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE kind='approval'").get().n,0);
  await inbound(message("return","Back to Lighthouse. Do you still have the file?","whatsapp"));
  assert.equal(task(db,"return").session,"story");
  assert.equal(db.prepare("SELECT revision FROM personal_work WHERE id=?").get(root.id).revision,1);
});

test("a topic title from the owner beats a detached legacy work result after the classifier times out",async t=>{
  const db=open();
  t.after(()=>db.close());
  receive(db,message("legacy","Back to the Cedar picnic. What time did we set?"));
  const inbound=topicReceiver(db,cfg,async()=>({ok:false,error:"timeout"}),receive);
  await inbound(message("main","/new I’m planning a fictional Cedar picnic for six people."));
  const main=task(db,"main");
  bindTopicSession(db,main.id,"cedar");
  db.prepare("UPDATE personal_topics SET label=? WHERE work=?").run("I’m planning a fictional Cedar picnic for",main.id);
  await inbound(message("switch","/new A mock game called Lantern Lab."));
  await inbound(message("named","Back to the Cedar picnic. What time did we set?"));
  await inbound(message("shorter","/new A mystery called Fog Bell."));
  await inbound(message("abbreviated","For the picnic, give me a recap."));
  assert.equal(task(db,"named").session,"cedar");
  assert.equal(task(db,"abbreviated").session,"cedar");
});

test("an unquoted visual revision keeps the active delivered images when classified as new", async t => {
  const db = open();
  t.after(() => db.close());
  const inbound = topicReceiver(db, cfg, async () => ({
    ok: true, value: {route:"new",work:null,label:"Holiday images"},
  }), receive);
  await inbound(message("slides", "/new Make three holiday carousel slides."));
  const original = task(db, "slides");
  bindTopicSession(db, original.id, "holiday-session");
  db.prepare("UPDATE tasks SET state='success',session=?,turn=? WHERE id=?")
    .run("holiday-session", "holiday-turn", original.id);
  const files = ["workspace/outputs/slide-1.png", "workspace/outputs/slide-2.png", "workspace/outputs/slide-3.png"];
  db.prepare("INSERT INTO personal_final(task,refs,verification) VALUES(?,?,'verified')")
    .run(original.id, JSON.stringify(files));
  for (const path of files) {
    db.prepare("INSERT INTO result_files(id,task,name,mime,hash) VALUES(?,?,?,'image/png',?)")
      .run(path, original.id, path.split("/").at(-1), path);
  }
  notice(db, "result:" + original.id, "imessage", "Slide 1 · Slide 2 · Slide 3");
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:" + original.id);

  const revision = "Concept is good, keep the woman and setup consistent, use the actual tea tin. You're just showing a picture.";
  await inbound(message("revision", revision));
  const amended = task(db, "revision");
  assert.equal(amended.session, "holiday-session");
  assert.equal(workContext(db, amended.id).revision, 2);
  assert.deepEqual(workContext(db, amended.id).files, files);

  await inbound(message("separate", "New topic. " + revision));
  assert.equal(task(db, "separate").session, null);
  assert.deepEqual(workContext(db, task(db, "separate").id).files, []);
});

test("an unquoted product correction keeps the sole unlabelled work and its approved preview", async t => {
  const db = open();
  t.after(() => db.close());
  let classifierCalls = 0;
  const inbound = topicReceiver(db,cfg,async route => {
    assert.equal(route,"/api/decide");
    classifierCalls++;
    return {ok:true,value:{route:"tie",work:null,label:""}};
  },receive);
  const preview = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAACXBIWXMAAAPoAAAD6AG1e1JrAAAAEUlEQVQImWMwj041j05lgFAAGloD3Z/oc7EAAAAASUVORK5CYII=","base64");
  const hash = createHash("sha256").update(preview).digest("hex");
  const session = "coffee-session";
  const originalReference = "artifacts/approved-preview.png";
  const confirmation = "I’ll keep your approved preview and use the exact brewer photo from the official listing.";
  await inbound({
    ...message("owner-preview","I’m preparing a coffee brewer product feature. Keep the attached image as my approved preview."),
    document:{name:"approved-preview.png",mime:"image/png",bytes:preview},
  });
  const original = task(db,"owner-preview");
  const admitted = [];
  const api = async (route,data) => {
    if (route === "/api/sessions") {
      assert.equal(admitted.length,0);
      return {session_id:session};
    }
    if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
    if (route === "/api/permissions") return {};
    if (route === `/api/sessions/${session}/upload` || route === `/api/sessions/${session}/upload?sha256=${hash}`) {
      assert.deepEqual(Buffer.from(await data.get("file").arrayBuffer()),preview);
      return {path:"inputs/approved-preview.png"};
    }
    if (route === "/api/chat/stream") {
      admitted.push(data);
      return {turn_id:admitted.length === 1 ? "confirmation" : "revision"};
    }
    if (route.includes("/events?turn_id=confirmation"))
      return {events:[{kind:"done",payload:{status:"success",message:confirmation,turn_artifacts:[originalReference]}}]};
    assert.match(route,/\/events\?turn_id=revision/);
    return {events:[]};
  };
  api.file = async route => {
    assert.equal(route,`/api/sessions/${session}/files/${originalReference}`);
    return preview;
  };
  await advance(db,original,api);
  assert.deepEqual(admitted[0].attachments,["inputs/approved-preview.png"]);
  assert.equal(task(db,"owner-preview").state,"success");
  assert.deepEqual(db.prepare("SELECT id FROM personal_work").all().map(row=>row.id),[original.id]);
  assert.equal(db.prepare("SELECT 1 FROM personal_topics").get(),undefined);
  assert.equal(db.prepare("SELECT 1 FROM personal_topic_focus").get(),undefined);
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run("preview-confirmation",`result:${original.id}`);
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run("preview-image",`file:${original.id}:${originalReference}`);

  const revision = "Actually, use Moccamaster KBGT Midnight instead. Keep the same approved preview unchanged. Attach only the original official product image.";
  const reply = await inbound(message("product-correction",revision));
  const amended = task(db,"product-correction");
  assert.ok(amended,reply);
  assert.equal(classifierCalls,0);
  assert.equal(amended.session,session);
  const context = workContext(db,amended.id);
  assert.equal(context.revision,2);
  assert.deepEqual(context.files,[originalReference]);
  assert.equal(context.next_step,confirmation);
  assert.equal(db.prepare("SELECT work FROM personal_work_runs WHERE task=?").get(amended.id).work,original.id);
  await advance(db,amended,api);
  assert.equal(admitted.length,2);
  assert.equal(admitted[1].session_id,session);
  assert.deepEqual(admitted[1].attachments,["inputs/approved-preview.png"]);
  assert.match(admitted[1].message,/Moccamaster KBGT Midnight/);
  const originalBytes = db.prepare("SELECT bytes FROM incoming_files WHERE task=?").get(original.id).bytes;
  assert.deepEqual(Buffer.from(originalBytes),preview);
  assert.equal(db.prepare("SELECT hash FROM result_files WHERE task=?").get(original.id).hash,hash);

  await inbound(message("new-product","/new " + revision));
  const separate = task(db,"new-product");
  assert.equal(separate.session,null);
  assert.equal(db.prepare("SELECT work FROM personal_work_runs WHERE task=?").get(separate.id).work,separate.id);
  assert.equal(classifierCalls,0);
});

test("check-ins, new-topic prefixes, bare URLs and reordered labels route cleanly without wasted classifier calls", async t => {
  const db = open();
  t.after(() => db.close());
  let decideCalls = 0;
  let lastInput = null;
  const api = async (_path, body) => {
    decideCalls++;
    lastInput = body.input;
    if (body.input.message.includes("Leaf & Ember")) {
      return { ok: true, value: { route: "new", work: null, label: "Leaf & Ember 5-slide Instagram carousel" } };
    }
    return { ok: true, value: { route: "tie", work: null, label: "" } };
  };
  const inbound = topicReceiver(db, cfg, api, receive);

  await inbound(message("t1", "Make a 5 slide Instagram carousel text outline for Leaf & Ember."));
  const t1 = task(db, "t1");
  assert.equal(decideCalls, 1);
  assert.equal(db.prepare("SELECT label FROM personal_topics WHERE work=?").get(t1.id).label, "Leaf & Ember 5-slide Instagram carousel");
  db.prepare("UPDATE tasks SET state='success',session='s1' WHERE id=?").run(t1.id);
  bindTopicSession(db, t1.id, "s1");

  await inbound(message("t2", "New topic. I’m setting up a Home Backup plan for my Mac using an external SSD."));
  assert.equal(decideCalls, 1, "explicit New topic. should skip /api/decide");
  const t2 = task(db, "t2");
  assert.equal(db.prepare("SELECT label FROM personal_topics WHERE work=?").get(t2.id).label, "Home Backup plan");
  db.prepare("UPDATE tasks SET state='success',session='s2' WHERE id=?").run(t2.id);
  bindTopicSession(db, t2.id, "s2");

  const ping1 = await inbound(message("ping1", "There?"));
  const ping2 = await inbound(message("ping2", "??"));
  assert.equal(ping1, "Yep, I’m here.");
  assert.equal(ping2, "I’m here 👋 What’s up?");
  assert.equal(decideCalls, 1, "check-ins should never call /api/decide");

  await inbound(message("url", "https://www.iana.org/domains/reserved"));
  assert.equal(decideCalls, 2);
  assert.ok(lastInput.topics.every(topic => typeof topic.minutes_ago === "number" && typeof topic.is_active === "boolean"));
  const t3 = task(db, "url");
  assert.notEqual(t3.id, t2.id);
  assert.equal(db.prepare("SELECT work FROM personal_topic_routes WHERE message='linq:url'").get().work, t3.id);
  assert.equal(db.prepare("SELECT label FROM personal_topics WHERE work=?").get(t3.id).label, "iana.org/domains/reserved");

  await inbound(message("back", "On Home Backup, what if the SSD is unplugged?"));
  assert.equal(decideCalls, 2, "named return should match without calling /api/decide");
  assert.equal(task(db, "back").session, "s2");

  const model = await inbound(message("model", "What model are you using?"));
  assert.equal(model, "I’ll check the model settings.");
  assert.equal(decideCalls, 2, "model question should not call /api/decide");

  const csvMsg = { id: "linq:csvdoc", channel: "imessage", text: "New topic. Analyze the attached expenses.csv", document: { name: "a.csv", mime: "text/csv", bytes: Buffer.from("a,b\n1,2\n") } };
  await inbound(csvMsg);
  assert.equal(decideCalls, 2, "New topic. with document should skip /api/decide and set focus");
  assert.equal(db.prepare("SELECT work FROM personal_topic_focus WHERE channel='imessage'").get().work, task(db, "csvdoc").id);
});

test("a named return keeps its confirmed plan, finished slides, and exact research after an unrelated answer", async t => {
  const dir = mkdtempSync(join(tmpdir(),"kageha-named-return-"));
  const file = join(dir,"gateway.sqlite");
  let db = open(file);
  t.after(() => { db.close(); rmSync(dir,{recursive:true,force:true}); });
  const owner = "+16045550109";
  const settings = {...cfg,ownerPhone:owner,hosted:{instance:"http://127.0.0.1:9",token:"fixture".repeat(8),origin:"https://desk.example.test"}};
  let classifierCalls = 0;
  const decide = async (route,{input}) => {
    assert.equal(route,"/api/decide");
    classifierCalls++;
    if (input.message.includes("mint tea")) return {ok:true,value:{route:"new",work:null,label:"Mint tea"}};
    const target = input.topics.find(topic => topic.label === "Moonlit Tea Reel");
    return {ok:true,value:{route:target ? "continue" : "new",work:target?.work ?? null,label:"Moonlit Tea Reel"}};
  };
  const desk = () => hostedDesk(db,settings,decide,null,topicReceiver(db,settings,decide,receive));
  let phone = desk();
  const send = async (id,text) => (await phone.inbox({id,sender:owner,text,files:[]})).reply;
  const finish = async (id,session,answer,refs=[]) => {
    const row = task(db,id);
    assert(row,`No task for ${id}`);
    bindTopicSession(db,row.id,session);
    db.prepare("UPDATE tasks SET state='working',session=?,turn=? WHERE id=?").run(session,id+"-turn",row.id);
    const bytes = ref => Buffer.from(`${session}:${ref}`);
    const api = async route => {
      assert.match(route,/\/events\?/);
      return {events:[{kind:"done",payload:{status:"success",message:answer,
        turn_artifacts:refs.length ? ["artifacts/draft.png",...refs.toSorted()] : []}}],next_after:12};
    };
    api.file = async route => bytes(route.split("/files/")[1]);
    await advance(db,task(db,id),api,assert.fail,settings);
    db.prepare("UPDATE outbox SET state='delivered',receipt=id WHERE id=? OR id GLOB ?")
      .run("result:"+row.id,"file:"+row.id+":*");
    return {...task(db,id),hashes:refs.map(ref=>createHash("sha256").update(bytes(ref)).digest("hex"))};
  };
  const seed = async (key,title,session,prop,findings) => {
    await send(key,"/new Create three slides for a carousel called " + title + ".");
    const refs = [2,1,3].map(i=>`artifacts/${key}-slide-${i}.png`);
    const slides = await finish(key,session,"Here are the final slides.\n"+refs.map(ref=>`[Slide](${ref})`).join("\n"),refs);
    await send(key+"-research","Use two subagents to research.");
    const research = await finish(key+"-research",session,findings);
    const planText = `For ${title}, when I say Go, create three new slides featuring ${prop}. For now, confirm the plan and wait.`;
    await send(key+"-plan",planText);
    const plan = await finish(key+"-plan",session,`Plan: I’ll include ${prop} after you say Go.`);
    assert.equal(db.prepare("SELECT work FROM personal_work_runs WHERE task=?").get(plan.id)?.work,slides.id);
    return {slides,refs,research,plan,planText};
  };
  const moon = await seed("moon","Moonlit Tea Reel","moon-session","a walnut tray",
    "A cream bowl keeps the moss-green tea clear. Source: trial note A.");
  await seed("ember","Ember Coffee Reel","ember-session","a brass tray",
    "A terracotta cup picks up the copper color. Source: trial note B.");
  const side = async key => {
    await send(key,"How long should I steep mint tea?");
    await finish(key,key+"-session","Steep it for five minutes.");
  };
  await side("side-go");
  assert.match(await send("ambiguous","Go"),/Which plan should I continue/i);
  assert.equal(task(db,"ambiguous"),undefined);
  assert.match(await send("ambiguous-slides","Give me the final slides"),/Which slides should I send/i);
  assert.equal(task(db,"ambiguous-slides"),undefined);
  assert.equal(db.prepare("SELECT 1 FROM result_requests WHERE id='linq:ambiguous-slides'").get(),undefined);
  db.prepare("UPDATE outbox SET state='delivered',receipt='slide-menu' WHERE id='ack:linq:ambiguous-slides'").run();
  assert.match(await send("choose-slides","Moonlit Tea Reel"),/send the saved final slides/i);
  assert.equal(task(db,"choose-slides"),undefined);
  worker(db,()=>assert.fail("Choosing saved slides needs no model or new file fetch"),assert.fail,settings)();
  const chosenSlides = () => db.prepare("SELECT task,state FROM result_requests WHERE id='linq:choose-slides'").get();
  for (let i=0; i<70 && chosenSlides()?.state !== "done"; i++) await delay(10);
  assert.deepEqual({...chosenSlides()},{task:moon.slides.id,state:"done"});
  const chosenHashes = db.prepare(`SELECT f.hash FROM result_delivery d JOIN result_files f ON f.id=d.file
    WHERE d.id GLOB 'resend:linq:choose-slides:*' ORDER BY d.rowid`).all();
  assert.deepEqual(chosenHashes.map(row=>row.hash),moon.slides.hashes);

  const beforeRecap = classifierCalls;
  const storedResearch = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+moon.research.id).text;
  assert.equal(await send("recap","Back to Moonlit Tea Reel. What did the research say?"),storedResearch);
  assert.equal(task(db,"recap"),undefined);
  const route = id => db.prepare("SELECT work,task FROM personal_topic_routes WHERE message=?").get("linq:"+id);
  assert.deepEqual({...route("recap")},{work:moon.slides.id,task:moon.research.id});
  assert.equal(classifierCalls,beforeRecap);

  await side("side-files");
  const beforeResend = classifierCalls;
  const resendText = "Back to Moonlit Tea Reel. Send me the finished ones.";
  assert.match(await send("resend",resendText),/send the saved final slides/i);
  assert.equal(task(db,"resend"),undefined);
  assert.equal(route("resend")?.work,moon.slides.id);
  assert.equal(classifierCalls,beforeResend);
  db.close();
  db = open(file);
  phone = desk();
  await send("resend",resendText);
  worker(db,()=>assert.fail("Resend requires no native admission or file fetch"),assert.fail,settings)();
  const request = () => db.prepare("SELECT task,state FROM result_requests WHERE id='linq:resend'").get();
  for (let i=0; i<70 && request()?.state !== "done"; i++) await delay(10);
  assert.deepEqual({...request()},{task:moon.slides.id,state:"done"});
  const deliveries = db.prepare(`SELECT f.id,f.hash FROM result_delivery d JOIN result_files f ON d.file=f.id
    WHERE d.id GLOB 'resend:linq:resend:*' ORDER BY d.rowid`).all();
  assert.deepEqual(deliveries.map(row=>row.id),moon.refs.map(ref=>moon.slides.id+":"+ref));
  assert.deepEqual(deliveries.map(row=>row.hash),moon.slides.hashes);

  await side("side-run");
  const beforeRun = classifierCalls;
  const runText = "Back to Moonlit Tea Reel. Run that plan.";
  await send("run",runText);
  await send("run",runText);
  const run = task(db,"run");
  assert.equal(run.session,"moon-session");
  assert.equal(route("run")?.work,moon.slides.id);
  assert.equal(db.prepare("SELECT plan FROM personal_visual_plan_runs WHERE task=?").get(run.id)?.plan,moon.plan.id);
  assert.equal(classifierCalls,beforeRun);
  const admitted = [];
  await advance(db,run,async (route,payload) => {
    if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
    if (route === "/api/permissions") return {};
    if (route === "/api/chat/stream") {
      admitted.push(payload);
      return {turn_id:"moon-plan-execution"};
    }
    assert.match(route,/\/events\?turn_id=moon-plan-execution/);
    return {events:[]};
  },assert.fail,settings);
  assert.equal(admitted.length,1);
  assert.equal(admitted[0].session_id,"moon-session");
  assert(admitted[0].message.includes(moon.planText));
  assert.doesNotMatch(admitted[0].message,/brass tray|mint tea/i);
});

test("execution replies after an interruption use confirmed plans and preserve topic choices across restart", async t => {
  const localDesk = createServer((_req,res) => {
    res.writeHead(200,{"content-type":"application/json"});
    res.end('{"errands":[]}');
  });
  await new Promise(resolve=>localDesk.listen(0,"127.0.0.1",resolve));
  t.after(()=>new Promise(resolve=>localDesk.close(resolve)));
  for (const [wording, selection] of [
    ["Go", "ordinal"],
    ["Go ahead", "quoted"],
    ["Proceed", "ordinal"],
    ["Go ahead", "offer"],
  ]) {
    await t.test(`${wording} with ${selection}`, async () => {
      const dir = mkdtempSync(join(tmpdir(), "kageha-execution-choice-"));
      const file = join(dir, "gateway.sqlite");
      let db = open(file);
      const ownerPhone = "+16045550109";
      const settings = {...cfg, ownerPhone, hosted:{instance:"http://127.0.0.1:"+localDesk.address().port, token:"fixture".repeat(8), origin:"https://desk.example.test"}};
      let classifierCalls = 0;
      const classify = async () => {
        classifierCalls++;
        return {ok:false};
      };
      const connect = () => hostedDesk(db,settings,classify,null,topicReceiver(db,settings,classify,receive));
      let phone = connect();
      const send = async (id,text,reply) => (await phone.inbox({id,text,reply,sender:ownerPhone,sentAt:new Date().toISOString(),files:[]})).reply;
      const markDelivered = (id, receipt) => {
        phone.messageReceipt({id,receipt,state:"sent"});
        phone.messageReceipt({receipt,state:"delivered"});
      };
      const deliver = (key, session, answer) => {
        const row = task(db,key);
        assert(row,`Missing task for ${key}`);
        const work = workRun(db,row.id).id;
        bindTopicSession(db,work,session);
        db.prepare("UPDATE tasks SET state='success',session=?,turn=?,progress=? WHERE id=?")
          .run(session,key+"-turn",answer,row.id);
        notice(db,"result:"+row.id,"imessage",answer);
        const receipt = key+"-receipt";
        markDelivered("result:"+row.id,receipt);
        return {id:row.id,session,receipt};
      };
      const seedPlan = async (title, key, initial, latest) => {
        const session = key+"-session";
        await send(key,`/new When I say Go, create three slides with ${initial} for a deck called ${title}. Confirm the plan and wait.`);
        const original = deliver(key,session,`Plan: I’ll create the slides with ${initial} when you say Go.`);
        const revision = `Actually, when I say Go, create three slides with ${latest}. Confirm the plan and wait.`;
        await send(key+"-revision",revision,original.receipt);
        const current = deliver(key+"-revision",session,`Plan: I’ll create the slides with ${latest} when you say Go.`);
        assert.equal(workContext(db,current.id).revision,2);
        return {title,original,current,revision};
      };
      try {
        const orchard = await seedPlan("Orchard Launch","orchard","a red banner","a blue banner");
        const riverside = await seedPlan("Riverside Launch","riverside","an orange border","a green border");
        await send("side","/new Compare monthly passes for the city bus.");
        const side = deliver("side","transit-session",selection === "offer"
          ? "A monthly bus pass costs less after 20 trips. Would you like me to calculate the break-even point?"
          : "A monthly bus pass costs less after 20 trips.\nNext steps: Check whether your employer offers a transit discount.");

        const count = () => db.prepare("SELECT count(*) AS n FROM tasks").get().n;
        const priorCount = count();
        const reply = await send("continue",wording);
        if (selection === "offer") {
          assert.equal(task(db,"continue").session,side.session);
          assert.equal(db.prepare("SELECT count(*) AS n FROM personal_visual_plan_runs").get().n,0);
          assert.equal(count(),priorCount+1);
          assert.equal(classifierCalls,0);
          return;
        }

        assert.match(reply,/Which plan should I continue/i);
        for (const plan of [orchard,riverside]) assert.ok(reply.includes(plan.title),reply);
        assert.doesNotMatch(reply,/transit|bus pass/i);
        assert.equal(task(db,"continue"),undefined);
        assert.equal(count(),priorCount);
        const promptReceipt = "execution-choice-receipt";
        markDelivered("ack:linq:continue",promptReceipt);
        db.close();
        db = open(file);
        phone = connect();
        assert.equal(await send("continue",wording),reply);

        const ordered = [orchard,riverside].sort((a,b)=>reply.indexOf(a.title)-reply.indexOf(b.title));
        const expected = selection === "quoted" ? orchard : ordered[1];
        const answer = selection === "quoted" ? expected.title : "second one";
        const quoted = selection === "quoted" ? promptReceipt : undefined;
        const resolvedReply = await send("choice",answer,quoted);
        assert.equal(await send("choice",answer,quoted),resolvedReply);
        assert.equal(count(),priorCount+1);
        const run = task(db,"choice");
        assert.equal(run?.session,expected.current.session);
        assert.match(run.text,/carry out the plan.*work already saved/i);
        assert.equal(workRun(db,run.id).id,expected.original.id);
        const planLink = db.prepare("SELECT plan FROM personal_visual_plan_runs WHERE task=?").get(run.id);
        assert.equal(planLink?.plan,expected.current.id);
        const admitted = [];
        await advance(db,run,async (route,payload) => {
          if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
          if (route === "/api/permissions") return {};
          if (route === "/api/chat/stream") {
            admitted.push(payload);
            return {turn_id:"chosen-plan-turn"};
          }
          assert.match(route,/\/events\?turn_id=chosen-plan-turn/);
          return {events:[]};
        },assert.fail,settings);
        assert.equal(admitted.length,1);
        assert.equal(admitted[0].session_id,expected.current.session);
        assert.ok(admitted[0].message.includes(expected.revision));
        assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
        assert.equal(classifierCalls,0);
      } finally {
        db.close();
        rmSync(dir,{recursive:true,force:true});
      }
    });
  }
});
