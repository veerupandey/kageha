import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { journal, receive } from "./assistant.mjs";
import { deskConnections } from "./connections.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { advance, worker } from "./runtime.mjs";

const origin = "https://desk.example.test";
const resultWithLink = (text, session, turn) => `${text}\n\nOpen your private Kageha task:\n` +
  `${origin}/workspace/?session=${session}&turn=${turn}&workItem=${turn}&focus=result`;
const connector = "google-calendar";
const workCalendar = connector+"-"+"b".repeat(32);
const scope = {connector,account:connector,operation:"read",recovery:"manage_access"};
const card = outcome => ({kind:"tool_card",tool_card:{name:"integration_read",status:"blocked",connectorOutcome:outcome}});
const done = (message,status="success") => ({kind:"done",payload:{status,message}});

async function recoverCalendarGrant(t,account,callbackConnector) {
  const folder = mkdtempSync(join(tmpdir(),"personal-calendar-reconnect-"));
  const filename = join(folder,"journal.sqlite");
  let db = journal(filename);
  t.after(() => { db.close(); rmSync(folder,{recursive:true,force:true}); });
  configureContinuity(db,"imessage");
  const originalRequest = "Check my calendar for the supplier meeting and find the latest supplier quote in Gmail.";
  receive(db,{id:"linq:calendar-reconnect",text:originalRequest,channel:"imessage"});
  const original = db.prepare("SELECT * FROM tasks").get();
  const tasks = () => db.prepare("SELECT * FROM tasks ORDER BY id").all();
  const result = task => db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task)?.text;
  const cfg = {hosted:{origin}};
  const base = "/api/integrations/"+connector;
  const exact = account === connector ? base : base+"/accounts/"+account;
  const callbackRoute = "/api/integrations/"+callbackConnector+"/callback";
  const authState = (account === connector ? "calendar" : account) + "." + "a".repeat(32);
  const authorization = "fixture-authorization-calendar";
  const marker = {connector,account,key:"a".repeat(64)};
  const admissions = [];
  const originalSession = "supplier-meeting-and-quote";
  const quote = "The latest Gmail supplier quote is CAD 84.";
  const meeting = "Google Calendar shows the supplier meeting starts Wednesday at 2 p.m.";
  let finished = false, authorized = false, redeemed = 0, sessions = 0;
  const receipts = [];
  const api = async (route,body) => {
    if (route === "/api/integrations/gmail") return {configured:true,connected:true};
    if (route === exact) return {configured:true,connected:authorized,redirect_uri:origin+callbackRoute};
    if (route === base) return {configured:true,connected:true,accounts:[{id:account}]};
    if (route === exact+"/connect")
      return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+authState};
    if (route.startsWith(callbackRoute+"?")) {
      assert.equal(new URL(route,origin).searchParams.get("state"),authState);
      authorized = true;
      redeemed++;
      return {ok:true};
    }
    if (route === exact+"/callback-receipt") {
      assert.equal(redeemed,1);
      assert.deepEqual(body,{state_hash:createHash("sha256").update(authState).digest("hex")});
      receipts.push(route);
      return {status:"committed",authorization_id:authorization,drive_content:false};
    }
    if (route === "/api/sessions") {
      sessions++;
      return {session_id:originalSession};
    }
    if (route.includes("/requests/")) throw Object.assign(Error("missing receipt"),{status:404});
    if (route === "/api/permissions") return {};
    if (route.startsWith("/api/chat/")) {
      admissions.push({route,...body});
      return {turn_id:body.personal_connector_recovery ? "calendar-only" : "initial"};
    }
    if (route.includes("turn_id=initial")) {
      if (!finished) return {events:[{kind:"tool_card",tool_card:{
        ...card({...scope,account,state:"needs_verification"}).tool_card,personal_connector_read:marker,
      }}],next_after:7};
      assert.match(route,/after_sequence=7/);
      return {events:[done(quote)],next_after:8};
    }
    if (route.includes("turn_id=calendar-only")) return {events:[{kind:"tool_card",tool_card:{name:"integration_read",status:"done",
      personal_connector_read:marker,result_preview:JSON.stringify({items:[{id:"supplier-meeting"}]})}},done(meeting)],next_after:2};
    assert.fail(route);
  };
  await advance(db,original,api,assert.fail,cfg);
  assert.equal(tasks()[0].state,"working");
  db.close();
  db = journal(filename);
  configureContinuity(db,"imessage");
  finished = true;
  await advance(db,tasks()[0],api,assert.fail,cfg);
  assert.equal(tasks()[0].state,"unverified");
  const link = /#connection=google-calendar&recovery=([0-9a-f-]{36})/.exec(result(original.id))?.[1];
  assert.ok(link);
  assert.ok(result(original.id).startsWith(quote));
  assert.equal(db.prepare("SELECT count(*) AS n FROM personal_connection_waits").get().n,1);
  await deskConnections(api,{op:"connect",connection:connector,recovery:link},db);
  const callback = {op:"google_callback",connection:connector,state:authState,code:"fixture"};
  assert.equal((await deskConnections(api,callback,db)).resume_requested,true);
  const tick = worker(db,api,assert.fail,cfg);
  for (let n = 0; n < 100 && tasks()[1]?.state !== "success"; n++) {
    tick();
    await pause(10);
  }
  assert.equal(tasks().length,2);
  assert.equal(tasks()[1].state,"success");
  assert.equal(result(tasks()[1].id), resultWithLink(meeting, admissions[0].session_id, "calendar-only"));
  assert.equal(admissions[1].route,"/api/chat/connector-recovery");
  assert.equal(admissions[1].personal_connector_recovery,connector);
  assert.equal(admissions[1].personal_connector_account,account);
  assert.equal(admissions[1].personal_connector_authorization_id,authorization);
  assert.equal(admissions[1].session_id,admissions[0].session_id);
  assert.equal(workRun(db,tasks()[1].id).id,workRun(db,original.id).id);
  assert.equal((await deskConnections(api,callback,db)).resume_requested,false);
  assert.equal(sessions,1);
  assert.equal(redeemed,1);
  assert.deepEqual(receipts,[exact+"/callback-receipt"]);
}

test("a Calendar grant lost during a mixed request preserves Gmail and resumes only Calendar after restart",
  t=>recoverCalendarGrant(t,connector,connector));

test("a Work Calendar reconnect through the shared Gmail callback pins only the exact account and read",
  t=>recoverCalendarGrant(t,workCalendar,"gmail"));

test("an incomplete all-account Calendar read keeps verified Gmail evidence without choosing a reconnect account", async t => {
  for (const partial of [false,true]) await t.test(partial ? "one Calendar supplied data" : "no Calendar supplied data",async t => {
    const db = journal(":memory:");
    t.after(() => db.close());
    receive(db,{id:"linq:calendar-aggregate",text:"Check all my Google Calendars and find the latest Gmail quote.",channel:"imessage"});
    const task = db.prepare("SELECT * FROM tasks").get();
    const quote = "The latest Gmail quote is CAD 84.";
    const api = async route => {
      if (route.startsWith("/api/integrations/")) return {configured:true,connected:true};
      if (route === "/api/sessions") return {session_id:"grouped-calendar"};
      if (route.includes("/requests/")) throw Object.assign(Error("missing receipt"),{status:404});
      if (route === "/api/permissions") return {};
      if (route === "/api/chat/stream") return {turn_id:"grouped-calendar"};
      assert.match(route,/\/events\?/);
      return {events:[{kind:"tool_card",tool_card:{name:"integration_read",status:"done",connectorOutcome:{
        connector,operation:"read",state:"needs_verification",aggregate:true,partial,
      }}},done(quote)],next_after:2};
    };
    await advance(db,task,api,assert.fail,{hosted:{origin}});
    const reply = db.prepare("SELECT state,progress FROM tasks WHERE id=?").get(task.id);
    assert.equal(reply.state,"unverified");
    assert.match(reply.progress,/CAD 84/);
    assert.match(reply.progress,/couldn’t verify access to every requested Google Calendar account/);
    assert.equal(db.prepare("SELECT text FROM personal_connection_findings WHERE task=?").get(task.id)?.text,quote);
    assert.equal(db.prepare("SELECT count(*) AS n FROM personal_connection_waits").get().n,0);
    assert.doesNotMatch(reply.progress,/#connection=google-calendar/);
  });
});

test("two secondary Calendar reads keep distinct tokens and ambiguous or non-read outcomes do not request primary sign-in", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  receive(db,{id:"wa-self:calendar-secondary",text:"Find the supplier quote in Gmail and check the work calendar meeting.",channel:"whatsapp"});
  const task = db.prepare("SELECT * FROM tasks").get();
  const otherCalendar = connector+"-"+"d".repeat(32);
  const readDenied = (account,key) => ({kind:"tool_card",tool_card:{
    ...card({...scope,state:"disconnected",account}).tool_card,personal_connector_read:{connector,account,key},
  }});
  const firstKey = "1".repeat(64), secondKey = "2".repeat(64);
  const api = async route => {
    if (route.startsWith("/api/integrations/")) return {configured:true,connected:true};
    if (route === "/api/sessions") return {session_id:"secondary-calendar"};
    if (route.includes("/requests/")) throw Object.assign(Error("missing receipt"),{status:404});
    if (route === "/api/permissions") return {};
    if (route === "/api/chat/stream") return {turn_id:"secondary-calendar"};
    assert.match(route,/\/events\?/);
    return {events:[readDenied(workCalendar,firstKey),readDenied(otherCalendar,secondKey),
      card({...scope,state:"disconnected",operation:"status"}),
      card({...scope,account:undefined,state:"disconnected"}),
      done("Gmail confirms the price. The work calendar could not be verified.","unverified")],next_after:6};
  };
  await advance(db,task,api,assert.fail,{hosted:{origin}});
  const saved = db.prepare(`SELECT token,calendar_account FROM personal_connection_waits
    WHERE task=? AND connector='google-calendar' ORDER BY calendar_account`).all(task.id);
  assert.deepEqual(saved.map(row=>row.calendar_account),[workCalendar,otherCalendar]);
  assert.notEqual(saved[0].token,saved[1].token);
  const keys = db.prepare("SELECT key FROM personal_connection_read_targets WHERE token=?");
  assert.deepEqual(saved.map(({token})=>keys.get(token)?.key),[firstKey,secondKey]);
  const reply = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text;
  assert.deepEqual([...reply.matchAll(/#connection=google-calendar&recovery=([a-f0-9-]{36})/g)].map(match=>match[1]).sort(),
    saved.map(row=>row.token).sort());
});

test("confirmed Calendar API outages keep the affected account and preserve unrelated setup prompts", async t => {
  for (const affected of [connector,connector+"-"+"c".repeat(32)]) {
    await t.test(affected === connector ? "primary API outage" : "secondary API outage", async t => {
      const db = journal(":memory:");
      t.after(() => db.close());
      receive(db,{id:"linq:calendar-outage",text:"Check Google Calendar for the meeting and find the quote in Gmail.",channel:"imessage"});
      const task = db.prepare("SELECT * FROM tasks").get();
      const api = async route => {
        if (route === "/api/integrations/google-calendar" && affected !== connector)
          return {configured:true,connected:true,accounts:[{id:affected}]};
        if (route.startsWith("/api/integrations/")) return {configured:true,connected:false};
        if (route === "/api/sessions") return {session_id:"mixed-outage"};
        if (route.includes("/requests/")) throw Object.assign(Error("missing receipt"),{status:404});
        if (route === "/api/permissions") return {};
        if (route === "/api/chat/stream") return {turn_id:"calendar-outage"};
        assert.match(route,/\/events\?/);
        return {events:[card({connector,account:affected,state:"provider_disabled",operation:"read"}),
          done("The desktop draft is ready.")],next_after:3};
      };
      await advance(db,task,api,assert.fail,{hosted:{origin}});
      const text = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text;
      assert.match(text,/Google Cloud API is disabled/);
      assert.match(text,/#connection=gmail/);
      assert.doesNotMatch(text,/\b(?:connect|reconnect|sign in to) Google Calendar\b/i);
      const waits = db.prepare(`SELECT token,calendar_account,provider_disabled,calendar_outage,continuation FROM personal_connection_waits
        WHERE task=? AND connector=? AND retired=0`).all(task.id,connector);
      assert.equal(waits.length,1);
      const [{token,...calendarWait}] = waits;
      assert.deepEqual(calendarWait,{calendar_account:affected === connector ? null : affected,provider_disabled:1,
        calendar_outage:1,continuation:null});
      if (affected !== connector) assert.ok(text.includes("#connection=google-calendar&recovery="+token));
      else assert.doesNotMatch(text,/#connection=google-calendar/);
    });
  }
});

test("mixed Calendar preflight preserves a known outage without blocking an untested second account", async t => {
  for (const hasSecondAccount of [false,true]) {
    await t.test(hasSecondAccount ? "secondary account can still be read" : "independent Gmail result stays partial", async t => {
      const db = journal(":memory:");
      t.after(() => db.close());
      receive(db,{id:"linq:calendar-preflight",text:"Check Google Calendar for the meeting and find the quote in Gmail.",channel:"imessage"});
      const task = db.prepare("SELECT * FROM tasks").get();
      const quote = "The Gmail quote is CAD 84.";
      const meeting = "The work calendar lists the meeting at 4 p.m.";
      const api = async (route,body) => {
        if (route === "/api/integrations/google-calendar") return {configured:true,connected:true,
          read_access:{state:"provider_disabled",checkedAt:Date.now()},
          accounts:[{id:connector},...(hasSecondAccount ? [{id:connector+"-"+"c".repeat(32)}] : [])]};
        if (route === "/api/integrations/gmail") return {configured:true,connected:true};
        if (route === "/api/sessions") return {session_id:"mixed-preflight"};
        if (route.includes("/requests/")) throw Object.assign(Error("missing receipt"),{status:404});
        if (route === "/api/permissions") return {};
        if (route === "/api/chat/stream") {
          assert.equal(body.message.includes("Google Cloud API is disabled"),!hasSecondAccount);
          return {turn_id:"mixed-preflight"};
        }
        assert.match(route,/\/events\?/);
        return {events:[done(hasSecondAccount ? quote+" "+meeting : quote)],next_after:1};
      };
      await advance(db,task,api,assert.fail,{hosted:{origin}});
      const text = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text;
      assert(text.includes(quote));
      assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(task.id).state,hasSecondAccount ? "success" : "unverified");
      if (hasSecondAccount) {
        assert.equal(text, resultWithLink(quote + " " + meeting, "mixed-preflight", "mixed-preflight"));
      } else {
        assert.match(text,/Google Cloud API is disabled/);
        assert.doesNotMatch(text,/#connection=/);
      }
      const waits = db.prepare("SELECT connector,provider_disabled,calendar_outage FROM personal_connection_waits WHERE retired=0")
        .all().map(row=>({...row}));
      assert.deepEqual(waits,hasSecondAccount ? [] : [{connector,provider_disabled:1,calendar_outage:1}]);
    });
  }
});

test("public Calendar product research does not depend on the owner's connection", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  receive(db,{id:"linq:calendar-public-sharing",text:"Compare Google Calendar and Outlook Calendar sharing.",channel:"imessage"});
  const task = db.prepare("SELECT * FROM tasks").get();
  const comparison = "Both products let users share a calendar with selected people.";
  const api = async (route,body) => {
    if (route === "/api/integrations/google-calendar") return {configured:true,connected:true,
      read_access:{state:"provider_disabled",checkedAt:Date.now()}};
    if (route === "/api/sessions") return {session_id:"public-calendar-comparison"};
    if (route.includes("/requests/")) throw Object.assign(Error("missing receipt"),{status:404});
    if (route === "/api/permissions") return {};
    if (route === "/api/chat/stream") {
      assert.doesNotMatch(body.message,/Google Cloud API is disabled/);
      return {turn_id:"public-calendar-comparison"};
    }
    assert.match(route,/\/events\?/);
    return {events:[{kind:"tool_card",tool_card:{name:"web_fetch",status:"done"}},done(comparison)],next_after:2};
  };
  await advance(db,task,api,assert.fail,{hosted:{origin}});
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(task.id).state,"success");
  assert.equal(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text,
    resultWithLink(comparison, "public-calendar-comparison", "public-calendar-comparison"));
  assert.equal(db.prepare("SELECT count(*) AS n FROM personal_connection_waits").get().n,0);
});

test("Calendar preflight reports a known outage once beside mixed-source findings", async t => {
  const outage = "• Calendar: Could not be read; its Google Cloud API is disabled.";
  for (const [name, modelLine, includeNotice, partial = false] of [
    ["the live Calendar wording is already present",outage,false],
    ["an uncertain statement still needs the notice","• Calendar: I couldn't tell whether its Google Cloud API is disabled.",true],
    ["another connector cannot stand in for Calendar","• Google Drive: Its Google Cloud API is disabled.",true],
    ["a full outage is not an account-specific outage",outage,true,true],
    ["an account-specific outage is already present","• Calendar: Some accounts could not be read; their Google Cloud API is disabled.",false,true],
  ]) {
    await t.test(name,async t => {
      const db = journal(":memory:");
      t.after(() => db.close());
      receive(db,{id:"linq:calendar-once",text:"Check my Google Calendar for tomorrow and find the quote in Gmail.",channel:"imessage"});
      const task = db.prepare("SELECT * FROM tasks").get();
      const reply = "• Gmail: The latest quote is CAD 84.\n"+modelLine;
      const api = async route => {
        if (route === "/api/integrations/google-calendar") return {configured:true,connected:true,
          read_access:{state:"provider_disabled",checkedAt:Date.now()}};
        if (route === "/api/integrations/gmail") return {configured:true,connected:true};
        if (route === "/api/sessions") return {session_id:"calendar-notice-once"};
        if (route.includes("/requests/")) throw Object.assign(Error("missing receipt"),{status:404});
        if (route === "/api/permissions") return {};
        if (route === "/api/chat/stream") return {turn_id:"calendar-notice-once"};
        assert.match(route,/\/events\?/);
        const evidence = partial ? [card({connector,operation:"read",state:"provider_disabled",partial:true})] : [];
        return {events:[...evidence,done(reply)],next_after:evidence.length+1};
      };
      await advance(db,task,api,assert.fail,{hosted:{origin}});
      const text = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text;
      assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(task.id).state,"unverified");
      assert(text.includes("The latest quote is CAD 84."));
      const notice = partial
        ? "I couldn’t read one or more Google Calendar accounts because their Google Cloud API is disabled."
        : "Google Calendar read access is unavailable because its Google Cloud API is disabled.";
      assert.equal(text.includes(notice),includeNotice);
      if (!includeNotice) assert.equal(text.match(/Google Cloud API is disabled/g).length,1);
    });
  }
});
