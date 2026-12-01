import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { deskConnections } from "./connections.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";

const gmail = "gmail", drive = "google-drive";
const gmailAccount = gmail + "-" + "a".repeat(32), driveAccount = drive + "-" + "b".repeat(32);
const calendarFinding = "Google Calendar verified the renewal is January 29.";
const gmailFinding = "The Gmail quote verifies CAD 306.";
const allFindings = calendarFinding + " " + gmailFinding + " The signed Drive contract agrees.";
const brief = "Read the signed renewal contract in Google Drive, find the vendor estimate in Gmail, and compare the expiry to Google Calendar.";
const ownerPhone = "+12025550125";
const blockedRead = (connector,account,state,operation)=>({kind:"tool_card",tool_card:{name:"integration_read",status:"blocked",
  connectorOutcome:{connector,account,state,recovery:"manage_access",operation}}});
const page = (message,cards=[])=>({events:[...cards,{kind:"done",payload:{status:"success",message}}],next_after:cards.length+1});

test("Desk shows the whole task as unverified until both saved connector reads complete",async t=>{
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,true);
  const nativeDesk = createServer(async (req,res)=>{
    const parts = [];
    for await (const part of req) parts.push(part);
    assert.equal(JSON.parse(Buffer.concat(parts)).op,"list");
    res.writeHead(200,{"content-type":"application/json"}).end('{"errands":[]}');
  }).listen(0,"127.0.0.1");
  await once(nativeDesk,"listening");
  t.after(()=>new Promise(resolve=>nativeDesk.close(resolve)));
  const cfg = {ownerPhone,personalContinuity:true,hosted:{origin:"https://desk.example.test",
    instance:"http://127.0.0.1:"+nativeDesk.address().port,token:"paused-desk-fixture-private-token"}};
  const session = "renewal-desk-session";
  const admissions = [];
  const api = async (route,body)=>{
    if (route.startsWith("/api/integrations/")) return {configured:true,connected:true,content_access:true};
    if (route==="/api/permissions") return {};
    if (route==="/api/sessions") return {session_id:session};
    if (route.includes("/requests/")) throw Object.assign(Error("No fixture receipt"),{status:404});
    if (route==="/api/chat/stream") return {turn_id:"original"};
    if (route==="/api/chat/connector-recovery") {
      assert.equal(body.session_id,session);
      admissions.push([body.personal_connector_recovery,body.personal_connector_account]);
      return {turn_id:body.personal_connector_recovery};
    }
    if (route.includes("turn_id=original")) return page(calendarFinding,[
      blockedRead(gmail,gmailAccount,"needs_verification","search"),
      blockedRead(drive,driveAccount,"content_access_required","read_content"),
    ]);
    if (route.includes("turn_id="+gmail)) return page(gmailFinding);
    if (route.includes("turn_id="+drive)) return page(allFindings);
    assert.fail(route);
  };
  const phone = hostedDesk(db,cfg,api);
  const tick = worker(db,api,assert.fail,cfg);
  await phone.inbox({id:"renewal",sender:ownerPhone,files:[],text:brief});
  const original = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:renewal"));
  assert.ok(original);
  await advance(db,original,api,assert.fail,cfg);
  const work = workRun(db,original.id);
  const deskStatus = async ()=> (await phone.owner({op:"list"})).tasks.find(task=>task.id===work.id);
  const scope = connector=>db.prepare("SELECT * FROM personal_connection_waits WHERE task=? AND connector=?")
    .get(original.id,connector);

  async function resume(connector) {
    const reply = await deskConnections(api,{op:"resume_connection",connection:connector,recovery:scope(connector).token},db);
    assert.deepEqual(reply,{resume_requested:true});
    for (let n=0;n<120;n++) {
      const child = db.prepare("SELECT * FROM tasks WHERE turn=? AND state='success'").get(connector);
      if (child) {
        assert.equal(workRun(db,child.id).id,work.id);
        assert.equal(workRun(db,child.id).run_revision,work.run_revision);
        return child;
      }
      tick();
      await pause(10);
    }
    assert.fail("No successful recovery for "+connector);
  }

  assert.equal((await deskStatus()).state,"unverified");
  const gmailChild = await resume(gmail);
  assert.equal(scope(gmail).continuation,gmailChild.id);
  assert.equal(scope(drive).continuation,null);
  assert.equal(scope(drive).retired,0);
  const partial = await deskStatus();
  assert.equal(partial.state,"unverified");
  assert.equal(partial.verification,null);
  assert.ok(partial.progress.includes(gmailFinding));
  assert.match(partial.progress,/I still need to check Google Drive/);
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(gmailChild.id).state,"success");

  const driveChild = await resume(drive);
  assert.equal(scope(drive).continuation,driveChild.id);
  const done = await deskStatus();
  assert.equal(done.state,"success");
  assert.equal(done.progress,allFindings);
  assert.deepEqual(admissions,[[gmail,gmailAccount],[drive,driveAccount]]);
});
