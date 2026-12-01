import assert from "node:assert/strict";
import {test} from "node:test";
import {journal, notice, requestId} from "./assistant.mjs";
import {connectionLink, connectionRecovery} from "./connections.mjs";
import {configureContinuity, linkWork} from "./continuity.mjs";
import {hostedDesk} from "./hosted.mjs";
import {recordTopic} from "./topic-routing.mjs";

const channel = "imessage";
const origin = "https://desk.example.test";
const ownerPhone = "+16045550100";

function setup(t) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,channel);
  const ordinary = [];
  const cfg = {ownerPhone,personalContinuity:channel,personalTopicRouting:channel,
    hosted:{origin,instance:"http://127.0.0.1:9",token:"fixture connector retry continuity only"}};
  const desk = hostedDesk(db,cfg,async()=>assert.fail("a retry should retain the original request for the worker"),null,input=>{
    ordinary.push(input);
    return "Continue ordinary routing";
  });
  let deliveredAt = Date.now()-1000;
  const create = (name,connector,{state="delivered",providerDisabled=false}={})=>{
    const request = requestId(`linq:${name}`);
    const task = Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state)
      VALUES(?,?,?,?,'fixture-turn',?)`).run(request,`Search for the ${name} update`,channel,name,
        connector ? "unverified" : "success").lastInsertRowid);
    linkWork(db,task,`Related project ${name}`);
    recordTopic(db,{id:`linq:${name}`,channel},task,task,{label:name,reason:"new"},name);
    const recovery = connector && connectionRecovery(db,task,connector);
    if (providerDisabled) db.prepare("INSERT INTO personal_calendar_provider_waits(token) VALUES(?)").run(recovery.token);
    const receipt = `receipt-${name}`;
    const result = connector && !providerDisabled ? connectionLink(origin,connector,recovery.token) : "Existing result";
    notice(db,`result:${task}`,channel,result);
    db.prepare("UPDATE outbox SET state=?,receipt=? WHERE id=?").run(state,receipt,`result:${task}`);
    if (state === "delivered") db.prepare("UPDATE phone_delivery_times SET delivered=? WHERE id=?").run(deliveredAt++,`result:${task}`);
    return {task,receipt,recovery};
  };
  const send = (id,text,reply,sentAt=new Date().toISOString())=>desk.inbox({id,text,reply,sentAt,sender:ownerPhone,files:[]});
  const requested = task=>db.prepare("SELECT requested FROM personal_connection_waits WHERE task=?").get(task).requested;
  return {db,ordinary,create,send,requested};
}

test("natural confirmation on a quoted Gmail recovery retries only that exact owner request",async t=>{
  const {db,ordinary,create,send,requested} = setup(t);
  const first = create("north-mail","gmail");
  const recent = create("west-mail","gmail");
  const result = await send("healed","Done, try again.",first.receipt);
  assert.deepEqual(result,{ok:true});
  assert.equal(requested(first.task),1);
  assert.equal(requested(recent.task),0);
  assert.deepEqual(await send("healed","Done, try again.",first.receipt),result);
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id='ack:linq:healed'").get().n,1);
  assert.deepEqual(ordinary,[]);
});

test("unquoted retry binds only the latest delivered recovery in the active project",async t=>{
  const {ordinary,create,send,requested} = setup(t);
  const old = create("first-mail","gmail");
  const focus = create("calendar","google-calendar",{providerDisabled:true});
  assert.deepEqual(await send("retry","Retry."),{ok:true});
  assert.equal(requested(focus.task),1);
  assert.equal(requested(old.task),0);
  assert.deepEqual(ordinary,[]);
});

test("a scoped notice chooses one connection inside the same multi-source lookup",async t=>{
  const {db,ordinary,create,send} = setup(t);
  const read = create("document-and-mail","gmail");
  connectionRecovery(db,read.task,"google-drive");
  assert.deepEqual(await send("scoped-confirmation","I’m signed in, you can continue now.",read.receipt),{ok:true});
  assert.deepEqual(db.prepare("SELECT connector,requested FROM personal_connection_waits WHERE task=? ORDER BY connector")
    .all(read.task).map(({connector,requested})=>[connector,requested]),[["gmail",1],["google-drive",0]]);
  assert.deepEqual(ordinary,[]);
});

test("undelivered, superseded, unrelated, and generic requests cannot infer a retry",async t=>{
  const {ordinary,create,send,requested} = setup(t);
  const old = create("mail","gmail");
  const unreached = create("calendar","google-calendar",{state:"sent"});
  assert.equal((await send("sent","Retry.")).reply,"Continue ordinary routing");
  const unrelated = create("art",null);
  assert.equal((await send("none","Retry.")).reply,"Continue ordinary routing");
  assert.equal((await send("wrong-quote","I connected it, try again.",unrelated.receipt)).reply,"Continue ordinary routing");
  assert.equal((await send("old-stamp","Retry.",undefined,new Date(Date.now()-60_000).toISOString())).reply,"Continue ordinary routing");
  assert.equal((await send("go","Go.")).reply,"Continue ordinary routing");
  assert.equal(requested(old.task),0);
  assert.equal(requested(unreached.task),0);
  assert.equal(ordinary.length,5);
  assert.deepEqual(await send("exact","I connected it, try again.",old.receipt),{ok:true});
  assert.equal(requested(old.task),1);
});
