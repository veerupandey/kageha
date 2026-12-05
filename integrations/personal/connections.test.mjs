import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, notice, receive } from "./assistant.mjs";
import { connectionRecovery, connectionStatus, deskConnections, reconcileGoogleCallback } from "./connections.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";

const origin = "https://desk.example";
const providers = [["google-drive","Google Drive"],["zoho-mail","Zoho Mail"]];
const notFound = () => { throw Object.assign(Error("not found"),{status:404}); };
const done = message => ({events:[{kind:"done",payload:{message,status:"success"}}],next_after:1});
const recoveredRead = (connector,message) => ({events:[{
  kind:"tool_card",turn_id:"continued",tool_card:{name:"integration_read",status:"done",
    personal_connector_read:{connector,account:connector,key:"a".repeat(64)},
    ...(connector === "gmail" && {connectorOutcome:{connector,state:"ok",operation:"search"}}),
    result_preview:JSON.stringify(connector === "gmail" ? {status:"ok",account:"gmail",data:{messages:[{id:"fixture"}]}}
      : {kind:"drive#fileList",files:[{id:"fixture",name:"Vendor quote"}]})},
},...done(message).events],next_after:2});
const unblocked = {configured:true,connected:true};
const committedCallback = (body,state,authorization,drive_content=false) => {
  assert.deepEqual(body,{state_hash:createHash("sha256").update(state).digest("hex")});
  return {status:"committed",authorization_id:authorization,drive_content};
};
const cfg = {hosted:{origin}};

test("Personal email settings use the linked home workspace", async t => {
  const db = journal(":memory:");
  t.after(()=>db.close());
  const calls = [];
  const emailApi = async (path, body) => {
    calls.push([path,body]);
    return {state:body?.op==="pause"?"paused":"enabled"};
  };
  const settings = {hosted:{origin,instance:"http://127.0.0.1:1",token:"fixture-hosted-token-with-adequate-length"}};
  const desk = hostedDesk(db, settings, () => assert.fail("Used the separate Personal backend"), null, undefined, emailApi);
  assert.deepEqual(await desk.owner({op:"email_commands"}),{state:"enabled"});
  assert.deepEqual(await desk.owner({op:"email_commands",change:{op:"pause"}}),{state:"paused"});
  await assert.rejects(desk.owner({op:"email_commands",change:{op:"send"}}),/Invalid email command setting/);
  assert.deepEqual(calls,[
    ["/api/email-commands",undefined],
    ["/api/email-commands",{op:"pause"}],
  ]);
});

async function until(check) {
  for (let i=0;i<120;i++) {
    const value = check();
    if (value) return value;
    await pause(10);
  }
  assert.fail("Recovery did not settle");
}

test("phone retry continues a quoted account scope without creating a new task", async t => {
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,true);
  const settings = {ownerPhone:"owner",hosted:{...cfg.hosted,token:"fixture-hosted-token-with-adequate-length",instance:"http://127.0.0.1:1"}};
  const gmail = "gmail-" + "d".repeat(32);
  const accountPath = "/api/integrations/gmail/accounts/" + gmail;
  let ready = false;
  const calls = [], admissions = [];
  const api = async (route,body) => {
    calls.push(route);
    if (route === accountPath) return {configured:true,connected:ready};
    if (route === "/api/permissions") return {};
    if (route.includes("/requests/")) return notFound();
    if (route === "/api/chat/connector-recovery") {
      admissions.push(body);
      return {turn_id:"continued"};
    }
    if (route.includes("turn_id=continued")) return done("The work account has the CAD 72 receipt.");
    assert.fail(route);
  };
  const desk = hostedDesk(db,settings,api);
  const seed = (channel,session,connector,account) => {
    const text = "Find the vendor receipt in " + connector;
    const {id} = db.prepare(`INSERT INTO tasks(request,text,channel,state,session,turn)
      VALUES(?,?,?,'unverified',?,'blocked') RETURNING id`).get(session,text,channel,session);
    const saved = connectionRecovery(db,id,connector,account);
    notice(db,"result:"+id,channel,"Access needed for this request.");
    desk.messageReceipt({id:"result:"+id,state:"delivered",receipt:session});
    return {id,token:saved.token};
  };
  const first = seed("imessage","work-gmail","gmail",gmail);
  const other = seed("imessage","home-gmail","gmail","gmail");
  const drive = seed("whatsapp","whatsapp-drive","google-drive","google-drive");
  const saved = token => db.prepare("SELECT * FROM personal_connection_waits WHERE token=?").get(token);
  const inbound = (id,text,reply)=>desk.inbox({id,text,reply,sender:"owner"});
  await inbound("ambiguous","I’ve reconnected Gmail. Try again.");
  assert.equal(saved(first.token).requested,0);
  assert.equal(saved(other.token).requested,0);
  assert.match(db.prepare("SELECT text FROM outbox WHERE id='ack:linq:ambiguous'").get().text,/more than one saved lookup/);

  await desk.whatsappInbox({id:"wa-self:drive-resume",text:"Signed into Google Drive."});
  assert.equal(saved(drive.token).requested,1);
  db.prepare("UPDATE personal_connection_recovery SET requested=0 WHERE task=?").run(drive.id);
  await inbound("quoted","Try again now","work-gmail");
  await inbound("quoted","Try again now","work-gmail");
  assert.equal(saved(first.token).requested,1);
  assert.equal(saved(other.token).requested,0);
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id='ack:linq:quoted'").get().n,1);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,3);
  assert.deepEqual(calls,[]);

  const tick = worker(db,api,assert.fail,settings);
  tick();
  await until(()=>calls.length===1);
  assert.equal(saved(first.token).continuation,null);
  assert.equal(admissions.length,0);
  ready = true;
  await inbound("retry-ready","Resume","work-gmail");
  tick();
  const child = await until(()=>saved(first.token).continuation);
  await inbound("already-running","Try again","work-gmail");
  assert.match(db.prepare("SELECT text FROM outbox WHERE id='ack:linq:already-running'").get().text,/already continuing/);
  tick();
  await until(()=>db.prepare("SELECT state FROM tasks WHERE id=?").get(child)?.state==="success");
  assert.equal(admissions.length,1);
  assert.equal(admissions[0].session_id,"work-gmail");
  assert.equal(admissions[0].personal_connector_account,gmail);
  assert.match(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+child).text,/CAD 72/);
  assert.equal(saved(other.token).continuation,null);
});

test("Calendar preflight recognizes a secondary account and lets the native read select it", async () => {
  const status = await connectionStatus(async () => ({
    configured:true,connected:false,accounts:[{id:"google-calendar-"+"a".repeat(32),connected:true}],
  }),"google-calendar");
  assert.equal(status.otherAccountsPresent,true);
});

test("iMessage and WhatsApp provide the private connection link and skip the model while a named connector needs setup", async () => {
  for (const [name,label] of providers) {
    for (const channel of ["imessage","whatsapp"]) {
      const db = journal(":memory:");
      try {
        initActions(db);
        const id = channel === "imessage" ? "linq:" : "wa-self:";
        const expected = origin + "/personal/#connection=" + name;
        const sent = receive(db,{id:id+"connect",channel,text:"Connect " + label,connectionOrigin:origin});
        assert.ok(sent.includes(expected));
        assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,0);
        receive(db,{id:id+"lookup",channel,text:"Search " + label + " for fixture"});
        const task = db.prepare("SELECT * FROM tasks").get();
        await advance(db,task,async route=>{
          assert.equal(route,name==="google-drive" ? "/api/integrations/google-drive" : "/api/extensions/settings/zoho-mail");
          return {configured:true,connected:false,status:"needs_setup"};
        },assert.fail,{hosted:{origin}});
        const result = db.prepare("SELECT channel,text FROM outbox WHERE id=?").get("result:"+task.id);
        assert.equal(result.channel,channel);
        assert.ok(result.text.includes(expected));
      } finally { db.close(); }
    }
  }
});

test("a direct Gmail search with no readable grant gives one private reconnect link before model admission", async t => {
  for (const [channel, id] of [["imessage","linq:gmail-search"],["whatsapp","wa-self:gmail-search"]]) {
    await t.test(channel, async () => {
      const db = journal(":memory:");
      try {
        initActions(db);
        receive(db,{id,channel,text:"Search Gmail for the fixture receipt"});
        const task = db.prepare("SELECT * FROM tasks").get();
        const calls = [];
        await advance(db,task,async route => {
          calls.push(route);
          assert.equal(route,"/api/integrations/gmail");
          return {configured:true,connected:false,needs_verification:true,accounts:[]};
        },assert.fail,cfg);

        assert.deepEqual(calls,["/api/integrations/gmail"]);
        const result = db.prepare("SELECT channel,text FROM outbox WHERE id=?").get("result:"+task.id);
        const saved = db.prepare("SELECT connector,token,continuation FROM personal_connection_recovery WHERE task=?").get(task.id);
        assert.equal(result.channel,channel);
        assert.equal(saved.connector,"gmail");
        assert.equal(saved.continuation,null);
        const link = origin+"/personal/#connection=gmail&recovery="+saved.token;
        assert.deepEqual(result.text.match(/https:\/\/[^\s]+/g),[link]);
        const queuedLinks = db.prepare("SELECT text FROM outbox WHERE channel=?").all(channel)
          .flatMap(row => row.text.match(/https:\/\/[^\s]+/g) || []);
        assert.deepEqual(queuedLinks,[link]);
        const final = db.prepare("SELECT state,session,turn FROM tasks WHERE id=?").get(task.id);
        assert.equal(final.state,"unverified");
        assert.equal(final.session,null);
        assert.equal(final.turn,null);
      } finally { db.close(); }
    });
  }
});

test("a direct Calendar lookup saves the disabled API lookup without a model call or reconnect link", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  receive(db,{id:"linq:calendar-disabled",channel:"imessage",text:"Check Google Calendar for Wednesday"});
  const task = db.prepare("SELECT * FROM tasks").get();
  const calls = [];
  await advance(db,task,async route => {
    calls.push(route);
    assert.equal(route,"/api/integrations/google-calendar");
    return {...unblocked,read_access:{state:"provider_disabled",checkedAt:Date.now()}};
  },assert.fail,cfg);

  assert.deepEqual(calls,["/api/integrations/google-calendar"]);
  const [saved] = db.prepare("SELECT task,connector,provider_disabled,calendar_outage,continuation FROM personal_connection_waits WHERE retired=0").all();
  assert.deepEqual({...saved},{task:task.id,connector:"google-calendar",provider_disabled:1,calendar_outage:1,continuation:null});
  const final = db.prepare("SELECT state,session,turn FROM tasks WHERE id=?").get(task.id);
  assert.equal(final.state,"unverified");
  assert.equal(final.session,null);
  assert.equal(final.turn,null);
  const result = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text;
  assert.match(result,/Google Calendar read access is unavailable because its Google Cloud API is disabled\./);
  assert.match(result,/Retry Calendar lookup/i);
  assert.ok(db.prepare("SELECT text FROM outbox").all().every(row => !row.text.includes("#connection=")));
});

test("a disabled Calendar API stays visible beside completed work after the gateway restarts", async t => {
  for (const partial of [false,true]) {
    await t.test(partial ? "another Calendar account succeeded" : "Calendar was blocked", async t => {
      const dir = mkdtempSync(join(tmpdir(),"personal-calendar-limit-"));
      const filename = join(dir,"journal.sqlite");
      let db = journal(filename);
      t.after(() => { db.close(); rmSync(dir,{recursive:true,force:true}); });
      configureContinuity(db,"imessage");
      receive(db,{id:"linq:calendar-limit",channel:"imessage",text:"Check the deadline in Google Calendar and read the vendor quote in Gmail."});
      const task = () => db.prepare("SELECT * FROM tasks").get();
      let terminal = false;
      const findings = partial ? "The work calendar has the Friday deadline, and Gmail confirms CAD 72." : "Gmail confirms CAD 72.";
      const api = async route => {
        if (route.startsWith("/api/integrations/")) return unblocked;
        if (route === "/api/sessions") return {session_id:"calendar-limited"};
        if (route.includes("/requests/")) return notFound();
        if (route === "/api/permissions") return {};
        if (route === "/api/chat/stream") return {turn_id:"calendar-limited-turn"};
        assert.match(route,/\/events\?/);
        if (terminal) {
          assert.match(route,/after_sequence=2/);
          return done(findings);
        }
        return {events:[{kind:"tool_card",tool_card:{name:"integration_read",status:partial ? "done" : "blocked",
          connectorOutcome:{connector:"google-calendar",state:"provider_disabled",partial}}}],next_after:2};
      };
      await advance(db,task(),api,assert.fail,cfg);
      db.close();
      db = journal(filename);
      configureContinuity(db,"imessage");
      terminal = true;
      await advance(db,task(),api,assert.fail,cfg);
      assert.equal(task().state,"unverified");
      const text = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task().id).text;
      assert.match(text,/Google Cloud API is disabled/);
      if (partial) assert.match(text,/one or more Google Calendar accounts/);
      assert.ok(text.includes(findings));
      assert.doesNotMatch(text,/#connection=/);
      assert.equal(db.prepare("SELECT count(*) n FROM personal_connection_waits").get().n,0);
    });
  }
});

test("disconnected Gmail keeps other source evidence and the matching callback resumes only one Gmail read after restart", async t => {
  const dir = mkdtempSync(join(tmpdir(),"personal-gmail-recovery-"));
  const filename = join(dir,"journal.sqlite");
  let db = journal(filename);
  t.after(() => { db.close(); rmSync(dir,{recursive:true,force:true}); });
  initActions(db);
  configureContinuity(db,"imessage");
  const text = "Find the vendor quote in Google Drive, check the delivery deadline in Google Calendar, and summarize the reply in Gmail.";
  receive(db,{id:"linq:gmail-mixed",channel:"imessage",text});
  const original = db.prepare("SELECT * FROM tasks").get();
  const gmail = "/api/integrations/gmail";
  const state = "gmail."+"a".repeat(32);
  const authorization = "fixture-authorization-primary-gmail";
  const evidence = "Google Drive confirms CAD 72. Google Calendar shows Friday at 4:00 PM.";
  let ready = false;
  const admitted = [];
  const callbacks = [];
  const redeemed = new Set();
  let sessions = 0;
  const api = async (route, body) => {
    if (route === "/api/integrations/google-drive" || route === "/api/integrations/google-calendar") return unblocked;
    if (route === gmail) return {configured:true,connected:ready,needs_verification:!ready,accounts:[]};
    if (route === gmail+"/connect") return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state};
    if (route.startsWith(gmail+"/callback?")) {
      const callbackState = new URLSearchParams(route.split("?")[1]).get("state");
      callbacks.push(callbackState);
      if (redeemed.has(callbackState)) throw Object.assign(Error("OAuth code already used"),{status:409});
      redeemed.add(callbackState);
      if (callbackState === state) ready = true;
      return {};
    }
    if (route === gmail+"/callback-receipt") {
      assert.equal(ready,true);
      return committedCallback(body,state,authorization);
    }
    if (route === "/api/sessions") {
      sessions += 1;
      return {session_id:"gmail-mixed-session"};
    }
    if (route.includes("/requests/")) return notFound();
    if (route === "/api/permissions") return {};
    if (route.startsWith("/api/chat/")) {
      admitted.push({route,...body});
      return {turn_id:admitted.length === 1 ? "mixed" : "continued"};
    }
    if (route.includes("turn_id=mixed")) return done(evidence);
    if (route.includes("turn_id=continued")) return recoveredRead("gmail","Gmail confirms the vendor accepted the quote.");
    assert.fail(route);
  };

  await advance(db,original,api,assert.fail,cfg);
  assert.equal(admitted.length,1);
  assert.equal(admitted[0].route,"/api/chat/stream");
  assert.match(admitted[0].message,/Gmail is unavailable.*Complete the independent parts/s);
  const originalWork = workRun(db,original.id);
  const result = () => db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+original.id).text;
  const saved = () => db.prepare("SELECT * FROM personal_connection_recovery WHERE task=?").get(original.id);
  assert.ok(result().includes(evidence));
  const recovery = saved().token;
  assert.equal(saved().connector,"gmail");
  assert.deepEqual(result().match(/https:\/\/[^\s]+/g),[origin+"/personal/#connection=gmail&recovery="+recovery]);
  await deskConnections(api,{op:"connect",connection:"gmail",recovery},db);
  const callback = {op:"google_callback",connection:"gmail",state,code:"fixture"};
  const unrelatedState = "gmail."+"b".repeat(32);
  assert.equal((await deskConnections(api,{...callback,state:unrelatedState,code:"unrelated"},db)).resume_requested,false);
  assert.equal((await deskConnections(api,callback,db)).resume_requested,true);
  assert.deepEqual(callbacks,[unrelatedState,state]);
  assert.equal((await deskConnections(api,callback,db)).resume_requested,false);
  db.close();

  db = journal(filename);
  configureContinuity(db,"imessage");
  assert.equal((await deskConnections(api,callback,db)).resume_requested,false);
  assert.deepEqual(callbacks,[unrelatedState,state]);
  const tick = worker(db,api,assert.fail,cfg);
  tick();
  const child = await until(() => saved().continuation);
  tick();
  await until(() => db.prepare("SELECT state FROM tasks WHERE id=?").get(child)?.state === "success");
  await deskConnections(api,{op:"resume_connection",connection:"gmail",recovery},db);
  tick();
  assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,2);
  assert.equal(admitted.length,2);
  assert.equal(sessions,1);
  const continuation = admitted[1];
  assert.equal(continuation.route,"/api/chat/connector-recovery");
  assert.equal(continuation.session_id,admitted[0].session_id);
  assert.equal(continuation.personal_connector_recovery,"gmail");
  assert.equal(continuation.personal_connector_account,"gmail");
  assert.equal(continuation.personal_connector_authorization_id,authorization);
  assert.match(continuation.message,/Reuse findings already obtained/);
  assert.equal(workRun(db,child).id,originalWork.id);
  assert.ok(result().includes(evidence));
  assert.match(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+child).text,/Gmail confirms the vendor accepted the quote/);
});

test("ordinary Gmail search can use a ready secondary account when the primary grant has expired", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  receive(db,{id:"linq:gmail-secondary",channel:"imessage",text:"Search Gmail for the fixture receipt"});
  const task = db.prepare("SELECT * FROM tasks").get();
  const reads = [];
  let statusChecks = 0;
  const api = async (route,body) => {
    if (route === "/api/integrations/gmail") {
      statusChecks += 1;
      return {configured:true,connected:false,needs_verification:true,
        accounts:[{id:"gmail-"+"a".repeat(32),label:"Work",connected:true,needs_verification:false}]};
    }
    if (route === "/api/sessions") return {session_id:"gmail-secondary-session"};
    if (route.includes("/requests/")) return notFound();
    if (route === "/api/permissions") return {};
    if (route === "/api/chat/stream") { reads.push(body); return {turn_id:"secondary"}; }
    if (route.includes("turn_id=secondary")) return done("The receipt is in your Work Gmail account.");
    assert.fail(route);
  };
  await advance(db,task,api,assert.fail,cfg);
  assert.equal(statusChecks,1);
  assert.equal(reads.length,1);
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(task.id).state,"success");
  assert.equal(db.prepare("SELECT count(*) n FROM personal_connection_recovery").get().n,0);
  const result = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text;
  assert.match(result,/Work Gmail account/);
  assert.doesNotMatch(result,/#connection=gmail/);
});

test("a native blocked Gmail read reconnects the exact secondary account in the same topic", async t => {
  for (const block of ["disconnected","needs_verification"]) {
    await t.test(block, async () => {
      const db = journal(":memory:");
      try {
        initActions(db);
        configureContinuity(db,"imessage");
        const label = "Vendor receipts";
        receive(db,{id:"linq:gmail-topic",channel:"imessage",text:"Summarize the vendor quote in Google Drive.",
          topicChoice:{work:null,label,reason:"new"}});
        const original = db.prepare("SELECT * FROM tasks").get();
        const gmail = "/api/integrations/gmail";
        const account = "gmail-"+"d".repeat(32);
        const secondary = gmail+"/accounts/"+account;
        const state = account+"."+"e".repeat(32);
        const authorization = "fixture-authorization-secondary-gmail";
        let ready = false, primaryChecks = 0, secondaryChecks = 0;
        const connect = [];
        const admitted = [];
        const api = async (route,body) => {
          if (route === "/api/integrations/google-drive") return unblocked;
          if (route === gmail) {
            primaryChecks += 1;
            return {...unblocked,connected:block !== "disconnected",email:"home@example.test",
              accounts:[{id:account,label:"Work",connected:ready}]};
          }
          if (route === secondary) {
            secondaryChecks += 1;
            return {configured:true,connected:ready,needs_verification:!ready,email:"work@example.test"};
          }
          if (route.endsWith("/connect")) {
            connect.push(route);
            assert.equal(route,secondary+"/connect");
            return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state};
          }
          if (route.startsWith(gmail+"/callback?")) {
            assert.equal(new URLSearchParams(route.split("?")[1]).get("state"),state);
            ready = true;
            return {};
          }
          if (route === secondary+"/callback-receipt") {
            assert.equal(ready,true);
            return committedCallback(body,state,authorization);
          }
          if (route === "/api/sessions") return {session_id:"gmail-account-topic"};
          if (route.includes("/requests/")) return notFound();
          if (route === "/api/permissions") return {};
          if (route.startsWith("/api/chat/")) {
            admitted.push({route,...body});
            return {turn_id:["seed","blocked","continued"][admitted.length-1]};
          }
          if (route.includes("turn_id=seed")) return done("The Drive quote is CAD 72.");
          if (route.includes("turn_id=blocked")) return {events:[
            {kind:"tool_card",tool_card:{name:"integration_read",status:"blocked",
              connectorOutcome:{connector:"gmail",state:block,account}}},
            ...done("I could not read the Work mailbox.").events,
          ],next_after:2};
          if (route.includes("turn_id=continued")) return done("The Work mailbox receipt confirms CAD 72.");
          assert.fail(route);
        };
        await advance(db,original,api,assert.fail,cfg);
        const work = workRun(db,original.id);
        receive(db,{id:"linq:gmail-topic-followup",channel:"imessage",text:"Find the receipt in my Work Gmail account.",
          topicChoice:{work:work.id,label,reason:"classified"}});
        const blocked = db.prepare("SELECT * FROM tasks ORDER BY id DESC LIMIT 1").get();
        assert.equal(workRun(db,blocked.id).id,work.id);
        await advance(db,blocked,api,assert.fail,cfg);
        assert.equal(admitted[1].route,"/api/chat/stream");
        assert.equal(admitted[1].session_id,admitted[0].session_id);
        assert.equal(primaryChecks,1);
        const saved = () => db.prepare("SELECT * FROM personal_connection_recovery WHERE task=?").get(blocked.id);
        const recovery = saved().token;
        const reply = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+blocked.id).text;
        assert.deepEqual(reply.match(/https:\/\/[^\s]+/g),[origin+"/personal/#connection=gmail&recovery="+recovery]);

        const tick = worker(db,api,assert.fail,cfg);
        await deskConnections(api,{op:"resume_connection",connection:"gmail",recovery},db);
        tick();
        await until(() => secondaryChecks === 1);
        assert.equal(saved().continuation,null);
        assert.equal(primaryChecks,1);
        assert.equal(admitted.length,2);

        await deskConnections(api,{op:"connect",connection:"gmail",recovery},db);
        assert.deepEqual(connect,[secondary+"/connect"]);
        assert.equal((await deskConnections(api,{op:"google_callback",connection:"gmail",state,code:"fixture"},db)).resume_requested,true);
        tick();
        const child = await until(() => saved().continuation);
        tick();
        await until(() => db.prepare("SELECT state FROM tasks WHERE id=?").get(child)?.state === "success");
        assert.equal(primaryChecks,1);
        assert.equal(secondaryChecks,2);
        assert.equal(admitted.length,3);
        const continuation = admitted[2];
        assert.equal(continuation.route,"/api/chat/connector-recovery");
        assert.equal(continuation.session_id,admitted[0].session_id);
        assert.equal(continuation.personal_connector_recovery,"gmail");
        assert.equal(continuation.personal_connector_account,account);
        assert.equal(continuation.personal_connector_authorization_id,authorization);
        assert.equal(workRun(db,child).id,work.id);
      } finally { db.close(); }
    });
  }
});

test("the owner desk uses native Google OAuth and only the dedicated Zoho settings API", async () => {
  const calls = [];
  const api = async (route,body,method) => {
    calls.push({route,body,method});
    return route.endsWith("/connect") ? {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state=drive.fixture"} : {};
  };
  await deskConnections(api,{op:"connect",connection:"google-drive"});
  assert.equal(calls.at(-1).route,"/api/integrations/google-drive/connect");
  await deskConnections(api,{op:"google_callback",connection:"google-drive",state:"drive."+"x".repeat(32),code:"fixture"});
  assert.match(calls.at(-1).route,/^\/api\/integrations\/google-drive\/callback\?/);
  await assert.rejects(deskConnections(api,{op:"google_callback",connection:"gmail",state:"drive."+"x".repeat(32),code:"fixture"}));
  await deskConnections(api,{op:"save_connection",connection:"zoho-mail",revision:2,enabled:true,values:{region:"ca"},url:"ignored"});
  assert.deepEqual(calls.at(-1),{route:"/api/extensions/settings/zoho-mail",body:{revision:2,enabled:true,values:{region:"ca"}},method:"PUT"});
  await assert.rejects(deskConnections(api,{op:"save_connection",connection:"another-extension"}));
});

test("the owner desk exposes only the selected Google read check and safe cached status", async () => {
  const checkedAt=Date.now();
  const calls=[];
  const api=async(route,body)=>{
    calls.push({route,body});
    const access={state:"provider_disabled",checkedAt,privateProviderText:"hidden"};
    return route.endsWith("/check-access") ? access
      : {configured:true,connected:true,read_access:access};
  };
  assert.deepEqual(await deskConnections(api,{op:"check_connection_access",connection:"google-calendar"}),
    {access:{state:"provider_disabled",checkedAt}});
  assert.deepEqual(calls,[{route:"/api/integrations/google-calendar/check-access",body:{}}]);
  calls.length=0;
  const {connections}=await deskConnections(api,{op:"connections"});
  assert.deepEqual(connections.find(row=>row.name==="google-calendar").readAccess,{state:"provider_disabled",checkedAt});
  assert.ok(calls.every(call=>!call.route.endsWith("/check-access")));
  assert.equal(connections.find(row=>row.name==="zoho-mail").readAccess,undefined);
  await assert.rejects(deskConnections(api,{op:"check_connection_access",connection:"zoho-mail"}),{status:400});
  await assert.rejects(deskConnections(async()=>({state:"untrusted",checkedAt}),{op:"check_connection_access",connection:"gmail"}),{status:502});
});

test("mixed-source work preserves its Gmail result and one matching OAuth callback resumes the saved read after restart", async t => {
  const dir = mkdtempSync(join(tmpdir(),"personal-recovery-"));
  t.after(() => rmSync(dir,{recursive:true,force:true}));
  const filename = join(dir,"journal.sqlite");
  let db = journal(filename);
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db,"imessage");
  const text = "Find the quote in Google Drive and summarize the vendor email from Gmail.";
  receive(db,{id:"linq:mixed",channel:"imessage",text});
  const original = db.prepare("SELECT * FROM tasks").get();
  const state = "drive."+"a".repeat(32);
  const authorization = "fixture-authorization-primary-drive";
  let ready = false;
  const admitted = [];
  const api = async (route,body) => {
    if (route === "/api/integrations/google-drive") return {configured:true,connected:ready};
    if (route === "/api/integrations/gmail") return unblocked;
    if (route === "/api/integrations/google-drive/connect") return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state};
    if (route.startsWith("/api/integrations/google-drive/callback?")) {
      assert.equal(new URLSearchParams(route.split("?")[1]).get("state"),state);
      ready = true;
      return {};
    }
    if (route === "/api/integrations/google-drive/callback-receipt") {
      assert.equal(ready,true);
      return committedCallback(body,state,authorization);
    }
    if (route === "/api/sessions") return {session_id:"mixed-session"};
    if (route.includes("/requests/")) return notFound();
    if (route === "/api/permissions") return {};
    if (route.startsWith("/api/chat/")) {
      admitted.push({route,...body});
      return {turn_id:admitted.length===1?"first":"continued"};
    }
    if (route.includes("turn_id=first")) return done("Gmail confirms the vendor quoted $72.");
    if (route.includes("turn_id=continued")) return recoveredRead("google-drive","I found the saved quote.");
    assert.fail(route);
  };
  await advance(db,original,api,assert.fail,cfg);
  assert.equal(admitted.length,1);
  assert.equal(admitted[0].route,"/api/chat/stream");
  assert.match(admitted[0].message,/Gmail.*\n\nGoogle Drive is unavailable/s);
  assert.match(admitted[0].message,/Complete the independent parts/);
  const result = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+original.id).text;
  assert.match(result,/Gmail confirms the vendor quoted \$72\./);
  const [token] = result.match(/[0-9a-f-]{36}/i);
  await assert.rejects(deskConnections(api,{op:"resume_connection",connection:"zoho-mail",recovery:token},db));
  const anotherOwner = journal(":memory:");
  try {
    await assert.rejects(deskConnections(api,{op:"resume_connection",connection:"google-drive",recovery:token},anotherOwner));
  } finally { anotherOwner.close(); }
  await deskConnections(api,{op:"connect",connection:"google-drive",recovery:token},db);
  const callback = {op:"google_callback",connection:"google-drive",state,code:"fixture"};
  assert.equal((await deskConnections(api,callback,db)).resume_requested,true);
  assert.equal((await deskConnections(api,callback,db)).resume_requested,false);
  db.close();

  db = journal(filename);
  configureContinuity(db,"imessage");
  const tick = worker(db,api,assert.fail,cfg);
  const recovered = () => db.prepare("SELECT * FROM personal_connection_recovery WHERE task=?").get(original.id);
  tick();
  const child = await until(() => recovered().continuation);
  tick();
  await until(() => db.prepare("SELECT state FROM tasks WHERE id=?").get(child)?.state === "success");
  await deskConnections(api,{op:"resume_connection",connection:"google-drive",recovery:token},db);
  tick();
  assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,2);
  assert.equal(admitted.length,2);
  assert.equal(admitted[1].session_id,admitted[0].session_id);
  assert.equal(admitted[1].route,"/api/chat/connector-recovery");
  assert.equal(admitted[1].personal_connector_recovery,"google-drive");
  assert.equal(admitted[1].personal_connector_account,"google-drive");
  assert.equal(admitted[1].personal_connector_authorization_id,authorization);
  assert.match(admitted[1].message,/Reuse findings already obtained/);
});

test("Drive file content recovery keeps other findings and resumes the exact granted account", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db,"imessage");
  receive(db,{id:"linq:drive-content",channel:"imessage",text:"Read the contract in Google Drive and find the delivery estimate in Gmail."});
  const original = db.prepare("SELECT * FROM tasks").get();
  const drive = "/api/integrations/google-drive";
  const account = "google-drive-" + "8".repeat(32);
  const state = account + "." + "a".repeat(32);
  const secondary = drive + "/accounts/" + account;
  const authorization = "fixture-authorization-drive-content";
  let contentAccess = false, scopeAsked = 0;
  const admitted = [];
  const api = async (route,body) => {
    if (route === secondary) return {configured:true,connected:true,content_access:contentAccess,email:"work@example.test",
      redirect_uri:origin+"/api/integrations/gmail/callback"};
    if (route === secondary + "/connect") {
      assert.deepEqual(body,{enable_drive_content:true}); scopeAsked++;
      return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state};
    }
    if (route.startsWith("/api/integrations/gmail/callback?")) {
      assert.equal(new URLSearchParams(route.split("?")[1]).get("state"),state);
      contentAccess = true; return {};
    }
    if (route === secondary+"/callback-receipt") {
      assert.equal(contentAccess,true);
      return committedCallback(body,state,authorization,true);
    }
    if (route === drive) return {...unblocked,content_access:true,email:"personal@example.test"};
    if (route === "/api/integrations/gmail") return unblocked;
    if (route.startsWith("/api/integrations/") || route === "/api/extensions/settings/zoho-mail") return {};
    if (route === "/api/sessions") return {session_id:"scoped-session"};
    if (route.includes("/requests/")) return notFound();
    if (route === "/api/permissions") return {};
    if (route.startsWith("/api/chat/")) {
      admitted.push({route,...body});
      return {turn_id:body.message === "What did the vendor email confirm?" ? "side-answer" : admitted.length===1?"first":"continued"};
    }
    if (route.includes("turn_id=first")) return {events:[
      {kind:"tool_card",tool_card:{name:"integration_read",status:"blocked",connectorOutcome:
        {connector:"google-drive",state:"content_access_required",account}}},
      ...done("Gmail says the estimate is seven days.").events,
    ],next_after:2};
    if (route.includes("turn_id=side-answer")) return done("The vendor email says seven days.");
    if (route.includes("turn_id=continued")) return done("The exact contract confirms the date.");
    assert.fail(route);
  };
  await advance(db,original,api,assert.fail,cfg);
  const result = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:" + original.id).text;
  assert.match(result,/Gmail says the estimate is seven days/);
  assert.match(result,/Allow read-only file contents in Google Drive here/);
  const [recovery] = result.match(/[0-9a-f-]{36}/i);
  const settings = {op:"connections",connection:"google-drive",recovery};
  const connected = (await deskConnections(api,settings,db)).connections.find(c=>c.name==="google-drive");
  assert.equal(connected.accountEmail,"work@example.test"); assert.equal(connected.contentAccess,false);
  const action = {op:"connect",connection:"google-drive",recovery};
  await assert.rejects(deskConnections(api,action,db),/needs read-only Drive file content access/);
  assert.equal(scopeAsked,0);
  await deskConnections(api,{...action,enable_drive_content:true},db);
  const work = workRun(db,original.id);
  receive(db,{id:"linq:side-answer",channel:"imessage",text:"What did the vendor email confirm?",
    topicChoice:{work:work.id,label:"Vendor quote",reason:"classified"}});
  const side = db.prepare("SELECT * FROM tasks ORDER BY id DESC LIMIT 1").get();
  assert.notEqual(side.id,original.id);
  assert.equal(workRun(db,side.id).run_revision,work.run_revision);
  assert.equal(workRun(db,original.id).current_task,side.id);
  await advance(db,side,api,assert.fail,cfg);
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(side.id).state,"success");
  const callback = {op:"google_callback",connection:"google-drive",state,code:"fixture"};
  await assert.rejects(deskConnections(api,{...callback,connection:"gmail"},db));
  assert.equal((await deskConnections(api,callback,db)).resume_requested,true);
  assert.equal((await deskConnections(api,callback,db)).resume_requested,false);
  const tick = worker(db,api,assert.fail,cfg);
  const recovered = () => db.prepare("SELECT continuation FROM personal_connection_recovery WHERE task=?").get(original.id);
  tick(); const child = await until(() => recovered().continuation);
  tick(); await until(() => db.prepare("SELECT state FROM tasks WHERE id=?").get(child)?.state === "success");
  assert.equal(scopeAsked,1); assert.equal(admitted.length,3);
  const continuation = admitted[2];
  assert.equal(continuation.route,"/api/chat/connector-recovery");
  assert.equal(continuation.personal_connector_account,account);
  assert.equal(continuation.personal_connector_authorization_id,authorization);
  assert.equal(continuation.session_id,admitted[0].session_id);
  assert.match(continuation.message,new RegExp(account));
});

test("a task's old sign-in stays retired after replacement, correction and a gateway restart", async t => {
  const dir = mkdtempSync(join(tmpdir(),"kageha-retired-signin-"));
  const file = join(dir,"gateway.sqlite");
  let db = journal(file);
  t.after(() => { db.close(); rmSync(dir,{recursive:true,force:true}); });
  const connector = "google-drive";
  const base = "/api/integrations/" + connector;
  const states = ["a","b","c","d"].map(letter=>"drive."+letter.repeat(32));
  const legacy = "drive."+"e".repeat(32);
  const requests = [];
  const callbacks = [];
  const receiptStates = [];
  const api = async (route, body) => {
    if (route === base + "/connect") {
      const state = states[requests.length];
      requests.push(body);
      return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state};
    }
    if (route === base+"/callback-receipt") {
      const state = callbacks.at(-1);
      receiptStates.push(state);
      assert.equal(state,states[2]);
      return committedCallback(body,state,"fixture-authorization-current-drive");
    }
    assert.ok(route.startsWith(base+"/callback?"),route);
    callbacks.push(new URLSearchParams(route.split("?")[1]).get("state"));
    return {ok:true};
  };
  function held(id, mode) {
    db.prepare(`INSERT INTO tasks(id,request,text,channel,session,state) VALUES(?,?,?,'imessage',?,'unverified')`)
      .run(id,"held-"+id,"Find a Drive inspection report.","inspection-session");
    return connectionRecovery(db,id,connector,connector,mode).token;
  }
  const signIn = (recovery, enable_drive_content) => deskConnections(api,{op:"connect",connection:connector,recovery,enable_drive_content},db);
  const finish = state => deskConnections(api,{op:"google_callback",connection:connector,state,code:"disposable-code"},db);
  const old = held(1,"content");
  db.prepare("UPDATE personal_connection_recovery SET oauth_state=? WHERE token=?").run(legacy,old);
  await signIn(old,true);
  await assert.rejects(finish(legacy),{status:409});
  await signIn(old,true);
  await assert.rejects(finish(states[0]),{status:409});
  db.prepare("UPDATE tasks SET state='cancelled' WHERE id=1").run();
  db.close();
  db = journal(file);
  await assert.rejects(finish(states[1]),{status:409});
  assert.deepEqual(callbacks,[]);
  const current = held(2,"metadata");
  await signIn(current,false);
  assert.deepEqual(await finish(states[2]),{connected:true,resume_requested:true});
  assert.deepEqual(await finish(states[2]),{connected:true,resume_requested:false});
  await signIn(undefined,false);
  assert.deepEqual(await finish(states[3]),{connected:true,resume_requested:false});
  assert.deepEqual(callbacks,states.slice(2));
  assert.deepEqual(receiptStates,[states[2]]);
  assert.deepEqual(requests,[{enable_drive_content:true},{enable_drive_content:true},{},{}]);
  assert.equal(db.prepare("SELECT requested FROM personal_connection_waits WHERE token=?").get(old).requested,0);
  assert.equal(db.prepare("SELECT requested FROM personal_connection_waits WHERE token=?").get(current).requested,1);
});

test("a secondary Drive reconnect rechecks the saved task after looking up its callback route", async t => {
  const db = journal(":memory:");
  t.after(()=>db.close());
  const connector = "google-drive";
  const account = connector + "-" + "a".repeat(32);
  const state = account + "." + "b".repeat(32);
  const route = "/api/integrations/" + connector + "/accounts/" + account;
  db.exec("INSERT INTO tasks(id,request,text,channel,session,state) VALUES(1,'fixture','Find my report.','imessage','inspection-session','unverified')");
  const recovery = connectionRecovery(db,1,connector,account).token;
  const lookup = Promise.withResolvers();
  const entered = Promise.withResolvers();
  let callbackRequests = 0;
  const api = async target => {
    if (target === route+"/connect") return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state};
    if (target === route) { entered.resolve(); return lookup.promise; }
    callbackRequests += 1;
    return {ok:true};
  };
  await deskConnections(api,{op:"connect",connection:connector,recovery,enable_drive_content:true},db);
  const completed = deskConnections(api,{op:"google_callback",connection:connector,state,code:"disposable-code"},db);
  const stale = assert.rejects(completed,{status:409});
  await entered.promise;
  db.exec("UPDATE tasks SET state='cancelled' WHERE id=1");
  lookup.resolve({redirect_uri:"https://fixture.example/api/integrations/gmail/callback"});
  await stale;
  assert.equal(callbackRequests,0);
});

test("only an exact live native receipt resumes a submitted Google sign-in after restart", async t => {
  for (const scenario of ["committed","absent","superseded","changed-work","wrong-drive-scope"]) {
    await t.test(scenario,async t => {
      const dir = mkdtempSync(join(tmpdir(),"kageha-signin-receipt-"));
      const file = join(dir,"gateway.sqlite");
      let db = journal(file);
      t.after(() => { db.close(); rmSync(dir,{recursive:true,force:true}); });
      const drive = scenario === "wrong-drive-scope";
      const connector = drive ? "google-drive" : "gmail";
      const state = (drive ? "drive." : "gmail.") + "a".repeat(32);
      const authorization = "fixture-authorization-lost-callback";
      const base = "/api/integrations/" + connector;
      const hash = createHash("sha256").update(state).digest("hex");
      db.exec("INSERT INTO tasks(id,request,text,channel,session,state) VALUES(1,'fixture','Find the document.','imessage','original-session','unverified')");
      const recovery = connectionRecovery(db,1,connector,connector,drive ? "metadata" : undefined).token;
      const signIn = async path => {
        if (path === base + "/connect") return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state};
        assert.ok(path.startsWith(base + "/callback?"));
        assert.deepEqual(db.prepare("SELECT state_hash FROM personal_connection_oauth_pending").all().map(row=>row.state_hash),[hash]);
        throw Object.assign(Error("Native response did not reach the gateway"),{status:502});
      };
      await deskConnections(signIn,{op:"connect",connection:connector,recovery},db);
      await assert.rejects(deskConnections(signIn,{op:"google_callback",connection:connector,state,code:"disposable-code"},db),{status:502});
      db.close();
      db = journal(file);
      const pending = db.prepare("SELECT check_after,expires FROM personal_connection_oauth_pending").get();
      let probes = 0;
      const receipt = async (path,body) => {
        assert.equal(path,base + "/callback-receipt");
        assert.deepEqual(body,{state_hash:hash});
        probes++;
        if (scenario === "changed-work") db.exec("UPDATE tasks SET state='cancelled' WHERE id=1");
        return scenario === "absent" || scenario === "superseded" ? {status:scenario} :
          {status:"committed",authorization_id:authorization,drive_content:drive};
      };
      await reconcileGoogleCallback(db,receipt,pending.check_after);
      // An absent receipt expires. An already final reconciliation is a no-op.
      await reconcileGoogleCallback(db,receipt,pending.expires);
      assert.equal(probes,scenario === "absent" ? 2 : 1);
      assert.equal(db.prepare("SELECT count(*) n FROM personal_connection_oauth_pending").get().n,0);
      const saved = db.prepare("SELECT requested,continuation FROM personal_connection_waits WHERE token=?").get(recovery);
      assert.deepEqual({...saved},{requested:Number(scenario === "committed"),continuation:null});
      assert.equal(db.prepare("SELECT authorization FROM personal_connection_oauth_grants WHERE token=?").get(recovery)?.authorization,
        scenario === "committed" ? authorization : undefined);
      assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,1);
    });
  }
});

test("a mixed task resumes only the latest sign-in for its exact blocked account", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db,"imessage");
  receive(db,{id:"linq:overlapping-reconnect",channel:"imessage",
    text:"Find the quote in Google Drive and confirm the receipt in Work Gmail."});
  const original = db.prepare("SELECT * FROM tasks").get();
  const gmail = "/api/integrations/gmail";
  const account = "gmail-" + "d".repeat(32);
  const anotherAccount = "gmail-" + "e".repeat(32);
  const secondary = gmail + "/accounts/" + account;
  const staleState = account + "." + "a".repeat(32);
  const currentState = account + "." + "b".repeat(32);
  const authorization = "fixture-authorization-current-work-gmail";
  const wrongState = anotherAccount + "." + "c".repeat(32);
  const urlFor = state => "https://accounts.google.com/o/oauth2/v2/auth?state=" + state;
  const delayed = Promise.withResolvers();
  let signIns = 0, redeemed = 0;
  const admissions = [];
  const api = async (route,data) => {
    if (route === gmail || route === "/api/integrations/google-drive") return unblocked;
    if (route === secondary) return {...unblocked,connected:redeemed === 1};
    if (route === secondary + "/connect") {
      signIns += 1;
      if (signIns === 1) return delayed.promise;
      return {authorization_url:urlFor(signIns === 2 ? currentState : wrongState)};
    }
    if (route.startsWith(gmail + "/callback?")) {
      assert.equal(new URLSearchParams(route.split("?")[1]).get("state"),currentState);
      redeemed += 1;
      return {ok:true};
    }
    if (route === secondary+"/callback-receipt") {
      assert.equal(redeemed,1);
      return committedCallback(data,currentState,authorization);
    }
    if (route === "/api/sessions") return {session_id:"mixed-account"};
    if (route.includes("/requests/")) return notFound();
    if (route === "/api/permissions") return {};
    if (route.startsWith("/api/chat/")) {
      admissions.push({route,...data});
      return {turn_id:admissions.length === 1 ? "initial" : "continuation"};
    }
    if (route.includes("turn_id=initial")) return {events:[
      {kind:"tool_card",tool_card:{name:"integration_read",status:"blocked",connectorOutcome:
        {connector:"gmail",state:"needs_verification",account}}},
      ...done("The saved Drive quote is CAD 72.").events,
    ],next_after:2};
    if (route.includes("turn_id=continuation")) return done("The Work Gmail receipt confirms CAD 72.");
    assert.fail(route);
  };
  await advance(db,original,api,assert.fail,cfg);
  const recovery = () => db.prepare("SELECT * FROM personal_connection_recovery WHERE task=?").get(original.id);
  const signIn = {op:"connect",connection:"gmail",recovery:recovery().token};
  const first = assert.rejects(deskConnections(api,signIn,db),{status:409});
  assert.equal(signIns,1);
  assert.equal((await deskConnections(api,signIn,db)).url,urlFor(currentState));
  delayed.resolve({authorization_url:urlFor(staleState)});
  await first;
  assert.equal(recovery().oauth_state,currentState);
  await assert.rejects(deskConnections(api,signIn,db),{status:409});
  assert.equal(recovery().oauth_state,currentState);

  const callback = {op:"google_callback",connection:"gmail",state:currentState,code:"fixture"};
  assert.equal((await deskConnections(api,callback,db)).resume_requested,true);
  assert.equal((await deskConnections(api,callback,db)).resume_requested,false);
  const tick = worker(db,api,assert.fail,cfg);
  tick();
  const child = await until(() => recovery().continuation);
  tick();
  await until(() => db.prepare("SELECT state FROM tasks WHERE id=?").get(child)?.state === "success");
  assert.equal(redeemed,1);
  assert.equal(admissions.length,2);
  assert.equal(admissions[1].route,"/api/chat/connector-recovery");
  assert.equal(admissions[1].personal_connector_account,account);
  assert.equal(admissions[1].personal_connector_authorization_id,authorization);
  assert.equal(admissions[1].session_id,admissions[0].session_id);
  assert.match(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:" + original.id).text,/Drive quote is CAD 72/);
});

test("a task with two blocked accounts resumes each unfinished read independently after restart", async t => {
  const gmail = "gmail", drive = "google-drive";
  const account = {[gmail]:gmail + "-" + "a".repeat(32),[drive]:drive + "-" + "b".repeat(32)};
  const email = {[gmail]:"work-mail@example.test",[drive]:"contracts@example.test"};
  const findings = {[gmail]:"The vendor email confirms February 12.",[drive]:"The renewal contract sets the fee at CAD 84."};
  const independent = "Google Calendar shows the renewal meeting is February 2.";
  const callbackRoute = "/api/integrations/gmail/callback";
  const secondary = name => "/api/integrations/" + name + "/accounts/" + account[name];
  const state = name => account[name] + "." + "c".repeat(32);
  const authorization = name => "fixture-authorization-" + name;
  const signInUrl = value => "https://accounts.google.com/o/oauth2/v2/auth?state=" + value;
  const callback = name => ({op:"google_callback",connection:name,state:state(name),code:"fixture"});
  const blocked = name => ({kind:"tool_card",tool_card:{name:"integration_read",status:"blocked",connectorOutcome:{
    connector:name,account:account[name],state:name===gmail ? "needs_verification" : "content_access_required"}}});
  for (const order of [[gmail,drive],[drive,gmail]]) {
    await t.test(order.join(" then "), async t => {
      const dir = mkdtempSync(join(tmpdir(),"personal-multiple-recovery-"));
      const filename = join(dir,"journal.sqlite");
      let db = journal(filename);
      t.after(() => { db.close(); rmSync(dir,{recursive:true,force:true}); });
      initActions(db);
      configureContinuity(db,"imessage");
      const request = "Read the renewal contract in Google Drive, confirm the vendor payment deadline in Gmail, and check the renewal meeting in Google Calendar.";
      receive(db,{id:"linq:renewal-details",channel:"imessage",text:request});
      const original = db.prepare("SELECT * FROM tasks").get();
      const ready = new Set();
      const providerCallbacks = [];
      const accountChecks = [];
      const unknownState = "gmail-" + "d".repeat(32) + "." + "e".repeat(32);
      const admissions = [];
      let sessions = 0;
      const api = async (route,body) => {
        for (const name of [gmail,drive]) {
          if (route === secondary(name)) {
            accountChecks.push(name);
            return {...unblocked,email:email[name],content_access:ready.has(name),
              needs_verification:name===gmail && !ready.has(name),redirect_uri:origin+callbackRoute};
          }
          if (route === secondary(name) + "/connect") {
            assert.deepEqual(body,name===drive ? {enable_drive_content:true} : {});
            return {authorization_url:signInUrl(state(name))};
          }
          if (route === secondary(name)+"/callback-receipt") {
            assert.ok(ready.has(name));
            return committedCallback(body,state(name),authorization(name),name===drive);
          }
        }
        if (route.startsWith(callbackRoute+"?")) {
          const value = new URLSearchParams(route.split("?")[1]).get("state");
          assert.ok(!providerCallbacks.includes(value),"A replay should not redeem the provider state again");
          providerCallbacks.push(value);
          const name = order.find(name => state(name) === value);
          if (name) ready.add(name);
          else assert.equal(value,unknownState);
          return {ok:true};
        }
        if (route.startsWith("/api/integrations/")) return {...unblocked,content_access:true};
        if (route === "/api/extensions/settings/zoho-mail" || route === "/api/permissions") return {};
        if (route === "/api/sessions") return {session_id:"renewal-session-" + ++sessions};
        if (route.includes("/requests/")) return notFound();
        if (route.startsWith("/api/chat/")) {
          admissions.push({route,...body});
          return {turn_id:body.personal_connector_recovery || "initial"};
        }
        if (route.includes("turn_id=initial"))
          return {events:[...order.toReversed().map(blocked),...done(independent).events],next_after:3};
        const name = order.find(name => route.includes("turn_id="+name));
        if (name) return done(findings[name]);
        assert.fail(route);
      };
      const result = id => db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+id)?.text;
      await advance(db,original,api,assert.fail,cfg);
      assert.equal(admissions.length,1);
      assert.equal(admissions[0].route,"/api/chat/stream");
      assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(original.id).state,"unverified");
      assert.ok(result(original.id).includes(independent));
      const links = [...result(original.id).matchAll(/#connection=([a-z-]+)&recovery=([a-f0-9-]{36})/g)];
      assert.deepEqual(links.map(([,name])=>name).sort(),[gmail,drive]);
      assert.notEqual(links[0][2],links[1][2]);
      for (const [,name,recovery] of links) {
        const settings = {op:"connections",connection:name,recovery};
        const {connections} = await deskConnections(api,settings,db);
        assert.equal(connections.find(c=>c.name===name).accountEmail,email[name]);
        const auth = await deskConnections(api,{op:"connect",connection:name,recovery,
          enable_drive_content:name===drive},db);
        assert.equal(auth.url,signInUrl(state(name)));
      }
      assert.equal((await deskConnections(api,{...callback(gmail),state:unknownState},db)).resume_requested,false);
      await assert.rejects(deskConnections(api,{...callback(drive),connection:gmail},db),{status:400});
      const work = workRun(db,original.id);
      const tasks = () => db.prepare("SELECT * FROM tasks ORDER BY id").all();
      const scopedChecks = accountChecks.length;
      worker(db,api,assert.fail,cfg)();
      await pause(0);
      assert.equal(accountChecks.length,scopedChecks);
      assert.equal(tasks().length,1);
      assert.equal(admissions.length,1);
      for (const [index,name] of order.entries()) {
        assert.equal((await deskConnections(api,callback(name),db)).resume_requested,true);
        db.close();
        db = journal(filename);
        configureContinuity(db,"imessage");
        const tick = worker(db,api,assert.fail,cfg);
        assert.equal((await deskConnections(api,callback(name),db)).resume_requested,false);
        const followUp = await until(() => {
          tick();
          const task = tasks()[index+1];
          return task?.state === "success" && task;
        });
        assert.equal(tasks().length,index+2);
        const resumed = admissions[index+1];
        assert.equal(resumed.route,"/api/chat/connector-recovery");
        assert.equal(resumed.personal_connector_recovery,name);
        assert.equal(resumed.personal_connector_account,account[name]);
        assert.equal(resumed.personal_connector_authorization_id,authorization(name));
        assert.equal(resumed.session_id,admissions[0].session_id);
        assert.match(resumed.message,/Continue only the unfinished read.*Reuse findings already obtained/);
        assert.equal(workRun(db,followUp.id).id,work.id);
        if (index === 0) {
          assert.ok(result(followUp.id).startsWith(findings[name]));
          assert.match(result(followUp.id),new RegExp("still need to check " + (name === gmail ? "Google Drive" : "Gmail")));
        } else assert.equal(result(followUp.id), findings[name] + "\n\nOpen your private Kageha task:\n" +
          `${origin}/workspace/?session=${admissions[0].session_id}&turn=${name}&workItem=${name}&focus=result`);
      }
      assert.deepEqual(providerCallbacks,[unknownState,...order.map(state)]);
      assert.equal(admissions.length,3);
      assert.equal(sessions,1);
      assert.ok(result(original.id).includes(independent));
    });
  }
});

test("explicit Resume probes the original backend and a classified correction retires the earlier lookup", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  const request = "Search Zoho Mail for the latest quote";
  const blocked = async () => ({enabled:false,status:"needs_setup"});
  receive(db,{id:"wa-self:zoho",channel:"whatsapp",text:request});
  const original = db.prepare("SELECT * FROM tasks").get();
  await advance(db,original,blocked,assert.fail,cfg);
  db.prepare("INSERT INTO task_routes VALUES(?,'workspace')").run(original.id);
  const record = db.prepare("SELECT * FROM personal_connection_recovery WHERE task=?");
  const token = record.get(original.id).token;
  await deskConnections(assert.fail,{op:"resume_connection",connection:"zoho-mail",recovery:token},db);
  let readiness = false;
  let calls = 0;
  const workspace = async route => {
    assert.equal(route,"/api/extensions/settings/zoho-mail");
    calls++;
    return {enabled:readiness,status:readiness?"configured":"needs_setup"};
  };
  const tick = worker(db,assert.fail,assert.fail,{...cfg,messagingWorkspace:{}},undefined,workspace);
  tick();
  await until(() => calls===1);
  assert.equal(record.get(original.id).continuation,null);
  readiness = true;
  db.prepare("UPDATE personal_connection_recovery SET retry=0 WHERE task=?").run(original.id);
  tick();
  const child = await until(() => record.get(original.id).continuation);
  assert.equal(db.prepare("SELECT host FROM task_routes WHERE task=?").get(child).host,"workspace");
  db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(child);

  configureContinuity(db,true);
  const label = "Vendor schedules";
  receive(db,{id:"wa-self:drive",channel:"whatsapp",text:"Search Google Drive for the 2024 schedule",
    topicChoice:{work:null,label,reason:"new"}});
  const old = db.prepare("SELECT * FROM tasks ORDER BY id DESC LIMIT 1").get();
  await advance(db,old,async () => ({configured:true,connected:false}),assert.fail,cfg);
  const previousConsent = {op:"resume_connection",connection:"google-drive",recovery:record.get(old.id).token};
  await deskConnections(assert.fail,previousConsent,db);
  const planned = workRun(db,old.id);
  receive(db,{id:"wa-self:correction",channel:"whatsapp",text:"Actually, search Google Drive for the 2025 schedule instead.",
    topicChoice:{work:planned.id,label,reason:"classified"}});
  const newer = db.prepare("SELECT id FROM tasks ORDER BY id DESC LIMIT 1").get().id;
  assert.equal(workRun(db,newer).id,planned.id);
  assert.equal(workRun(db,newer).run_revision,planned.run_revision+1);
  db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(newer);
  await assert.rejects(deskConnections(assert.fail,previousConsent,db));
  tick();
  await until(() => record.get(old.id).retired);
  assert.equal(record.get(old.id).continuation,null);
  assert.equal(calls,2);
});
