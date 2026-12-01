import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal } from "./assistant.mjs";
import { connectionRecovery, reopenConnectionAttempt, retrySavedConnection } from "./connections.mjs";
import { configureContinuity, linkTopicTurn, linkWork, workRun } from "./continuity.mjs";
import { worker } from "./runtime.mjs";
import { recordTopic, topicSession } from "./topic-routing.mjs";

const channel = "imessage";
const originalText = "Search Gmail for Project Maple email from yesterday.";
const created = Date.parse("2026-11-26T23:16:00.000Z");
const blocker = {approval_id:"independent-question",action:"ask_human",turn_id:"topic-question",
  question:"Which file is the current brochure?"};
const cfg = {timezone:"America/Vancouver",hosted:{origin:"https://mydesk.example",instance:"http://127.0.0.1:9",
  token:"private-fixture-token-for-session-recovery"}};

async function waitFor(read) {
  for (let attempt=0; attempt<80; attempt++) {
    const value = read();
    if (value) return value;
    await delay(4);
  }
  return null;
}

function setup(t,{started=false,exactTarget=false,parked=true,waitingForSibling=false}={}) {
  const box = mkdtempSync(join(tmpdir(),"personal-connector-session-"));
  const filename = join(box,"journal.sqlite");
  function open() {
    const db = journal(filename);
    initActions(db);
    configureContinuity(db,channel);
    return db;
  }
  let db = open();
  t.after(()=>{db.close(); rmSync(box,{recursive:true,force:true});});
  const put = db.prepare("INSERT INTO tasks(request,text,channel,session,turn,state,decision,created) VALUES(?,?,'imessage',?,?,?,?,?)");
  const original = Number(put.run("blocked-gmail",originalText,"primary-project",started?"previous-gmail-turn":null,"unverified",null,created).lastInsertRowid);
  const work = linkWork(db,original,"Project Maple");
  recordTopic(db,{id:"original-arrival",channel},original,work,{label:"Project Maple",reason:"new"},"primary-project");
  const recovery = connectionRecovery(db,original,"gmail","gmail");
  const aside = Number(put.run("independent","Make a one-page brochure.","primary-project","topic-question",parked?"waiting":"success",
    parked?JSON.stringify(blocker):null,created+300000).lastInsertRowid);
  linkTopicTurn(db,aside,work,"Make a one-page brochure.");
  if (started || exactTarget) db.prepare("INSERT INTO personal_connection_read_targets VALUES(?,?)").run(recovery.token,"c".repeat(64));
  if (waitingForSibling) {
    const sibling = connectionRecovery(db,original,"google-drive","google-drive","metadata");
    const child = Number(put.run("drive-recovery","Finish the requested Google Drive lookup.","other-session","drive-turn",
      "waiting",JSON.stringify({...blocker,turn_id:"drive-turn"}),created+600000).lastInsertRowid);
    db.prepare("UPDATE personal_drive_metadata_recovery SET continuation=? WHERE token=?").run(child,sibling.token);
  }
  retrySavedConnection(db,channel,"gmail",original);
  db.close();
  db = open();
  const starts = [], allRoutes = [];
  const api = async (route,body) => {
    allRoutes.push(route);
    if (route === "/api/integrations/gmail") return {configured:true,connected:true};
    if (route === "/api/sessions") return {session_id:"isolated-read"};
    if (route === "/api/permissions") return {};
    if (route.includes("/requests/")) throw Object.assign(new Error("Not started"),{status:404});
    if (route === "/api/chat/connector-recovery") {
      starts.push(body);
      return {turn_id:"new-gmail-turn"};
    }
    if (route.includes("turn_id=topic-question")) return {events:[],live:{pending_approval:blocker}};
    if (route.includes("turn_id=drive-turn")) return {events:[],live:{pending_approval:{...blocker,turn_id:"drive-turn"}}};
    assert.match(route,/turn_id=new-gmail-turn/);
    return {events:[{sequence:1,kind:"tool_card",turn_id:"new-gmail-turn",tool_card:{name:"integration_read",status:"done",
      personal_connector_read:{connector:"gmail",account:"gmail",key:"a".repeat(64)},
      connectorOutcome:{connector:"gmail",account:"gmail",state:"ok"}}},
    {sequence:2,kind:"done",payload:{status:"success",message:"The earlier date had a matching email."}}],next_after:2};
  };
  const tick = worker(db,api,assert.fail,cfg);
  const saved = () => db.prepare("SELECT * FROM personal_connection_waits WHERE token=?").get(recovery.token);
  const task = id => db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
  return {db,original,work,aside,starts,allRoutes,tick,saved,task};
}

test("a connected preflight read keeps its original date even while another turn owns the project session",async t=>{
  const {db,original,work,aside,starts,allRoutes,tick,saved,task} = setup(t);
  tick();
  const child = await waitFor(()=>saved().continuation);
  assert.ok(child,"A different parked question must not hold the saved read indefinitely");
  tick();
  assert.equal(await waitFor(()=>task(child).state==="success"),true);
  assert.equal(workRun(db,child).id,work);
  assert.equal(topicSession(db,work),"primary-project");
  assert.equal(starts[0].session_id,"isolated-read");
  assert.equal(starts[0].personal_connector_account,"gmail");
  assert.ok(starts[0].message.includes(originalText));
  assert.match(starts[0].message,/2026-11-26T23:16:00\.000Z in the America\/Vancouver time zone/);
  assert.equal(task(original).state,"unverified");
  assert.equal(task(aside).state,"waiting");
  assert.deepEqual(JSON.parse(task(aside).decision),blocker);

  db.prepare("UPDATE tasks SET state='unverified' WHERE id=?").run(child);
  assert.ok(reopenConnectionAttempt(db,saved(),child));
  retrySavedConnection(db,channel,"gmail",child);
  tick();
  const retry = await waitFor(()=>saved().continuation);
  assert.ok(retry && retry!==child);
  tick();
  assert.equal(await waitFor(()=>task(retry).state==="success"),true);
  assert.deepEqual(starts.map(start=>start.session_id),["isolated-read","isolated-read"]);
  assert.equal(allRoutes.filter(route=>route==="/api/sessions").length,1);
  assert.deepEqual(JSON.parse(task(aside).decision),blocker);
});

test("a read without a competing wake-up reuses the original project session",async t=>{
  const {starts,tick,saved,task} = setup(t,{parked:false});
  tick();
  const child = await waitFor(()=>saved().continuation);
  assert.ok(child);
  tick();
  assert.equal(await waitFor(()=>task(child).state==="success"),true);
  assert.equal(starts[0].session_id,"primary-project");
});

test("an exact started read and an active sibling recovery retain their existing sequencing",async t=>{
  for (const mode of [{started:true},{exactTarget:true},{parked:false,waitingForSibling:true}]) {
    await t.test(JSON.stringify(mode),async t=>{
      const {tick,saved,allRoutes} = setup(t,mode);
      tick();
      await delay(15);
      assert.equal(saved().continuation,null);
      assert.equal(allRoutes.includes("/api/integrations/gmail"),false);
    });
  }
});
