// Run after cargo build -p kageha-loop --bin kageha-loop.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";
import { journal } from "../../../integrations/personal/assistant.mjs";
import { backend } from "../../../integrations/personal/runtime.mjs";
import { createService } from "../../../integrations/personal/server.mjs";

const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-scheduled-jobs-"));
const binary = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const serverToken = "scheduled-tests-disposable-server-token";
const toolToken = "scheduled-tests-disposable-gateway-token";
const bridgeToken = "scheduled-tests-disposable-bridge-token";
const owner = "+15555550100";
const instruction = "Prepare the fixture briefing using current sources.";
const teamInstruction = "Prepare the scheduled editorial team brief.";
const coordinatorPrompt = "Apply the editorial coordinator's verification rules.";
const commerceBridge = path.join(root, "fixture-commerce.mjs");
const commerceCalls = path.join(root, "fixture-commerce.jsonl");
const modelCalls = [];
let child;
let origin;
let gateway;
let gatewayOrigin;
let personalDb;
let startup = 0;

async function until(check, label, timeout = 20000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const value = await check();
    if (value) return value;
    await delay(100);
  }
  throw Error("Timed out waiting for " + label);
}

const model = http.createServer(async (req, res) => {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  const body = JSON.parse(Buffer.concat(chunks));
  const prompt = body.messages.filter(message => message.role === "user").at(-1)?.content;
  const names = (body.tools || []).map(tool => tool.function.name);
  const toolResults = body.messages.filter(message => message.role === "tool");
  const coordinator = body.messages.some(message => message.role === "system" &&
    typeof message.content === "string" && message.content.includes(coordinatorPrompt));
  modelCalls.push({prompt,names,model:body.model,coordinator,toolResults});
  let message = {role:"assistant",content:"Scheduled fixture result from fresh sources."};
  if (prompt === teamInstruction && names.includes("knowledge_list")) {
    if (toolResults.length < 2) {
      const tool = toolResults.length === 0 ? ["knowledge_list",{}] : ["commerce_read",{app:"meta",operation:"list"}];
      message = {role:"assistant",content:null,tool_calls:[{
        id:"editorial-source-" + toolResults.length,type:"function",
        function:{name:tool[0],arguments:JSON.stringify(tool[1])},
      }]};
    } else {
      message = {role:"assistant",content:"Editorial team result with authorized sources."};
    }
  }
  if (typeof prompt === "string" && /schedule (?:another |a )?fixture briefing/i.test(prompt)) {
    if (body.messages.some(message => message.role === "tool")) {
      message = {role:"assistant",content:"The briefing schedule is saved."};
    } else if (names.includes("scheduled_jobs")) {
      message = {role:"assistant",content:null,tool_calls:[{
        id:"schedule-fixture",type:"function",function:{
          name:"scheduled_jobs",
          arguments:JSON.stringify({
            op:"create",job:{
              name:prompt.includes("another") ? "Phone briefing" : "Fixture briefing",
              instruction, delivery:"imessage",
              timing:{cadence:"daily",timezone:"UTC",time:"09:00"},
            },
          }),
        },
      }]};
    }
  }
  res.end(JSON.stringify({choices:[{message}]}));
});

async function listen(server, port = 0) {
  server.listen(port,"127.0.0.1");
  await once(server,"listening");
  return "http://127.0.0.1:" + server.address().port;
}

function createGateway() {
  return createService({toolToken,bridgeToken,macOwner:owner},personalDb,{
    api:(...args)=>backend(origin,serverToken)(...args),
  });
}

async function start(modelOrigin, personal = true) {
  const file = path.join(root, "backend-" + ++startup + ".log");
  const descriptor = fs.openSync(file,"a",0o600);
  child = spawn(binary,["serve",path.join(root,"workspace"),path.join(root,"state"),"127.0.0.1:0"],{
    env:{
      ...credentialFixture(root), KAGEHA_SERVER_TOKEN:serverToken,
      KAGEHA_PROVIDER_URL:modelOrigin + "/v1/chat/completions", KAGEHA_MODEL:"scheduled-fixture",
      KAGEHA_LEGACY_SESSIONS_DIR:path.join(root,"empty"),
      KAGEHA_COMMERCE_PYTHON:process.execPath,KAGEHA_COMMERCE_BRIDGE:commerceBridge,
      ...(personal ? {KAGEHA_PERSONAL_GATEWAY:gatewayOrigin,KAGEHA_PERSONAL_TOKEN:toolToken} : {}),
    },
    stdio:["ignore",descriptor,descriptor],
  });
  fs.closeSync(descriptor);
  origin = await until(() => {
    const logs = fs.readFileSync(file,"utf8");
    if (child.exitCode !== null || child.signalCode !== null) throw Error(logs);
    const found = logs.match(/listening on ([^\s]+)/);
    return found && "http://" + found[1];
  },"backend startup");
}

async function stop() {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child,"exit");
  child.kill("SIGTERM");
  await exited;
}

function forceDue(id, secondsAgo) {
  const db = new DatabaseSync(path.join(root,"state","native-chats.sqlite"));
  try {
    const due = Math.floor(Date.now()/1000) - secondsAgo;
    assert.equal(db.prepare("UPDATE ui_schedules SET next=? WHERE id=?").run(due,id).changes,1);
  } finally {
    db.close();
  }
}

async function bridge(route, data, token = bridgeToken, expected = 200) {
  const res = await fetch(gatewayOrigin + route,{
    method:"POST",headers:{Authorization:"Bearer " + token,"Content-Type":"application/json"},
    body:JSON.stringify(data),
  });
  const result = await res.json();
  assert.equal(res.status, expected, JSON.stringify(result));
  return result;
}

try {
  fs.mkdirSync(path.join(root,"workspace"));
  fs.writeFileSync(commerceBridge, `
    import fs from "node:fs";
    const call = JSON.parse(fs.readFileSync(0,"utf8"));
    fs.appendFileSync(${JSON.stringify(commerceCalls)}, JSON.stringify(call) + "\\n");
    const settings = {
      "/api/integrations/social": {accounts:[{platform:"instagram",key:"fixture-instagram"}]},
      "/api/integrations/shopify": {configured:true,stores:[{shop:"fixture.myshopify.com"}]},
    };
    if (call.kind === "route" && call.method === "GET" && settings[call.url]) {
      process.stdout.write(JSON.stringify({status:200,body:JSON.stringify(settings[call.url]),type:"application/json"}));
      process.exit(0);
    }
    const allowed = call.kind === "tool" && call.action === "read" && call.app === "meta" &&
      call.agent === "editorial-coordinator" && call.arguments.operation === "list";
    process.stdout.write(JSON.stringify(allowed
      ? {status:200,value:{accounts:[{platform:"instagram",account:"fixture-instagram"}]}}
      : {status:403,error:"Fixture connector denied access"}));
  `);
  const modelOrigin = await listen(model);
  personalDb = journal(path.join(root,"personal.sqlite"));
  gateway = createGateway();
  gatewayOrigin = await listen(gateway);
  await start(modelOrigin);
  const api = (...args) => backend(origin,serverToken)(...args);

  assert.equal((await fetch(origin + "/api/schedules")).status,401);
  for (const integration of ["social", "shopify"]) {
    assert.equal((await fetch(`${origin}/api/integrations/${integration}`)).status, 401);
  }
  assert.equal((await api("/api/integrations/social")).accounts[0].key, "fixture-instagram");
  assert.equal((await api("/api/integrations/shopify")).stores[0].shop, "fixture.myshopify.com");
  await bridge("/internal/scheduled-job",{op:"binding"},bridgeToken,403);
  const {session_id} = await api("/api/sessions",{});
  await api("/api/chat/stream",{session_id,client_request_id:"web-schedule",
    event_stream:"session", message:"Schedule a fixture briefing over iMessage"});
  const job = await until(async () => (await api("/api/schedules")).jobs.find(job=>job.name==="Fixture briefing"),
    "schedule created by regular chat");
  assert.equal(job.delivery,"imessage");
  const listed = await bridge("/bridge/receive",{id:"job-list",sender:owner,text:"List scheduled jobs"});
  assert.match(listed.reply,/Fixture briefing/);
  const phoneEdit = {id:"job-edit",sender:owner,text:"Reschedule scheduled job Fixture briefing to 09:17"};
  const changed = await bridge("/bridge/receive",phoneEdit);
  assert.match(changed.reply,/Fixture briefing/);
  assert.equal((await bridge("/bridge/receive",phoneEdit)).reply,changed.reply);
  const revised = (await api("/api/schedules")).jobs.find(item=>item.id===job.id);
  assert.equal(revised.revision, job.revision + 1);
  assert.equal(revised.timing.time,"09:17");

  await bridge("/bridge/receive",{id:"job-create",sender:owner,
    text:"Please schedule another fixture briefing over iMessage"});
  const phoneJob = await until(async () => (await api("/api/schedules")).jobs.find(item=>item.name==="Phone briefing"),
    "schedule created by an iMessage request");
  const stopped = await bridge("/bridge/receive",{id:"phone-cancel",sender:owner,
    text:"Cancel scheduled job " + phoneJob.id});
  assert.match(stopped.reply,/Cancelled/);
  assert.equal((await api("/api/schedules")).jobs.find(item=>item.id===phoneJob.id).active,false);

  const missed = (await api("/api/schedules",{op:"create",job:{
    name:"Expired briefing",instruction,delivery:"imessage",
    timing:{cadence:"daily",timezone:"UTC",time:"23:55"},
  }})).job;
  await stop();
  forceDue(job.id,15);
  forceDue(missed.id,31*60);
  await start(modelOrigin);
  const result = await until(async () => {
    const {messages} = await bridge("/bridge/poll",{});
    return messages.find(message=>message.text.includes("Scheduled fixture result from fresh sources."));
  },"iMessage outbox result after restart");
  assert.match(result.text,/Fixture briefing/);
  await bridge("/bridge/receipt",{kind:"message",id:result.id,state:"sent"});
  const skipped = await until(async () => {
    const {messages} = await bridge("/bridge/poll",{});
    return messages.find(message=>message.text.includes("missed the scheduled run for “Expired briefing”"));
  },"missed run iMessage");
  assert.ok(skipped);
  const status = await until(async () => {
    const value = await api("/api/schedules",{op:"status",id:job.id});
    return value.runs[0]?.delivery_state === "sent" && value;
  },"iMessage receipt projection");
  assert.equal(status.runs.length,1);
  assert.equal(status.runs[0].state,"completed");
  const findInbox = async () => (await api("/api/work-inbox")).results
    .filter(entry => entry.session === status.runs[0].session_id);
  const initialInbox = await findInbox();
  assert.equal(initialInbox.length, 1);
  assert.equal(initialInbox[0].delivery, "sent");
  const gatewayPort = Number(new URL(gatewayOrigin).port);
  await new Promise(resolve => gateway.close(resolve));
  const offline = await api("/api/work-inbox");
  assert.equal(offline.phone_available, false);
  assert.deepEqual(offline.results.filter(entry => entry.id === initialInbox[0].id), initialInbox);
  gateway = createGateway();
  assert.equal(await listen(gateway, gatewayPort), gatewayOrigin);
  // This standalone bridge only acknowledges assignment to Messages. Reproduce
  // the outbox state the hosted gateway writes after a carrier callback.
  personalDb.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run(result.id);
  assert.equal((await api("/api/work-inbox")).phone_available, true);
  const reconciled = await findInbox();
  assert.equal(reconciled.length, 1);
  assert.equal(reconciled[0].id, initialInbox[0].id);
  assert.equal(reconciled[0].delivery, "delivered");
  assert.equal((await api("/api/schedules",{op:"status",id:job.id})).runs[0].delivery_state,"sent");
  await assert.rejects(api("/api/permissions",{session_id:status.runs[0].session_id,
    profile:"full",confirm_full:true}),error=>error.status===409);
  assert.equal((await api("/api/schedules",{op:"status",id:missed.id})).runs[0].state,"missed");

  await api("/api/provider-setup/connect",{provider_name:"editorial-model",model_id:"editorial-executor",
    model:"editorial-fixture",protocol:"openai_compat",base_url:modelOrigin});
  await api("/api/knowledge-bases",{id:"editorial-selected"});
  await api("/api/knowledge-bases",{id:"editorial-unselected"});
  await api("/api/agents",{id:"editorial-coordinator",name:"Editorial coordinator",system_prompt:coordinatorPrompt,
    knowledge:{inherit_workspace:true,extra_kb_ids:["editorial-unselected"]},
    model_preferences:{executor:["unavailable-editorial-model","editorial-executor"]},
    tool_policy:{allow:["knowledge_list","commerce_read"]}});
  await api("/api/teams",{id:"editorial-team",name:"Editorial team",agents:["editorial-coordinator"],mode:"coordinate"});
  const teamJob = (await api("/api/schedules",{op:"run_now",job:{
    name:"Editorial team brief",instruction:teamInstruction,team_id:"editorial-team",delivery:"imessage",
    knowledge_bases:["editorial-selected"],
  }})).job;
  const teamResult = await until(async () => {
    const {messages} = await bridge("/bridge/poll",{});
    return messages.find(message=>message.text.includes("Editorial team result with authorized sources."));
  },"team coordinator's iMessage brief");
  await bridge("/bridge/receipt",{kind:"message",id:teamResult.id,state:"sent"});
  const teamStatus = await until(async () => {
    const value = await api("/api/schedules",{op:"status",id:teamJob.id});
    return value.runs[0]?.delivery_state === "sent" && value.runs[0];
  },"team iMessage receipt");
  assert.equal(teamStatus.state,"completed");
  const teamSession = await api(`/api/sessions/${teamStatus.session_id}`);
  assert.equal(teamSession.persona_id,"editorial-coordinator");
  const teamCalls = modelCalls.filter(call=>call.prompt===teamInstruction && call.names.length>0);
  assert.ok(teamCalls.length>=3);
  assert.ok(teamCalls.every(call=>call.coordinator && call.model==="editorial-fixture"));
  const teamTools = teamCalls.at(-1);
  assert.deepEqual(teamTools.names.toSorted(),["commerce_read","knowledge_list"]);
  const seenSources = teamTools.toolResults.map(result=>result.content).join("\n");
  assert.match(seenSources,/editorial-selected/);
  assert.doesNotMatch(seenSources,/editorial-unselected/);
  assert.match(seenSources,/fixture-instagram/);
  const adapterCalls = fs.readFileSync(commerceCalls,"utf8").trim().split("\n").map(line=>JSON.parse(line));
  assert.deepEqual(adapterCalls.filter(call=>call.kind==="route").map(({method,url})=>[method,url]),
    [["GET","/api/integrations/social"],["GET","/api/integrations/shopify"]]);
  assert.deepEqual(adapterCalls.filter(call=>call.kind==="tool").map(({agent,action})=>[agent,action]),
    [["editorial-coordinator","read"]]);

  const later = (await api("/api/schedules",{op:"create",job:{
    name:"Later editorial team brief",instruction:teamInstruction,team_id:"editorial-team",
    knowledge_bases:["editorial-selected"],timing:{cadence:"daily",timezone:"UTC",time:"17:00"},
  }})).job;
  await api("/api/agents/editorial-coordinator",{knowledge:{inherit_workspace:false}},"PUT");
  await assert.rejects(api("/api/schedules",{op:"run_now",job:{
    name:"Out-of-scope team brief",instruction:teamInstruction,team_id:"editorial-team",
    knowledge_bases:["editorial-selected"],
  }}),error=>error.status===400 && error.message.includes("does not inherit workspace knowledge"));
  forceDue(later.id,3);
  const blocked = await until(async () => {
    const value = await api("/api/schedules",{op:"status",id:later.id});
    return value.runs[0]?.reason && value.runs[0];
  },"saved schedule with revoked coordinator knowledge inheritance");
  assert.equal(blocked.state,"waiting");
  assert.equal(blocked.session_id,null);
  assert.match(blocked.reason,/unavailable to the scheduled coordinator/);
  assert.equal(modelCalls.filter(call=>call.prompt===teamInstruction && call.names.length>0).length,teamCalls.length);

  await stop();
  await start(modelOrigin,false);
  assert.equal((await api("/api/schedules",{op:"status",id:job.id})).runs.length,1);
  assert.equal(personalDb.prepare("SELECT COUNT(*) AS count FROM outbox WHERE id=?").get(result.id).count,1);
  const runs = modelCalls.filter(call=>call.prompt===instruction && call.names.includes("write_file"));
  assert.equal(runs.length,1);
  assert.ok(runs.every(call=>!call.names.includes("scheduled_jobs") && !call.names.includes("shell")));
  assert.deepEqual(await api("/api/schedules",{op:"preferences",timezone:"America/Vancouver"}),
    {timezone:"America/Vancouver",source:"saved"});
  const standalone = (await api("/api/schedules",{op:"create",job:{
    name:"Standalone result",instruction:"Prepare the standalone fixture result.",
    timing:{cadence:"daily",time:"17:00"},
  }})).job;
  assert.equal(standalone.timing.timezone,"America/Vancouver");
  await stop();
  forceDue(standalone.id,3);
  await start(modelOrigin,false);
  assert.equal((await api("/api/schedules",{op:"preferences"})).timezone,"America/Vancouver");
  const local = await until(async () => {
    const value = await api("/api/schedules",{op:"status",id:standalone.id});
    return value.runs[0]?.state==="completed" && value.runs[0];
  },"standalone scheduled run");
  assert.equal(local.delivery_state,"chat");
  console.log("Verified shared schedules, coordinator identity and source scope, iMessage delivery, restart recovery, retry expiry, and standalone runs.");
} catch (error) {
  for (let index=1;index<=startup;index++) {
    const log = fs.readFileSync(path.join(root,"backend-" + index + ".log"),"utf8");
    if (log) console.error(log);
  }
  throw error;
} finally {
  await stop();
  if (gateway) { gateway.closeAllConnections(); await new Promise(resolve=>gateway.close(resolve)); }
  model.closeAllConnections();
  await new Promise(resolve=>model.close(resolve));
  personalDb?.close();
  fs.rmSync(root,{recursive:true,force:true});
}
