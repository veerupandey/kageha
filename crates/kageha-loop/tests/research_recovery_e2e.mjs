// Disposable public-source recovery fixture. No external model or website is contacted.
// KAGEHA_LOOP_BIN=... KAGEHA_BROWSER_BIN=... node research_recovery_e2e.mjs
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import https from "node:https";
import { spawn, execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const root = fs.mkdtempSync(path.join(process.env.KAGEHA_TEST_TMP_ROOT || "/tmp", "kageha-research-e2e-"));
const binary = process.env.KAGEHA_LOOP_BIN || path.join(repo, "target/debug/kageha-loop");
const browser = process.env.KAGEHA_BROWSER_BIN || path.join(repo, "target/debug/kageha-browser");
const chrome = process.env.KAGEHA_CHROMIUM || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const children = [];
const token = "disposable-research-recovery-fixture-token";
const curlCalls = path.join(root, "curl-calls");
const quote = (value) => "'" + value.replaceAll("'", "'\"'\"'") + "'";
let controlChat, authChat, handoffTab, gmailArtifact;
const gmailFile = Buffer.from([37, 80, 68, 70, 0, 255]);
const gmailReads = [];
let base, url, sourceId, sourceRequests = 0, providerRequests = 0, jobFeedReads = 0;
const sourceText = "é".repeat(45000) + "🌲needle café終";
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check, timeout = 20000) {
  for (const end = Date.now() + timeout; Date.now() < end; ) {
    const value = await check(); if (value) return value;
    await sleep(50);
  }
  throw Error("Fixture timed out; logs at " + root);
}
function start(bin, args, env, name) {
  const log = path.join(root, name + ".log");
  const child = spawn(bin, args, { env, stdio: ["ignore", fs.openSync(log, "a"), fs.openSync(log, "a")] });
  children.push(child); return { child, log };
}
async function api(route, body, method) {
  const response = await fetch(base + route, {signal:AbortSignal.timeout(60000),method:method || (body ? "POST" : "GET"),
    headers:{Authorization:`Bearer ${token}`,"Content-Type":"application/json"},
    body:body ? JSON.stringify(body) : undefined});
  const value = await response.json(); assert.equal(response.status, 200, JSON.stringify(value)); return value;
}
execFileSync("/usr/bin/openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
  "-keyout", path.join(root,"key.pem"), "-out", path.join(root,"cert.pem")], {stdio:"ignore"});
// The oversized adapter deterministically exercises the exact screenshot error.
const curl = path.join(root, "oversized-curl");
fs.writeFileSync(curl, `#!/bin/sh
for argument do
  case "$argument" in
    https://127.0.0.1:*/job-board) exec /usr/bin/curl --cacert ${quote(path.join(root,"cert.pem"))} "$@" ;;
  esac
done
echo attempt >> ${quote(curlCalls)}
/usr/bin/head -c 10616833 /dev/zero
`, {mode:0o700});
// Only this disposable Chromium fixture accepts this disposable TLS certificate.
const chromium = path.join(root, "fixture-chromium");
fs.writeFileSync(chromium, `#!/bin/sh\nexec ${quote(chrome)} --ignore-certificate-errors "$@"\n`, {mode:0o700});
const source = https.createServer({key:fs.readFileSync(path.join(root,"key.pem")),cert:fs.readFileSync(path.join(root,"cert.pem"))}, (req,res) => {
  if (req.url.startsWith("/gmail/")) {
    assert.equal(req.method, "GET");
    assert.equal(req.headers.authorization, "Bearer fixture-gmail-access");
    gmailReads.push(req.url);
    res.setHeader("Content-Type", "application/json");
    const fixtures = {
      "/gmail/profile": { emailAddress: "fixture@example.test" },
      "/gmail/messages/msg-fixture?format=full": { payload: { parts: [
        { partId: "0", filename: "fixture.pdf", mimeType: "application/pdf",
          body: { size: gmailFile.length, attachmentId: "opaque_attachment" } },
      ] } },
      "/gmail/messages/msg-fixture/attachments/opaque_attachment": { size: gmailFile.length, data: gmailFile.toString("base64url") },
    };
    if (!fixtures[req.url]) { res.writeHead(404); res.end("{}"); return; }
    res.end(JSON.stringify(fixtures[req.url])); return;
  }
  if (req.url === "/account/start") {
    res.writeHead(302, { Location: "/account/signin" }); res.end(); return;
  }
  if (req.url === "/account/signin" || req.url === "/account/finish") {
    res.setHeader("Content-Type","text/html");
    if (req.url === "/account/finish") {
      res.writeHead(302, { "Set-Cookie": "fixture_signed_in=1; Path=/account; HttpOnly; Secure; SameSite=Lax", Location: "/account" });
      res.end(); return;
    }
    res.end('<!doctype html><title>Fixture sign in</title><h1>Sign in</h1>'); return;
  }
  if (req.url === "/account") {
    res.setHeader("Content-Type","text/html");
    res.end(req.headers.cookie?.includes("fixture_signed_in=1")
      ? '<!doctype html><title>Signed-in fixture</title><h1>Private workspace fixture confirmed</h1>'
      : '<!doctype html><title>Signed out</title>'); return;
  }
  if(req.url === "/form") {res.setHeader("Content-Type","text/html");res.end('<!doctype html><title>Validation fixture</title><input id="email" type="email" required value="test@example.com"><input id="secret" type="password" value="do-not-expose">');return;}
  if (req.url === "/job-board") {
    jobFeedReads++;
    const jobs = Array.from({length:22}, (_, id) => ({
      id, title:id === 0 ? "Product designer" : "Machine Learning Engineer",
      location:{name:"Vancouver"}, ignored:"omitted field",
    }));
    res.setHeader("Content-Type","application/json"); res.end(JSON.stringify({jobs})); return;
  }
  if(req.url !== "/source") {res.writeHead(404);res.end();return;}
  sourceRequests++;
  res.setHeader("Content-Type","text/html; charset=utf-8");
  res.end(`<!doctype html><title>Unicode source</title><body><p>${sourceText}</p></body>`);
});
const model = http.createServer(async (req,res) => {
  try {
    let bytes="";for await(const part of req) bytes+=part;
    const input=JSON.parse(bytes);
    providerRequests++;
    const user=input.messages.find(message=>message.role==="user")?.content || "";
    const results=input.messages.filter(message=>message.role==="tool");
    let call, answer;
    if (!input.tools?.length) {
      answer = JSON.stringify({lessons:[]});
    } else if (user.includes("Structured job feed fixture")) {
      const args = {url:url.replace("/source","/job-board"),records:{array_pointer:"/jobs",
        fields:{id:"/id",title:"/title",location:"/location/name"},contains:{pointer:"/title",text:"machine learning"}}};
      if (!results.length) {
        call = {name:"discover_capabilities",arguments:{kind:"skill",query:"Greenhouse"}};
      } else if (results.length === 1) {
        assert(JSON.parse(results[0].content).results.some(row => row.id === "job-apply"));
        call = {name:"skill_read",arguments:{name:"job-apply"}};
      } else if (results.length === 2) {
        assert(results[1].content.includes("references/greenhouse-job-board.md"));
        call = {name:"read_file",arguments:{path:"skills/job-apply/references/greenhouse-job-board.md"}};
      } else if (results.length === 3) {
        assert(results[2].content.includes('"array_pointer": "/jobs"'));
        assert(input.tools.find(tool => tool.function.name === "web_fetch").function.parameters.properties.records);
        call = {name:"web_fetch",arguments:{url:args.url}};
      } else if (results.length === 4) {
        assert(JSON.parse(results[3].content).source_id, "Expected a retained text read of the same URL");
        call = {name:"web_fetch",arguments:args};
      } else if (results.length === 5) {
        const first = JSON.parse(results[4].content);
        assert.equal(first.format,"json_records");
        assert.equal(first.records.matches,21);
        assert.equal(first.records.rows.length,20);
        assert.equal(first.records.rows[0].location,"Vancouver");
        assert(!Object.hasOwn(first, "source_id"));
        assert(!results[4].content.includes("omitted field"));
        call = {name:"web_fetch",arguments:{...args,offset:first.records.next_offset}};
      } else {
        const last = JSON.parse(results.at(-1).content);
        assert.deepEqual(last.records.rows.map(row => row.id),[21]);
        assert.equal(last.records.next_offset,null);
        answer = "Verified 21 listings through the job skill and public JSON reader.";
      }
    } else if (user.includes("Gmail attachment fixture")) {
      if (!results.length) {
        assert(input.tools.some(tool=>tool.function.name==="gmail_download_attachment"));
        call = {name:"integration_read",arguments:{integration:"gmail",operation:"attachments",id:"msg-fixture"}};
      } else if (results.length === 1) {
        const content = String(results[0].content);
        const metadata = JSON.parse(content);
        assert.equal(metadata.data.attachments[0].filename, "fixture.pdf");
        assert(!content.includes("opaque_attachment"));
        assert(!content.includes(gmailFile.toString("base64url")));
        call = {name:"gmail_download_attachment",arguments:{message_id:"msg-fixture",part_id:metadata.data.attachments[0].part_id}};
      } else {
        const downloaded = JSON.parse(results.at(-1).content);
        gmailArtifact = downloaded.artifact_path;
        assert(gmailArtifact.endsWith("/fixture.pdf"));
        assert.equal(downloaded.size, gmailFile.length);
        answer = "Gmail binary attachment saved.";
      }
    } else if (user.includes("Failed search fixture")) {
      if (!results.length) call = {name:"web_search",arguments:{query:"x"}};
      else {
        assert(results.at(-1).content.includes("2 to 400 characters"));
        answer = "The search tool failed.";
      }
    } else if (user.includes("Signed-in fallback fixture")) {
      if (!results.length) {
        call = {name:"browser_open", arguments:{profile:"personal",url:url.replace("/source","/account/start")}};
      } else if (results.length === 1) {
        assert(!results[0].content.startsWith("Tool failed:"), results[0].content);
        const opened = JSON.parse(results[0].content);
        assert.equal(opened.profile_resolution.requested, "personal");
        assert.equal(opened.profile_resolution.used, "private");
        assert.equal(opened.browser_access.kind, "sign_in");
        assert.equal(opened.browser_access.account_open, undefined);
        handoffTab = opened.target_id;
        call = {name:"browser_sign_in_handoff",arguments:{tab_handle:handoffTab}};
      } else {
        assert(!results.at(-1).content.startsWith("Tool failed:"), results.at(-1).content);
        const resumed = JSON.parse(results.at(-1).content);
        assert.equal(resumed.target_id, handoffTab);
        assert.equal(resumed.handoff.state, "returned");
        assert(resumed.text.includes("Private workspace fixture confirmed"));
        answer = "Verified the signed-in fixture on its original tab.";
      }
    } else if(user.includes("Control fixture")) {
      if(!results.length) call={name:"browser_open",arguments:{url:url.replace("/source","/form")}};
      else if(results.length===1) call={name:"record_required_outcomes",arguments:{outcomes:[{id:"input",kind:"action",description:"Perform the requested browser input with verified evidence"}]}};
      else if(results.length===2) {
        const browserState=await api(`/api/sessions/${controlChat}/browser`);
        await api(`/api/sessions/${controlChat}/browser/lease`,{action:"take",bindingId:browserState.bindingId});
        call={name:"browser_click",arguments:{target:"unused-preflight",observation_id:"unused-preflight"}};
      } else if (results.length === 3) {
        assert(results.at(-1).content.includes("browser_user_control"));
        call = {name:"report_blocker", arguments:{
          outcome_id:"input", category:"missing_access",
          reason:"Return control to the agent in the Browser panel to continue the saved task.",
          references:[results.at(-1).tool_call_id],
        }};
      } else {
        assert.equal(JSON.parse(results.at(-1).content).blocked, true);
        answer = "Browser input is awaiting handoff.";
      }
    } else if(user.includes("Validate fixture")) {
      const assertions = [
        {selector:"#email", property:"value", expected:"test@example.com"},
        {selector:"#email", property:"validity.valid", expected:true},
      ];
      if (!results.length) call = {name:"browser_open", arguments:{url:url.replace("/source","/form")}};
      else if (results.length === 1) call = {name:"browser_validate", arguments:{assertions}};
      else if (results.length === 2) {
        const checked = JSON.parse(results.at(-1).content);
        assert.equal(checked.validation.passed, true);
        assert.equal(checked.validation.checks.length, 2);
        assert(!JSON.stringify(checked).includes("do-not-expose"));
        call = {name:"record_required_outcomes", arguments:{outcomes:[{
          id:"fields", kind:"validation", description:"Check the explicitly requested email and native validity",
          verify:"Both assertions pass on the observed form.",
          proof:{type:"browser_fields", target_id:checked.page.target_id, document_id:checked.page.document_id, assertions},
        }]}};
      } else if (results.length === 3) {
        const checked = JSON.parse(results[1].content);
        call = {name:"record_outcome_evidence", arguments:{outcome_id:"fields", reference:checked.validation_evidence_reference}};
      } else {
        const checked = JSON.parse(results[1].content);
        assert.equal(JSON.parse(results.at(-1).content).verified_reference, checked.validation_evidence_reference);
        answer = "Explicit browser field checks verified.";
      }
    } else if(user.includes("Cross-scope")) {
      if(!results.length) call={name:"web_fetch",arguments:{source_id:sourceId}};
      else { assert(results.at(-1).content.includes("research_source_expired")); answer="Expected source scope rejection verified."; }
    } else if(!results.length) call={name:"web_fetch",arguments:{url}};
    else {
      const result=JSON.parse(results.at(-1).content);
      assert.equal(result.ok,true,JSON.stringify(result));
      assert(!Object.hasOwn(result,"source_text"),"Full source text leaked into model preview");
      if(results.length===1) {
        sourceId=result.source_id; assert(sourceId);
        assert.equal(result.recovery.recovered,true);
        assert.equal(result.recovery.reason,"research_response_too_large");
        assert.equal(Array.from(result.text).length,8000);
        call={name:"web_fetch",arguments:{source_id:sourceId,offset:45000}};
      } else if(results.length===2) {
        assert.equal(result.text,"🌲needle café終");
        call={name:"web_fetch",arguments:{source_id:sourceId,search_phrase:"needle"}};
      } else if(results.length===3) {
        assert.equal(result.match_offset,45001);assert.equal(result.text,"needle café終");
        call={name:"web_fetch",arguments:{url}};
      } else {assert.equal(result.source_id,sourceId);answer="Source recovered and selective reading verified.";}
    }
    res.setHeader("Content-Type","application/json");
    res.end(JSON.stringify({choices:[{message:call ? {role:"assistant",content:null,tool_calls:[{id:`read-${results.length}`,type:"function",function:{name:call.name,arguments:JSON.stringify(call.arguments)}}]} : {role:"assistant",content:answer}}]}));
  } catch(error) {console.error(error);res.writeHead(500);res.end(JSON.stringify({error:String(error.stack||error)}));}
});
try {
  await new Promise(resolve=>source.listen(0,"127.0.0.1",resolve));
  await new Promise(resolve=>model.listen(0,"127.0.0.1",resolve));
  url=`https://127.0.0.1:${source.address().port}/source`;
  const daemonRoot=path.join(root,"browser");fs.mkdirSync(daemonRoot,{mode:0o700});
  start(browser,["--state-dir",daemonRoot,"--instance-id","research-fixture","--application-id","fixture","--standalone","on","--chromium",chromium,"--curl",curl],{PATH:"/usr/bin:/bin"},"browser");
  await until(()=>fs.existsSync(path.join(daemonRoot,"daemon.json")));
  fs.mkdirSync(path.join(root,"workspace"));
  const runtimeEnv = {};
  if (process.env.KAGEHA_RESEARCH_BRIDGE === "1") {
    const runtimeToken = path.join(root,"runtime.token"); fs.writeFileSync(runtimeToken,token,{mode:0o600});
    const runtime=start(process.env.KAGEHA_RUNTIME_BIN || path.join(repo,"target/debug/kageha-runtime-service"),
      ["bridge","--state",path.join(root,"runtime"),"--token-file",runtimeToken,"--bind","127.0.0.1:0"],{PATH:"/usr/bin:/bin"},"runtime");
    runtimeEnv.KAGEHA_RUNTIME_SERVICE_URL=await until(()=>{
      if(runtime.child.exitCode!==null)throw Error(fs.readFileSync(runtime.log,"utf8"));
      const address=fs.readFileSync(runtime.log,"utf8").match(/runtime bridge listening on ([^\s]+)/)?.[1];return address && `http://${address}`;
    });
    runtimeEnv.KAGEHA_RUNTIME_SERVICE_TOKEN_FILE=runtimeToken;
  }
  const fixtureOrigin = new URL(url).origin;
  const host=start(binary,["serve",path.join(root,"workspace"),path.join(root,"state"),"127.0.0.1:0"], {
    PATH:"/usr/bin:/bin",...credentialFixture(root),...isolatedModelFixture(root),
    ...runtimeEnv,
    KAGEHA_SERVER_TOKEN:token,KAGEHA_BROWSER_STATE_DIR:daemonRoot,KAGEHA_MODEL:"fixture",KAGEHA_RESOURCE_DIR:path.join(repo,"resources"),
    KAGEHA_CHROME_CDP_ENDPOINT:"http://127.0.0.1:1", KAGEHA_COMET_CDP_ENDPOINT:"http://127.0.0.1:1",
    KAGEHA_CA_BUNDLE:path.join(root,"cert.pem"),
    KAGEHA_OAUTH_GMAIL_PROFILE_URL:fixtureOrigin.replace("127.0.0.1","localhost")+"/gmail/profile",
    KAGEHA_OAUTH_GMAIL_API_URL:fixtureOrigin.replace("127.0.0.1","localhost")+"/gmail",
    KAGEHA_PROVIDER_URL:`http://127.0.0.1:${model.address().port}/v1/chat/completions`,
  },"host");
  base=await until(()=>{
    if(host.child.exitCode!==null)throw Error(fs.readFileSync(host.log,"utf8"));
    const address=fs.readFileSync(host.log,"utf8").match(/listening on ([^\s]+)/)?.[1];return address && `http://${address}`;
  });
  const policy=(await api("/api/settings/persistence")).policy;
  assert.equal(policy.max_model_calls,5000);assert.equal(policy.max_duration_seconds,86400);
  const chat=(await api("/api/sessions",{})).session_id;
  const result=await api("/api/chat/send",{session_id:chat,client_request_id:"recover-source",message:"Read the public source, inspect the later characters, and find needle."});
  assert.equal(result.message,"Source recovered and selective reading verified.");
  assert.equal(sourceRequests,1,"Selective reads downloaded the source again");
  assert.equal(fs.readFileSync(curlCalls,"utf8").trim().split("\n").length,1,"HTTP adapter repeated");
  const events=(await api(`/api/sessions/${chat}/events`)).events;
  assert(events.some(event=>event.kind==="status" && event.payload?.detail==="Trying browser extraction"));
  assert(events.some(event=>event.tool_card?.researchRecovery?.recovered===true),"Successful fallback was not represented as recovered");
  const journal = new DatabaseSync(path.join(root,"state/native-chats.sqlite"),{readOnly:true});
  try {
    const budgets=journal.prepare("SELECT used_model_calls,max_model_calls,max_duration_ms FROM ui_request_budgets").all();
    assert.equal(budgets.length,1);assert.equal(budgets[0].used_model_calls,providerRequests,"Actual provider calls were charged incorrectly");
    assert.equal(budgets[0].max_model_calls,5000);assert.equal(budgets[0].max_duration_ms,86400000);
  } finally {journal.close();}
  const other=(await api("/api/sessions",{})).session_id;
  assert.equal((await api("/api/chat/send",{session_id:other,client_request_id:"reject-cross-scope",message:"Cross-scope retained source check."})).message,"Expected source scope rejection verified.");
  assert.equal(sourceRequests,1);assert.equal(fs.readFileSync(curlCalls,"utf8").trim().split("\n").length,1);
  const jobChat=(await api("/api/sessions",{})).session_id;
  const jobResult=await api("/api/chat/send",{session_id:jobChat,client_request_id:"public-job-feed",message:"Structured job feed fixture: find machine learning listings using the Greenhouse job skill."});
  assert.equal(jobResult.message,"Verified 21 listings through the job skill and public JSON reader.");
  assert.equal(jobFeedReads,3);
  const formChat=(await api("/api/sessions",{})).session_id;
  assert.equal((await api("/api/chat/send",{session_id:formChat,client_request_id:"validate-fields",message:"Validate fixture email equals test@example.com and its native validity is true. Read only."})).message,"Explicit browser field checks verified.");
  controlChat=(await api("/api/sessions",{})).session_id;
  const blocked=await api("/api/chat/send",{session_id:controlChat,client_request_id:"human-control",message:"Control fixture: exercise the user handoff on a disposable page."});
  assert(blocked.message.includes("Return control to the agent"),JSON.stringify(blocked));
  assert(!blocked.message.includes("Continue actionable work"));
  const controlEvents=(await api(`/api/sessions/${controlChat}/events`)).events;
  const clickCards = controlEvents.map(event => event.tool_card).filter(card => card?.name === "browser_click");
  assert.equal(new Set(clickCards.map(card => card.id)).size, 1, "Browser retried input under user control");
  const blockedCards = clickCards.filter(card => card.status === "blocked");
  assert.equal(blockedCards.length, 1, "Browser input should wait for the user to return control");
  const block = JSON.parse(blockedCards[0].result_preview.replace(/^Tool failed: /, ""));
  assert.equal(block.error_code, "browser_user_control");
  assert.equal(block.execution_phase, "not_dispatched");
  assert.equal(block.retryable, false);
  await api("/api/integrations/gmail/connect",{token:"fixture-gmail-access"});
  await api("/api/integrations/gmail/access",{agents:["main"]},"PUT");
  const gmailChat=(await api("/api/sessions",{})).session_id;
  const received=await api("/api/chat/send",{session_id:gmailChat,client_request_id:"gmail-download",message:"Gmail attachment fixture: download the original PDF."});
  assert.equal(received.status, "success", JSON.stringify(received));
  assert.equal(received.message, "Gmail binary attachment saved.");
  assert(received.artifacts.includes(gmailArtifact));
  assert.deepEqual(gmailReads.filter(route=>route.includes("/messages/")),[
    "/gmail/messages/msg-fixture?format=full",
    "/gmail/messages/msg-fixture?format=full",
    "/gmail/messages/msg-fixture/attachments/opaque_attachment",
  ]);

  const failedChat=(await api("/api/sessions",{})).session_id;
  const failed=await api("/api/chat/send",{session_id:failedChat,client_request_id:"failed-search",message:"Failed search fixture: run the tool once and report the outcome."});
  assert.equal(failed.status, "error", JSON.stringify(failed));
  assert.equal(failed.failure_code, "tools_failed");
  assert.equal(failed.message, "The search tool failed.");
  const failedEvents=(await api(`/api/sessions/${failedChat}/events`)).events;
  assert(failedEvents.some(event=>event.kind==="done" && event.payload?.status==="error"));

  authChat=(await api("/api/sessions",{})).session_id;
  const authRun = api("/api/chat/send",{session_id:authChat,client_request_id:"signed-in-fallback",
    message:"Signed-in fallback fixture: read the account page in a personal browser."});
  try {
    await until(async()=>{
      const events=(await api(`/api/sessions/${authChat}/events`)).events;
      return events.find(event=>event.kind==="browser_manual_handoff" &&
        event.payload?.tool_name==="browser_sign_in_handoff");
    });
  } catch (error) {
    const result = await Promise.race([authRun, sleep(100).then(()=>null)]);
    throw Error(`${error.message} ${JSON.stringify(result)}`);
  }
  const before=await api(`/api/sessions/${authChat}/browser`);
  assert.equal(before.tabs.find(tab=>tab.active).tabHandle, handoffTab);
  const handoffId = before.manualHandoff?.id;
  assert(handoffId);
  assert.equal(before.manualHandoff.tabHandle, handoffTab);
  await api(`/api/sessions/${authChat}/browser/paint`,{bindingId:before.bindingId,displayed:true});
  const taken=await api(`/api/sessions/${authChat}/browser/lease`,{action:"take",bindingId:before.bindingId,handoffId});
  const navigated=await api(`/api/sessions/${authChat}/browser/action`,{action:"navigate",bindingId:taken.bindingId,
    controlGeneration:taken.controlGeneration,url:url.replace("/source","/account/finish")});
  assert.equal(navigated.tabs.find(tab=>tab.active).tabHandle, handoffTab);
  await api(`/api/sessions/${authChat}/browser/lease`,{action:"return",handoffId,controlGeneration:taken.controlGeneration});
  const signedIn=await authRun;
  assert.equal(signedIn.status, "success", JSON.stringify(signedIn));
  assert.equal(signedIn.message, "Verified the signed-in fixture on its original tab.");
  console.log(JSON.stringify({ok:true,bridge:process.env.KAGEHA_RESEARCH_BRIDGE==="1",sourceRequests,httpAttempts:1,selectiveReads:3,scopeRejected:true,jobFeedReads,providerRequests,fixture:root}));
} finally {
  for(const child of children.reverse())if(child.exitCode===null)child.kill("SIGTERM");
  source.closeAllConnections();model.closeAllConnections();
  await Promise.all([new Promise(resolve=>source.close(resolve)),new Promise(resolve=>model.close(resolve))]);
}
