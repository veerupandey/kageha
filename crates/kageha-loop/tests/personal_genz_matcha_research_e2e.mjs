// Disposable hosted iMessage route, native workers, and loopback fixture model. No live carrier or social account.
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

const binary = process.env.KAGEHA_LOOP_BIN;
assert(binary,"Set KAGEHA_LOOP_BIN to the native binary under test");
const gatewayDir = process.env.KAGEHA_PERSONAL_GATEWAY_DIR || fileURLToPath(new URL("../../../integrations/personal/",import.meta.url));
const load = name => import(pathToFileURL(path.join(gatewayDir,name+".mjs")));
const [{journal,requestId},{workRun},{backend},{createService}] = await Promise.all(
  ["assistant","continuity","runtime","server"].map(load),
);
const root = fs.mkdtempSync(path.join(tmpdir(),"personal-genz-matcha-"));
const owner = "+16045550100", gatewayToken = randomUUID(), nativeToken = randomUUID();
const guide = "https://kageha.ca/products/signature-ceremonial-matcha";
const initial = `Draft the “Matcha not matching?” retro error-message carousel. Cover three fixes for clumps, water temperature, and whisking. Keep the official Kageha source ${guide} in the concept. Draft only for review.`;
const canonicalControl = process.argv.includes("--canonical-control");
const revision = canonicalControl ? "Use two subagents to research" : "This is good, make it Gen Z let insta expert agents do all kind of research";
const initialDraft = `Draft — Matcha not matching? Retro error messages for clumps, water temperature, and whisking. Official Kageha source: ${guide}`;
const genZDraft = `Draft for review — Matcha not matching?\n1. Error 404: Smooth matcha not found. Sift first.\n2. Water said too much. Try cooler water.\n3. Whisk.exe is running. Use quick zigzags.\nOfficial Kageha source: ${guide}`;
const specialties = [
  {id:"hook",title:"Instagram hook and voice",task:"Assess retro carousel hooks and Gen Z tone",finding:"Keep the joke in the error headline and the action clear underneath."},
  {id:"brew",title:"Matcha brewing and carousel order",task:"Check clumps, water temperature, and whisking content order",finding:"Preserve the practical sequence: sift out clumps, manage water temperature, then whisk."},
];
const admissions = [], workersSeen = new Set();
let gateway, model, child, db, nativeDb, fixtureError, gatewayOrigin, nativeApi;
let verifiedParent = false, collectedWorkers = false;
let parentCatalog;

async function until(check,label,timeout=18_000) {
  for (const end=Date.now()+timeout; Date.now()<end;) {
    if (fixtureError) throw fixtureError;
    const value = await check();
    if (value) return value;
    await sleep(35);
  }
  throw Error(label+" timed out");
}

async function listen(server) {
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  return "http://127.0.0.1:"+server.address().port;
}

function respond(res,value,status=200) {
  res.writeHead(status,{"content-type":"application/json"}).end(JSON.stringify(value));
}

function call(id,name,args) {
  return {id,type:"function",function:{name,arguments:JSON.stringify(args)}};
}

function assertReadOnly(tools) {
  assert(tools.size>0,"A real model execution should receive a tool catalog");
  assert.deepEqual([...tools].filter(name =>
    /(?:^shell$|script|(?:^browser_)|publish|^personal_instagram$|^write_file$|^edit_file$)/i.test(name)),[]);
}

function fixtureReply({messages,tools=[]}) {
  const names = new Set(tools.map(tool => tool.function.name));
  const i = messages.findLastIndex(row => row.role === "user");
  const prompt = JSON.stringify(messages[i]?.content ?? "");
  const context = JSON.stringify(messages.slice(0,i+1));
  const results = new Map(messages.slice(i+1).filter(row => row.role === "tool").map(row => [row.tool_call_id,row.content]));
  const finish = (content,tool_calls) => ({choices:[{message:{role:"assistant",content,tool_calls},
    finish_reason:tool_calls ? "tool_calls" : "stop"}]});
  const specialist = specialties.find(({task}) => prompt.includes(task));
  if (specialist) {
    if (!names.size) return finish("{}");
    assertReadOnly(names);
    assert(!names.has("agent_spawn"),"A nested worker must not add unrestricted descendants");
    assert(prompt.includes(guide),"The worker lost its official source reference");
    workersSeen.add(specialist.id);
    return finish(specialist.finding);
  }
  if (canonicalControl ? prompt.includes(revision) : prompt.includes("Gen Z") && prompt.includes("insta")) {
    if (!names.size) return finish("{}");
    parentCatalog = [...names];
    if (admissions.at(-1)?.personal_context?.read_only_research !== true) return finish("Revision drafted without specialist research.");
    assertReadOnly(names);
    assert(names.has("agent_spawn") && names.has("agent_wait_all"));
    assert(context.includes(guide) && /Matcha not matching\?/.test(context) && /clumps/.test(context) && /whisk/i.test(context),
      "The specialist revision lost its existing matcha concept or official source");
    assert.match(context,/draft only for review/i,"The earlier draft-only constraint should survive the revision");
    verifiedParent = true;
    if (results.has("collect")) {
      const receipt=JSON.parse(results.get("collect"));
      assert.deepEqual(receipt.pending_job_ids,[]);
      assert.equal(receipt.jobs.length,2);
      for (const target of specialties) assert(results.get("collect").includes(target.finding));
      collectedWorkers = true;
      return finish(genZDraft);
    }
    if (specialties.every(({id})=>results.has(id))) {
      const ids = specialties.map(({id})=>JSON.parse(results.get(id)).id);
      assert(ids.every(Boolean) && new Set(ids).size === 2);
      return finish(null,[call("collect","agent_wait_all",{job_ids:ids,timeout_ms:15_000})]);
    }
    return finish(null,specialties.map(({id,title,task})=>call(id,"agent_spawn",{agent_id:"main",title,
      objective:`${task}. Research the existing “Matcha not matching?” carousel using the supplied official source ${guide} as context. Keep it draft only.`})));
  }
  if (prompt.includes("Matcha not matching?")) return finish(initialDraft);
  return finish("{}");
}

async function hosted(route,data={}) {
  const response = await fetch(gatewayOrigin+"/hosted/"+route,{method:"POST",headers:{
    "x-personal-owner":owner,authorization:"Bearer "+gatewayToken,"content-type":"application/json",
  },body:JSON.stringify(data),signal:AbortSignal.timeout(8_000)});
  const value = await response.json();
  assert.equal(response.status,200,JSON.stringify(value));
  return value;
}

const ledgerTask = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
async function deliver(task) {
  const id = "result:"+task.id;
  const message = await until(async () => (await hosted("outbox")).messages.find(row => row.id===id),id);
  assert((await hosted("allow-delivery",{id})).allowed);
  const receipt = "fixture-carrier-"+id;
  await hosted("receipt",{id,receipt,state:"sent"});
  await hosted("receipt",{receipt,state:"delivered"});
  return message.text;
}

const nativeLog = path.join(root,"native.log");
try {
  model = http.createServer(async (req,res) => {
    try {
      let input="";
      for await (const chunk of req) input+=chunk;
      const parsed=JSON.parse(input);
      if (req.url==="/desk") {
        assert.equal(req.headers.authorization,"Bearer "+gatewayToken);
        assert(["notifications","list"].includes(parsed.op));
        return respond(res,{events:[],unresolved:[],errands:[]});
      }
      assert.equal(req.url,"/v1/chat/completions");
      respond(res,fixtureReply(parsed));
    } catch(error) {
      fixtureError ??= error;
      respond(res,{error:"Fixture assertion failed"},500);
    }
  });
  const modelOrigin=await listen(model);
  const workspace=path.join(root,"workspace"), state=path.join(root,"state");
  fs.mkdirSync(workspace);
  const fd=fs.openSync(nativeLog,"w",0o600);
  child=spawn(binary,["serve",workspace,state,"127.0.0.1:0"],{env:{
    ...credentialFixture(root),...isolatedModelFixture(root),HOME:root,PATH:"/usr/bin:/bin",
    KAGEHA_SERVER_TOKEN:nativeToken,KAGEHA_LEGACY_SESSIONS_DIR:path.join(root,"legacy"),
    KAGEHA_MODEL:"fixture",KAGEHA_PROVIDER_URL:modelOrigin+"/v1/chat/completions",
  },stdio:["ignore",fd,fd]});
  fs.closeSync(fd);
  const nativeOrigin=await until(()=>{
    const output=fs.readFileSync(nativeLog,"utf8");
    assert.equal(child.exitCode,null,output);
    const address=output.match(/^Rust chat service listening on (127\.0\.0\.1:\d+)$/m)?.[1];
    return address && "http://"+address;
  },"Native startup");
  nativeApi = backend(nativeOrigin,nativeToken);
  const api = Object.assign((route,...args)=>{
    if (route==="/api/chat/stream") admissions.push(args[0]);
    return nativeApi(route,...args);
  },{file:nativeApi.file});
  db=journal(path.join(root,"gateway.sqlite"));
  nativeDb=new DatabaseSync(path.join(state,"native-chats.sqlite"),{readOnly:true});
  gateway=createService({ownerPhone:owner,defaultChannel:"imessage",personalContinuity:"imessage",personalTopicRouting:"imessage",
    channelModels:["fixture"],hosted:{instance:modelOrigin,origin:"https://desk.example.test",token:gatewayToken}},db,{api});
  gatewayOrigin=await listen(gateway);

  await hosted("inbox",{id:"concept",sender:owner,text:"/new "+initial,files:[]});
  const seed=await until(()=>{
    const row=ledgerTask("concept");
    return row?.state==="success" && row;
  },"Original matcha draft");
  assert.match(await deliver(seed),/Matcha not matching\?/);
  const work=workRun(db,seed.id);
  assert(work?.id);

  const followup={id:"genz",sender:owner,text:revision,files:[]};
  await hosted("inbox",followup);
  const admission=await until(()=>admissions[1],"Gen Z actual native admission");
  const revisedTask=ledgerTask("genz");
  const scope=admission.personal_context;
  const sameWork=workRun(db,revisedTask.id)?.id===work.id;
  console.log(JSON.stringify({phase:"native-admission",same_work:sameWork,same_session:admission.session_id===seed.session,
    read_only_research:scope?.read_only_research===true,official_source_preserved:JSON.stringify(admission).includes(guide)}));
  assert(sameWork,"The revision opened another project instead of continuing the matcha concept");
  assert.equal(admission.session_id,seed.session);
  assert.equal(scope?.read_only_research,true,"The ordinary combined request missed native read-only specialist research");
  assert.equal(scope.research_worker_limit,2,"The research delegation must have a bounded worker budget");
  assert(JSON.stringify(admission).includes(guide));

  const completed=await until(()=>{
    const row=ledgerTask("genz");
    return row?.state==="success" && row;
  },"Specialist-backed matcha draft",35_000);
  const delivered = await deliver(completed);
  assert.match(delivered,/Draft for review/);
  assert.match(delivered,/Matcha not matching\?/);
  assert.match(delivered,/Error 404/);
  assert.match(delivered,/sift/i);
  assert.match(delivered,/cooler water/i);
  assert.match(delivered,/zigzags/i);
  assert(delivered.includes(guide));
  assert.doesNotMatch(delivered,/permission|approve|posted|published/i);
  assert(!delivered.includes("/personal/"));
  await hosted("inbox",followup);
  await sleep(450);
  assert.deepEqual([...workersSeen].sort(),["brew","hook"]);
  assert(verifiedParent && collectedWorkers);
  const workers=nativeDb.prepare("SELECT child_chat,state,depth FROM ui_jobs WHERE parent_chat=? ORDER BY created").all(seed.session);
  assert.equal(workers.length,2);
  assert.equal(new Set(workers.map(row=>row.child_chat)).size,2);
  assert(workers.every(row=>row.state==="succeeded" && row.depth===1));
  const parentEvents=await nativeApi(`/api/sessions/${completed.session}/events?turn_id=${completed.turn}&include_live=0`);
  assert(!parentEvents.events.some(row=>row.kind==="approval_required"));
  for (const worker of workers) {
    const page=await nativeApi(`/api/sessions/${worker.child_chat}/events?include_live=0`);
    assert(!page.events.some(row=>row.kind==="approval_required"));
  }
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id GLOB 'decision:*'").get().n,0);
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id GLOB 'result:*'").get().n,2);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,2);
  assert.equal(admissions.length,2);
  console.log(JSON.stringify({phase:"draft-delivered",same_work:true,same_session:true,real_native_workers:2,
    verified_worker_collection:true,official_source_preserved:true,script_tools_visible:0,approval_prompts:0,
    publication_actions:0,duplicate_results:0,allocation:"hosted phone fixture with loopback model"}));
} catch(error) {
  if (fs.existsSync(nativeLog)) console.error(fs.readFileSync(nativeLog,"utf8").slice(-1400));
  if (db) console.error(JSON.stringify({tasks:db.prepare("SELECT id,state,progress FROM tasks ORDER BY id").all(),
    forbidden_catalog:parentCatalog?.filter(name=>/(?:^shell$|script|^browser_|publish|^personal_instagram$|^write_file$|^edit_file$)/i.test(name))}));
  throw fixtureError || error;
} finally {
  for (const server of [gateway,model]) if (server?.listening) {
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
  }
  if (child && child.exitCode===null && child.signalCode===null) {
    const exited=once(child,"exit");
    child.kill();
    await exited;
  }
  nativeDb?.close();
  db?.close();
  fs.rmSync(root,{recursive:true,force:true});
}
