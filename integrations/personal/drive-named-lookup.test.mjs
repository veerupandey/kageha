import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { deskConnections } from "./connections.mjs";
import { configureContinuity } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";

const owner = "+12025550125";
const cfg = {ownerPhone:owner,personalContinuity:"imessage",hosted:{
  origin:"https://desk.example.test",instance:"http://127.0.0.1:9",token:"named-drive-fixture-private-token",
}};
const filename = "Cedar Renewal Specification.pdf";
const fileId = "cedarRenewalFixture012";
const secondId = "cedarRenewalFixture024";
const fileLink = "https://drive.google.com/file/d/"+fileId+"/view";
const endpoint = "/api/integrations/google-drive/exact-name";
const direct = 'Find the file named exactly "'+filename+'" in Google Drive and send me its link.';
const email = "Gmail confirms the renewal estimate is CAD 306.";
const calendar = "Google Calendar lists the renewal for January 29.";
const ordinary = "I still need to identify the file.";
const session = "personal-named-drive";
const ordinaryResult = ordinary + "\n\nOpen your private Kageha task:\n" +
  `${cfg.hosted.origin}/workspace/?session=${session}&turn=named-drive-fallback&workItem=named-drive-fallback&focus=result`;

function fixture(t,{message=ordinary,lookup,driveAccounts=[]}={}) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,"imessage");
  const calls = [];
  const api = async (route,body,method)=>{
    calls.push({route,body,method:method ?? (body === undefined ? "GET" : "POST")});
    const reply = await lookup?.(route,body,method);
    if (reply !== undefined) return reply;
    if (route==="/api/integrations/google-drive")
      return {configured:true,connected:true,content_access:false,accounts:driveAccounts};
    if (["/api/integrations/gmail","/api/integrations/google-calendar"].includes(route))
      return {configured:true,connected:true,content_access:false};
    if (route==="/api/permissions") return {};
    if (route==="/api/sessions") return {session_id:session};
    if (route.includes("/requests/")) throw Object.assign(Error("No fixture receipt"),{status:404});
    if (["/api/chat/stream","/api/chat/connector-recovery"].includes(route)) return {turn_id:"named-drive-fallback"};
    if (route.includes("turn_id=named-drive-fallback")) return {
      events:[{kind:"done",payload:{status:"success",message}}],next_after:1,
    };
    assert.fail("Unexpected native endpoint " + route);
  };
  const phone = hostedDesk(db,cfg,api);
  const tick = worker(db,api,assert.fail,cfg);
  const task = db.prepare("SELECT * FROM tasks WHERE id=?");
  const result = db.prepare("SELECT id,channel,text,state FROM outbox WHERE id=?");
  return {
    calls,
    admissions:()=>calls.filter(({route})=>route.startsWith("/api/chat/")),
    exactReads:()=>calls.filter(({route})=>route===endpoint),
    recovery:taskId=>db.prepare("SELECT connector,token,content_account,metadata_account,continuation,retired FROM personal_connection_waits WHERE task=?").get(taskId),
    async resume(token,attempt,signIn = false) {
      if (signIn) {
        const connect=await deskConnections(api,{op:"connect",connection:"google-drive",recovery:token},db);
        const state=new URL(connect.url).searchParams.get("state");
        assert.deepEqual(await deskConnections(api,{op:"google_callback",connection:"google-drive",state,code:"fixture"},db),
          {connected:true,resume_requested:true});
      } else assert.deepEqual(await deskConnections(api,{op:"resume_connection",connection:"google-drive",recovery:token},db),{resume_requested:true});
      const child = db.prepare("SELECT task FROM personal_connection_attempts WHERE token=? AND attempt=?");
      for (let n=0;n<130;n++) {
        const id = child.get(token,attempt)?.task;
        const delivery = id && result.get("result:"+id);
        if (delivery) return {task:task.get(id),text:delivery.text};
        tick();
        await pause(10);
      }
      assert.fail("The exact-name recovery did not complete");
    },
    async send(text,useWorker=false) {
      await phone.inbox({id:"named-drive",sender:owner,files:[],text});
      const original = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:named-drive"));
      assert.ok(original,"The owner's original request must be recorded");
      if (useWorker) {
        for (let n=0;n<130 && !result.get("result:"+original.id);n++) {
          tick();
          await pause(10);
        }
      } else await advance(db,original,api,assert.fail,cfg);
      const delivery = result.get("result:"+original.id);
      assert.ok(delivery,"A result must return to the original request");
      assert.equal(delivery.channel,"imessage");
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM tasks").get().n,1);
      return {task:task.get(original.id),text:delivery.text};
    },
  };
}

const exactNative = (ids,complete=true)=>(route)=>route===endpoint ? {state:"ok",ids,complete} : undefined;
const expectedRead = {route:endpoint,body:{name:filename},method:"POST"};

test("an exact named Drive file returns its verified link without a model turn",async t=>{
  const f = fixture(t,{lookup:exactNative([fileId])});
  const result = await f.send(direct);
  assert.match(result.text,/Cedar Renewal Specification\.pdf/);
  assert.ok(result.text.includes(fileLink));
  assert.equal(result.task.state,"success");
  assert.deepEqual(f.exactReads(),[expectedRead]);
  assert.deepEqual(f.admissions(),[]);
});

test("exact Drive discovery distinguishes zero, duplicate names, and incomplete search",async t=>{
  for (const [kind,ids,complete,expectedState,answer] of [
    ["zero",[],true,"success",/\b(?:no (?:exact )?match(?:es)?|no files?|found (?:no|0)|couldn’t find)\b/i],
    ["duplicate names",[fileId,secondId],true,"success",/\b(?:2|two|multiple)\b/i],
    ["incomplete",[fileId],false,"unverified",/\b(?:at least|incomplete|partial|couldn’t verify)\b/i],
  ]) await t.test(kind,async t=>{
    const f = fixture(t,{lookup:exactNative(ids,complete)});
    const result = await f.send(direct);
    assert.match(result.text,answer);
    assert.equal(result.task.state,expectedState);
    assert.deepEqual(f.exactReads(),[expectedRead]);
    assert.deepEqual(f.admissions(),[]);
  });
});

test("a rejected exact-name metadata grant saves one primary metadata-only reconnect scope",async t=>{
  const f = fixture(t,{lookup:route=>route===endpoint ? {state:"reconnect"} : undefined});
  const result = await f.send(direct);
  assert.equal(result.task.state,"unverified");
  const saved = f.recovery(result.task.id);
  assert.ok(saved);
  assert.equal(saved.connector,"google-drive");
  assert.equal(saved.metadata_account,"google-drive");
  assert.equal(saved.content_account,null);
  assert.match(saved.token,/^[a-f0-9-]{36}$/);
  assert.ok(result.text.includes(cfg.hosted.origin+"/personal/#connection=google-drive&recovery="+saved.token));
  assert.doesNotMatch(result.text,/allow read-only file contents/i);
  assert.deepEqual(f.exactReads(),[expectedRead]);
  assert.deepEqual(f.admissions(),[]);
});

test("an incomplete exact-name result keeps the original recovery link usable",async t=>{
  const results = [{state:"reconnect"},{state:"ok",ids:[fileId],complete:false},{state:"ok",ids:[fileId],complete:true}];
  const f = fixture(t,{lookup:route=>route===endpoint ? results.shift() : undefined});
  const original = await f.send(direct);
  const {token} = f.recovery(original.task.id);
  const partial = await f.resume(token,1);
  assert.equal(partial.task.state,"unverified");
  assert.match(partial.text,/\bat least (?:1|one)\b/i);
  assert.ok(partial.text.includes(cfg.hosted.origin+"/personal/#connection=google-drive&recovery="+token));
  assert.equal(f.recovery(original.task.id).continuation,null);
  assert.equal(f.recovery(original.task.id).retired,0);
  const done = await f.resume(token,2);
  assert.equal(done.task.state,"success");
  assert.ok(done.text.includes(fileLink));
  assert.equal(f.recovery(original.task.id).continuation,done.task.id);
  assert.deepEqual(f.exactReads(),[expectedRead,expectedRead,expectedRead]);
});

test("exact-name Drive recovery uses the verified grant and reopens the same link after the grant changes",async t=>{
  const base = "/api/integrations/google-drive";
  let exchanges = 0;
  let lookupCalls = 0;
  const state = () => "drive." + (exchanges ? "b" : "a").repeat(32);
  const f = fixture(t,{lookup:(route,body)=>{
    if (route === base+"/connect") return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state()};
    if (route.startsWith(base+"/callback?")) {
      assert.equal(new URL(route,"http://localhost").searchParams.get("state"),state());
      exchanges++;
      return {ok:true};
    }
    if (route === base+"/callback-receipt") {
      const expected = "drive." + (exchanges===1 ? "a" : "b").repeat(32);
      assert.deepEqual(body,{state_hash:createHash("sha256").update(expected).digest("hex")});
      return {status:"committed",authorization_id:"fixture-drive-"+exchanges,drive_content:false};
    }
    if (route === endpoint) {
      assert.deepEqual(body,{name:filename,...(exchanges && {authorization_id:"fixture-drive-"+exchanges})});
      return ++lookupCalls < 3 ? {state:"reconnect",...(lookupCalls === 2 && {authorization_changed:true})} :
        {state:"ok",complete:true,ids:[fileId]};
    }
  }});
  const original = await f.send(direct);
  const {token} = f.recovery(original.task.id);
  const paused = await f.resume(token,1,true);
  assert.equal(paused.task.state,"unverified");
  assert.ok(paused.text.includes("recovery="+token));
  assert.doesNotMatch(paused.text,new RegExp(fileId));
  assert.equal(f.recovery(original.task.id).continuation,null);
  const completed = await f.resume(token,2,true);
  assert.ok(completed.text.includes(fileLink));
  assert.equal(completed.task.session,original.task.session);
  assert.equal(f.admissions().length,0);
  assert.equal(exchanges,2);
});

test("verified Drive metadata joins Gmail and Calendar results on the original mixed request",async t=>{
  const mixed = 'Run a read-only check. Search my primary Gmail for the Cedar renewal quote and search my primary Google Drive account for a file named exactly "' +
    filename + '". Check my Google Calendar for tomorrow separately.';
  const f = fixture(t,{lookup:exactNative([fileId]),message:email + " " + calendar});
  const result = await f.send(mixed,true);
  assert.equal(result.task.state,"success");
  assert.ok(result.text.includes(email));
  assert.ok(result.text.includes(calendar));
  assert.ok(result.text.includes(filename));
  assert.ok(result.text.includes(fileLink));
  assert.deepEqual(f.exactReads(),[expectedRead]);
  const [admission] = f.admissions();
  assert.equal(f.admissions().length,1);
  assert.equal(admission.route,"/api/chat/stream");
  assert.ok(f.calls.indexOf(f.exactReads()[0]) < f.calls.indexOf(admission),"The Drive receipt must exist before model admission");
  assert.equal(admission.body.personal_drive_exact_lookup,true);
  assert.ok(admission.body.message.includes(mixed));
  assert.ok(admission.body.message.includes(filename));
  assert.ok(admission.body.message.includes(fileId),"The admitted synthesis includes the verified Drive candidate");
});

test("a primary-only lookup preserves the normal cross-account path when the owner did not name an account",async t=>{
  const driveAccounts = [{id:"google-drive-"+"a".repeat(32),connected:true}];
  const f = fixture(t,{lookup:exactNative([]),driveAccounts});
  assert.equal((await f.send(direct)).text,ordinaryResult);
  assert.deepEqual(f.exactReads(),[]);
  assert.equal(f.admissions().length,1);
  assert.equal(f.admissions()[0].body.personal_drive_exact_lookup,undefined);
});

test("a broad, ambiguous, or content-reading command does not use the metadata shortcut",async t=>{
  const prompts = [
    "Find the latest renewal worksheet in Google Drive and send me its link.",
    'Search Google Drive for a file named exactly "'+filename+'" or "Renewal Draft.pdf" and send me its link.',
    'Find the file named exactly "'+filename+'" in Google Drive and summarize its contents.',
    'Do not search my primary Google Drive account for a file named exactly "'+filename+'". Check my Google Calendar for tomorrow.',
    'Compare the file contents against the Gmail renewal quote, then find the file named exactly "'+filename+'" in Google Drive.',
  ];
  for (const prompt of prompts) await t.test(prompt,async t=>{
    const f = fixture(t,{lookup:exactNative([fileId])});
    const result = await f.send(prompt);
    assert.equal(result.text,ordinaryResult);
    assert.deepEqual(f.exactReads(),[]);
    assert.equal(f.admissions().length,1);
    assert.equal(f.admissions()[0].route,"/api/chat/stream");
    assert.equal(f.admissions()[0].body.personal_drive_exact_lookup,undefined);
  });
});
