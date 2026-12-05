// Run with Node 22.13+ and KAGEHA_LOOP_BIN. All endpoints and journals are disposable.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath, pathToFileURL } from "node:url";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const nativeBin = process.env.KAGEHA_LOOP_BIN;
assert(nativeBin, "Set KAGEHA_LOOP_BIN to the built native loop binary");
const gatewayDir = process.env.KAGEHA_PERSONAL_GATEWAY_DIR || fileURLToPath(new URL("../../../integrations/personal/",import.meta.url));
const moduleUrl = name => pathToFileURL(path.resolve(gatewayDir,name+".mjs")).href;
const { requestId } = await import(moduleUrl("assistant"));
const { backend } = await import(moduleUrl("runtime"));

const root = fs.mkdtempSync(path.join(tmpdir(),"personal-question-recovery-"));
const owner = "+16045550100", nativeToken = randomUUID(), gatewayToken = randomUUID();
const database = path.join(root,"gateway.sqlite"), stateDir = path.join(root,"native-state");
const request = "Write a one-line label for the sample storage box. Ask which color to use before you write it.";
const question = "Which color should I use for the sample storage box label?";
const answer = "Cobalt blue, please.";
const result = "Sample storage box label: Cobalt blue.";
const initial = {id:"fixture-label-request",sender:owner,text:request,files:[]};
const plainReply = process.argv.includes("--plain-reply");
const requestKey = requestId("linq:"+initial.id);
let native, gateway, db, nativeDb, model, fixtureError;
let questionsAskedByModel = 0, answeredModelCalls = 0;

async function until(check, label, timeout = 15_000) {
  const deadline = Date.now()+timeout;
  while (Date.now() < deadline) {
    if (fixtureError) throw fixtureError;
    const value = await check();
    if (value) return value;
    await sleep(30);
  }
  throw Error(label+" timed out");
}

function respond(res, value, status = 200) {
  res.writeHead(status,{"content-type":"application/json"}).end(JSON.stringify(value));
}

function completion(content, tool_calls) {
  return {choices:[{message:{role:"assistant",content,tool_calls}}]};
}

function modelReply(messages, tools) {
  const user = messages.findLastIndex(message => message.role === "user" && JSON.stringify(message.content).includes(request));
  if (user < 0 || !tools?.some(tool => tool.function?.name === "ask_human"))
    return completion("I’ll check the label preference.");
  const response = messages.slice(user+1).find(message => message.role === "tool" && message.tool_call_id === "label-color");
  if (response) {
    assert.deepEqual(JSON.parse(response.content),{status:"answered",answer});
    answeredModelCalls++;
    return completion(result);
  }
  questionsAskedByModel++;
  return completion(null,[{id:"label-color",type:"function",function:{
    name:"ask_human",arguments:JSON.stringify({question}),
  }}]);
}

async function startModel() {
  model = http.createServer(async (req,res) => {
    try {
      let input = "";
      for await (const chunk of req) input += chunk;
      const body = JSON.parse(input);
      if (req.url === "/desk") {
        assert.equal(req.headers.authorization,"Bearer "+gatewayToken);
        assert(["notifications","list"].includes(body.op));
        return respond(res,{events:[],unresolved:[],errands:[]});
      }
      assert.equal(req.url,"/v1/chat/completions");
      return respond(res,modelReply(body.messages,body.tools));
    } catch (error) {
      fixtureError ??= error;
      return respond(res,{error:"Fixture model assertion failed"},500);
    }
  });
  model.listen(0,"127.0.0.1");
  await once(model,"listening");
  return "http://127.0.0.1:"+model.address().port;
}

async function startProcess(name, executable, args, env, listening) {
  const log = path.join(root,name+".log");
  const fd = fs.openSync(log,"w",0o600);
  const child = spawn(executable,args,{env,stdio:["ignore",fd,fd]});
  fs.closeSync(fd);
  try {
    const address = await until(() => {
      const output = fs.readFileSync(log,"utf8");
      assert(child.exitCode === null && child.signalCode === null,output);
      return output.match(listening)?.[1];
    },name+" start");
    return {child,origin:"http://"+address,log};
  } catch (error) {
    await stopProcess({child});
    throw error;
  }
}

async function stopProcess(process, signal = "SIGKILL") {
  const child = process?.child;
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child,"exit");
  child.kill(signal);
  await exited;
}

const gatewayProgram = `
  import { journal } from ${JSON.stringify(moduleUrl("assistant"))};
  import { createService } from ${JSON.stringify(moduleUrl("server"))};
  const cfg = JSON.parse(process.argv[1]);
  const server = createService(cfg,journal(cfg.database));
  server.listen(0,"127.0.0.1",()=>console.log("Fixture gateway listening on 127.0.0.1:"+server.address().port));
`;

function startGateway(origin, name) {
  const cfg = {database,backend:native.origin,backendToken:nativeToken,ownerPhone:owner,defaultChannel:"imessage",
    personalContinuity:"imessage",personalTopicRouting:"imessage",channelModels:["fixture"],
    hosted:{instance:origin,origin:"https://desk.example.test",token:gatewayToken}};
  return startProcess(name,process.execPath,["--input-type=module","--eval",gatewayProgram,JSON.stringify(cfg)],
    {HOME:root,PATH:"/usr/bin:/bin"},/^Fixture gateway listening on (127\.0\.0\.1:\d+)$/m);
}

async function phone(route, data = {}) {
  const response = await fetch(gateway.origin+"/hosted/"+route,{method:"POST",headers:{
    "x-personal-owner":owner,authorization:"Bearer "+gatewayToken,"content-type":"application/json",
  },body:JSON.stringify(data),signal:AbortSignal.timeout(8_000)});
  const value = await response.json();
  assert.equal(response.status,200,JSON.stringify(value));
  return value;
}

function outbox(id) {
  const row = db.prepare("SELECT id,state,receipt FROM outbox WHERE id=?").get(id);
  return row && {...row};
}

function liveEvents(task) {
  const args = new URLSearchParams({turn_id:task.turn});
  return backend(native.origin,nativeToken)("/api/sessions/"+task.session+"/events?"+args);
}

async function deliver(id, receipt) {
  const message = await until(async () => (await phone("outbox")).messages.find(message => message.id === id),id);
  assert((await phone("allow-delivery",{id})).allowed);
  await phone("receipt",{id,receipt,state:"sent"});
  await phone("receipt",{receipt,state:"delivered"});
  assert.deepEqual(outbox(id),{id,state:"delivered",receipt});
  return message.text;
}

try {
  const modelOrigin = await startModel();
  const workspace = path.join(root,"workspace");
  fs.mkdirSync(workspace);
  const env = {...credentialFixture(root),...isolatedModelFixture(root),HOME:root,PATH:"/usr/bin:/bin",
    KAGEHA_SERVER_TOKEN:nativeToken,KAGEHA_MODEL:"fixture",KAGEHA_LEGACY_SESSIONS_DIR:path.join(root,"legacy"),
    KAGEHA_PROVIDER_URL:modelOrigin+"/v1/chat/completions"};
  const startNative = name => startProcess(name,nativeBin,["serve",workspace,stateDir,"127.0.0.1:0"],env,
    /^Rust chat service listening on (127\.0\.0\.1:\d+)$/m);
  native = await startNative("native-initial");
  gateway = await startGateway(modelOrigin,"gateway-initial");
  db = new DatabaseSync(database,{readOnly:true});
  nativeDb = new DatabaseSync(path.join(stateDir,"native-chats.sqlite"),{readOnly:true});

  await phone("inbox",initial);
  const task = await until(() => db.prepare("SELECT * FROM tasks WHERE request=? AND state='waiting' AND decision IS NOT NULL").get(requestKey),
    "Original question on iMessage");
  const pending = JSON.parse(task.decision);
  assert.equal(pending.action,"ask_human");
  assert.equal(pending.question,question);
  const questionId = pending.approval_id;
  assert.match(questionId,/^question-[a-f0-9]{32}$/);
  const inbox = () => backend(native.origin,nativeToken)("/api/work-inbox");
  const currentAttention = async () => (await inbox()).attention.find(item => item.session === task.session);
  const attention = await currentAttention();
  assert.equal(attention.id,questionId);
  assert.equal(attention.turn,task.turn);
  assert.equal(attention.kind,"question");
  const unauthenticated = await fetch(native.origin+"/api/work-inbox",{redirect:"manual"});
  assert.equal(unauthenticated.status,401);
  const promptId = `decision:${task.id}:${questionId}`;
  const promptReceipt = "fixture-carrier-question";
  const promptText = await deliver(promptId,promptReceipt);
  assert(promptText.startsWith(question));
  const questionLink = new URL(promptText.match(/https:\/\/[^\s]+/)[0]);
  assert.equal(questionLink.origin,"https://desk.example.test");
  assert.equal(questionLink.searchParams.get("session"),task.session);
  assert.equal(questionLink.searchParams.get("turn"),task.turn);
  assert.equal(questionLink.searchParams.get("workItem"),questionId);
  assert.equal((await liveEvents(task)).live.pending_approval.approval_id,questionId);
  assert.equal(questionsAskedByModel,1);

  const oldNativePID = native.child.pid, oldGatewayPID = gateway.child.pid;
  await stopProcess(gateway);
  await stopProcess(native);
  native = await startNative("native-restarted");
  gateway = await startGateway(modelOrigin,"gateway-restarted");
  assert.notEqual(native.child.pid,oldNativePID);
  assert.notEqual(gateway.child.pid,oldGatewayPID);
  const recovered = await until(async () => {
    const page = await liveEvents(task);
    const failed = page.events.find(event => event.kind === "done");
    assert(!failed,"Native terminated while its original iMessage question was pending: "+JSON.stringify(failed?.payload));
    return page.live?.pending_approval;
  },"Original pending question after both restarts");
  assert.equal(recovered.approval_id,questionId);
  assert.equal((await currentAttention()).id,questionId);
  assert.equal(recovered.turn_id,task.turn);
  assert.equal(recovered.session_id,task.session);
  assert.deepEqual(outbox(promptId),{id:promptId,state:"delivered",receipt:promptReceipt});
  const queued = (await phone("outbox")).messages;
  assert(!queued.some(message => message.id.startsWith("decision:")),"Gateway delivered the question again after restart");
  assert.deepEqual(nativeDb.prepare("SELECT id,chat,turn,response FROM ui_questions").all().map(row => ({...row})),[
    {id:questionId,chat:task.session,turn:task.turn,response:null},
  ]);

  const reply = {id:"fixture-label-answer",sender:owner,text:answer,files:[],
    ...(plainReply ? {sentAt:new Date().toISOString()} : {reply:promptReceipt})};
  // An at-least-once carrier redelivery uses the same inbound message ID.
  await phone("inbox",reply);
  await phone("inbox",reply);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,1,"The original answer started another iMessage task");
  const resultId = "result:"+task.id;
  const resultText = await deliver(resultId,"fixture-carrier-result");
  assert(resultText.startsWith(result));
  const resultLink = new URL(resultText.match(/https:\/\/[^\s]+/)[0]);
  assert.equal(resultLink.searchParams.get("turn"),task.turn);
  assert.equal(resultLink.searchParams.get("focus"),"result");
  await phone("inbox",reply);
  await sleep(450);
  const final = db.prepare("SELECT * FROM tasks WHERE id=?").get(task.id);
  assert.equal(final.state,"success");
  assert.equal(final.session,task.session);
  assert.equal(final.turn,task.turn);
  assert.equal(final.decision,null);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,1);
  assert.deepEqual(db.prepare("SELECT task,kind,state FROM commands").all().map(row => ({...row})),[
    {task:task.id,kind:"answer",state:"done"},
  ]);
  assert.deepEqual(db.prepare("SELECT id FROM outbox WHERE id GLOB 'decision:*' OR id GLOB 'result:*' ORDER BY rowid").all().map(row => row.id),
    [promptId,resultId]);
  const row = nativeDb.prepare("SELECT id,chat,turn,response FROM ui_questions").get();
  assert.deepEqual({...row,response:JSON.parse(row.response)},
    {id:questionId,chat:task.session,turn:task.turn,response:{status:"answered",answer}});
  const page = await liveEvents(final);
  assert.equal(await currentAttention(),undefined);
  const events = kind => page.events.filter(event => event.kind === kind);
  assert.deepEqual(events("approval_required").map(event => event.payload.approval_id),[questionId]);
  assert.deepEqual(events("approval_resolved").map(event => [event.payload.approval_id,event.payload.answer]),[[questionId,answer]]);
  assert.equal(events("done").length,1);
  assert.match(events("done")[0].payload.message,/Cobalt blue/);
  assert.equal(questionsAskedByModel,1);
  assert.equal(answeredModelCalls,1);
  console.log(JSON.stringify({scenario:"imessage-question-recovery",native_process_restarted:true,gateway_process_restarted:true,
    same_question:true,same_delivery_receipt:true,same_task_session_turn:true,native_question_resolutions:1,
    owner_results:1,repeated_questions:0,duplicate_effects:0,answer_route:plainReply ? "plain text" : "quoted reply",
    carrier:"disposable fixture"}));
} catch (error) {
  for (const process of [gateway,native]) if (process?.log) console.error(fs.readFileSync(process.log,"utf8").slice(-1600));
  if (db && nativeDb) console.error(JSON.stringify({
    tasks:db.prepare("SELECT id,state,progress,decision FROM tasks ORDER BY id").all(),
    commands:db.prepare("SELECT id,task,kind,state FROM commands ORDER BY rowid").all(),
    outbox:db.prepare("SELECT id,state,text FROM outbox ORDER BY rowid").all(),
    questions:nativeDb.prepare("SELECT id,turn,response FROM ui_questions ORDER BY rowid").all(),
    questionsAskedByModel,answeredModelCalls,
  }));
  throw fixtureError || error;
} finally {
  await Promise.all([stopProcess(gateway),stopProcess(native)]);
  db?.close();
  nativeDb?.close();
  if (model?.listening) {
    model.closeAllConnections();
    await new Promise(resolve => model.close(resolve));
  }
  fs.rmSync(root,{recursive:true,force:true});
}
