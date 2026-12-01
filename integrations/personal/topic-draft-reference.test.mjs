import assert from "node:assert/strict";
import test from "node:test";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, linkWork, workRun } from "./continuity.mjs";
import { projectFocus, recordTopic, topicReceiver } from "./topic-routing.mjs";

const channel = "imessage";
const cfg = {personalContinuity:channel,personalTopicRouting:channel};
const origin = "https://desk.example";
const privateDraft = {
  id:"58140ba8-21fe-4760-8bb3-6f4416429595",work:1,
  caption:"Which outfit is your matcha wearing today?",state:"draft",
  version:"first-version",
  review:origin+"/personal/#instagram=58140ba8-21fe-4760-8bb3-6f4416429595",
};
const reel = "https://www.instagram.com/reel/StrategyExample/";
const transfer = "Yes please apply the concept if it make sense to our matcha outfit post draft";

function setup(t,{drafts=[privateDraft],ownerLink=true,parked=false}={}) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,cfg.personalContinuity);
  function delivered(id,text,label,session,result) {
    const key = "linq:seed-"+id;
    db.prepare("INSERT INTO tasks(id,request,text,channel,session,turn,state) VALUES(?,?,?,?,?,?,'success')")
      .run(id,requestId(key),text,channel,session,"turn-"+id);
    linkWork(db,id,text);
    recordTopic(db,{id:key,channel},id,id,{label,reason:"new"},session);
    db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(key,channel,id === 2 && !ownerLink ? "Please review the advice article." : text,result);
    notice(db,"result:"+id,channel,result);
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run("receipt-"+id,"result:"+id);
  }
  delivered(1,"Create a holiday carousel for Kageha.","Autumn matcha campaign","design-chat","Five approved slides are ready.");
  delivered(2,reel+"?igsh=tracking-token","Instagram Reel growth strategy","reel-chat","Try a clearer caption hook. Should I apply the concept?");
  if (parked) {
    for (const [id,work,session] of [[3,1,"design-chat"],[4,2,"reel-chat"]]) {
      const request = "Let’s edit the draft and post.";
      const approval = "old-"+id;
      const question = "Could you share the review link or the finished carousel slides?";
      db.prepare("INSERT INTO tasks(id,request,text,channel,session,turn,state,decision) VALUES(?,?,?,?,?,?,'waiting',?)")
        .run(id,requestId("earlier-"+id),request,channel,session,"turn-"+id,JSON.stringify({action:"ask_human",approval_id:approval,question}));
      linkTopicTurn(db,id,work,request);
      notice(db,`decision:${id}:${approval}`,channel,question);
      db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run("parked-"+id,`decision:${id}:${approval}`);
    }
  }
  const classify = [];
  const inbound = topicReceiver(db,cfg,async(...args)=>{
    classify.push(args);
    return {ok:true,value:{route:"continue",work:2,label:"Instagram Reel growth strategy"}};
  },receive);
  const instagramLookup = ({query,id}={})=>{
    const matches = drafts.filter(draft=>id ? draft.id === id : !query || draft.caption.toLowerCase().includes(query));
    return {total:matches.length,drafts:matches};
  };
  const send = (id,text,quotedReceipt)=>inbound({id:"linq:"+id,channel,text,quotedReceipt,instagramLookup,connectionOrigin:origin});
  const task = id=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  return {db,send,task,classify};
}

test("an explicit saved carousel target outranks the active recommendation while carrying its source", async t=>{
  const {db,send,task,classify} = setup(t,{parked:true});
  assert.equal(projectFocus(db,channel),2);
  const response = await send("apply",transfer);
  assert.equal(await send("apply",transfer),response);
  const applied = task("apply");
  assert.equal(applied.session,"design-chat");
  assert.equal(workRun(db,applied.id).id,1);
  assert.equal(projectFocus(db,channel),1);
  assert.ok(applied.text.includes(privateDraft.review));
  assert.ok(applied.text.includes(reel));
  assert.doesNotMatch(applied.text,/tracking-token/);
  assert.equal(db.prepare("SELECT text FROM inbox WHERE id='linq:apply'").get().text,transfer);
  assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,0);
  assert.equal(db.prepare("SELECT count(*) n FROM tasks WHERE state='waiting'").get().n,2);
  assert.deepEqual(classify,[]);
});

test("a quoted research result is a source only when the owner names a distinct destination draft", async t=>{
  const {db,send,task,classify} = setup(t);
  await send("quoted-transfer",transfer,"receipt-2");
  const applied = task("quoted-transfer");
  assert.equal(workRun(db,applied.id).id,1);
  assert.ok(applied.text.includes(reel));

  await send("clarify-source","Make it shorter.","receipt-2");
  assert.equal(workRun(db,task("clarify-source").id).id,2);
  assert.doesNotMatch(task("clarify-source").text,/Earlier Instagram reference/);
  assert.deepEqual(classify,[]);
});

test("the named caption edit carries only its exact private draft, while a duplicate caption asks which draft", async t=>{
  const edit = "Please edit the caption on our matcha outfit carousel draft.";
  const first = setup(t);
  await first.send("caption",edit);
  const task = first.task("caption");
  assert.equal(workRun(first.db,task.id).id,1);
  assert.ok(task.text.includes(privateDraft.review));
  assert.doesNotMatch(task.text,/Earlier Instagram reference/);
  const duplicate = {...privateDraft, id:"69251cb9-3342-4871-844b-ee00df4aa14a",
    review:origin+"/personal/#instagram=69251cb9-3342-4871-844b-ee00df4aa14a"};
  const second = setup(t,{drafts:[privateDraft,duplicate]});
  assert.match(await second.send("ambiguous",edit),/more than one saved Instagram draft/);
  assert.equal(second.task("ambiguous"),undefined);
  assert.equal(projectFocus(second.db,channel),2);
  second.db.prepare("UPDATE outbox SET state='delivered',receipt='draft-choices' WHERE id='ack:linq:ambiguous'").run();
  await second.send("select-second","2","draft-choices");
  const selected = second.task("select-second");
  assert.equal(workRun(second.db,selected.id).id,1);
  assert.ok(selected.text.startsWith(edit));
  assert.ok(selected.text.includes(duplicate.review));
  assert.ok(!selected.text.includes(privateDraft.review));
  assert.deepEqual(second.classify,[]);
});

test("a synthetic reference link absent from the owner's message cannot follow a named draft", async t=>{
  const {db,send,task} = setup(t,{ownerLink:false});
  await send("unattested-source",transfer);
  const applied = task("unattested-source");
  assert.equal(workRun(db,applied.id).id,1);
  assert.doesNotMatch(applied.text,/StrategyExample|Earlier Instagram reference/);
});
