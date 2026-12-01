// Actual native adapter and hosted gateway against disposable Google and carrier fixtures.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { setTimeout as sleep } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const binary = process.env.KAGEHA_LOOP_BIN;
assert(binary, "Set KAGEHA_LOOP_BIN to the native binary under test");
const gatewayDir = process.env.KAGEHA_PERSONAL_GATEWAY_DIR || fileURLToPath(new URL("../../../integrations/personal/",import.meta.url));
const load = name => import(pathToFileURL(path.resolve(gatewayDir,name+".mjs")));
const [{journal,requestId},{workRun},{backend},{createService}] = await Promise.all(
  ["assistant","continuity","runtime","server"].map(load),
);
const root = fs.mkdtempSync(path.join(tmpdir(),"calendar-secondary-recovery-"));
const owner = "+16045550100", nativeToken = randomUUID(), gatewayToken = randomUUID();
const calendarRoute = "/api/integrations/google-calendar", gmailRoute = "/api/integrations/gmail";
const request = "Read the Cedar pickup instructions from Gmail message cedar-pickup and check the meeting in my Work Google Calendar.";
const independent = "Gmail verifies Cedar pickup at the west entrance at 18:20.";
const eventName = "Work calendar handoff at 18:45";
const aggregateRequest = "Read Gmail message cedar-pickup and check Friday across all my Google Calendar accounts.";
const primaryEvent = "Primary Calendar supplier check at 09:30";
const gmailReads = [], dataReads = [], exchanges = [], admissions = [], challenges = new Map();
const scopedConnects = [], recoveredAuthorities = [];
let db, child, nativeBase, gateway, gatewayBase, google, model, workAccount, expectedReceiptHash, fixtureError;
let groupedPhase = false;
const log = path.join(root,"native.log");
const digest = data => createHash("sha256").update(data).digest("hex");
const json = (res,value,status=200) => res.writeHead(status,{"content-type":"application/json"}).end(JSON.stringify(value));
const providerAccounts = {
  "gmail": {scope:"https://www.googleapis.com/auth/gmail.readonly",email:"mail-owner@example.test"},
  "main": {scope:"openid email https://www.googleapis.com/auth/calendar.readonly",email:"main-calendar@example.test"},
  "work-expired": {scope:"openid email https://www.googleapis.com/auth/calendar.readonly",email:"work-calendar@example.test"},
  "work-obsolete": {scope:"openid email https://www.googleapis.com/auth/calendar.readonly",email:"work-calendar@example.test"},
  "work-restored": {scope:"openid email https://www.googleapis.com/auth/calendar.readonly",email:"work-calendar@example.test"},
};
async function listen(server) {
  const started = once(server,"listening");
  server.listen(0,"127.0.0.1");
  await started;
  return server.address().port;
}
async function close(server) {
  if (!server?.listening) return;
  server.closeAllConnections();
  await new Promise(resolve=>server.close(resolve));
}
async function until(check,label,timeout=16_000) {
  const end = Date.now()+timeout;
  while (Date.now() < end) {
    if (fixtureError) throw fixtureError;
    const value = await check();
    if (value) return value;
    await sleep(25);
  }
  throw Error(label+" timed out");
}
async function body(request) {
  let data = "";
  for await (const part of request) data += part;
  return data;
}
function fixture(handler) {
  return async (req,res) => {
    try { await handler(req,res); }
    catch (error) { fixtureError ??= error; json(res,{error:"Synthetic provider assertion failed"},500); }
  };
}

function provider(req,res,raw) {
  const url = new URL(req.url,"https://localhost");
  if (url.pathname === "/token") {
    assert.equal(req.method,"POST");
    const form = new URLSearchParams(raw), code = form.get("code");
    if (form.get("grant_type") === "refresh_token") return json(res,{error:"invalid_grant"},400);
    assert(Object.hasOwn(providerAccounts,code),"Unexpected synthetic authorization code");
    assert.equal(form.get("grant_type"),"authorization_code");
    assert.equal(form.get("client_id"),"calendar-fixture-client");
    assert.equal(createHash("sha256").update(form.get("code_verifier")).digest("base64url"),challenges.get(code));
    exchanges.push(code);
    return json(res,{access_token:"synthetic-"+code,refresh_token:"refresh-"+code,expires_in:3600,scope:providerAccounts[code].scope});
  }
  assert.equal(req.method,"GET","A read-only acceptance must not mutate provider resources");
  const code = Object.keys(providerAccounts).find(code=>req.headers.authorization === "Bearer synthetic-"+code);
  assert(code,"Unexpected synthetic credential");
  if (url.pathname === "/profile") return json(res,{
    sub:code.startsWith("work-")?"same-work-subject":code,email:providerAccounts[code].email,
    emailAddress:providerAccounts[code].email,
  });
  if (url.pathname === "/gmail/messages/cedar-pickup") {
    assert.equal(code,"gmail");
    gmailReads.push(url.pathname);
    const text = Buffer.from("Cedar pickup is at the west entrance at 18:20.");
    return json(res,{id:"cedar-pickup",threadId:"cedar-thread",payload:{
      mimeType:"text/plain",headers:[{name:"Subject",value:"Cedar pickup"}],
      body:{size:text.length,data:text.toString("base64url")},
    }});
  }
  if (url.pathname === "/calendar/calendars/primary/events") {
    dataReads.push({code,query:url.searchParams.toString()});
    if (code === "work-expired" || groupedPhase && code === "work-restored")
      return json(res,{error:{message:"Expired fixture credential"}},401);
    if (code === "main") return json(res,{items:[{id:"main-only",summary:groupedPhase?primaryEvent:"PRIMARY CALENDAR CANARY"}]});
    assert.equal(code,"work-restored");
    return json(res,{items:[{id:"cedar-work",summary:eventName,start:{dateTime:"2030-01-11T18:45:00Z"}}]});
  }
  throw Error("Unexpected provider route "+url.pathname);
}

const calendarArguments = () => ({integration:"google-calendar",account:workAccount,path:"calendars/primary/events?maxResults=10"});
const eventRead = code => ({code,query:"maxResults=10"});
const say = content => ({role:"assistant",content});
function scriptedModel(input) {
  if (!input.tools?.length) return say('{"lessons":[]}');
  const i = input.messages.findLastIndex(message=>message.role === "user");
  const prompt = input.messages[i]?.content;
  const outputs = input.messages.slice(i+1).filter(message=>message.role==="tool");
  const read = args => ({role:"assistant",content:null,tool_calls:[{id:"read-"+outputs.length,type:"function",
    function:{name:"integration_read",arguments:JSON.stringify(args)}}]});
  assert.equal(typeof prompt,"string");
  if (prompt.includes(aggregateRequest)) {
    if (!outputs.length) return read({integration:"gmail",account:"gmail",operation:"message",id:"cedar-pickup"});
    assert.match(outputs[0].content,/west entrance at 18:20/);
    if (outputs.length===1) return read({integration:"google-calendar",path:"calendars/primary/events?maxResults=10"});
    assert.equal(outputs.length,2);
    const result=JSON.parse(outputs[1].content);
    assert.equal(result.status,"partial");
    const primary=result.accounts.find(account=>account.id==="google-calendar");
    const work=result.accounts.find(account=>account.id===workAccount);
    assert.equal(primary?.data?.items?.[0]?.summary,primaryEvent);
    assert.equal(work?.error_code,"needs_verification");
    assert.equal(work?.data,undefined);
    return say(independent+" "+primaryEvent+". Some Calendar accounts could not be checked.");
  }
  if (prompt.includes("Continue only the unfinished read")) {
    assert(prompt.includes(request) && prompt.includes("exact account ID "+workAccount));
    const scope = input.tools.find(tool=>tool.function.name==="integration_read").function.parameters;
    assert.deepEqual(scope.properties.integration.enum,["google-calendar"]);
    assert.deepEqual(scope.properties.account.enum,[workAccount]);
    assert(input.messages.some(message=>JSON.stringify(message.content).includes(independent)),
      "The resumed secondary Calendar read lost the verified Gmail fact");
    if (!outputs.length) return read({...calendarArguments(),account:"google-calendar"});
    assert.match(outputs[0].content,/scope|selected|account|invalid|permission/i);
    if (outputs.length===1) return read(calendarArguments());
    assert.equal(outputs.length,2);
    assert.match(outputs[1].content,new RegExp(eventName));
    assert.doesNotMatch(outputs[1].content,/PRIMARY CALENDAR CANARY/);
    return say(independent+" Work Calendar verifies the "+eventName+".");
  }
  assert(prompt.includes(request),"The gateway changed the mixed owner request");
  if (!outputs.length) return read({integration:"gmail",account:"gmail",operation:"message",id:"cedar-pickup"});
  assert.match(outputs[0].content,/west entrance at 18:20/);
  if (outputs.length===1) return read(calendarArguments());
  assert.equal(outputs.length,2);
  assert.match(outputs[1].content,/needs_verification|401|reconnect|expired/i);
  return say(independent+" I still need access to the Work Calendar.");
}

function authorization(flow,code) {
  const url = new URL(flow.authorization_url ?? flow.url);
  assert.equal(url.origin,"https://accounts.google.com");
  assert.equal(url.searchParams.get("code_challenge_method"),"S256");
  assert.equal(url.searchParams.get("scope"),providerAccounts[code].scope);
  challenges.set(code,url.searchParams.get("code_challenge"));
  const state = url.searchParams.get("state");
  assert(state);
  return {state,code,redirect:new URL(url.searchParams.get("redirect_uri")).pathname};
}
async function nativeStartup(address="127.0.0.1:0") {
  const fd = fs.openSync(log,"w",0o600);
  try {
    const env = {...credentialFixture(root),...isolatedModelFixture(root),HOME:root,PATH:"/usr/bin:/bin",
      KAGEHA_SERVER_TOKEN:nativeToken,KAGEHA_MODEL:"fixture",KAGEHA_LEGACY_SESSIONS_DIR:path.join(root,"legacy"),
      KAGEHA_CA_BUNDLE:path.join(root,"cert"),KAGEHA_PROVIDER_URL:"http://127.0.0.1:"+model.address().port+"/v1/chat/completions",
    };
    const origin = "https://127.0.0.1:"+google.address().port;
    for (const [name,resource] of [["GMAIL","gmail"],["GOOGLE_CALENDAR","calendar"]]) {
      for (const [key,value] of Object.entries({TOKEN_URL:"token",PROFILE_URL:"profile",API_URL:resource})) {
        env["KAGEHA_OAUTH_"+name+"_"+key]=origin+"/"+value;
      }
    }
    child=spawn(binary,["serve",path.join(root,"workspace"),path.join(root,"state"),address],{env,stdio:["ignore",fd,fd]});
  } finally { fs.closeSync(fd); }
  nativeBase=await until(()=>{
    assert.equal(child.exitCode,null,"The native fixture process exited");
    const address=fs.readFileSync(log,"utf8").match(/^Rust chat service listening on (127\.0\.0\.1:\d+)\r?\n/m)?.[1];
    return address&&"http://"+address;
  },"Native Calendar fixture start");
}
async function stopNative(signal="SIGTERM") {
  if (!child || child.exitCode!==null || child.signalCode!==null) return;
  const exited=once(child,"exit");child.kill(signal);await exited;
}
const native=(route,...args)=>backend(nativeBase,nativeToken)(route,...args);
const gatewayApi=Object.assign(async (route,...args)=>{
  if (route === "/api/chat/stream" || route === "/api/chat/connector-recovery")
    admissions.push({route,session:args[0].session_id,account:args[0].personal_connector_account,
      connector:args[0].personal_connector_recovery,authority:args[0].personal_connector_authorization_id});
  if (route.startsWith(calendarRoute) && route.endsWith("/connect")) scopedConnects.push(route);
  const result = await native(route,...args);
  if (route.startsWith(calendarRoute) && route.endsWith("/callback-receipt")) {
    assert.equal(route,calendarRoute+"/accounts/"+workAccount+"/callback-receipt");
    assert.deepEqual(args[0],{state_hash:expectedReceiptHash});
    assert.equal(result.status,"committed");
    recoveredAuthorities.push(result.authorization_id);
  }
  return result;
},{file:route=>backend(nativeBase,nativeToken).file(route)});
async function openGateway() {
  db=journal(path.join(root,"gateway.sqlite"));
  gateway=createService({
    ownerPhone:owner,defaultChannel:"imessage",personalContinuity:"imessage",personalTopicRouting:"imessage",
    channelModels:["fixture"],hosted:{instance:"http://127.0.0.1:"+model.address().port,origin:"https://desk.example.test",token:gatewayToken},
  },db,{api:gatewayApi});
  gatewayBase="http://127.0.0.1:"+await listen(gateway);
}
async function closeGateway() {
  await close(gateway);gateway=null;db?.close();db=null;
}
async function hosted(route,data={},status=200) {
  const response=await fetch(gatewayBase+"/hosted/"+route,{method:"POST",headers:{
    "content-type":"application/json","x-personal-owner":owner,authorization:"Bearer "+gatewayToken,
  },body:JSON.stringify(data),signal:AbortSignal.timeout(8_000)});
  const value=await response.json();
  assert.equal(response.status,status,JSON.stringify(value));
  return value;
}
async function deliverResult(task) {
  const id="result:"+task.id;
  const result=(await hosted("outbox")).messages.find(message=>message.id===id);
  assert(result && (await hosted("allow-delivery",{id})).allowed);
  const receipt="calendar-fixture:"+id;
  await hosted("receipt",{id,receipt,state:"sent"});
  await hosted("receipt",{receipt,state:"delivered"});
  return result.text;
}
const nativeOAuth=(flow,code)=>{
  const {state,redirect}=authorization(flow,code);
  return native(redirect+"?"+new URLSearchParams({state,code}));
};

try {
  fs.mkdirSync(path.join(root,"workspace"));
  execFileSync("/usr/bin/openssl",["req","-x509","-newkey","rsa:2048","-nodes","-days","1",
    "-subj","/CN=localhost","-addext","subjectAltName=DNS:localhost,IP:127.0.0.1",
    "-keyout",path.join(root,"key"),"-out",path.join(root,"cert")],{stdio:"ignore"});
  google=https.createServer({key:fs.readFileSync(path.join(root,"key")),cert:fs.readFileSync(path.join(root,"cert"))},
    fixture(async (req,res)=>provider(req,res,await body(req))));
  model=http.createServer(fixture(async (req,res)=>{
    const input=JSON.parse(await body(req));
    if (req.url==="/desk") {
      assert.equal(req.headers.authorization,"Bearer "+gatewayToken);
      assert(["notifications","list"].includes(input.op));
      return json(res,{events:[],unresolved:[],errands:[]});
    }
    return json(res,{choices:[{message:scriptedModel(input)}]});
  }));
  await Promise.all([listen(google),listen(model)]);
  await nativeStartup();
  await native(gmailRoute+"/setup",{client_id:"calendar-fixture-client",redirect_uri:nativeBase+gmailRoute+"/callback"},"PUT");
  await nativeOAuth(await native(gmailRoute+"/connect",{}),"gmail");
  await nativeOAuth(await native(calendarRoute+"/connect",{}),"main");
  assert.equal((await native(calendarRoute)).connected,true);
  const work=await native(calendarRoute+"/accounts",{});
  workAccount=work.account;
  assert.match(workAccount,/^google-calendar-[0-9a-f]{32}$/);
  await nativeOAuth(work,"work-expired");
  assert.equal((await native(calendarRoute+"/accounts/"+workAccount)).email,providerAccounts["work-expired"].email);

  await openGateway();
  const phone={id:"secondary-calendar",sender:owner,text:request,files:[]};
  await hosted("inbox",phone);
  const original=await until(()=>{
    const row=db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+phone.id));
    return row&&db.prepare("SELECT 1 FROM outbox WHERE id=?").get("result:"+row.id)&&row;
  },"Mixed phone request");
  const partial=await deliverResult(original);
  assert.match(partial,/Gmail verifies Cedar pickup at the west entrance at 18:20/);
  assert.doesNotMatch(partial,/PRIMARY CALENDAR CANARY|Work calendar handoff at 18:45/);
  const events=await native("/api/sessions/"+original.session+"/events?turn_id="+original.turn+"&include_live=0");
  const card=events.events.filter(event=>event.tool_card?.name==="integration_read"&&event.tool_card?.result_preview).at(-1)?.tool_card;
  const recovery=/#connection=google-calendar&recovery=([0-9a-f-]{36})/.exec(partial)?.[1];
  console.log(JSON.stringify({phase:"expired-secondary",secondary_data_calls:dataReads.filter(read=>read.code==="work-expired").length,
    primary_data_calls:dataReads.filter(read=>read.code==="main").length,gmail_data_calls:gmailReads.length,phone_state:original.state,
    typed_secondary_block:card?.connectorOutcome?.account===workAccount,private_scoped_link:!!recovery}));
  assert.equal(card?.connectorOutcome?.account,workAccount,"The actual native denial must identify the secondary Calendar slot");
  assert.equal(card.connectorOutcome.state,"needs_verification");
  assert.equal(card.status,"blocked");
  assert(recovery,"The phone must offer one private reconnect link for Work Calendar");
  assert.equal(original.state,"unverified");
  assert.deepEqual(dataReads,[eventRead("work-expired")]);

  const link={op:"connect",connection:"google-calendar",recovery};
  const stale=authorization(await hosted("desk",link),"work-obsolete");
  const signIn=authorization(await hosted("desk",link),"work-restored");
  assert.notEqual(stale.state,signIn.state);
  expectedReceiptHash=digest(signIn.state);
  assert.match(signIn.state,new RegExp("^("+workAccount+"|calendar\\."+workAccount+")\\."));
  const callback={op:"google_callback",connection:"google-calendar",state:signIn.state,code:signIn.code};
  const address=new URL(nativeBase).host;
  await closeGateway();
  await stopNative("SIGKILL");
  await nativeStartup(address);
  await openGateway();

  await hosted("desk",{...callback,state:stale.state,code:stale.code},409);
  assert.deepEqual(exchanges,["gmail","main","work-expired"]);
  assert.deepEqual(dataReads,[eventRead("work-expired")]);
  assert.equal(admissions.length,1);
  assert.deepEqual(await hosted("desk",callback),{connected:true,resume_requested:true});
  const continued=await until(()=>{
    const wait=db.prepare("SELECT continuation FROM personal_connection_waits WHERE token=?").get(recovery);
    const row=wait?.continuation&&db.prepare("SELECT * FROM tasks WHERE id=?").get(wait.continuation);
    return row?.state==="success"&&row;
  },"Exact secondary Calendar continuation");
  const final=await deliverResult(continued);
  assert.match(final,/Gmail verifies Cedar pickup at the west entrance at 18:20/);
  assert.match(final,new RegExp(eventName));
  assert.doesNotMatch(final,/PRIMARY CALENDAR CANARY/);
  assert.equal(continued.session,original.session);
  assert.deepEqual(workRun(db,continued.id).id,workRun(db,original.id).id);
  assert.equal(workRun(db,continued.id).run_revision,workRun(db,original.id).run_revision);
  assert.equal(admissions.length,2);
  const secondaryConnect=calendarRoute+"/accounts/"+workAccount+"/connect";
  assert.deepEqual(scopedConnects,[secondaryConnect,secondaryConnect]);
  assert.equal(recoveredAuthorities.length,1);
  assert.deepEqual(admissions[1],{route:"/api/chat/connector-recovery",session:original.session,
    account:workAccount,connector:"google-calendar",authority:recoveredAuthorities[0]});
  assert.match(admissions[1].authority,/^[A-Za-z0-9_:-]+$/);
  await hosted("inbox",phone);
  assert.deepEqual(await hosted("desk",callback),{connected:true,resume_requested:false});
  await sleep(600);
  assert.deepEqual(gmailReads,["/gmail/messages/cedar-pickup"]);
  assert.deepEqual(dataReads,[eventRead("work-expired"),eventRead("work-restored")]);
  assert.deepEqual(exchanges,["gmail","main","work-expired","work-restored"]);
  assert.equal(admissions.length,2);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,2);
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id GLOB 'result:*'").get().n,2);
  console.log(JSON.stringify({phase:"secondary-resumed",same_session:true,same_work_revision:true,gateway_restarted:true,
    native_restarted:true,exact_pinned_secondary:true,gmail_data_calls:1,primary_data_calls:0,
    recovered_secondary_data_calls:1,resumed_results:1,stale_token_exchanges:0,
    duplicate_effects:0,provider_mutations:0,carrier:"fixture"}));

  groupedPhase=true;
  const groupedPhone={id:"grouped-calendar",sender:owner,text:"/new "+aggregateRequest,files:[]};
  await hosted("inbox",groupedPhone);
  const grouped=await until(()=>{
    const row=db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+groupedPhone.id));
    return row&&db.prepare("SELECT 1 FROM outbox WHERE id=?").get("result:"+row.id)&&row;
  },"All-calendars source check");
  const groupedReply=await deliverResult(grouped);
  assert(groupedReply.includes(independent));
  assert(groupedReply.includes(primaryEvent));
  assert.doesNotMatch(groupedReply,/recovery=|Work calendar handoff at 18:45/);
  assert.equal(grouped.state,"unverified");
  assert.notEqual(grouped.session,original.session);
  const groupedEvents=await native("/api/sessions/"+grouped.session+"/events?turn_id="+grouped.turn+"&include_live=0");
  const groupedCard=groupedEvents.events.find(({tool_card})=>tool_card?.connectorOutcome?.aggregate===true)?.tool_card;
  const groupedOutcome=groupedCard?.connectorOutcome;
  assert.equal(groupedCard?.status,"done","The native all-calendars card retains its successful partial read");
  assert.deepEqual(groupedOutcome && {
    connector:groupedOutcome.connector,operation:groupedOutcome.operation,state:groupedOutcome.state,
    aggregate:groupedOutcome.aggregate,partial:groupedOutcome.partial,
  },{connector:"google-calendar",operation:"read",state:"needs_verification",aggregate:true,partial:true});
  assert.equal(groupedOutcome.account,undefined);
  assert.equal(db.prepare("SELECT 1 FROM personal_connection_waits WHERE task=?").get(grouped.id),undefined);
  await hosted("inbox",groupedPhone);
  await sleep(450);
  assert.deepEqual(gmailReads,["/gmail/messages/cedar-pickup","/gmail/messages/cedar-pickup"]);
  assert.deepEqual(dataReads.slice(2).sort((a,b)=>a.code.localeCompare(b.code)),[eventRead("main"),eventRead("work-restored")]);
  assert.deepEqual(exchanges,["gmail","main","work-expired","work-restored"]);
  assert.deepEqual(scopedConnects,[secondaryConnect,secondaryConnect]);
  assert.equal(admissions.length,3);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,3);
  console.log(JSON.stringify({phase:"grouped-calendar-partial",typed_aggregate:true,gmail_finding_retained:true,
    verified_primary_finding_retained:true,blocked_secondary_data_unavailable:true,phone_state:grouped.state,
    mis_scoped_recovery_links:0,duplicate_effects:0,provider_mutations:0,carrier:"fixture"}));
} catch (error) {
  if (fs.existsSync(log)) console.error(fs.readFileSync(log,"utf8").slice(-1600));
  throw fixtureError || error;
} finally {
  await closeGateway();
  await stopNative();
  await Promise.all([close(model),close(google)]);
  fs.rmSync(root,{recursive:true,force:true});
}
