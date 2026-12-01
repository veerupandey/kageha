import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, receive, requestId } from "./assistant.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { ownerFileId } from "./results.mjs";
import { advance, worker } from "./runtime.mjs";
import { topicReceiver } from "./topic-routing.mjs";

const channel = "imessage";
const owner = "+12025550125";
const settings = {personalContinuity:true,personalTopicRouting:true,ownerPhone:owner,
  hosted:{instance:"http://127.0.0.1:9",token:"continuity-fixture-private-token",origin:"https://desk.example.test"}};
const pdfRef = "artifacts/cedar-renewal-brief.pdf";
const pdf = Buffer.from("%PDF-1.4\nFixture signed renewal brief\n%%EOF\n");
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aPrsAAAAASUVORK5CYII=","base64");

function fixture(t, path = ":memory:", classifier = async()=>assert.fail("An explicit project or quoted receipt should not need a classifier")) {
  let db, phone;
  function restart() {
    db?.close();
    db = journal(path);
    configureContinuity(db,true);
    initActions(db);
    phone = hostedDesk(db,settings,classifier,null,topicReceiver(db,settings,classifier,receive));
  }
  restart();
  t.after(()=>db.close());
  const task = id=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const send = async (id,text,receipt)=>(await phone.inbox({id,sender:owner,text,reply:receipt,files:[]})).reply;
  const result = id=>db.prepare("SELECT * FROM outbox WHERE id=?").get("result:"+task(id).id);

  function delivered(id) {
    const receipt = randomUUID();
    phone.messageReceipt({id,receipt,state:"sent"});
    phone.messageReceipt({receipt,state:"delivered"});
    return receipt;
  }

  async function finish(id,session,reply,files={}) {
    let admission;
    const uploads = [];
    const api = async (route,body)=>{
      if (route === "/api/sessions") return {session_id:session};
      if (route === "/api/permissions") return {};
      if (route.startsWith("/api/integrations/")) return {connected:true,configured:true};
      if (route.includes("/requests/")) throw Object.assign(Error("No prior native receipt"),{status:404});
      if (route.startsWith("/api/sessions/"+session+"/upload?sha256=")) {
        const file = body.get("file");
        const hash = createHash("sha256").update(Buffer.from(await file.arrayBuffer())).digest("hex");
        assert.equal(new URL(route,"http://localhost").searchParams.get("sha256"),hash);
        uploads.push({name:file.name,hash});
        return {path:"inputs/"+file.name};
      }
      if (route === "/api/chat/stream") {
        admission = body;
        assert.equal(body.session_id,session);
        return {turn_id:id+"-native"};
      }
      assert.match(route,/\/events\?/);
      return {events:[{kind:"done",payload:{status:"success",message:reply,turn_artifacts:Object.keys(files)}}],next_after:1};
    };
    api.file = async route=>files[route.split("/files/")[1]];
    await advance(db,task(id),api,assert.fail,settings);
    const row = task(id);
    assert.equal(row.state,"success");
    const offered = db.prepare("SELECT id FROM outbox WHERE id=? OR id GLOB ? ORDER BY rowid").all("result:"+row.id,"file:"+row.id+":*");
    for (const {id} of offered) delivered(id);
    return {...row,admission,uploads};
  }

  function file(task, name) {
    return db.prepare(`SELECT f.id,f.hash,o.receipt FROM result_files f JOIN outbox o ON o.id='file:'||f.id
      WHERE f.task=? AND f.name=?`).get(task,name);
  }

  const resend = id=>db.prepare("SELECT task,state FROM result_requests WHERE id=?").get("linq:"+id);
  async function runResend(id) {
    const tick = worker(db,()=>assert.fail("A saved resend must use frozen bytes without model admission"),assert.fail,settings);
    for(let i=0;i<60&&resend(id)?.state!=="done";i++) {
      tick();
      await delay(10);
    }
    assert.equal(resend(id)?.state,"done");
    return db.prepare("SELECT text FROM outbox WHERE id GLOB ? ORDER BY id").all("resend:linq:"+id+":*").map(({text})=>{
      const [,address] = text.split("\n");
      const link = new URL(address);
      assert.equal(link.origin,settings.hosted.origin);
      assert.ok(link.pathname.startsWith("/api/personal/files/"));
      const file = ownerFileId(link.pathname.split("/").at(-1),settings.hosted.token);
      return {...db.prepare(`SELECT f.id,f.name,f.mime,f.hash,b.bytes FROM result_files f JOIN result_bytes b USING(hash)
        WHERE f.id=?`).get(file)};
    });
  }
  return {get db() { return db; },restart,send,task,finish,result,file,resend,runResend,delivered};
}

test("an explicitly resumed project is the destination even when the revision names a related project as a source", async t=>{
  const f = fixture(t);
  await f.send("launch","/new Design a public event carousel called Cedar Launch. Keep a cream preview and a CAD 80 print budget.");
  const preview = "artifacts/cream-preview.png";
  const launch = await f.finish("launch","cedar-session","The approved cream preview is ready. [Preview]("+preview+")",{[preview]:png});
  await f.send("premium","/new Design a member invitation called Cedar Launch Premium. Use a pine-green backdrop and a CAD 160 budget.");
  const premium = await f.finish("premium","premium-session","The pine-green invitation is ready.");
  await f.send("side","/new Explain how fogbows form.");
  await f.finish("side","weather-session","Fogbows form through diffraction in tiny water droplets.");

  assert.match(await f.send("unknown","Back to Cedar Opening. Use the Cedar Launch Premium backdrop."),/couldn’t find that project/);
  assert.equal(f.task("unknown"),undefined);
  const update = "Back to Cedar Launch.\nWhen I say Go, create three slides using the Cedar Launch Premium backdrop as a reference. Keep the current preview unchanged and lower the print budget to CAD 75. For now, confirm the plan and wait.";
  await f.send("launch-edit",update);
  const edit = f.task("launch-edit");
  assert.equal(edit.session,launch.session);
  assert.equal(workRun(f.db,edit.id).id,launch.id);
  assert.equal(edit.text,update);
  assert.equal(workRun(f.db,premium.id).current_task,premium.id);
  const planned = await f.finish("launch-edit",launch.session,"Plan: I’ll use the backdrop as inspiration, keep the preview, and stay within CAD 75. I’ll wait for Go.");
  await f.send("go","Go");
  await f.send("go","Go");
  const run = f.task("go");
  assert.equal(run.session,launch.session);
  assert.equal(f.db.prepare("SELECT plan FROM personal_visual_plan_runs WHERE task=?").get(run.id).plan,edit.id);
  const executed = await f.finish("go",launch.session,"The deck is ready.");
  assert.ok(executed.admission.message.includes(update));
  assert.doesNotMatch(executed.admission.message,/CAD 160/);
  const hash = createHash("sha256").update(png).digest("hex");
  assert.deepEqual(planned.uploads,[{name:"cream-preview.png",hash}]);
  assert.deepEqual(executed.uploads,[{name:"cream-preview.png",hash}]);
  assert.equal(f.file(launch.id,"cream-preview.png").hash,hash);
});

test("a shared project name asks once and replays the pending edit on the chosen project after restart", async t=>{
  const dir = mkdtempSync(join(tmpdir(),"kageha-project-choice-"));
  const f = fixture(t,join(dir,"personal.sqlite"));
  t.after(()=>rmSync(dir,{recursive:true,force:true}));
  await f.send("west","/new Prepare the West showroom. This project is called Cedar Launch. Keep the confirmed CAD 250 cap.");
  const west = await f.finish("west","west-session","West showroom is confirmed.");
  await f.send("east","/new Prepare the East gallery. This project is called Cedar Launch. Keep the confirmed CAD 170 cap.");
  const east = await f.finish("east","east-session","East gallery is confirmed.");
  const update = "Back to Cedar Launch. Open at 6 instead, and leave the confirmed budget in place.";
  const question = await f.send("edit",update);
  assert.match(question,/Which project/);
  assert.match(question,/West showroom/);
  assert.match(question,/East gallery/);
  assert.equal(f.task("edit"),undefined);
  const receipt = f.delivered("ack:linq:edit");
  f.restart();
  await f.send("side","/new Explain how fogbows form.");
  await f.finish("side","weather-session","Fogbows form in tiny water droplets.");

  const options = JSON.parse(f.db.prepare("SELECT options FROM personal_topic_choices WHERE message='linq:edit'").get().options);
  const position = String(1+options.findIndex(option=>option.work===west.id));
  await f.send("confirmed",position,receipt);
  await f.send("replayed",position,receipt);
  const edit = f.task("confirmed");
  assert.equal(edit.session,west.session);
  assert.equal(workRun(f.db,edit.id).id,west.id);
  assert.equal(edit.text,update);
  assert.equal(f.task("replayed"),undefined);
  assert.equal(workRun(f.db,east.id).current_task,east.id);
  assert.equal(f.db.prepare("SELECT count(*) AS total FROM tasks WHERE text=?").get(update).total,1);
});

test("a classifier tie never runs on unrelated focus and a choice cannot apply a stale correction", async t=>{
  const f = fixture(t,":memory:",async()=>({ok:true,value:{route:"tie",work:null,label:""}}));
  await f.send("north","/new Plan an inspection called Apartment North. Keep its existing fee.");
  const north = await f.finish("north","north-session","The inspection starts at 4:00 p.m.");
  await f.send("south","/new Plan an inspection called Apartment South. Keep its existing fee.");
  const south = await f.finish("south","south-session","The inspection starts at 4:30 p.m.");
  await f.send("side","/new Explain how fogbows form.");
  await f.finish("side","weather-session","Fogbows form in tiny water droplets.");
  const update = "Can we push it to after 5 p.m. and keep its fee?";
  const question = await f.send("edit",update);
  assert.match(question,/Which project/);
  assert.match(question,/Apartment North/);
  assert.match(question,/Apartment South/);
  assert.equal(f.task("edit"),undefined);
  const receipt = f.delivered("ack:linq:edit");
  await f.send("latest","For Apartment North, only give me the current checklist.");
  assert.match(await f.send("stale","Apartment North",receipt),/project changed/);
  assert.equal(f.task("stale"),undefined);
  assert.equal(workRun(f.db,north.id).current_task,f.task("latest").id);
  assert.equal(workRun(f.db,south.id).current_task,south.id);
});

test("after returning to a cross-source project, bare delegation reopens that project", async t=>{
  const f = fixture(t);
  await f.send("cedar","/new Compare the Gmail renewal quote with the Drive worksheet for a project called Cedar Renewal.");
  const cedar = await f.finish("cedar","cedar-session","Plan: compare the Gmail quote with the signed Drive worksheet.");
  await f.send("cedar-research","Use two subagents to research.");
  const evidence = "The Gmail quote lists CAD 306. The Drive worksheet lists CAD 322 after the support fee. Sources are renewal.eml and signed-worksheet.xlsx.";
  await f.finish("cedar-research","cedar-session",evidence);
  await f.send("side","/new How long should I steep peppermint tea?");
  await f.finish("side","steeping-session","Steep peppermint tea for five minutes.");
  assert.equal(await f.send("return","Back to Cedar Renewal. What did the research say?"),f.result("cedar-research").text);
  assert.equal(f.db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel).work,workRun(f.db,cedar.id).id);

  await f.send("another-research","Use two subagents to research.");
  const selected = f.task("another-research");
  assert.equal(selected?.session,cedar.session);
  assert.equal(workRun(f.db,selected.id).id,workRun(f.db,cedar.id).id);
  const completed = await f.finish("another-research","cedar-session",evidence);
  assert.equal(completed.admission.personal_context.read_only_research,true);
  assert.equal(completed.admission.personal_context.research_worker_limit,2);
  assert.match(completed.admission.personal_context.objective,/Gmail renewal quote with the Drive worksheet/);
});

test("replying to a delivered PDF with a final-PDF request resends only that file's frozen bytes", async t=>{
  const f = fixture(t);
  await f.send("report","/new Write the Cedar Renewal comparison brief from my Gmail and Drive and send it as a PDF.");
  const report = await f.finish("report","report-session","Here is the delivered Cedar Renewal brief and chart. [PDF]("+pdfRef+") [Chart](artifacts/chart-preview.png).",{
    [pdfRef]:pdf,"artifacts/chart-preview.png":png,
  });
  const source = f.file(report.id,"cedar-renewal-brief.pdf");
  assert.equal(source.hash,createHash("sha256").update(pdf).digest("hex"));
  assert.notEqual(f.file(report.id,"chart-preview.png").id,source.id);

  await f.send("named","Send me the final PDF",source.receipt);
  assert.equal(f.resend("named")?.task,report.id);
  assert.equal(f.task("named"),undefined);
  const [delivered,...unexpected] = await f.runResend("named");
  assert.deepEqual(unexpected,[]);
  assert.deepEqual({...delivered,bytes:Buffer.from(delivered.bytes)},{id:source.id,name:"cedar-renewal-brief.pdf",mime:"application/pdf",hash:source.hash,bytes:pdf});
});

test("a final-PDF request tied to a picture cannot resend that picture or another topic's PDF", async t=>{
  const f = fixture(t);
  await f.send("report","/new Write the Cedar Renewal PDF.");
  await f.finish("report","report-session","Here is the Cedar Renewal brief. [PDF]("+pdfRef+").",{[pdfRef]:pdf});
  await f.send("photo","/new Show me a picture of the test garden.");
  const picture = await f.finish("photo","photo-session","Here is the garden picture.",{"artifacts/garden.png":png});
  const source = f.file(picture.id,"garden.png");
  assert.ok(source.receipt);
  await f.send("wrong-type","Send me the final PDF",source.receipt);
  assert.equal(f.resend("wrong-type"),undefined);
});
