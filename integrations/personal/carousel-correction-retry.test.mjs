import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import sharp from "sharp";
import { journal, notice, requestId } from "./assistant.mjs";
import { savedCarouselCorrection } from "./carousel-correction.mjs";
import { incompleteCarouselFiles } from "./carousel-revision.mjs";
import { linkTopicTurn, linkWork, recordFinal, workRun } from "./continuity.mjs";
import { queueResults } from "./results.mjs";
import { createService } from "./server.mjs";
import { recordTopic } from "./topic-routing.mjs";

const owner = "+12025550120";
const channel = "imessage";
const session = "bare-and-fair-native";
const objective = "Create a five-slide carousel for Bare & Fair skincare.";
const feedback = "No, product images look so bad, looks like you have added them on top";
const originalCarrier = "visual-correction";
const failureReceipt = "sandbox-delivered-incomplete";
const digest = bytes => createHash("sha256").update(bytes).digest("hex");
const request = id => requestId("linq:"+id);

async function fixture(t,{photo = null,failureDelivery = "delivered",ownerAuthenticated = true} = {}) {
  const directory = mkdtempSync(join(tmpdir(),"personal-carousel-retry-"));
  const path = join(directory,"journal.sqlite");
  const cfg = {ownerPhone:owner,defaultChannel:channel,personalContinuity:channel,personalTopicRouting:channel,
    hosted:{origin:"https://desk.example.test",token:randomUUID()}};
  const deskCalls = [];
  const desk = createServer(async (req,res)=>{
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const call = JSON.parse(raw);
    deskCalls.push([req.url,call]);
    res.writeHead(200,{"content-type":"application/json"});
    res.end(JSON.stringify(call.op === "notifications" ? {events:[],unresolved:[]} : {errands:[]}));
  });
  desk.listen(0,"127.0.0.1");
  await once(desk,"listening");
  cfg.hosted.instance = `http://127.0.0.1:${desk.address().port}`;
  let server,db;
  const archives = new Map();
  const admissions = [];
  const uploads = [];
  const ownerUploads = [];
  const classifiers = [];
  const unexpected = [];
  const images = await Promise.all(Array.from({length:5},async (_,index)=>{
    const name = `${digest("original-"+index).slice(0,32)}-image.png`;
    const bytes = await sharp({create:{width:18,height:22,channels:3,background:{r:index*24,g:75,b:99}}}).png().toBuffer();
    return {ref:"artifacts/"+name,name,mime:"image/png",bytes,hash:digest(bytes)};
  }));
  const ownerPhoto = photo && {
    name:"owner-product.png",path:"inputs/owner-product.png",
    bytes:await sharp({create:{width:18,height:22,channels:3,background:{r:180,g:20,b:80}}}).png().toBuffer(),
  };
  const lookup = id => db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
  const inbound = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(request(id));
  function add(id,text,{work,state="success",sameRevision=false,sessionId=session,label="Bare & Fair",progress="Here are the final slides.",
    authenticated=true,focus=true,decision=null,retry=0}={}) {
    const nativeTurn = digest(`${sessionId}:${request(id)}`).slice(0,32);
    const row = db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,cursor,state,progress,decision,retry)
      VALUES(?,?,?,?,?,23,?,?,?,?)`).run(request(id),text,channel,sessionId,nativeTurn,state,progress,decision && JSON.stringify(decision),retry);
    const task = lookup(Number(row.lastInsertRowid));
    db.prepare("INSERT INTO task_routes VALUES(?,'personal')").run(task.id);
    if (sameRevision) linkTopicTurn(db,task.id,work,text);
    else linkWork(db,task.id,text,work ? lookup(work) : null,work ? text : null);
    if (focus) recordTopic(db,{id:"linq:"+id,channel},task.id,work ?? task.id,{label,reason:"named"},sessionId);
    if (authenticated) {
      db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run(id,task.request);
      db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run("linq:"+id,channel,text,"Received.");
    }
    const delivery = decision ? `decision:${task.id}:${decision.approval_id}` : "result:"+task.id;
    notice(db,delivery,channel,progress);
    return task;
  }
  function save(task) {
    recordFinal(db,task.id,{files:images,caption:"Saved caption.",evidence:[]},"verified");
    queueResults(db,task.id,channel,images,`file:${task.id}`,cfg,notice);
    db.prepare("UPDATE outbox SET state='delivered',receipt=id WHERE id GLOB ?").run(`file:${task.id}:*`);
    archives.set(task.turn,{task,completion:{
      status:"success",turn_artifacts:images.map(file=>file.ref),
      message:images.map((file,index)=>`[Slide ${index+1}](${file.ref})`).join("\n"),
    }});
  }
  const api = async (route,data) => {
    const url = new URL(route,"http://native.invalid");
    if (route === "/api/permissions") return {};
    if (route === "/api/decide") { classifiers.push(data); return {ok:false}; }
    if (route === "/api/chat/stream") {
      admissions.push(data);
      const turn = digest(`${data.session_id}:${data.client_request_id}`).slice(0,32);
      return {turn_id:turn};
    }
    if (url.pathname.startsWith("/api/sessions/") && url.pathname.includes("/requests/")) {
      const admission = admissions.find(item=>url.pathname.endsWith("/requests/"+item.client_request_id));
      if (admission) return {receipt:{state:"accepted",turn_id:digest(`${admission.session_id}:${admission.client_request_id}`).slice(0,32)}};
      throw Object.assign(Error("No native receipt"),{status:404});
    }
    if (url.pathname === `/api/sessions/${session}/upload`) {
      const file = data.get("file");
      const hash = digest(Buffer.from(await file.arrayBuffer()));
      if (file.name === ownerPhoto?.name) {
        assert.equal(hash,digest(ownerPhoto.bytes));
        ownerUploads.push(hash);
      } else {
        assert.equal(url.searchParams.get("sha256"),hash);
        uploads.push(hash);
      }
      return {path:"inputs/"+file.name};
    }
    if (url.pathname.startsWith("/api/sessions/") && url.pathname.endsWith("/events")) {
      const turn = url.searchParams.get("turn_id");
      const item = archives.get(turn);
      if (item) {
        assert.equal(url.searchParams.get("include_live"),"0");
        return {turn:{turn_id:turn,request_id:item.task.request,status:"success"},next_after:23,has_more:false,
          events:[{kind:"done",turn_id:turn,sequence:23,payload:item.completion}]};
      }
      return {events:[],live:{},next_after:0,has_more:false};
    }
    if (["/api/integrations/gmail/invitation-mail","/api/integrations/google-calendar/followed-event"].includes(route))
      throw Object.assign(Error("No fixtures for background connector polling"),{status:404});
    unexpected.push(route);
    throw Error("Unexpected fixture API route");
  };
  async function open() {
    db = journal(path);
    server = createService(cfg,db,{api});
    server.listen(0,"127.0.0.1");
    await once(server,"listening");
  }
  async function close() {
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
    db.close();
  }
  t.after(async()=>{
    await close();
    desk.closeAllConnections();
    await new Promise(resolve=>desk.close(resolve));
    rmSync(directory,{recursive:true,force:true});
    assert.deepEqual(unexpected,[]);
    assert.ok(deskCalls.every(([route,call])=>route==="/desk" && ["list","notifications"].includes(call.op)));
  });
  await open();
  async function call(route,body,token=cfg.hosted.token) {
    const response = await fetch(`http://127.0.0.1:${server.address().port}${route}`,{
      method:"POST",headers:{authorization:"Bearer "+token,"x-personal-owner":owner,"content-type":"application/json"},
      body:JSON.stringify(body),
    });
    return {status:response.status,body:await response.json()};
  }
  const send = (id,text,reply,token,sentAt = new Date().toISOString()) =>
    call("/hosted/inbox",{id,sender:owner,text,reply,files:[],sentAt},token);
  async function deliver(task,receipt,id = "result:"+task.id,state = "delivered") {
    assert.equal((await call("/hosted/receipt",{id,receipt,state})).status,200);
  }
  const source = add("source",objective);
  save(source);
  await deliver(source,"sandbox-original-slides");
  const edit = ownerPhoto ? "Fix slide two. Use the attached product photo." : feedback;
  const failed = add(originalCarrier,edit,{work:source.id,state:"unverified",progress:incompleteCarouselFiles,
    authenticated:ownerAuthenticated});
  recordFinal(db,failed.id,{files:[],caption:null,evidence:[]},"unverified");
  archives.set(failed.turn,{task:failed,completion:{
    status:"success",turn_artifacts:[],
    message:"These are visual previews, not final product artwork. The product labels were AI-recreated.",
  }});
  if (ownerPhoto) {
    const insertFile = db.prepare("INSERT INTO incoming_files(id,name,mime,bytes,task,command,session,path) VALUES(?,?,'image/png',?,?,?,?,?)");
    insertFile.run("linq:visual-correction:photo",ownerPhoto.name,ownerPhoto.bytes,failed.id,null,
      photo === "saved path" ? session : null,photo === "saved path" ? ownerPhoto.path : null);
    insertFile.run("linq:visual-correction:parked", "parked-photo.png",images[0].bytes,failed.id,"different-command",session,"inputs/parked-photo.png");
  }
  await deliver(failed,failureReceipt,undefined,failureDelivery);
  const savedFailure = () => db.prepare("SELECT receipt,state,text FROM outbox WHERE id=?").get("result:"+failed.id);
  const count = () => db.prepare("SELECT count(*) AS n FROM tasks").get().n;
  const commandCount = () => db.prepare("SELECT count(*) AS n FROM commands").get().n;
  const scope = id => db.prepare("SELECT task,state FROM result_requests WHERE id=?").get("linq:"+id);
  const work = id => workRun(db,id);
  const pin = id => savedCarouselCorrection(db,id);
  const plan = id => db.prepare("SELECT plan FROM personal_visual_plan_runs WHERE task=?").get(id)?.plan;
  function keepExistingPinWithoutNativeArchive() {
    db.prepare("INSERT INTO personal_carousel_corrections VALUES(?,?)").run(failed.id,JSON.stringify({
      source:source.id,session,positions:null,product:true,
      slides:images.map(({ref,name,mime,hash,bytes})=>({ref,name,mime,sha256:hash,size:bytes.length})),
    }));
    archives.delete(source.turn);
  }
  async function waitForAdmission(id) {
    for (let attempt=0;attempt<100 && !inbound(id)?.turn;attempt++) await delay(10);
    const task = inbound(id);
    assert.ok(task?.turn,`Expected a native retry turn, got ${task?.state}: ${task?.progress}`);
    return task;
  }
  return {source,failed,images,add,save,deliver,send,savedFailure,count,commandCount,lookup,scope,work,pin,plan,inbound,admissions,uploads,classifiers,
    ownerPhoto,ownerUploads,keepExistingPinWithoutNativeArchive,waitForAdmission,restart:async()=>{await close();await open();}};
}

test("an exact signed retry creates one same-revision native task and preserves the delivered failure",async t=>{
  const f = await fixture(t);
  const old = {...f.savedFailure()};
  const unauthorized = await f.send("try","Try again",failureReceipt,"wrong-token");
  assert.equal(unauthorized.status,403);
  assert.equal(f.inbound("try"),undefined);
  const first = await f.send("try","Try again",failureReceipt);
  assert.equal(first.status,200);
  const run = await f.waitForAdmission("try");
  assert.notEqual(run.id,f.failed.id);
  assert.notEqual(run.turn,f.failed.turn);
  assert.equal(run.text,feedback);
  assert.equal(run.session,session);
  assert.equal(f.work(run.id).id,f.source.id);
  assert.equal(f.work(run.id).run_revision,f.work(f.failed.id).run_revision);
  assert.equal(f.pin(run.id).source,f.source.id);
  assert.deepEqual(f.pin(run.id).slides.map(slide=>slide.sha256),f.images.map(file=>file.hash));
  assert.deepEqual(f.uploads,f.images.map(file=>file.hash));
  assert.deepEqual(f.classifiers,[]);
  assert.deepEqual({...f.savedFailure()},old);

  await f.restart();
  assert.deepEqual(await f.send("try","Try again",failureReceipt),first);
  assert.equal(f.inbound("try").id,run.id);
  assert.equal((await f.send("retry-active","Retry",failureReceipt)).status,200);
  assert.equal((await f.send("slides-active","Give me the final slides")).status,200);
  assert.equal(f.inbound("retry-active"),undefined);
  assert.equal(f.scope("slides-active"),undefined);
  assert.equal(f.count(),3);
  assert.equal(f.admissions.length,1);
  assert.deepEqual({...f.savedFailure()},old);
});

test("a short unquoted retry uses the unfinished carousel in the focused project",async t=>{
  const f = await fixture(t);
  assert.equal((await f.send("focused","Retry")).status,200);
  const run = await f.waitForAdmission("focused");
  assert.equal(run.text,feedback);
  assert.equal(run.session,session);
  assert.equal(f.work(run.id).id,f.source.id);
  assert.equal(f.work(run.id).run_revision,f.work(f.failed.id).run_revision);
  assert.equal(f.pin(run.id).source,f.source.id);
  assert.deepEqual(f.classifiers,[]);
});

test("a reply flattened to the owner’s original correction resumes the exact delivered failure",async t=>{
  for (const text of ["Try again","Go"]) await t.test(text,async t=>{
    const f = await fixture(t);
    const savedFailure = {...f.savedFailure()};
    const first = await f.send("flattened",text,originalCarrier);
    assert.equal(first.status,200,JSON.stringify(first.body));
    const run = await f.waitForAdmission("flattened");
    assert.equal(run.text,feedback);
    assert.equal(run.session,session);
    assert.equal(f.work(run.id).id,f.source.id);
    assert.equal(f.work(run.id).run_revision,f.work(f.failed.id).run_revision);
    assert.equal(f.pin(run.id).source,f.source.id);
    assert.deepEqual(f.uploads,f.images.map(file=>file.hash));
    assert.deepEqual({...f.savedFailure()},savedFailure);
    assert.deepEqual(await f.send("flattened",text,originalCarrier),first);
    assert.equal(f.count(),3);
    assert.equal(f.admissions.length,1);
  });
});

test("a flattened owner reply requires the exact authenticated and current correction failure",async t=>{
  for (const [label,options] of [
    ["undelivered failure",{failureDelivery:"sent"}],
    ["owner request without a matching authenticated arrival",{ownerAuthenticated:false}],
    ["reply sent before failure delivery",{}],
  ]) await t.test(label,async t=>{
    const f = await fixture(t,options);
    const time = label === "reply sent before failure delivery" ? new Date(Date.now()-60*60*1000).toISOString() : undefined;
    const answer = await f.send("blocked","Try again",originalCarrier,undefined,time);
    assert.equal(answer.status,200,JSON.stringify(answer.body));
    assert.equal(f.inbound("blocked"),undefined);
    assert.equal(f.count(),2);
    assert.deepEqual(f.admissions,[]);
    assert.deepEqual(f.uploads,[]);
    assert.equal(f.commandCount(),0);
  });

  await t.test("newer visual output in the same revision supersedes the flattened root",async t=>{
    const f = await fixture(t);
    const newer = f.add("newer","Fix the product on slide two.",{work:f.source.id,sameRevision:true});
    f.save(newer);
    await f.deliver(newer,"sandbox-newer-corrected-slides");
    const answer = await f.send("blocked","Try again",originalCarrier);
    assert.equal(answer.status,200,JSON.stringify(answer.body));
    assert.equal(f.inbound("blocked"),undefined);
    assert.equal(f.count(),3);
    assert.deepEqual(f.admissions,[]);
    assert.deepEqual(f.uploads,[]);
  });

  await t.test("an earlier owner root in the same project cannot select the correction",async t=>{
    const f = await fixture(t);
    const answer = await f.send("unrelated","Go","source");
    assert.equal(answer.status,200,JSON.stringify(answer.body));
    assert.equal(f.inbound("unrelated"),undefined);
    assert.equal(f.count(),2);
    assert.deepEqual(f.admissions,[]);
  });

  await t.test("another project’s owner root cannot select the failed carousel",async t=>{
    const f = await fixture(t);
    const other = f.add("other","Research an unrelated coffee menu.",{
      sessionId:"coffee-workspace",label:"Coffee",progress:"The coffee research is complete.",focus:false,
    });
    await f.deliver(other,"sandbox-different-project");
    const answer = await f.send("unrelated","Go","other");
    assert.equal(answer.status,200,JSON.stringify(answer.body));
    assert.equal(f.inbound("unrelated"),undefined);
    assert.equal(f.count(),3);
    assert.deepEqual(f.admissions,[]);
    assert.deepEqual(f.uploads,[]);
  });
});

test("Go retries an exact failed correction while a delivered plan retains its existing go-ahead",async t=>{
  await t.test("quoted correction",async t=>{
    const f = await fixture(t);
    assert.equal((await f.send("go","Go",failureReceipt)).status,200);
    const run = await f.waitForAdmission("go");
    assert.equal(run.text,feedback);
    assert.equal(run.session,session);
    assert.equal(f.pin(run.id).source,f.source.id);
    assert.equal(f.plan(run.id),undefined);
  });
  await t.test("unquoted Go sent after the failure was delivered",async t=>{
    const f = await fixture(t);
    assert.equal((await f.send("go","Go")).status,200);
    const run = await f.waitForAdmission("go");
    assert.equal(run.text,feedback);
    assert.equal(run.session,session);
    assert.equal(f.pin(run.id).source,f.source.id);
  });
  await t.test("unquoted Go sent before the failure was delivered",async t=>{
    const f = await fixture(t);
    const stale = new Date(Date.now()-60*60*1000).toISOString();
    assert.equal((await f.send("stale-go","Go",undefined,undefined,stale)).status,200);
    assert.equal(f.inbound("stale-go"),undefined);
    assert.equal(f.count(),2);
    assert.deepEqual(f.admissions,[]);
    assert.deepEqual(f.uploads,[]);
  });
  await t.test("a newer delivered approval blocks unquoted Go from retrying the carousel",async t=>{
    const f = await fixture(t);
    const decision = {action:"browser_checkout",approval_id:"reservation-fee",detail:"Confirm the reservation with a cancellation fee."};
    const reservation = f.add("booking","Book a table for two.",{
      state:"waiting",sessionId:"restaurant-session",focus:false,decision,retry:Date.now()+60000,
      progress:"Confirm the reservation with a cancellation fee. Reply yes or no.",
    });
    await f.deliver(reservation,"sandbox-newer-approval",`decision:${reservation.id}:${decision.approval_id}`);
    const result = await f.send("go-after-approval","Go");
    assert.equal(result.status,200,JSON.stringify(result.body));
    assert.equal(f.inbound("go-after-approval"),undefined);
    assert.equal(f.count(),3);
    assert.deepEqual(f.admissions,[]);
    assert.deepEqual(f.uploads,[]);
    assert.equal(f.commandCount(),0);
    assert.equal(f.lookup(reservation.id).state,"waiting");
    assert.deepEqual(JSON.parse(f.lookup(reservation.id).decision),decision);
  });
  await t.test("confirmed plan",async t=>{
    const f = await fixture(t);
    const task = f.add("plan","When I say Go, create five new slides with a blue background. For now, confirm the plan and wait.",{
      work:f.source.id,sameRevision:true,progress:"Plan: I’ll create five new slides with a blue background after you say Go.",
    });
    const receipt = "sandbox-confirmed-visual-plan";
    await f.deliver(task,receipt);
    assert.equal((await f.send("go","Go",receipt)).status,200);
    const run = await f.waitForAdmission("go");
    assert.equal(run.session,session);
    assert.equal(f.plan(run.id),task.id);
    assert.equal(f.pin(run.id),null);
    assert.match(f.admissions[0].message,/create five new slides with a blue background/i);
  });
});

test("an exact failure quote can return to the carousel after the owner switches projects",async t=>{
  const f = await fixture(t);
  const other = f.add("other","Research an unrelated coffee menu.",{sessionId:"coffee-workspace",label:"Coffee",progress:"The coffee research is complete."});
  await f.deliver(other,"sandbox-different-project");
  const result = await f.send("return","Retry",failureReceipt);
  assert.equal(result.status,200);
  const run = await f.waitForAdmission("return");
  assert.equal(run.text,feedback);
  assert.equal(run.session,session);
  assert.equal(f.work(run.id).id,f.source.id);
  assert.equal(f.pin(run.id).source,f.source.id);
  assert.deepEqual(f.classifiers,[]);
});

test("a retry reuses the failed run’s existing pin if the original native archive is unavailable",async t=>{
  const f = await fixture(t);
  f.keepExistingPinWithoutNativeArchive();
  assert.equal((await f.send("restore","Try again",failureReceipt)).status,200);
  const run = await f.waitForAdmission("restore");
  assert.deepEqual(f.pin(run.id),{...f.pin(f.failed.id),cutout:true,cutout_review:1});
  assert.deepEqual(f.uploads,f.images.map(file=>file.hash));
  assert.equal(f.admissions.length,1);
});

test("a numbered retry keeps the exact owner's original product photo beside the pinned slides",async t=>{
  for (const photo of ["saved path","durable bytes"]) await t.test(photo,async t=>{
    const f = await fixture(t,{photo});
    assert.equal((await f.send("photo-retry","Try again",failureReceipt)).status,200);
    const run = await f.waitForAdmission("photo-retry");
    assert.equal(run.text,f.failed.text);
    assert.deepEqual(f.pin(run.id).positions,[2]);
    assert.deepEqual(f.uploads,f.images.map(file=>file.hash));
    assert.deepEqual(f.ownerUploads,photo === "saved path" ? [] : [digest(f.ownerPhoto.bytes)]);
    const [admission] = f.admissions;
    assert.deepEqual(new Set(admission.attachments),new Set([f.ownerPhoto.path,...f.images.map(file=>"inputs/"+file.name)]));
    assert.equal(admission.attachments.length,6);
    assert.ok(admission.message.includes(f.ownerPhoto.path));
    assert.match(admission.message,/correct only slide 2/i);
    assert.ok(!admission.message.includes("parked-photo.png"));
  });
});

test("a stale failure quote and bare Yes cannot open a carousel retry",async t=>{
  await t.test("newer visual work keeps the current carousel",async t=>{
    const f = await fixture(t);
    const newer = f.add("newer","Correct the label on the new five-slide carousel.",{work:f.source.id});
    f.save(newer);
    await f.deliver(newer,"sandbox-current-slides");
    assert.equal((await f.send("stale","Retry",failureReceipt)).status,200);
    assert.equal(f.inbound("stale"),undefined);
    assert.equal(f.count(),3);
    assert.deepEqual(f.admissions,[]);
    assert.equal(f.work(f.source.id).current_task,newer.id);
  });
  for (const [label,receipt] of [["quoted Yes",failureReceipt],["unquoted Yes",undefined]]) {
    await t.test(label,async t=>{
      const f = await fixture(t);
      const result = await f.send("yes","Yes",receipt);
      assert.equal(result.status,200,JSON.stringify(result.body));
      assert.equal(f.inbound("yes"),undefined);
      assert.equal(f.count(),2);
      assert.deepEqual(f.admissions,[]);
    });
  }
});
