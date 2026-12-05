// Private-channel continuity through the real workspace and gateway with disposable providers.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { EventEmitter, once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";
import { journal } from "../../../integrations/personal/assistant.mjs";
import { createService } from "../../../integrations/personal/server.mjs";
import { backend } from "../../../integrations/personal/runtime.mjs";
import { linkedWhatsApp } from "../../../integrations/whatsapp-qr/personal.mjs";

const root = fs.mkdtempSync(path.join(os.tmpdir(),"kageha-channel-handoff-"));
const stateDir = path.join(root,"state");
const workspace = path.join(root,"workspace");
const token = randomUUID(), hostedToken = randomUUID(), toolToken = randomUUID();
const phoneOwner = "+16045550100";
const whatsappOwner = "16045550100@s.whatsapp.net";
const publicOrigin = "https://desk.example.test";
const binary = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const questions = "Which fixture finish should I use?";
const answer = "Use cobalt blue.";
const channels = [];
const telegramUpdates = [];
const telegramSent = [];
const whatsappSent = [];
const whatsappAcks = new Map();
const db = journal(path.join(root,"gateway.sqlite"));
let child, origin, nativeDb, logs = "", failure, holdTelegramReceipt = false, crashed = false;
let requests = 0;
let finishRevokedRun;
fs.mkdirSync(workspace);

async function until(description, observe, timeout = 18_000) {
  for (const deadline = Date.now() + timeout; Date.now() < deadline;) {
    if (failure) throw failure;
    const value = await observe();
    if (value) return value;
    await delay(45);
  }
  throw Error("Timed out waiting for " + description);
}
async function listen(server, protocol = "http") {
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  channels.push(server);
  return protocol + "://127.0.0.1:" + server.address().port;
}
async function stopNative() {
  if (child?.exitCode !== null || child?.signalCode !== null) return;
  const done = once(child,"exit");
  child.kill("SIGKILL");
  await done;
}
const collect = async req => {
  let input = "";
  for await (const chunk of req) input += chunk;
  return JSON.parse(input || "{}");
};
const json = (res, value) => res.writeHead(200,{"content-type":"application/json"}).end(JSON.stringify(value));
const completion = (res,content,tool_calls) => json(res,{choices:[{message:{role:"assistant",content,tool_calls}}]});
const model = http.createServer(async (req,res) => {
  try {
    const body = await collect(req);
    if (req.url === "/desk") return json(res,{events:[],unresolved:[],errands:[]});
    const index = body.messages.findLastIndex(item=>item.role === "user" &&
      /Ask about the fixture finish|Revise only the earlier fixture\.|Revise the returned fixture again\.|verified fixture|Hold the fixture revision/i.test(String(item.content)));
    const latest = String(body.messages[index]?.content);
    const after = body.messages.slice(index+1);
    if (/^Ask about the fixture finish/.test(latest)) {
      const reply = after.find(item=>item.tool_call_id === "fixture-finish");
      if (reply) {
        assert.equal(JSON.parse(reply.content).answer,answer);
        if (latest.includes("two checks")) {
          const format = after.find(item=>item.tool_call_id === "fixture-format");
          if (!format) return completion(res,null,[{id:"fixture-format",type:"function",function:{
            name:"ask_human",arguments:JSON.stringify({question:"Which fixture layout should I use?"}),
          }}]);
          assert.equal(JSON.parse(format.content).answer,"Wide layout.");
        }
        return completion(res,"Verified result for the fixture in cobalt blue.");
      }
      return completion(res,null,[{id:"fixture-finish",type:"function",function:{name:"ask_human",arguments:JSON.stringify({question:questions})}}]);
    }
    if (latest === "Revise only the earlier fixture.") {
      const revision = body.messages.find(item=>String(item.content).includes("saved_response"));
      assert.match(String(revision?.content),/Older verified fixture/);
      assert.doesNotMatch(String(revision?.content),/Newer verified fixture/);
      return completion(res,"Revision of the original fixture result.");
    }
    if (latest === "Revise the returned fixture again.") {
      const revision = body.messages.find(item=>String(item.content).includes("saved_response"));
      assert.match(String(revision?.content),/Revision of the original fixture result/);
      return completion(res,"Revision from the returned result.");
    }
    if (latest === "Hold the fixture revision while the channel changes.") {
      await new Promise(resolve=>{ finishRevokedRun = resolve; });
      return completion(res,"Completed after the channel changed.");
    }
    if (/verified fixture/i.test(latest)) return completion(res,latest);
    return completion(res,"Fixture message acknowledged.");
  } catch (error) { failure ??= error; res.writeHead(500).end("{}"); }
});

execFileSync("/usr/bin/openssl",["req","-x509","-newkey","rsa:2048","-nodes","-days","1",
  "-subj","/CN=127.0.0.1","-addext","subjectAltName=IP:127.0.0.1",
  "-addext","basicConstraints=critical,CA:FALSE","-keyout",path.join(root,"key.pem"),
  "-out",path.join(root,"cert.pem")],{stdio:"ignore"});
const telegram = https.createServer({key:fs.readFileSync(path.join(root,"key.pem")),cert:fs.readFileSync(path.join(root,"cert.pem"))},async (req,res) => {
  const data = await collect(req);
  if (req.url.endsWith("/getUpdates")) return json(res,{ok:true,result:telegramUpdates.filter(v=>v.update_id>=data.offset)});
  if (req.url.endsWith("/getMe")) return json(res,{ok:true,result:{id:90001,is_bot:true}});
  assert(req.url.endsWith("/sendMessage"),req.url);
  const result = {message_id:1000+telegramSent.length,chat:{id:Number(data.chat_id),type:"private"},text:data.text};
  telegramSent.push({...result,replyMarkup:data.reply_markup,linkPreview:data.link_preview_options});
  if (holdTelegramReceipt) { holdTelegramReceipt = false; return req.socket.destroy(); }
  return json(res,{ok:true,result});
});

const ownerApi = (...args) => backend(origin,token)(...args);
const socketEvents = new EventEmitter();
const cfg = {toolToken,ownerPhone:phoneOwner,defaultChannel:"imessage",whatsappSelfChat:true,personalContinuity:"imessage",
  channelModels:["fixture"],hosted:{origin:publicOrigin,token:hostedToken}};
let gateway, stopWhatsApp, gatewayOrigin;
let whatsappSocketOwner = whatsappOwner;

async function phone(route, data = {}, status = 200) {
  const response = await fetch(gatewayOrigin+"/hosted/"+route,{method:"POST",headers:{
    "x-personal-owner":phoneOwner,authorization:"Bearer "+hostedToken,"content-type":"application/json",
  },body:JSON.stringify(data),signal:AbortSignal.timeout(6000)});
  const value = await response.json();
  assert.equal(response.status,status,JSON.stringify(value));
  return value;
}
function telegramUpdate({number,sender=123,chat=sender,type="private",text,quote}) {
  telegramUpdates.push({update_id:number,message:{message_id:number,from:{id:sender},chat:{id:chat,type},
    text,reply_to_message:quote}});
}
function whatsappReply(id,text,quotedReceipt,remoteJid = whatsappOwner,type="notify",age=0) {
  socketEvents.emit("messages.upsert",{type,messages:[{
    key:{id,fromMe:true,remoteJid},
    message:{extendedTextMessage:{text,contextInfo:{stanzaId:quotedReceipt}}},
    messageTimestamp:Math.floor(Date.now()/1000)-age,
  }]});
}
async function api(route, data, status = 200, method = data ? "POST" : "GET", auth = token) {
  const response = await fetch(origin+route,{method,headers:{Authorization:"Bearer "+auth,"content-type":"application/json"},
    body:data && JSON.stringify(data),signal:AbortSignal.timeout(12000)});
  const body = await response.json();
  assert.equal(response.status,status,JSON.stringify(body));
  return body;
}
const handoffPath = session => "/api/sessions/"+session+"/handoff";
const destinations = (session,turn) => api(handoffPath(session)+"?turn="+turn);
async function handoff(session,target,channel,status = 200) {
  const found = (await destinations(session,target.turn)).destinations.find(d=>d.channel === channel);
  assert(found,"Missing "+channel);
  return api(handoffPath(session),{target,channel,binding:found.binding},status);
}
async function run(session,message) {
  return api("/api/chat/stream",{session_id:session,client_request_id:"fixture-"+ ++requests,message,event_stream:"session"});
}
const exactResult = (session,turn) => api("/api/sessions/"+session+"/turns/"+turn);
async function terminal(session,turn) {
  return until("saved result "+turn,async () => {
    const result = await exactResult(session,turn);
    return result.status === "completed" && result;
  });
}

try {
  const modelOrigin = await listen(model);
  const botOrigin = await listen(telegram,"https");
  cfg.hosted.instance = modelOrigin;
  gateway = createService(cfg,db,{api:ownerApi});
  gatewayOrigin = await listen(gateway);
  stopWhatsApp = linkedWhatsApp(db,path.join(root,"whatsapp"),(_journal,input)=>gateway.receiveLinkedWhatsApp(input),()=>{
    setImmediate(()=>socketEvents.emit("connection.update",{connection:"open"}));
    return {ev:socketEvents,user:{id:whatsappSocketOwner},end(){},sendPresenceUpdate:async()=>{},
      waitForMessage(id) { return new Promise(resolve=>whatsappAcks.set(id,resolve)); },
      async relayMessage(jid,payload,{messageId}) {
        whatsappSent.push({jid,text:payload.conversation ?? payload.extendedTextMessage?.text,receipt:messageId});
        whatsappAcks.get(messageId)?.({tag:"ack",attrs:{id:messageId,class:"message"}});
        whatsappAcks.delete(messageId);
      }};
  },undefined,gateway.canSendWhatsAppHandoff);
  const env = {...credentialFixture(root),...isolatedModelFixture(root),HOME:root,PATH:process.env.PATH,
    KAGEHA_PERSONAL_GATEWAY:gatewayOrigin,KAGEHA_PERSONAL_TOKEN:toolToken,
    KAGEHA_SERVER_TOKEN:token,KAGEHA_MODEL:"fixture",KAGEHA_LEGACY_SESSIONS_DIR:path.join(root,"legacy"),
    KAGEHA_CA_BUNDLE:path.join(root,"cert.pem"),KAGEHA_PROVIDER_URL:modelOrigin+"/v1/chat/completions",
    ...(process.env.KAGEHA_WEBUI_DIST && {KAGEHA_WEBUI_DIST:process.env.KAGEHA_WEBUI_DIST})};
  const start = async () => {
    origin = null;
    let output = "";
    child = spawn(binary,["serve",workspace,stateDir,"127.0.0.1:0"],{env,stdio:["ignore","ignore","pipe"]});
    child.stderr.on("data",chunk=>{
      output += chunk;
      logs += chunk;
      const address = output.match(/listening on (127\.0\.0\.1:\d+)/)?.[1];
      if (address) origin = "http://"+address;
    });
    await until("workspace startup",()=>origin);
  };
  await start();
  nativeDb = new DatabaseSync(path.join(stateDir,"native-chats.sqlite"),{readOnly:true});
  const {session_id:session} = await api("/api/sessions",{title:"Fixture shared handoff"});
  const source = await run(session,"Older verified fixture result.");
  await terminal(session,source.turn_id);
  const newer = await run(session,"Newer verified fixture result.");
  await terminal(session,newer.turn_id);
  const turn = await run(session,"Ask about the fixture finish before proceeding.");
  const pending = await until("exact workspace question",async ()=>(await api("/api/sessions/"+session)).pending_approval);
  const target = {turn:turn.turn_id,kind:"question",item:pending.approval_id};
  const [a,b] = await Promise.all([handoff(session,target,"imessage"),handoff(session,target,"imessage")]);
  assert.equal(a.handoffs[0].id,b.handoffs[0].id);
  const id = a.handoffs[0].id;
  const offered = await until("iMessage private link",async ()=>(await phone("outbox")).messages.find(row=>row.id===id));
  const questionLink = new URL(offered.text.match(/https:\/\/\S+/)[0]);
  assert.equal(questionLink.origin,publicOrigin);
  assert.equal(questionLink.searchParams.get("turn"),turn.turn_id);
  assert.equal(questionLink.searchParams.get("workItem"),pending.approval_id);
  assert(!offered.text.includes(questions),"Handoff preview exposed private question text");
  await phone("receipt",{id,receipt:"imessage-fixture-parent",state:"sent"});
  await until("provider acceptance",async ()=>(await destinations(session,turn.turn_id)).handoffs.find(row=>row.id===id && row.state==="sent"));
  await phone("receipt",{receipt:"imessage-fixture-parent",state:"delivered"});
  await until("provider delivery",async ()=>(await destinations(session,turn.turn_id)).handoffs.find(row=>row.id===id && row.state==="delivered"));
  await api("/api/internal/handoff-replies",{text:answer},401,"POST","");

  const quoted = {sender:phoneOwner,id:"fixture-quoted-imessage",reply:"imessage-fixture-parent",text:answer,files:[]};
  await phone("inbox",{...quoted,sender:"+16045550099"},403);
  const badWeb = await fetch(origin+questionLink.pathname+questionLink.search,{redirect:"manual"});
  if (process.env.KAGEHA_WEBUI_DIST) assert.match(badWeb.headers.get("location") || "",/^\/login\?next=/);
  const apiQuestion = await api(handoffPath(session)+"?check=1&"+new URLSearchParams({
    focus:"question",turn:turn.turn_id,workItem:pending.approval_id,
  }));
  assert.equal(apiQuestion.current,true);
  await stopNative();
  crashed = true;
  await phone("inbox",quoted);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM personal_task_handoff_inbound").get().n,1);
  await start();
  await Promise.all([phone("inbox",quoted),phone("inbox",quoted)]);
  const completed = await terminal(session,turn.turn_id);
  assert.match(completed.response,/cobalt blue/);
  const returned = await until("result returned to iMessage without opening the Web UI",async ()=>(await phone("outbox")).messages
    .find(row=>row.text.includes("The result is ready in Kageha.") && row.text.includes(turn.turn_id)));
  assert.match(returned.text,/focus=result/);
  assert(!returned.text.includes(completed.response),"The return message exposed private result text");
  await phone("receipt",{id:returned.id,receipt:"imessage-fixture-complete",state:"sent"});
  await phone("receipt",{receipt:"imessage-fixture-complete",state:"delivered"});
  const redundant = await phone("inbox",{...quoted,id:"fixture-late-other",text:"Use orange."});
  assert.match(redundant.reply,/no longer waiting/);
  assert.equal(nativeDb.prepare("SELECT count(*) AS count FROM ui_channel_handoff_replies WHERE handoff=? AND state='applied'").get(id).count,1);

  const earlyResult = {turn:source.turn_id,kind:"result"};
  await handoff(session,earlyResult,"whatsapp");
  const whatsapp = await until("linked WhatsApp self-chat delivery",()=>whatsappSent.find(row=>row.text?.includes(source.turn_id)));
  assert.equal(whatsapp.jid,whatsappOwner);
  const waBinding = (await destinations(session,earlyResult.turn)).destinations.find(row=>row.channel==="whatsapp").binding;
  const replyRequest = "handoff-reply-" + createHash("sha256")
    .update(JSON.stringify(["whatsapp",waBinding,waBinding,"wa-self:fixture-wa-revision"])).digest("hex").slice(0,32);
  const interruptedAdmission = new DatabaseSync(path.join(stateDir,"native-chats.sqlite"));
  try {
    interruptedAdmission.prepare("INSERT INTO ui_pending_admissions VALUES (?,?,1)").run(session,replyRequest);
  } finally { interruptedAdmission.close(); }
  whatsappReply("fixture-group","Revise only the earlier fixture.",whatsapp.receipt,"12345@g.us");
  whatsappReply("fixture-wa-stale-chat","Do not open an unrelated task.",undefined,whatsappOwner,"append",60);
  whatsappReply("fixture-wa-revision","Revise only the earlier fixture.",whatsapp.receipt,whatsappOwner,"append",60);
  whatsappReply("fixture-wa-revision","Revise only the earlier fixture.",whatsapp.receipt,whatsappOwner,"append",60);
  const revised = await until("same-session reply revision",()=>nativeDb.prepare(
    "SELECT * FROM native_chat_turns WHERE chat_id=? AND request_id LIKE 'handoff-reply-%' AND status='completed'"
  ).get(session));
  assert.equal(revised.request_id,replyRequest);
  assert.match(revised.answer,/Revision of the original fixture/);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM inbox WHERE id='wa-self:fixture-wa-stale-chat'").get().n,0);
  const waResult = await until("the revision returned to WhatsApp",()=>whatsappSent.find(row=>row.text?.includes("The result is ready in Kageha.")));
  const waResultLink = new URL(waResult.text.match(/https:\/\/\S+/)[0]);
  assert.equal(waResultLink.searchParams.get("session"),session);
  assert.notEqual(waResultLink.searchParams.get("turn"),source.turn_id);
  assert.equal((await exactResult(session,waResultLink.searchParams.get("turn"))).response,revised.answer);
  assert.equal((await exactResult(session,source.turn_id)).response,"Older verified fixture result.");
  assert.equal(nativeDb.prepare("SELECT count(*) AS count FROM ui_channel_handoff_replies WHERE state='applied'").get().count,2);

  whatsappReply("fixture-wa-origin","Ask about the fixture finish from WhatsApp.");
  const whatsappQuestion = await until("WhatsApp-originated Web UI question link",
    ()=>whatsappSent.find(row=>row.text?.includes(questions) && row.text.includes("focus=question")));
  const whatsappLink = new URL(whatsappQuestion.text.match(/https:\/\/\S+/)[0]);
  const waSession = whatsappLink.searchParams.get("session");
  const waTurn = whatsappLink.searchParams.get("turn");
  await api("/api/sessions/"+waSession+"/questions/"+whatsappLink.searchParams.get("workItem"),{answer});
  assert.match((await terminal(waSession,waTurn)).response,/cobalt blue/);

  await api("/api/channels/telegram",{bot_token:"fixture-bot",base_url:botOrigin,allowed_users:"123",enabled:true},
    200,"PUT");
  assert.equal((await api("/api/channels/telegram/check",{})).ok,true);
  telegramUpdate({number:1,text:"Ask about the fixture finish in Telegram."});
  const telegramQuestion = await until("Telegram-originated exact question link",()=>telegramSent.find(row=>row.text.includes("focus=question")));
  assert(telegramQuestion.text.startsWith(questions));
  assert.match(telegramQuestion.text,/answer in Telegram[\s\S]+Optional Kageha Web link/);
  assert.equal(telegramQuestion.replyMarkup.force_reply,true);
  assert.equal(telegramQuestion.linkPreview.is_disabled,true);
  const telegramLink = new URL(telegramQuestion.text.match(/https:\/\/\S+/)[0]);
  const telSession = telegramLink.searchParams.get("session"), telTurn = telegramLink.searchParams.get("turn");
  assert(telSession && telTurn);
  telegramUpdate({number:2,chat:999,type:"group",text:"Use orange.",quote:telegramQuestion});
  const ordinaryText = "Independent verified fixture request queued before the answer.";
  telegramUpdate({number:3,text:ordinaryText});
  telegramUpdate({number:4,text:answer,quote:telegramQuestion});
  assert.match((await terminal(telSession,telTurn)).response,/cobalt blue/);
  const inlineTelegramResult = await until("the answer returned to the same Telegram chat",
    ()=>telegramSent.find(row=>row.text.startsWith("Verified result for the fixture in cobalt blue.")));
  assert.equal(inlineTelegramResult.chat.id,telegramQuestion.chat.id);
  assert.equal(new URL(inlineTelegramResult.text.match(/https:\/\/\S+/)[0]).searchParams.get("turn"),telTurn);
  await until("the earlier ordinary Telegram request completes once",()=>nativeDb.prepare(
    "SELECT count(*) AS count FROM native_chat_turns WHERE message=? AND status='completed'"
  ).get(ordinaryText).count===1);
  telegramUpdate({number:5,text:"Use green.",quote:telegramQuestion});
  await until("Telegram stale reply",()=>telegramSent.find(row=>row.text.includes("no longer waiting")));

  holdTelegramReceipt = true;
  await handoff(session,earlyResult,"telegram");
  await until("E2E uncertain delivery",async ()=>(await destinations(session,earlyResult.turn)).handoffs
    .some(row=>row.channel==="telegram" && row.state==="uncertain"));
  await handoff(session,earlyResult,"telegram");
  await delay(800);
  assert.equal(telegramSent.filter(row=>row.text.includes(source.turn_id)).length,1,"Uncertain delivery was replayed");

  const previous = (await destinations(session,earlyResult.turn)).destinations.find(row=>row.channel==="telegram");
  await api("/api/channels/telegram",{allowed_users:"321",enabled:true},200,"PUT");
  assert(!(await destinations(session,earlyResult.turn)).destinations.some(row=>row.channel==="telegram"));
  await api(handoffPath(session),{channel:"telegram",binding:previous.binding,target:earlyResult},409);
  telegramUpdate({number:6,text:"Use orange.",quote:telegramQuestion});
  telegramUpdate({number:7,sender:321,text:"Establish a fresh private Telegram chat."});
  const current = await until("new Telegram pairing",async ()=>(await destinations(session,earlyResult.turn)).destinations
    .find(row=>row.channel==="telegram"));
  assert.notEqual(current.binding,previous.binding);
  assert.match(current.detail,/321/);
  await handoff(session,earlyResult,"telegram");
  const newTelegramLink = await until("original result routed only to the newly enrolled private chat",
    ()=>telegramSent.find(row=>row.chat.id===321 && row.text.includes(source.turn_id)));
  telegramUpdate({number:8,sender:321,text:"Revise only the earlier fixture.",quote:newTelegramLink});
  const telegramReturn = await until("a quoted Telegram revision returns to its paired chat",()=>telegramSent.find(row=>
    row.chat.id===321 && row.text.includes("The result is ready in Kageha.")));
  telegramUpdate({number:9,sender:321,text:"Revise the returned fixture again.",quote:telegramReturn});
  const telegramChained = await until("the next Telegram revision uses the returned result",()=>telegramSent.find(row=>
    row.chat.id===321 && row.message_id > telegramReturn.message_id && row.text.includes("The result is ready in Kageha.")));
  const chainedLink = new URL(telegramChained.text.match(/https:\/\/\S+/)[0]);
  assert.equal(chainedLink.searchParams.get("session"),session);
  assert.equal((await exactResult(session,chainedLink.searchParams.get("turn"))).response,"Revision from the returned result.");

  const telegramCount = telegramSent.filter(row=>row.text.includes("The result is ready in Kageha.")).length;
  telegramUpdate({number:10,sender:321,text:"Hold the fixture revision while the channel changes.",quote:telegramChained});
  await until("the revision is running before disconnect",()=>finishRevokedRun);
  await api("/api/channels/telegram",{allowed_users:"654",enabled:true},200,"PUT");
  finishRevokedRun();
  const revokedResult = await until("the result is saved despite a changed pairing",()=>nativeDb.prepare(
    "SELECT request_id FROM native_chat_turns WHERE chat_id=? AND answer='Completed after the channel changed.' AND status='completed'"
  ).get(session));
  const revokedTurn = createHash("sha256").update(`${session}:${revokedResult.request_id}`).digest("hex").slice(0,32);
  await until("the original return route was withheld",async ()=>(await destinations(session,revokedTurn)).handoffs
    .find(row=>row.channel==="telegram" && row.state==="failed"));
  assert.equal(telegramSent.filter(row=>row.text.includes("The result is ready in Kageha.")).length,telegramCount);

  // Provision a fresh route for the browser check after proving the old one stayed closed.
  telegramUpdate({number:11,sender:654,text:"Establish a replacement private chat."});
  await until("replacement Telegram binding",async ()=>(await destinations(session,earlyResult.turn)).destinations.find(row=>row.channel==="telegram"));

  const {session_id:webQuestionSession} = await api("/api/sessions",{title:"Web question for Telegram"});
  const webQuestionTurn = (await run(webQuestionSession,"Ask about the fixture finish in the web workspace.")).turn_id;
  const webPending = await until("workspace question for Telegram",async ()=>
    (await api("/api/sessions/"+webQuestionSession)).pending_approval);
  await handoff(webQuestionSession,{turn:webQuestionTurn,kind:"question",item:webPending.approval_id},"telegram");
  const webNotice = await until("Telegram notice for the workspace question",()=>
    telegramSent.find(row=>row.text.includes(webQuestionTurn)));
  assert(!webNotice.text.includes(questions),"The workspace handoff exposed private question text");
  assert.match(webNotice.text,/View the question in Kageha Web/);
  assert.equal(webNotice.replyMarkup.force_reply,true);
  telegramUpdate({number:12,sender:654,text:answer,quote:webNotice});
  await terminal(webQuestionSession,webQuestionTurn);
  const webReturn = await until("workspace result link returned to the same Telegram chat",()=>
    telegramSent.find(row=>row.text.includes(webQuestionTurn) && row.text.includes("focus=result")));
  assert.equal(webReturn.chat.id,webNotice.chat.id);

  const {session_id:questionSession} = await api("/api/sessions",{title:"Two-question fixture"});
  const twoQuestions = await run(questionSession,"Ask about the fixture finish in two checks.");
  const twoTurn = twoQuestions.turn_id;
  const firstPending = await until("first question in the same task",async ()=>(await api("/api/sessions/"+questionSession)).pending_approval);
  const sentFirst = await handoff(questionSession,{turn:twoTurn,kind:"question",item:firstPending.approval_id},"imessage");
  const firstId = sentFirst.handoffs[0].id;
  await until("first link reaches iMessage",async ()=>(await phone("outbox")).messages.find(row=>row.id===firstId));
  await phone("receipt",{id:firstId,receipt:"imessage-two-questions-first",state:"sent"});
  await phone("inbox",{sender:phoneOwner,id:"fixture-two-first",reply:"imessage-two-questions-first",text:answer,files:[]});
  const secondQuestion = await until("next question returned to iMessage",async ()=>(await phone("outbox")).messages.find(row=>
    row.text.includes("Kageha has another question.") && row.text.includes(twoTurn)));
  const secondLink = new URL(secondQuestion.text.match(/https:\/\/\S+/)[0]);
  assert.notEqual(secondLink.searchParams.get("workItem"),firstPending.approval_id);
  assert.equal(secondLink.searchParams.get("turn"),twoTurn);
  await phone("receipt",{id:secondQuestion.id,receipt:"imessage-two-questions-second",state:"sent"});
  await phone("inbox",{sender:phoneOwner,id:"fixture-two-second",reply:"imessage-two-questions-second",text:"Wide layout.",files:[]});
  await terminal(questionSession,twoTurn);
  await until("completion of the two-question task returned once",async ()=>(await phone("outbox")).messages.find(row=>
    row.text.includes(twoTurn) && row.text.includes("The result is ready in Kageha.")));
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM outbox WHERE text LIKE ? AND text LIKE 'The result is ready in Kageha.%'").get(`%${twoTurn}%`).n,1);

  if (process.env.KAGEHA_HANDOFF_BROWSER_STATE) {
    fs.writeFileSync(process.env.KAGEHA_HANDOFF_BROWSER_STATE,JSON.stringify({origin,token,session,turn:source.turn_id,
      returnedQuery:chainedLink.search,answeredQuery:secondLink.search},null,2));
    await until("browser test completion",()=>fs.existsSync(process.env.KAGEHA_HANDOFF_BROWSER_STATE+".done"),120_000);
  }
  console.log(JSON.stringify({status:"passed",iMessage:"restart, duplicate suppression, verified delivery, next question and result returned",
    WhatsApp:"private origin, ignored group, exact historical revision returned",Telegram:"private origin, re-pair, chained revisions, revoked return route and uncertain dispatch",crashed}));
} catch (error) {
  console.error(logs.slice(-3400));
  console.error(JSON.stringify({outbox:db.prepare("SELECT id,channel,state,receipt FROM outbox").all(),telegramSent,whatsappSent}));
  throw failure || error;
} finally {
  finishRevokedRun?.();
  await stopNative();
  stopWhatsApp?.();
  nativeDb?.close();
  for (const channel of channels) { channel.closeAllConnections?.(); channel.close(); }
  db.close();
  fs.rmSync(root,{recursive:true,force:true});
}
