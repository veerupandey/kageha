import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance } from "./runtime.mjs";

async function localDesk(t,handler) {
  const service=http.createServer(async (req,res)=>{
    const chunks=[];
    for await (const chunk of req) chunks.push(chunk);
    const body=JSON.parse(Buffer.concat(chunks));
    res.setHeader("content-type","application/json");
    res.end(JSON.stringify(handler(body)));
  }).listen(0,"127.0.0.1");
  await once(service,"listening");
  t.after(async()=>{service.closeAllConnections(); await new Promise(resolve=>service.close(resolve));});
  return {token:"reconciliation-fixture-private-token",origin:"https://desk.example.test",
    instance:"http://127.0.0.1:"+service.address().port};
}

test("an uncertain booking rechecks the exact attempt across gateway restart on the original channel and reports uncertainty once", async t => {
  const dir=mkdtempSync(join(tmpdir(),"personal-booking-receipt-"));
  const filename=join(dir,"personal.sqlite");
  let db=journal(filename);
  t.after(()=>{db.close(); rmSync(dir,{recursive:true,force:true});});
  initActions(db);
  const session="original-reservation";
  const initial={errand:17,revision:4,session,age:120};
  let pending=[initial];
  const hosted=await localDesk(t, body=>{
    assert.equal(body.op,"notifications");
    return {events:[],unresolved:pending};
  });
  let desk=hostedDesk(db,{hosted},assert.fail);
  db.prepare("INSERT INTO hosted_errand_channels VALUES(?,'whatsapp')").run(initial.errand);
  const now=Date.now();
  const tasks=()=>db.prepare("SELECT * FROM tasks ORDER BY id").all();
  const notices=()=>db.prepare("SELECT id,channel,text FROM outbox ORDER BY id").all();
  const end=(task,state,completed)=>{
    db.prepare("UPDATE tasks SET state=? WHERE id=?").run(state,task.id);
    db.prepare("UPDATE phone_turn_times SET completed=? WHERE task=?").run(completed,task.id);
  };
  await desk.notifyChanges(now);
  assert.equal(tasks().length,1);
  const [first]=tasks();
  assert.equal(first.channel,"whatsapp");
  assert.equal(first.session,session);
  assert.equal(first.request,requestId("reconcile:17:4"));
  end(first,"failed",now);
  await desk.notifyChanges(now+60_000);
  assert.equal(tasks().length,1);
  db.close();
  db=journal(filename);
  initActions(db);
  desk=hostedDesk(db,{hosted},assert.fail);
  await desk.notifyChanges(now+120_001);
  assert.equal(tasks().length,2);
  const second=tasks()[1];
  assert.equal(second.channel,"whatsapp");
  assert.equal(second.session,session);
  assert.notEqual(second.request,first.request);
  assert.match(second.text,/errand #17.*submission revision 4/s);
  await desk.notifyChanges(now+600_000);
  assert.equal(tasks().length,2,"An active receipt check must not overlap a sibling");
  end(second,"unverified",now+600_000);
  await desk.notifyChanges(now+900_001);
  assert.equal(tasks().length,3);
  const third=tasks()[2];
  assert.equal(third.channel,"whatsapp");
  assert.equal(third.session,session);
  end(third,"success",now+900_001);
  await desk.notifyChanges(now+1_000_000);
  await desk.notifyChanges(now+2_000_000);
  assert.equal(tasks().length,3);
  assert.equal(notices().length,1);
  assert.equal(notices()[0].channel,"whatsapp");
  assert.match(notices()[0].text,/couldn’t verify.*vendor.*errand #17/is);
  pending=[];
  await desk.notifyChanges(now+2_001_000);
  assert.equal(tasks().length,3);
  assert.equal(notices().length,1);
});

test("a booking retry admits only the original read-only scope and only a matched receipt can finish it", async t => {
  const db=journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  const session="original-reservation";
  const record={id:17,revision:5,submission_revision:4,session,state:"reconciling",submission_kind:"book"};
  const initial={errand:17,revision:4,session,age:120};
  const quote="Confirmed for 4 guests at 7 pm on 2026-12-10. Confirmation code TEST-07.";
  const requests=[];
  let confirmed;
  const hosted=await localDesk(t, body=>{
    requests.push(body);
    if (body.op === "notifications") return {events:confirmed && body.after === 0 ? [confirmed] : [],
      unresolved:record.state === "reconciling" ? [initial] : []};
    if (body.op === "list") {
      assert.equal(body.errand,17);
      return {errands:[record]};
    }
    if (body.op === "history") return {events:[{kind:"submit",revision:4,
      note:"Table for 4 at 7 pm on 2026-12-10"}]};
    assert.equal(body.op,"confirm");
    assert.equal(body.errand,17);
    assert.equal(body.revision,5);
    assert.equal(body.quote,quote);
    record.state="confirmed";
    confirmed={id:43,errand:17,revision:6,kind:"confirm",note:quote,at:Date.now()/1000};
    return {errand:17,state:record.state,revision:6};
  });
  let probe;
  const thinReceipt = "Confirmed at 7 PM.";
  const wrongDateReceipt = "Confirmed for 4 guests at 7 PM on 2026-12-11.";
  const api=async (path,body)=>{
    if (path.includes("/requests/")) throw Object.assign(Error("missing native receipt"),{status:404});
    if (path === "/api/chat/connector-recovery") {
      assert.equal(body.session_id,session);
      assert.equal(body.event_stream,"session");
      assert.equal(body.personal_connector_recovery,"booking-receipt");
      assert.deepEqual(body.personal_booking_reconciliation,{errand:17,revision:4});
      assert.equal(body.attachments,undefined);
      probe={session,turn:createHash("sha256").update(session+":"+body.client_request_id).digest("hex").slice(0,32)};
      return {turn_id:probe.turn};
    }
    if (path.endsWith("include_live=0")) return {events:[
      ["vendor-receipt",quote],["thin-receipt",thinReceipt],["wrong-date",wrongDateReceipt],
    ].map(([id,result_preview])=>({tool_card:{id,name:"browser_inspect",status:"done",result_preview}}))};
    assert.match(path,/\/events\?.*include_live=decisions$/);
    const call=(id,args)=>desk.agent({...probe,id,arguments:args});
    await assert.rejects(call("submit",{op:"submit",errand:17}),error=>error.status === 403);
    await assert.rejects(call("wrong-errand",{op:"history",errand:18}),error=>error.status === 403);
    await assert.rejects(desk.vendorCall(probe),error=>error.status === 403);
    assert.deepEqual(await call("list",{op:"list"}),{errands:[record],call_receipts:[]});
    await assert.rejects(call("wrong-proof",{op:"confirm",errand:17,quote:"Confirmed for 4 guests at 6 pm",source:"vendor-receipt"}),/matching vendor evidence/);
    await assert.rejects(call("missing-terms",{op:"confirm",errand:17,quote:thinReceipt,source:"thin-receipt"}),/match the currently submitted booking/);
    await assert.rejects(call("wrong-date",{op:"confirm",errand:17,quote:wrongDateReceipt,source:"wrong-date"}),/match the currently submitted booking/);
    await call("verified-proof",{op:"confirm",errand:17,revision:46,quote,source:"vendor-receipt"});
    return {next_after:1,events:[{kind:"done",payload:{status:"success",message:"An ordinary model message must not ship.",
      artifacts:["workspace/outputs/unexpected.png"]}}]};
  };
  api.file=()=>assert.fail("Background checks cannot collect files");
  const desk=hostedDesk(db,{hosted},api);
  const now=Date.now();
  db.prepare("INSERT INTO hosted_errand_channels VALUES(17,'whatsapp')").run();
  await desk.notifyChanges(now);
  const task=()=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("reconcile:17:4"));
  assert.equal(task().state,"queued");
  const cfg={hosted,hostedReconciliationMarker:desk.reconciliationMarker,
    hostedValidateReconciliation:desk.validateReconciliation,hostedCompletion:desk.completion};
  await advance(db,task(),api,assert.fail,cfg);
  assert.ok(probe);
  assert.equal(task().state,"success");
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox").get().n,0);
  await desk.notifyChanges(now+120_001);
  await desk.notifyChanges(now+120_002);
  assert.deepEqual(db.prepare("SELECT id,channel,text FROM outbox").all().map(row=>({...row})),[
    {id:"errand-event:43",channel:"whatsapp",text:quote+"\n"+hosted.origin+"/personal/#errand=17"},
  ]);
  assert.equal(requests.filter(body=>body.op === "confirm").length,1);
});
