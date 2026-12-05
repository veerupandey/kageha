import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { deskConnections } from "./connections.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";

const connector = "google-calendar";
const account = connector;
const session = "cedar-renewal-calendar";
const origin = "https://desk.example.test";
const owner = "+12025550125";
const cfg = {ownerPhone:owner,personalContinuity:"imessage",hosted:{origin,
  token:"outstanding-read-fixture-private-token",instance:"http://127.0.0.1:9"}};
const readyDetail = "Gmail verified the renewal quote is CAD 306.";
const finishMessage = "Gmail verifies CAD 306 and the exact second Calendar event is January 29.";
const firstKey = "a".repeat(64), secondKey = "b".repeat(64);
const keyOf = (key,scope=account)=>({connector,account:scope,key});
const event = tool_card=>({kind:"tool_card",tool_card:{name:"integration_read",...tool_card}});
const block = key=>event({status:"blocked",...(key && {personal_connector_read:keyOf(key)}),connectorOutcome:{
  connector,account,state:"needs_verification",operation:"read",recovery:"manage_access"}});
const found = (key,{scope=account,cached=false}={})=>event({status:"done",cached,
  personal_connector_read:keyOf(key,scope),result_preview:JSON.stringify({items:[{id:"fixture-calendar-event"}]})});
const resultPage = (message,cards=[])=>({events:[...cards,{kind:"done",payload:{status:"success",message}}],next_after:cards.length+1});

async function exercise(t,initialReadKnown) {
  const dir = mkdtempSync(join(tmpdir(),"personal-outstanding-calendar-"));
  const file = join(dir,"gateway.sqlite");
  let db = journal(file), phone, tick;
  t.after(()=>{ db.close(); rmSync(dir,{recursive:true,force:true}); });
  const admissions = [], callbacks = [], signIns = [];
  const routePrefix = "/api/integrations/"+connector;
  const signInState = index=>"calendar." + String(index+1).repeat(32);
  const authorization = index=>"fixture-authorization-outstanding-calendar-"+index;
  const api = async (route,body)=>{
    if (route===routePrefix+"/connect") {
      signIns.push(route);
      return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+signInState(signIns.length-1)};
    }
    if (route.startsWith(routePrefix+"/callback?")) {
      const state = new URL(route,origin).searchParams.get("state");
      assert.equal(state,signInState(callbacks.length));
      callbacks.push(state);
      return {ok:true};
    }
    if (route===routePrefix+"/callback-receipt") {
      const state = callbacks.at(-1);
      assert.ok(state);
      assert.deepEqual(body,{state_hash:createHash("sha256").update(state).digest("hex")});
      return {status:"committed",authorization_id:authorization(callbacks.length-1),drive_content:false};
    }
    if (route.startsWith("/api/integrations/")) return {configured:true,connected:true};
    if (route==="/api/permissions") return {};
    if (route==="/api/sessions") return {session_id:session};
    if (route.includes("/requests/")) throw Object.assign(Error("No fixture receipt"),{status:404});
    if (route==="/api/chat/stream" || route==="/api/chat/connector-recovery") {
      admissions.push({route,body});
      return {turn_id:"turn-"+admissions.length};
    }
    const turn = new URL(route,origin).searchParams.get("turn_id");
    if (turn==="turn-1")
      return resultPage(readyDetail,[block(initialReadKnown ? secondKey : undefined)]);
    if (turn==="turn-2" && !initialReadKnown)
      return resultPage("The first retry hit another Calendar sign-in prompt.",[found(firstKey),block(secondKey)]);
    if (turn===(initialReadKnown ? "turn-2" : "turn-3"))
      return resultPage("All Calendar reads finished.",[found(firstKey),found(secondKey,{cached:true}),
        found(secondKey,{scope:connector+"-"+"c".repeat(32)})]);
    if (turn===(initialReadKnown ? "turn-3" : "turn-4"))
      return resultPage(finishMessage,[found(secondKey)]);
    assert.fail(route);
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
  open();
  await phone.inbox({id:"cedar-renewal",sender:owner,files:[],
    text:"Check both renewal slots in Google Calendar, and confirm the estimate in Gmail."});
  const original = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:cedar-renewal"));
  await advance(db,original,api,assert.fail,cfg);
  const message = id=>db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+id)?.text;
  const match = /#connection=google-calendar&recovery=([a-f0-9-]{36})/.exec(message(original.id));
  assert.ok(match);
  const token = match[1], link = origin+"/personal/"+match[0];
  const scope = ()=>db.prepare("SELECT continuation,requested,retired FROM personal_connection_waits WHERE token=?").get(token);
  assert.match(message(original.id),/CAD 306/);
  assert.equal(scope().continuation,null);
  const work = workRun(db,original.id);

  async function callback(index) {
    const connection = {connection:connector,recovery:token};
    const signIn = await deskConnections(api,{op:"connect",...connection},db);
    assert.equal(new URL(signIn.url).searchParams.get("state"),signInState(index));
    assert.equal((await deskConnections(api,{op:"google_callback",connection:connector,state:signInState(index),code:"fixture"},db)).resume_requested,true);
  }
  async function waitForTurn(turn) {
    for (let n=0;n<130;n++) {
      const row = db.prepare("SELECT * FROM tasks WHERE turn=?").get(turn);
      if (row && message(row.id)) {
        assert.equal(row.session,session);
        assert.equal(workRun(db,row.id).id,work.id);
        assert.equal(workRun(db,row.id).run_revision,work.run_revision);
        return row;
      }
      tick();
      await pause(10);
    }
    assert.fail("No completion for "+turn);
  }
  function assertOpen(row) {
    assert.equal(row.state,"unverified");
    assert.deepEqual({...scope()},{continuation:null,requested:0,retired:0});
    assert.ok(message(row.id).includes(link));
    assert.doesNotMatch(message(row.id),/All Calendar reads finished/);
  }

  await callback(0);
  const first = await waitForTurn("turn-2");
  assertOpen(first);
  restart();
  let outstanding = first;
  if (!initialReadKnown) {
    await callback(1);
    outstanding = await waitForTurn("turn-3");
    assertOpen(outstanding);
    restart();
  }
  assert.match(message(outstanding.id),/couldn’t verify the remaining Google Calendar read/i);
  assert.doesNotMatch(message(outstanding.id),/I lost access/i);

  const receipt = "fixture-outstanding-calendar-receipt";
  phone.messageReceipt({id:"result:"+outstanding.id,receipt,state:"sent"});
  phone.messageReceipt({receipt,state:"delivered"});
  const beforeRetry = admissions.length;
  await phone.inbox({id:"retry-outstanding",sender:owner,files:[],text:"Try again",reply:receipt});
  const resolved = await waitForTurn(initialReadKnown ? "turn-3" : "turn-4");
  assert.equal(resolved.state,"success");
  assert.equal(scope().continuation,resolved.id);
  assert.equal(message(resolved.id), `${finishMessage}\n\nOpen your private Kageha task:\n` +
    `${origin}/workspace/?session=${resolved.session}&turn=${resolved.turn}&workItem=${resolved.turn}&focus=result`);
  assert.equal(admissions.length,beforeRetry+1);
  assert.equal(callbacks.length,initialReadKnown ? 1 : 2);
  const resumed = admissions.slice(1);
  assert.deepEqual(resumed.map(({body})=>body.personal_connector_authorization_id),initialReadKnown
    ? [authorization(0),authorization(0)] : [authorization(0),authorization(1),authorization(1)]);
  for (const {route,body} of resumed) {
    assert.equal(route,"/api/chat/connector-recovery");
    assert.equal(body.personal_connector_recovery,connector);
    assert.equal(body.personal_connector_account,account);
    assert.equal(body.session_id,session);
  }
  assert.equal(new Set(admissions.map(({body})=>body.client_request_id)).size,admissions.length);
}

test("an ordinary typed blocked read remains outstanding when the first retry completes a different read",
  t=>exercise(t,true));
test("an exact read blocked during recovery survives another attempt and is consumed only by its own result",
  t=>exercise(t,false));
