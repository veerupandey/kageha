import assert from "node:assert/strict";
import test from "node:test";
import { journal, notice, requestId } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, linkWork } from "./continuity.mjs";
import { draftTopicChoiceReply, recordTopic, topicChoiceReply, topicReceiver } from "./topic-routing.mjs";

const channel = "imessage";
const cfg = {personalContinuity:channel,personalTopicRouting:channel};
const origin = "https://desk.example";
const oldId = "58140ba8-21fe-4760-8bb3-6f4416429595";
const newId = "69251cb9-3342-4871-844b-ee00df4aa14a";
const review = (id,host=origin)=>`${host}/personal/#instagram=${id}`;
const motion = "Make a video from the fourth slide of my Matcha Debugger draft.";

function setup(t,{duplicate=false}={}) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,cfg.personalContinuity);
  const insert = db.prepare(`INSERT INTO tasks(id,request,text,channel,session,turn,state) VALUES(?,?,?,?,?,?,'success')`);
  const task = (id,work=1,phone=channel)=>{
    const message = "linq:prior-"+id;
    const text = `Approved carousel ${id}`;
    const session = work === 1 ? "matcha-session" : "other-session";
    insert.run(id,requestId(message),text,phone,session,"turn-"+id);
    if (id === work) linkWork(db,id,text);
    else linkTopicTurn(db,id,work,text);
    recordTopic(db,{id:message,channel:phone},id,work,{label:"Holiday matcha",reason:"new"},session);
  };
  task(1);
  task(2);
  task(3,3);
  const drafts = [{id:oldId,work:1,sourceTask:1,caption:"Clumps trying to ruin the plot? Let’s debug your matcha.",
    sourceText:"## Matcha Debugger 🍵\nFive slides",version:"older",state:"draft",review:review(oldId),stale:true},
  {id:newId,work:1,sourceTask:2,caption:"Your newest green carousel.",sourceText:duplicate ? "Matcha Debugger, version 2" : "A different final carousel",
    version:"newer",state:"draft",review:review(newId)}];
  const lookups = [], classify = [];
  const lookup = ({id}={})=>{
    lookups.push(id ?? "owner-catalog");
    const matches = id ? drafts.filter(draft=>draft.id===id) : drafts;
    return {drafts:matches,total:matches.length};
  };
  const inbound = topicReceiver(db,cfg,async(...args)=>{
    classify.push(args);
    return {ok:true,value:{route:"continue",work:3,label:"Other work"}};
  },(_db,input)=>input.topicChoice);
  const send = (id,text,extra={})=>inbound({id:"linq:"+id,channel,text,connectionOrigin:origin,
    instagramMotionLookup:lookup,instagramLookup:lookup,...extra});
  return {db,send,task,lookup,lookups,classify};
}

test("a named older draft resolves against its original source even in a shared project",async t=>{
  const {send,lookups,classify} = setup(t);
  const choice = await send("old-by-name",motion);
  assert.equal(choice.reason,"named-draft-motion");
  assert.equal(choice.draft.sourceTask,1);
  assert.equal(choice.draft.review,review(oldId));
  assert.equal(choice.currentTask,2);
  assert.equal(choice.work,1);
  assert.deepEqual(lookups,["owner-catalog"]);
  assert.deepEqual(classify,[]);
});

test("a canonical review link selects the immutable source and a foreign lookalike cannot substitute another draft",async t=>{
  const {send,lookups,classify} = setup(t);
  const forLink = link=>`Please make a video from slide 4 of this saved draft: ${link}`;
  const linked = await send("exact",forLink(review(oldId)));
  assert.equal(linked.reason,"named-draft-motion");
  assert.equal(linked.draft.sourceTask,1);
  assert.deepEqual(lookups,[oldId]);
  assert.equal((await send("foreign",forLink(review(oldId,"https://elsewhere.example")))).reason,"missing-draft-motion");
  assert.equal((await send("bogus-name",motion.replace("Matcha Debugger","Solar Wind"))).reason,"missing-draft-motion");
  assert.equal((await send("just-link",`Make a video.\n${review(oldId)}`)).draft.sourceTask,1);
  assert.deepEqual(classify,[]);
});

test("an exact quoted review supplies a draft, while ordinary quoted motion stays unchanged",async t=>{
  const {db,send,classify} = setup(t,{duplicate:true});
  notice(db,"result:1",channel,`Here’s the saved draft. ${review(oldId)}`);
  notice(db,"result:3",channel,"Here’s the report.");
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id='result:1'").run("known-draft");
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id='result:3'").run("other-reply");
  const quoted = receipt=>({quotedReceipt:receipt});
  const text="Make a video from the fourth slide.";
  assert.equal((await send("quoted-old",text,quoted("known-draft"))).draft.sourceTask,1);
  assert.equal((await send("quoting-disambiguates",motion,quoted("known-draft"))).draft.sourceTask,1);
  assert.equal(await send("normal-quote",text,quoted("other-reply")),undefined);
  assert.deepEqual(classify,[]);
});

test("same-project drafts with the same name ask once and preserve the selected exact source",async t=>{
  const {db,send,task,classify} = setup(t,{duplicate:true});
  const choice = await send("ambiguous",motion);
  assert.equal(choice.reason,"ambiguous-draft");
  assert.deepEqual(choice.choices.map(option=>[option.work,option.draft.sourceTask,option.draftMotion]),[[1,1,true],[1,2,true]]);
  db.prepare("INSERT INTO personal_topic_choices(message,channel,action,options) VALUES(?,?,?,?)")
    .run("linq:ambiguous",channel,motion,JSON.stringify(choice.choices));
  notice(db,"ack:linq:ambiguous",channel,"Which saved draft should I use?");
  db.prepare("UPDATE outbox SET state='delivered',receipt='choice' WHERE id='ack:linq:ambiguous'").run();
  task(4);
  const selected = topicChoiceReply(db,channel,"2","choice");
  assert.equal(selected.draftMotion,true);
  assert.equal(selected.draft.sourceTask,2);
  assert.equal(selected.action,motion);
  assert.match(topicChoiceReply(db,channel,"2","choice").reply,/already received/);
  assert.deepEqual(classify,[]);
});

test("analysis, deferred plans and publishing instructions keep their existing route",async t=>{
  const {send,lookups} = setup(t);
  for (const request of [
    "What would a video from my Matcha Debugger draft look like?",
    "Create a video plan from my Matcha Debugger draft.",
    "Make a video from the fourth slide of my Matcha Debugger draft when I say Go.",
    motion+" Then post the video on Instagram.",
    motion.replace("draft.","draft, archive the original."),
    `Open the saved Instagram draft. ${review(oldId)}`,
  ]) assert.notEqual((await send(request,request))?.reason,"named-draft-motion",request);
  assert.deepEqual(lookups,[]);
  assert.equal((await send("draft-only",motion+" Do not publish.")).reason,"named-draft-motion");
});

test("a draft choice accepts a short confirmation only for its own delivered motion prompt",async t=>{
  const {db,send,lookup} = setup(t);
  const choice = await send("candidate",motion);
  const action = "Make a four-second video from slide two of this carousel.";
  db.exec(`CREATE TABLE hosted_inbound(id TEXT PRIMARY KEY,request TEXT NOT NULL);
    CREATE TABLE imessage_tapbacks(ack TEXT PRIMARY KEY,outcome TEXT);`);
  const arrive = db.prepare("INSERT INTO hosted_inbound VALUES(?,?)");
  arrive.run("prompt","prompt-request");
  arrive.run("response","response-request");
  db.prepare("INSERT INTO inbox VALUES('linq:prompt','imessage',?,'Which carousel should I use?')").run(action);
  db.prepare("INSERT INTO personal_topic_choices(message,channel,action,options) VALUES('linq:prompt','imessage',?,?)")
    .run(action,JSON.stringify([choice]));
  notice(db,"ack:linq:prompt",channel,"Which carousel should I use?");
  db.prepare("UPDATE outbox SET state='delivered',receipt='exact-question' WHERE id='ack:linq:prompt'").run();
  const now = Date.now();
  db.prepare("UPDATE phone_delivery_times SET delivered=? WHERE id='ack:linq:prompt'").run(now-1000);
  const context = {id:"linq:response",channel,text:"Yes, that one.",messageTime:now,instagramMotionLookup:lookup,connectionOrigin:origin};
  assert.equal(draftTopicChoiceReply(db,{...context,text:"Yes"}),null);
  assert.equal(draftTopicChoiceReply(db,{...context,messageTime:now-2000}),null);
  assert.equal(draftTopicChoiceReply(db,{...context,text:"Use Matcha Debugger and publish it"}),null);
  assert.equal(draftTopicChoiceReply(db,{...context,text:review(oldId,"https://another.example")}),null);
  assert.equal(draftTopicChoiceReply(db,context,false),true);
  arrive.run("unrelated","unrelated-request");
  assert.equal(draftTopicChoiceReply(db,context),null);
  const resumed = draftTopicChoiceReply(db,{...context,quotedReceipt:"exact-question"});
  assert.equal(resumed.action,action);
  assert.equal(resumed.draft.id,oldId);
  assert.match(draftTopicChoiceReply(db,{...context,quotedReceipt:"exact-question"}).reply,/already received/);
});

test("resending a named carousel does not consume a separate edit or publication request",async t=>{
  const {send} = setup(t);
  const text = "Give me the final slides from my Matcha Debugger draft";
  assert.equal((await send("resend-only",text)).reason,"named-draft-slides");
  for (const suffix of [" and update the caption", ". Then replace the slide", " and publish them"]) {
    assert.notEqual((await send(suffix,text+suffix))?.reason,"named-draft-slides");
  }
});
