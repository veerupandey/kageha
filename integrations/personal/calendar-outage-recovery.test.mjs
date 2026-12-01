import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";

const connector = "google-calendar";
const native = "/api/integrations/"+connector;
const ownerPhone = "+12025550125";
const origin = "https://desk.example.test";
const session = "cedar-calendar-outage";
const cfg = {ownerPhone,personalContinuity:"imessage",hosted:{origin,
  instance:"http://127.0.0.1:9",token:"calendar-outage-fixture-private-token"}};
const request = "Find the Cedar estimate in Gmail, check the signed Cedar contract in Google Drive, and check my Google Calendar for tomorrow’s Cedar meeting.";
const knownKey = "a".repeat(64);
const gmail = "Gmail confirms the estimate is CAD 306.";
const drive = "The signed Google Drive contract sets the renewal date at December 8.";
const calendar = "Google Calendar confirms the Cedar meeting starts at 2 p.m.";
const disabled = /Google Cloud API is disabled/i;
const readMarker = (key=knownKey,account=connector)=>({connector,account,key});
const tool = tool_card=>({kind:"tool_card",tool_card:{name:"integration_read",...tool_card}});
const outage = (personal_connector_read=readMarker())=>tool({status:"blocked",personal_connector_read,connectorOutcome:{
  connector,account:personal_connector_read.account,state:"provider_disabled",operation:"read",
}});
const read = (personal_connector_read=readMarker(),{cached=false}={})=>tool({status:"done",cached,personal_connector_read,
  result_preview:JSON.stringify({kind:"calendar#events",items:[{id:"cedar-meeting",summary:"Cedar meeting",
    start:{dateTime:"2026-12-08T14:00:00-08:00"}}]})});
const otherResults = [
  tool({status:"done",personal_connector_read:{connector:"gmail",account:"gmail",key:"c".repeat(64)},
    connectorOutcome:{connector:"gmail",account:"gmail",state:"ok",operation:"search"},
    result_preview:JSON.stringify({messages:[{id:"cedar-estimate",snippet:gmail}]})}),
  tool({status:"done",personal_connector_read:{connector:"google-drive",account:"google-drive",key:"d".repeat(64)},
    result_preview:JSON.stringify({files:[{id:"cedar-contract",name:"Cedar Signed Contract.pdf",description:drive}]})}),
];
const result = (message,cards=[])=>({events:[...cards,{kind:"done",payload:{status:"success",message}}],next_after:cards.length+1});

test("a primary Calendar outage preserves mixed findings until the exact saved read succeeds",async t=>{
  const folder = mkdtempSync(join(tmpdir(),"personal-calendar-provider-outage-"));
  const file = join(folder,"gateway.sqlite");
  let db = journal(file), phone, tick;
  t.after(()=>{db.close();rmSync(folder,{recursive:true,force:true});});
  let status = "ready", probeState = "provider_disabled", checkedAt = Date.now()-60_000;
  const admissions = [], probes = [], oauth = [], connectorChecks = [];
  const api = async (route,body)=>{
    if (route===native+"/check-access") {
      probes.push(body);
      status = probeState;
      checkedAt = Date.now();
      return {state:probeState,checkedAt};
    }
    if (/\/(?:connect|callback)\b/.test(route) && route.startsWith("/api/integrations/")) {
      oauth.push(route);
      assert.fail("A provider outage should not start another OAuth flow");
    }
    if (route===native) {
      connectorChecks.push(connector);
      return {configured:true,connected:true,read_access:{state:status,checkedAt}};
    }
    if (route==="/api/integrations/gmail" || route==="/api/integrations/google-drive") {
      connectorChecks.push(route.split("/").at(-1));
      return {configured:true,connected:true,content_access:true};
    }
    if (route==="/api/permissions") return {};
    if (route==="/api/sessions") return {session_id:session};
    if (route.includes("/requests/")) throw Object.assign(Error("No fixture receipt"),{status:404});
    if (route==="/api/chat/stream" || route==="/api/chat/connector-recovery") {
      admissions.push({route,body});
      return {turn_id:"calendar-outage-"+admissions.length};
    }
    if (route.includes("turn_id=calendar-outage-1")) return result(gmail+" "+drive,[...otherResults,outage()]);
    if (route.includes("turn_id=calendar-outage-2")) return result("I verified the Cedar meeting.",[
      read(readMarker(),{cached:true}),
      read(readMarker("b".repeat(64))),
      read(readMarker(knownKey,connector+"-"+"b".repeat(32))),
    ]);
    if (route.includes("turn_id=calendar-outage-3")) return result(calendar,[read()]);
    assert.fail("Unexpected native endpoint "+route);
  };
  function open() {
    initActions(db);
    configureContinuity(db,"imessage");
    phone = hostedDesk(db,cfg,api);
    tick = worker(db,api,assert.fail,cfg);
  }
  function restart() {
    db.close();
    db = journal(file);
    open();
  }
  async function waitFor(predicate,description) {
    for (let n=0;n<150;n++) {
      const value = predicate();
      if (value) return value;
      tick();
      await pause(10);
    }
    assert.fail(description);
  }
  open();
  await phone.inbox({id:"cedar-mixed",sender:ownerPhone,files:[],text:request});
  const original = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:cedar-mixed"));
  assert.ok(original);
  await advance(db,original,api,assert.fail,cfg);
  const task = id=>db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
  const message = id=>db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+id)?.text;
  assert.equal(task(original.id).state,"unverified");
  assert.ok(message(original.id).includes(gmail));
  assert.ok(message(original.id).includes(drive));
  assert.match(message(original.id),disabled);
  assert.doesNotMatch(message(original.id),/\b(?:connect|reconnect|sign in to) Google Calendar\b/i);
  assert.doesNotMatch(message(original.id),/#connection=google-calendar&recovery=/);
  const pending = ()=>db.prepare("SELECT * FROM personal_connection_waits WHERE task=? AND connector=? AND retired=0").all(original.id,connector);
  const [saved] = pending();
  assert.ok(saved,"Persist the Calendar read while its provider is disabled");
  assert.equal(saved.provider_disabled,1);
  assert.equal(saved.calendar_outage,1);
  assert.equal(saved.continuation,null);
  assert.equal(saved.requested,0);
  assert.deepEqual(db.prepare("SELECT key FROM personal_connection_read_targets WHERE token=?").all(saved.token).map(row=>row.key),[knownKey]);
  const work = workRun(db,original.id);
  const initialChecks = connectorChecks.length;
  const checkAccess = ()=>phone.owner({op:"check_connection_access",connection:connector});
  const retry = id=>phone.inbox({id,sender:ownerPhone,files:[],text:"Retry Calendar lookup"});
  const child = turn=>{
    const row = db.prepare("SELECT * FROM tasks WHERE turn=?").get(turn);
    return row && message(row.id) && row;
  };

  restart();
  assert.equal(pending()[0].token,saved.token);
  await retry("still-disabled");
  await waitFor(()=>probes.length && pending()[0].requested===0,"The explicit phone retry never checked the Calendar access");
  assert.equal(probes.length,1);
  assert.equal(admissions.length,1);
  assert.equal(pending()[0].provider_disabled,1);
  assert.equal(pending()[0].continuation,null);

  probeState = "ready";
  assert.equal((await checkAccess()).resume_requested,true);
  await checkAccess();
  const wrong = await waitFor(()=>child("calendar-outage-2"),"No Calendar-only attempt followed the owner’s access check");
  assert.equal(admissions.length,2);
  assert.equal(wrong.state,"unverified");
  assert.doesNotMatch(message(wrong.id),/I verified the Cedar meeting/i);
  assert.equal(pending()[0].token,saved.token);
  assert.equal(pending()[0].continuation,null);
  assert.equal(pending()[0].requested,0);
  assert.equal(workRun(db,wrong.id).id,work.id);
  assert.equal(workRun(db,wrong.id).run_revision,work.run_revision);

  restart();
  const priorProbes = probes.length;
  checkedAt = Date.now()-60_000;
  await retry("ready-calendar-retry");
  const completed = await waitFor(()=>child("calendar-outage-3"),"The exact Calendar read never completed the saved work");
  assert.equal(probes.length,priorProbes+1);
  assert.equal(completed.state,"success");
  assert.equal(workRun(db,completed.id).id,work.id);
  assert.equal(workRun(db,completed.id).run_revision,work.run_revision);
  assert.equal(pending()[0].continuation,completed.id);
  assert.ok(message(completed.id).includes(calendar));
  assert.doesNotMatch(message(completed.id),disabled);
  assert.equal((await checkAccess()).resume_requested||false,false);
  tick();
  await pause(30);
  assert.equal(admissions.length,3);
  for (const {route,body} of admissions.slice(1)) {
    assert.equal(route,"/api/chat/connector-recovery");
    assert.equal(body.personal_connector_recovery,connector);
    assert.equal(body.personal_connector_account,connector);
    assert.equal(body.session_id,session);
  }
  const current = (await phone.inbox({id:"current-cedar-status",sender:ownerPhone,files:[],text:"Status #"+original.id})).reply;
  assert.ok(current.includes(gmail));
  assert.ok(current.includes(drive));
  assert.ok(current.includes(calendar));
  assert.doesNotMatch(current,disabled);
  assert.ok(connectorChecks.slice(initialChecks).every(name=>name===connector));
  assert.deepEqual(oauth,[]);
});

test("only the exact Work Calendar access check resumes its outage and a lost grant keeps that scope",async t=>{
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,"imessage");
  const account = connector+"-"+"b".repeat(32);
  const exact = native+"/accounts/"+account;
  const marker = readMarker(knownKey,account);
  const probes = [], admissions = [];
  let checkedAt = Date.now()-60_000;
  const api = async (route,body)=>{
    if (route===native) return {configured:true,connected:true,accounts:[{id:account}],
      read_access:{state:"ready",checkedAt:Date.now()}};
    if (route===exact) return {configured:true,connected:true,email:"work@example.test",
      read_access:{state:"ready",checkedAt}};
    if (route===native+"/check-access" || route===exact+"/check-access") {
      probes.push(route);
      if (route===exact+"/check-access") checkedAt = Date.now();
      return {state:"ready",checkedAt:Date.now()};
    }
    if (route==="/api/integrations/gmail" || route==="/api/integrations/google-drive")
      return {configured:true,connected:true,content_access:true};
    if (route==="/api/permissions") return {};
    if (route==="/api/sessions") return {session_id:session};
    if (route.includes("/requests/")) throw Object.assign(Error("No fixture receipt"),{status:404});
    if (route==="/api/chat/stream" || route==="/api/chat/connector-recovery") {
      admissions.push({route,body});
      return {turn_id:"work-calendar-"+admissions.length};
    }
    if (route.includes("turn_id=work-calendar-1")) return result(gmail+" "+drive,[...otherResults,outage(marker)]);
    if (route.includes("turn_id=work-calendar-2")) return result("I verified the Cedar meeting.",[
      tool({status:"blocked",personal_connector_read:marker,connectorOutcome:{
        connector,account,state:"needs_verification",operation:"read",recovery:"manage_access",
      }}),
    ]);
    assert.fail("Unexpected native endpoint "+route);
  };
  const phone = hostedDesk(db,cfg,api);
  const tick = worker(db,api,assert.fail,cfg);
  await phone.inbox({id:"work-calendar-outage",sender:ownerPhone,files:[],text:request.replace("my Google Calendar","my Work Google Calendar")});
  const original = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:work-calendar-outage"));
  await advance(db,original,api,assert.fail,cfg);
  const pending = ()=>db.prepare("SELECT * FROM personal_connection_waits WHERE task=? AND connector=? AND retired=0").all(original.id,connector);
  const message = id=>db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+id)?.text;
  assert.equal(pending().length,1);
  const [saved] = pending();
  const link = "#connection=google-calendar&recovery="+saved.token;
  assert.equal(saved.calendar_account,account);
  assert.equal(saved.provider_disabled,1);
  assert.equal(saved.requested,0);
  assert.ok(message(original.id).includes(gmail));
  assert.ok(message(original.id).includes(drive));
  assert.match(message(original.id),disabled);
  assert.doesNotMatch(message(original.id),/\b(?:connect|reconnect|sign in to) Google Calendar\b/i);
  assert.ok(message(original.id).includes(link));

  const checkAccess = recovery=>phone.owner({op:"check_connection_access",connection:connector,recovery});
  assert.equal((await checkAccess()).resume_requested ?? false,false);
  assert.equal(pending()[0].requested,0);
  assert.equal(admissions.length,1);
  assert.equal((await checkAccess(saved.token)).resume_requested,true);
  assert.equal(pending()[0].requested,1);
  assert.equal((await checkAccess(saved.token)).resume_requested ?? false,false);

  const childTask = db.prepare("SELECT * FROM tasks WHERE turn='work-calendar-2'");
  let child;
  for (let n=0;n<150;n++) {
    child = childTask.get();
    if (child && message(child.id)) break;
    tick();
    await pause(10);
  }
  assert.ok(child && message(child.id),"The saved Work Calendar lookup should reopen when its grant is lost");
  assert.equal(admissions.length,2);
  assert.equal(admissions[1].route,"/api/chat/connector-recovery");
  assert.equal(admissions[1].body.session_id,session);
  assert.equal(admissions[1].body.personal_connector_recovery,connector);
  assert.equal(admissions[1].body.personal_connector_account,account);
  assert.deepEqual(probes,[native+"/check-access",exact+"/check-access",exact+"/check-access"]);
  assert.equal(child.state,"unverified");
  assert.doesNotMatch(message(child.id),/I verified the Cedar meeting/);
  assert.match(message(child.id),/Reconnect Google Calendar/);
  assert.ok(message(child.id).includes(link));
  assert.equal(pending().length,1);
  assert.deepEqual({...pending()[0]},{...saved,provider_disabled:0});
});

test("a paused Work Calendar lookup probes that exact account when its grant expires without cached access",async t=>{
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,"imessage");
  const account = connector+"-"+"b".repeat(32);
  const exact = native+"/accounts/"+account;
  const calls = [];
  let grantExpired = false;
  const api = async route=>{
    calls.push(route);
    if (route===native) return {configured:true,connected:true,accounts:[{id:account}],
      read_access:{state:"ready",checkedAt:Date.now()}};
    if (route===exact) return {configured:true,connected:!grantExpired,needs_verification:grantExpired};
    if (route===exact+"/check-access") {
      assert.ok(grantExpired);
      return {state:"reconnect",checkedAt:Date.now()};
    }
    if (route==="/api/permissions") return {};
    if (route==="/api/sessions") return {session_id:session};
    if (route.includes("/requests/")) throw Object.assign(Error("No fixture receipt"),{status:404});
    if (route==="/api/chat/stream") return {turn_id:"work-calendar-before-expiry"};
    if (route.includes("turn_id=work-calendar-before-expiry")) return result("The Work Calendar is temporarily unavailable.",[
      outage(readMarker(knownKey,account)),
    ]);
    assert.fail("Unexpected native endpoint "+route);
  };
  const phone = hostedDesk(db,cfg,api);
  const tick = worker(db,api,assert.fail,cfg);
  await phone.inbox({id:"work-calendar-grant-expired",sender:ownerPhone,files:[],
    text:"Check my Work Google Calendar for tomorrow’s Cedar meeting."});
  const original = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:work-calendar-grant-expired"));
  await advance(db,original,api,assert.fail,cfg);
  const pending = ()=>db.prepare("SELECT * FROM personal_connection_waits WHERE task=? AND connector=? AND retired=0").get(original.id,connector);
  const saved = pending();
  assert.equal(saved.calendar_account,account);
  assert.equal(saved.provider_disabled,1);
  assert.equal(saved.requested,0);

  grantExpired = true;
  calls.length = 0;
  const queued = await phone.owner({op:"resume_connection",connection:connector,recovery:saved.token});
  assert.equal(queued.resume_requested,true);
  assert.equal(pending().requested,1);
  for (let n=0;n<100 && pending().requested;n++) {
    tick();
    await pause(10);
  }
  assert.deepEqual(calls,[exact,exact+"/check-access"]);
  assert.deepEqual({...pending()},{...saved,provider_disabled:0});
  const reconnect = db.prepare("SELECT text FROM outbox WHERE text LIKE '%Reconnect Google Calendar%'").get()?.text;
  assert.match(reconnect ?? "",/#connection=google-calendar&recovery=/);
  assert.ok(reconnect.includes("#connection=google-calendar&recovery="+saved.token));
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM tasks").get().n,1);
});

test("an explicit Calendar-only request paused by cached outage status is saved before admission",async t=>{
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,"imessage");
  const calls = [];
  const api = async route=>{
    calls.push(route);
    if (route===native) return {configured:true,connected:true,read_access:{state:"provider_disabled",checkedAt:Date.now()}};
    assert.fail("The cached outage should leave the original lookup waiting: "+route);
  };
  const phone = hostedDesk(db,cfg,api);
  await phone.inbox({id:"calendar-only",sender:ownerPhone,files:[],text:"Check my Google Calendar for tomorrow."});
  const original = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:calendar-only"));
  assert.ok(original);
  await advance(db,original,api,assert.fail,cfg);
  const persisted = db.prepare("SELECT state,session,turn FROM tasks WHERE id=?").get(original.id);
  assert.deepEqual({...persisted},{state:"unverified",session:null,turn:null});
  const message = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+original.id).text;
  assert.match(message,disabled);
  assert.doesNotMatch(message,/#connection=google-calendar&recovery=/);
  const saved = db.prepare("SELECT * FROM personal_connection_waits WHERE task=? AND connector=? AND retired=0").get(original.id,connector);
  assert.ok(saved,"The cached outage must preserve the Calendar-only lookup even without a tool card");
  assert.equal(saved.provider_disabled,1);
  assert.equal(saved.calendar_outage,1);
  assert.equal(saved.continuation,null);
  assert.deepEqual(calls,[native]);
});
