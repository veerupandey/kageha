// Uses a simulated capture device and messaging routes. No real app or account is contacted.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";
import { journal } from "../../../integrations/personal/assistant.mjs";
import { attachment } from "../../../integrations/personal/results.mjs";
import { backend } from "../../../integrations/personal/runtime.mjs";
import { createService } from "../../../integrations/personal/server.mjs";

const require = createRequire(new URL("../../../integrations/personal/package.json",import.meta.url));
const sharp = require("sharp");
const root = fs.mkdtempSync(path.join(os.tmpdir(),"kageha-scheduled-capture-"));
const binary = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const ownerToken = "capture-fixture-owner-private-server-token";
const toolToken = "capture-fixture-personal-private-tool-token";
const bridgeToken = "capture-fixture-private-imessage-bridge-token";
const owner = "+15555550100";
const app = {id:"com.fixture.Codex",name:"Codex"};
const captureBytes = await sharp({create:{width:32,height:24,channels:3,background:"#145089"}}).jpeg().toBuffer();
const sms = [];
let origin;
let gateway;
let gatewayOrigin;
let personalDb;
let child;
let captureWorker;
let settings;
let modelOrigin;
let modelCalls = 0;

async function until(check,label,timeout=25000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const result = await check();
    if (result) return result;
    await delay(75);
  }
  throw Error("Timed out waiting for " + label);
}

async function listen(server) {
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  return "http://127.0.0.1:" + server.address().port;
}

async function post(host,route,token,body,expected=200,headers={}) {
  const response = await fetch(host+route,{method:"POST",
    headers:{Authorization:"Bearer "+token,"Content-Type":"application/json",...headers},
    body:JSON.stringify(body)});
  if (response.headers.get("content-type")==="image/jpeg") {
    assert.equal(response.status,expected);
    return Buffer.from(await response.arrayBuffer());
  }
  const result = await response.json();
  assert.equal(response.status,expected,JSON.stringify(result));
  return result;
}

const api = (route,body,expected) => post(origin,route,ownerToken,body,expected);
const bridge = (route,body) => post(gatewayOrigin,route,bridgeToken,body);
function device(route,identity,body={},expected=200) {
  return post(origin,"/api/capture-device/"+route,identity.secret,body,expected,
    {"X-Kageha-Capture-Device":identity.id});
}

const model = http.createServer(async (req,res) => {
  const chunks=[];
  for await (const chunk of req) chunks.push(chunk);
  const input=JSON.parse(Buffer.concat(chunks));
  modelCalls++;
  let message={role:"assistant",content:"Scheduled screenshot saved."};
  if (settings && !input.messages.some(message=>message.role==="tool") &&
      input.tools?.some(tool=>tool.function.name==="scheduled_jobs")) {
    message={role:"assistant",content:null,tool_calls:[{
      id:"fixture-schedule-capture",type:"function",function:{
        name:"scheduled_jobs",arguments:JSON.stringify({op:"create",job:settings}),
      },
    }]};
  }
  res.end(JSON.stringify({choices:[{message}]}));
});

async function start() {
  const log = fs.openSync(path.join(root,"backend.log"),"a",0o600);
  child=spawn(binary,["serve",path.join(root,"workspace"),path.join(root,"state"),"127.0.0.1:0"],{
    env:{...credentialFixture(root),KAGEHA_SERVER_TOKEN:ownerToken,
      KAGEHA_PERSONAL_GATEWAY:gatewayOrigin,KAGEHA_PERSONAL_TOKEN:toolToken,
      KAGEHA_PROVIDER_URL:modelOrigin+"/v1/chat/completions",KAGEHA_MODEL:"capture-fixture",
      KAGEHA_LEGACY_SESSIONS_DIR:path.join(root,"empty")},
    stdio:["ignore",log,log],
  });
  fs.closeSync(log);
  origin=await until(()=>{
    const logs=fs.readFileSync(path.join(root,"backend.log"),"utf8");
    if (child.exitCode !== null || child.signalCode !== null) throw Error(logs);
    const matches=[...logs.matchAll(/listening on ([^\s]+)/g)];
    return matches.at(-1) && "http://"+matches.at(-1)[1];
  },"backend");
}

function forceDue(id, secondsAgo = 2) {
  const db=new DatabaseSync(path.join(root,"state","native-chats.sqlite"));
  try {
    db.exec("PRAGMA busy_timeout=3000");
    const result=db.prepare("UPDATE ui_schedules SET next=? WHERE id=?").run(Math.floor(Date.now()/1000)-secondsAgo,id);
    assert.equal(result.changes,1);
  } finally {db.close();}
}

async function jobs() {
  const res=await fetch(origin+"/api/schedules",{headers:{Authorization:"Bearer "+ownerToken}});
  assert.equal(res.status,200);
  return (await res.json()).jobs;
}

async function capture(identity, turn) {
  return device("complete",identity,{...turn,jpeg:captureBytes.toString("base64"),captured_at:Math.floor(Date.now()/1000)});
}

async function status(id) {return (await api("/api/schedules",{op:"status",id})).runs[0];}

try {
  fs.mkdirSync(path.join(root,"workspace"));
  personalDb=journal(path.join(root,"personal.sqlite"));
  personalDb.prepare("INSERT INTO meta VALUES ('whatsapp-owner', ?)").run("15555550100@s.whatsapp.net");
  gateway=createService({
    toolToken,bridgeToken,macOwner:owner,ownerPhone:owner,whatsappSelfChat:true,
    sid:"AC"+"1".repeat(32),auth:"simulated-twilio",number:"+15555550101",
    publicUrl:"https://hooks.fixture.test",scheduledFilesOrigin:"https://kageha.fixture.test",
  },personalDb,{
    api:Object.assign((...args)=>backend(origin,ownerToken)(...args),{file:(...args)=>backend(origin,ownerToken).file(...args)}),
    client:{messages:{create:async (request)=>{sms.push(request);return {sid:"SMS-"+sms.length};}}},
  });
  modelOrigin=await listen(model);
  gatewayOrigin=await listen(gateway);
  await start();
  const first=await api("/api/capture-devices",{op:"enroll",label:"Mac One",apps:[app]});
  const second=await api("/api/capture-devices",{op:"enroll",label:"Mac Two",apps:[app]});
  const other=await api("/api/capture-devices",{op:"enroll",label:"Not approved for this job",apps:[app]});
  const wrongApp=await api("/api/capture-devices",{op:"enroll",label:"Mail only",apps:[{id:"com.fixture.Mail",name:"Mail"}]});
  const registered=(await api("/api/schedules",{op:"devices"})).devices;
  assert.equal(registered.length,4);
  assert.ok(registered.every(device=>!device.secret));
  assert.equal((await fetch(origin+"/api/schedules",{headers:{Authorization:"Bearer "+first.secret}})).status,401);
  await post(origin,"/api/capture-device/claim",ownerToken,{},401,{"X-Kageha-Capture-Device":first.id});
  const timing={cadence:"daily",timezone:"UTC",time:"08:00"};
  const target={app_id:app.id,devices:[first.id,second.id],window_title:"My Codex Window"};
  await api("/api/schedules",{op:"create",job:{name:"Invalid scope",timing,capture:{...target,devices:[wrongApp.id]}}},409);

  settings={name:"Codex window via iMessage",delivery:"imessage",timing,capture:target};
  const {session_id}=await api("/api/sessions",{});
  await api("/api/chat/stream",{session_id,client_request_id:"capture-fixture",event_stream:"session",
    message:"Every day at eight UTC, send a screenshot of My Codex Window from either approved Mac over iMessage."});
  const imessage=await until(async ()=>(await jobs()).find(job=>job.name===settings.name),"chat-created capture");
  const whatsapp=(await api("/api/schedules",{op:"create",job:{...settings,name:"Codex via WhatsApp",delivery:"whatsapp"}})).job;
  const smsJob=(await api("/api/schedules",{op:"create",job:{...settings,name:"Codex via SMS",delivery:"sms"}})).job;
  const missed=(await api("/api/schedules",{op:"create",job:{...settings,name:"Missed screenshot",delivery:"imessage"}})).job;
  forceDue(imessage.id);
  await until(async ()=>(await status(imessage.id))?.state==="waiting_for_device","capture queue");
  assert.equal((await device("claim",other)).capture,null);
  const lease=(await device("claim",first)).capture;
  assert.equal(lease.app_id,app.id);
  assert.equal(lease.window_title,target.window_title);
  assert.equal((await device("claim",second)).capture,null);
  await device("complete",other,{...lease,reason:"locked"},409);
  await device("complete",first,{...lease,reason:"locked"});
  const failover=(await device("claim",second)).capture;
  assert.equal(failover.turn,lease.turn);
  await device("complete",second,{...failover,jpeg:Buffer.from("wrong format").toString("base64"),
    captured_at:Math.floor(Date.now()/1000)},400);
  await capture(second,failover);
  await capture(second,failover);
  const result=await status(imessage.id);
  assert.equal(result.state,"completed");
  assert.equal(result.device,"Mac Two");
  assert.ok(result.captured_at);
  const message=await until(async ()=>(await bridge("/bridge/poll",{})).messages.find(
    item=>item.attachment==="scheduled-screenshot.jpg"),"iMessage attachment");
  const jpeg=await bridge("/bridge/attachment",{id:message.id});
  assert.equal((await sharp(jpeg).metadata()).width,32);
  await bridge("/bridge/receipt",{kind:"message",id:message.id,state:"sent"});

  forceDue(whatsapp.id);
  const wa=await until(async ()=>(await device("claim",second)).capture,"WhatsApp capture");
  await capture(second,wa);
  const waAttachment=await until(()=>{
    const row=personalDb.prepare("SELECT id FROM outbox WHERE channel='whatsapp' AND id LIKE 'file:%'").get();
    return row && attachment(personalDb,row.id);
  },"linked WhatsApp attachment");
  assert.equal(waAttachment.mime,"image/jpeg");
  assert.deepEqual(Buffer.from(waAttachment.bytes),jpeg);

  forceDue(smsJob.id);
  const smsLease=await until(async ()=>(await device("claim",second)).capture,"SMS capture");
  await capture(second,smsLease);
  const smsMessage=await until(()=>sms.find(item=>item.body.includes("Open screenshot in Kageha")),"SMS file link");
  assert.equal(smsMessage.to,owner);
  const link=new URL(smsMessage.body.split("\n").at(-1));
  assert.equal(link.origin,"https://kageha.fixture.test");
  assert.equal(link.pathname,"/login");
  const privateFile=link.searchParams.get("next");
  assert.match(privateFile,/\/api\/sessions\/scheduled-[a-f0-9]+\/files\/artifacts\/scheduled-screenshot\.jpg$/);
  assert.equal((await fetch(origin+privateFile)).status,401);
  const download=await fetch(origin+privateFile,{headers:{Authorization:"Bearer "+ownerToken}});
  assert.equal(download.status,200);
  assert.deepEqual(Buffer.from(await download.arrayBuffer()),jpeg);

  forceDue(missed.id,31*60);
  await until(async ()=>(await status(missed.id))?.state==="missed","capture cutoff");
  await until(async ()=>(await bridge("/bridge/poll",{})).messages.find(
    item=>item.text.includes("missed the scheduled run for “Missed screenshot”")),"missed capture notification");
  if (process.platform === "darwin") {
    const ownerFile=path.join(root,"owner.token");
    const deviceFile=path.join(root,"worker.json");
    const helper=path.join(root,"fake-computer");
    fs.writeFileSync(ownerFile,ownerToken,{mode:0o600});
    fs.writeFileSync(helper,`#!${process.execPath}
const fs = require("node:fs");
const readline = require("node:readline");
const epoch="fixture";
forLoop();
async function forLoop() {
  const input=readline.createInterface({input:process.stdin});
  for await (const line of input) {
    const {id,args:{operation,args}}=JSON.parse(line);
    let result;
    if (operation==="info") result={status:"ok",protocol:2,service_epoch:epoch,
      operations:["activity","permissions","list_apps","list_windows","inspect"]};
    if (operation==="activity") result={status:"ok",result:{screen_locked:false}};
    if (operation==="permissions") result={status:"ok",result:{screen_recording:true}};
    if (operation==="list_apps") result={status:"ok",result:{apps:[
      {running:true,pid:8,bundle_id:"com.fixture.Mail"},
      {running:true,pid:42,bundle_id:${JSON.stringify(app.id)}}]}};
    if (operation==="list_windows" && args.pid===42) result={status:"ok",result:{windows:[
      {window_id:1,title:"Other window",is_on_screen:true},
      {window_id:7,title:"My Codex Window",is_on_screen:true}]}};
    if (operation==="inspect" && args.pid===42 && args.window_id===7 &&
        args.expected_bundle_id===${JSON.stringify(app.id)} && args.include_screenshot===true &&
        args.include_accessibility_tree===false) {
      const root=process.argv[4]+".captures";
      fs.mkdirSync(root,{recursive:true,mode:0o700});
      const file=root+"/fixture.jpg";
      fs.writeFileSync(file,Buffer.from(${JSON.stringify(captureBytes.toString("base64"))},"base64"),{mode:0o600});
      result={status:"ok",result:{pid:42,window_id:7,bundle_id:args.expected_bundle_id,
        screenshot_file_path:file,window_title:"My Codex Window"}};
    }
    process.stdout.write(JSON.stringify({id,result:result||{status:"error"}})+"\\n");
  }
}
`,{mode:0o700});
    execFileSync(binary,["capture-device","enroll",origin,ownerFile,deviceFile,"Fixture Mac",app.id+"=Codex"]);
    const enrolled=JSON.parse(fs.readFileSync(deviceFile,"utf8"));
    assert.equal(fs.statSync(deviceFile).mode & 0o777,0o600);
    const runnerJob=(await api("/api/schedules",{op:"create",job:{
      name:"Capture worker test",timing,capture:{...target,devices:[enrolled.id]},
    }})).job;
    forceDue(runnerJob.id);
    captureWorker=spawn(binary,["capture-device","run",deviceFile],{
      env:{KAGEHA_COMPUTER_BIN:helper},stdio:"inherit",
    });
    const local=await until(async ()=>{
      const run=await status(runnerJob.id);
      return run?.state==="completed" && run;
    },"actual capture worker with the read-only helper fixture");
    assert.equal(local.device,"Fixture Mac");
    await api("/api/capture-devices",{op:"revoke",id:enrolled.id});
    await device("claim",enrolled,{},401);
  }
  assert.ok(modelCalls>0,"chat tool was exercised");
  console.log("Verified approved app and devices, lease and failover, screenshot bytes, iMessage/WhatsApp attachments, SMS private link, and expiry.");
} catch (error) {
  if (fs.existsSync(path.join(root,"backend.log"))) console.error(fs.readFileSync(path.join(root,"backend.log"),"utf8"));
  throw error;
} finally {
  if (captureWorker && captureWorker.exitCode===null && captureWorker.signalCode===null) {
    const finished=once(captureWorker,"exit");
    captureWorker.kill("SIGTERM");
    await finished;
  }
  if (child && child.exitCode===null && child.signalCode===null) {
    const finished=once(child,"exit");
    child.kill("SIGTERM");
    await finished;
  }
  if (gateway) {gateway.closeAllConnections();await new Promise(resolve=>gateway.close(resolve));}
  model.closeAllConnections();
  await new Promise(resolve=>model.close(resolve));
  personalDb?.close();
  fs.rmSync(root,{force:true,recursive:true});
}
