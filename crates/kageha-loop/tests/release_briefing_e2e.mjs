import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { checkRelease, openWatcher } from "../../../integrations/openclaw-release-watch/index.mjs";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const root = mkdtempSync(join(tmpdir(),"kageha-release-briefing-"));
const state = join(root,"state");
const workspace = join(root,"project");
const resources = fileURLToPath(new URL("../../../resources/",import.meta.url));
const binary = process.env.KAGEHA_LOOP_BIN || resolve("target/debug/kageha-loop");
const token = "disposable-release-briefing-fixture-token";
const report = "outputs/openclaw-v2026.12.2.pdf";
const notes = "Fixture worker A verified release notes.";
const docs = "Fixture worker B verified documentation.";
const review = "Fixture reviewer rejected the unsupported performance claim.";
const workerPrompts = ["Fixture A: inspect release notes.", "Fixture B: inspect primary documentation.", "Fixture review: independently check the claims."];
const workerCalls = [];
const call = (id,name,args) => ({id,type:"function",function:{name,arguments:JSON.stringify(args)}});
const tools = (...calls) => ({content:null,tool_calls:calls});
let child, origin, held, failure, watcher;
let logs = "";
mkdirSync(workspace);

const provider = createServer(async (req,res) => {
  try {
    let input = "";
    for await (const chunk of req) input += chunk;
    const {messages} = JSON.parse(input);
    const worker = workerPrompts.find(prompt => messages.some(m => m.role === "user" && String(m.content).includes(prompt)));
    let message;
    if (messages.some(m => m.role === "user" && String(m.content).includes('"entry_counts":'))) {
      message = {content:"[]"};
    } else if (worker) {
      workerCalls.push(worker);
      message = {content:[notes,docs,review][workerPrompts.indexOf(worker)]};
    } else {
      const result = id => messages.find(m => m.tool_call_id === id)?.content;
      if (!result("skill")) message = tools(call("skill","skill_read",{name:"research-briefing"}));
      else if (!result("outcomes")) {
        assert.match(result("skill"),/Collect sources/);
        assert.match(result("skill"),/reviewer to reopen/);
        message = tools(call("outcomes","record_required_outcomes",{outcomes:[
          {id:"report",kind:"artifact",description:"Deliver the verified release report.",verify:"The exact PDF is saved and supported."},
        ]}));
      } else if (!result("a")) {
        message = tools(...["a","b"].map((id,index) => call(id,"agent_spawn",{agent_id:"reader",objective:workerPrompts[index]})));
      } else if (!result("sources")) {
        message = tools(call("sources","agent_wait_all",{
          job_ids:["a","b"].map(id => JSON.parse(result(id)).id),timeout_ms:30000,
        }));
      } else if (!result("reviewer")) {
        assert.match(result("sources"),/verified release notes/);
        assert.match(result("sources"),/verified documentation/);
        if (!held) {
          held = res;
          return;
        }
        message = tools(call("reviewer","agent_spawn",{agent_id:"reader",objective:workerPrompts[2]}));
      } else if (!result("review")) {
        message = tools(call("review","agent_wait_all",{job_ids:[JSON.parse(result("reviewer")).id],timeout_ms:30000}));
      } else if (!result("write")) {
        assert.match(result("review"),/rejected the unsupported performance claim/);
        message = tools(call("write","write_file",{path:report,format:"markdown-report",
          content:"# OpenClaw release briefing\n\nVerified release notes and documentation.\n\n[Official release](https://github.com/openclaw/openclaw/releases/tag/v2026.12.2)"}));
      } else if (!result("proof")) {
        assert.equal(JSON.parse(result("write")).artifact_path,"workspace/" + report);
        message = tools(call("proof","record_outcome_evidence",{
          outcome_id:"report",reference:JSON.parse(result("write")).artifact_path,
        }));
      } else {
        message = {content:"The reviewed release report is ready."};
      }
    }
    res.setHeader("content-type","application/json");
    res.end(JSON.stringify({choices:[{message:{role:"assistant",...message}}]}));
  } catch (error) {
    failure = error;
    res.writeHead(500).end();
  }
});

async function until(description, observe) {
  for (let time=0; time<500; time++) {
    if (failure) throw failure;
    const result = await observe();
    if (result) return result;
    await delay(60);
  }
  throw Error("Timed out waiting for " + description + "\n" + logs);
}

async function api(route, body) {
  const response = await fetch(origin + route,{
    method:body ? "POST" : "GET",body:body && JSON.stringify(body),
    headers:{Authorization:"Bearer " + token,"content-type":"application/json"},
    signal:AbortSignal.timeout(15000),
  });
  const result = await response.json();
  assert(response.ok, JSON.stringify(result));
  return result;
}

async function start() {
  origin = undefined;
  child = spawn(binary,["serve",workspace,state,"127.0.0.1:0"],{
    env:{PATH:process.env.PATH,HOME:root,...credentialFixture(root),...isolatedModelFixture(root),
      KAGEHA_RESOURCE_DIR:resources,KAGEHA_SERVER_TOKEN:token,KAGEHA_LEGACY_SESSIONS_DIR:join(root,"empty"),
      ...(process.env.CHROMIUM_BIN && {KAGEHA_REPORT_CHROMIUM:process.env.CHROMIUM_BIN}),
      KAGEHA_PROVIDER_URL:"http://127.0.0.1:" + provider.address().port + "/v1/chat/completions",KAGEHA_MODEL:"release-fixture"},
    stdio:["ignore","ignore","pipe"],
  });
  let startup = "";
  child.stderr.on("data", chunk => {
    startup += chunk;
    logs += chunk;
    const bind = startup.match(/listening on (127\.0\.0\.1:\d+)/)?.[1];
    if (bind) origin = "http://" + bind;
  });
  await until("backend startup", () => origin);
}

async function stop(signal) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const done = once(child,"exit");
  child.kill(signal);
  await done;
}

try {
  provider.listen(0,"127.0.0.1");
  await once(provider,"listening");
  await start();
  await api("/api/agents",{id:"reader",name:"Release reader",system_prompt:"Inspect public evidence.",
    tool_policy:{allow:["web_fetch","read_file"]}});
  await api("/api/teams",{id:"briefing",name:"Release briefing",agents:["main","reader"],mode:"coordinate"});
  watcher = openWatcher(join(root,"watch.sqlite"),{backend:origin,team:"briefing"});
  let version = 1;
  let lose = true;
  const fetchFixture = async (url,args) => {
    if (url.startsWith("https://api.github.com/")) return Response.json([{
      id:version,draft:false,prerelease:false,tag_name:"v2026.12." + version,published_at:"2026-12-0" + version + "T00:00:00Z",
    }]);
    const response = await fetch(url,args);
    if (lose) {
      assert.equal(response.status,200);
      await response.text();
      throw Error("Scheduler accepted the job but its response was lost");
    }
    return response;
  };
  assert.equal((await checkRelease(watcher,token,fetchFixture)).status,"baseline");
  version = 2;
  await assert.rejects(checkRelease(watcher,token,fetchFixture),/response was lost/);
  lose = false;
  const accepted = await checkRelease(watcher,token,fetchFixture);
  assert.equal(accepted.status,"accepted");
  assert.equal((await checkRelease(watcher,token,fetchFixture)).status,"unchanged");
  assert.equal((await api("/api/schedules")).jobs.filter(job => job.name.includes("OpenClaw release")).length,1);
  await until("worker findings recorded in the parent checkpoint", () => held);
  assert.deepEqual([...workerCalls].sort(),workerPrompts.slice(0,2).sort());
  await stop("SIGKILL");
  held.destroy();
  await start();
  const saved = await until("reviewed report in the original run", async () => {
    const response = await api("/api/schedules",{op:"status",id:accepted.job});
    return response.runs.find(run => run.state === "completed");
  });
  assert.deepEqual([...workerCalls].sort(),[...workerPrompts].sort());
  const entry = (await api("/api/work-inbox")).results.find(item => item.session === saved.session_id);
  const file = entry.files.find(file => file.path === "workspace/" + report);
  const response = await fetch(origin + "/api/sessions/" + saved.session_id + "/files/" + file.path +
    "?sha256=" + file.sha256,{headers:{Authorization:"Bearer " + token}});
  assert.equal(response.status,200);
  assert.equal(Buffer.from(await response.arrayBuffer()).subarray(0,4).toString(),"%PDF");
  console.log("Verified one release admission, reused finished workers across restart, and saved the reviewed PDF.");
} finally {
  watcher?.db.close();
  await stop("SIGTERM");
  provider.closeAllConnections();
  await new Promise(resolve => provider.close(resolve));
  rmSync(root,{recursive:true,force:true});
}
