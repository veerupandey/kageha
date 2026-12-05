// Exercise the real shell and chat checkpoint across a host restart.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const root = mkdtempSync(join(tmpdir(), "ksw-"));
const state = join(root, "state");
const workspace = join(root, "project");
const token = "disposable-shell-wait-fixture-token";
const resumePrompt = "Wait for the fixture command.";
const stopPrompt = "Stop this fixture before it finishes.";
const binary = process.env.KAGEHA_LOOP_BIN || resolve("target/debug/kageha-loop");
const shellBinary = resolve(process.env.KAGEHA_SHELL_SERVICE_BIN || join(dirname(binary), "kageha-shell-service"));
const shellSocket = join(root, "shell.sock");
const fixtureEnv = {PATH:process.env.PATH, HOME:root, ...credentialFixture(root), ...isolatedModelFixture(root)};
const starts = new Map();
const confirmations = new Map();
let host, shell, origin, failure;
let logs = "";
mkdirSync(workspace);

const command = "mkdir -p outputs; i=0; while [ ! -f wait-gate ] && [ \"$i\" -lt 120 ]; do sleep 0.25; i=$((i+1)); done; [ -f wait-gate ] && printf '%s\\n' 'finished once' >> outputs/shell.txt";
const call = (id, name, args) => ({content:null,tool_calls:[{id,type:"function",function:{name,arguments:JSON.stringify(args)}}]});
const provider = createServer(async (req,res) => {
  try {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const {messages} = JSON.parse(raw);
    const request = [resumePrompt,stopPrompt].find(prompt => messages.some(m =>
      m.role === "user" && JSON.stringify(m.content).includes(prompt)));
    if (!request && messages.some(m => m.role === "user" && String(m.content).includes('"entry_counts":'))) {
      res.setHeader("Content-Type","application/json");
      res.end(JSON.stringify({choices:[{message:{role:"assistant",content:"[]"}}]}));
      return;
    }
    assert(request, "The shell wait must retain the original request");
    const outcome = messages.filter(m => m.role === "tool").at(-1);
    let message;
    if (outcome?.tool_call_id === "wait-shell") {
      const status = JSON.parse(outcome.content);
      assert.equal(status.exit_code, 0, `Unexpected shell wait result: ${JSON.stringify(status)}`);
      assert(status.files_changed.some(file => file.artifact_path === "workspace/outputs/shell.txt"));
      confirmations.set(request,(confirmations.get(request) ?? 0) + 1);
      message = {content:"The shell finished and saved its report."};
    } else if (outcome?.tool_call_id === "start-shell") {
      const {job_id} = JSON.parse(outcome.content);
      message = call("wait-shell","shell_job",{job_id,action:"wait",timeout_s:30});
    } else {
      starts.set(request,(starts.get(request) ?? 0) + 1);
      message = call("start-shell","shell",{command,background:true});
    }
    res.setHeader("Content-Type","application/json");
    res.end(JSON.stringify({choices:[{message:{role:"assistant", ...message}}]}));
  } catch (error) {
    failure = error;
    res.writeHead(500).end();
  }
});

async function until(label, observe) {
  for (let attempt=0; attempt<250; attempt++) {
    if (failure) throw failure;
    const value = await observe();
    if (value) return value;
    await delay(60);
  }
  throw Error("Timed out waiting for " + label + "\n" + logs);
}

async function start() {
  origin = undefined;
  host = spawn(binary, ["serve",workspace,state,"127.0.0.1:0"], {
    env:{...fixtureEnv, KAGEHA_SHELL_SERVICE:"process", KAGEHA_SHELL_SERVICE_BIN:shellBinary,
      KAGEHA_SHELL_SERVICE_SOCKET:shellSocket,
      KAGEHA_SERVER_TOKEN:token, KAGEHA_LEGACY_SESSIONS_DIR:join(root,"empty"),
      KAGEHA_PROVIDER_URL:"http://127.0.0.1:" + provider.address().port + "/v1/chat/completions",
      KAGEHA_MODEL:"shell-wait-fixture"},
    stdio:["ignore","ignore","pipe"],
  });
  let startup = "";
  host.stderr.on("data", chunk => {
    startup += chunk;
    logs += chunk;
    const address = startup.match(/listening on (127\.0\.0\.1:\d+)/)?.[1];
    if (address) origin = "http://" + address;
  });
  await until("backend startup", () => origin);
}

async function stop(child, signal) {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  const exit = once(child,"exit");
  child.kill(signal);
  await exit;
}

async function api(route, body) {
  const response = await fetch(origin + route, {
    method:body ? "POST" : "GET", body:body && JSON.stringify(body),
    headers:{Authorization:"Bearer " + token,"content-type":"application/json"},
    signal:AbortSignal.timeout(15_000),
  });
  const data = await response.json();
  assert(response.ok, JSON.stringify(data));
  return data;
}

async function waiting(message, request) {
  const {session_id:session} = await api("/api/sessions",{});
  const submitted = api("/api/chat/send",{session_id:session,client_request_id:request,message})
    .catch(error => ({error}));
  const wait = await until("durable shell wait", () => {
    const db = new DatabaseSync(join(state,"native-chats.sqlite"),{readOnly:true});
    try {
      return db.prepare("SELECT job_id,turn_id,deadline FROM ui_shell_waits WHERE chat_id=?").get(session);
    } finally {
      db.close();
    }
  });
  return {session, wait, submitted};
}

try {
  provider.listen(0,"127.0.0.1");
  await once(provider,"listening");
  // Keep the sandbox owner alive while the host restarts.
  shell = spawn(shellBinary, ["--socket",shellSocket,"--toolchains",join(fixtureEnv.KAGEHA_HOME,"toolchains")], {
    env:fixtureEnv, stdio:["ignore","ignore","pipe"],
  });
  shell.on("error", error => { failure = error; });
  shell.stderr.on("data", chunk => { logs += chunk; });
  await until("shell service startup", () => statSync(shellSocket,{throwIfNoEntry:false})?.isSocket());
  await start();
  const first = await waiting(resumePrompt,"sleep-and-restart");
  assert.equal(confirmations.size,0);
  await stop(host,"SIGKILL");
  assert.equal(shell.exitCode, null);
  assert.equal(shell.signalCode, null);
  await first.submitted;
  writeFileSync(join(state,"sessions",first.session,"workspace","wait-gate"), "");
  await start();
  const completed = await until("original run to complete", async () => {
    const details = await api("/api/sessions/" + first.session);
    return details.turns.find(turn => turn.turn_id === first.wait.turn_id && turn.status === "success");
  });
  assert.equal(completed.turn_id, first.wait.turn_id);
  assert.equal(starts.get(resumePrompt),1);
  assert.equal(confirmations.get(resumePrompt),1);
  const report = await fetch(origin + "/api/sessions/" + first.session + "/files/workspace/outputs/shell.txt", {
    headers:{Authorization:"Bearer " + token},
  });
  assert.equal(await report.text(),"finished once\n");

  const cancelled = await waiting(stopPrompt,"sleep-and-stop");
  assert.equal((await api("/api/chat/cancel",{session_id:cancelled.session,turn_id:cancelled.wait.turn_id})).cancelled,true);
  await cancelled.submitted;
  await stop(host,"SIGTERM");
  writeFileSync(join(state,"sessions",cancelled.session,"workspace","wait-gate"), "");
  await start();
  const cancelledState = await api("/api/sessions/" + cancelled.session);
  assert.equal(cancelledState.turns.find(turn => turn.turn_id === cancelled.wait.turn_id).status,"cancelled");
  assert.equal(confirmations.get(stopPrompt),undefined);
  assert.equal(starts.get(stopPrompt),1);
  console.log("Verified one shell continuation across restart and a stopped wait that stayed cancelled.");
} finally {
  await stop(host,"SIGTERM");
  await stop(shell,"SIGTERM");
  provider.closeAllConnections();
  await new Promise(resolve => provider.close(resolve));
  rmSync(root,{recursive:true,force:true});
}
