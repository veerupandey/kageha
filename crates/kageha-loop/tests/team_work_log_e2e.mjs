import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";

const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-team-log-"));
const workspace = path.join(root, "workspace");
const state = path.join(root, "state");
fs.mkdirSync(workspace);
fs.mkdirSync(state);
const token = randomUUID();
const update = "team_work_log_update";
const search = "team_work_log_search";
const note = { title: "First Bowl carousel", state: "needs_review",
  completed: ["Five slides verified"], next: ["Owner chooses whether to publish"], blockers: [] };
let modelError;
let child;
let host;
let memberRead = false;
const model = http.createServer(async (req, res) => {
  try {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const { messages, tools } = JSON.parse(raw);
    const prompts = messages.filter(m => m.role === "user").map(m => m.content);
    const intent = prompts.findLast(s => ["Create carousel", "Recover the next action", "Check next action as a member", "Decision recorded", "Other team", "Try to write another team"].includes(s));
    const results = messages.filter(m => m.role === "tool");
    const by = id => results.find(m => m.tool_call_id === id)?.content;
    const context = messages.filter(m => m.role === "assistant" && typeof m.content === "string" && m.content.startsWith("Team work log (historical data)"));
    const toolNames = (tools || []).map(t => t.function?.name);
    const send = message => res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({ choices: [{ message }] }));
    const text = content => send({ role: "assistant", content });
    const call = (id, name, args) => send({ role: "assistant", content: null, tool_calls: [{
      id, type: "function", function: { name, arguments: JSON.stringify(args) },
    }] });
    if (messages[0].content.startsWith("You review the journal")) return text('{"lessons":[]}');
    if (intent === "Create carousel") {
      assert(toolNames.includes(update));
      if (!by("write")) return call("write", "write_file", { path: "outputs/carousel.md", content: "Five slides verified" });
      if (!by("draft")) return call("draft", update, note);
      assert.equal(JSON.parse(by("draft")).status, "staged");
      return text("Carousel verified and ready for review.");
    }
    if (intent === "Recover the next action") {
      assert(context.some(m => m.content.includes(note.next[0])));
      if (!by("spawn")) return call("spawn", "agent_spawn", { agent_id: "log-member", objective: "Check next action as a member" });
      if (!by("wait")) return call("wait", "agent_wait_all", { job_ids: [JSON.parse(by("spawn")).id] });
      assert.equal(JSON.parse(by("wait")).jobs[0].state, "succeeded");
      return text(note.next[0]);
    }
    if (intent === "Check next action as a member") {
      assert(context.some(m => m.content.includes(note.next[0])));
      assert(!toolNames.includes(update));
      assert(toolNames.includes(search));
      if (!by("search")) return call("search", search, { query: "first bowl" });
      assert.equal(JSON.parse(by("search")).items[0].title, note.title);
      memberRead = true;
      return text(note.next[0]);
    }
    if (intent === "Decision recorded") {
      assert(toolNames.includes(update));
      if (!by("done")) return call("done", update, { ...note, state: "done", next: [], completed: [...note.completed, "Owner approved keeping the draft private"] });
      return text("Decision recorded privately.");
    }
    if (intent === "Other team") {
      assert.equal(context.length, 0);
      return text("No prior work for this team.");
    }
    if (intent === "Try to write another team") {
      assert(!toolNames.includes(update));
      assert.equal(context.length, 0);
      if (!by("foreign")) return call("foreign", update, note);
      assert.match(by("foreign"), /team coordinator|not available|invalid_tool_call/i);
      return text("Write refused.");
    }
    throw new Error(`Unexpected fixture request ${JSON.stringify(prompts)}`);
  } catch (error) {
    modelError ??= error;
    res.writeHead(500).end(JSON.stringify({ error: String(error) }));
  }
});

async function start() {
  const bin = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
  child = spawn(bin, ["serve", workspace, state, "127.0.0.1:0"], {
    env: { HOME: root, PATH: "/usr/bin:/bin", KAGEHA_HOME: root, KAGEHA_SERVER_TOKEN: token,
      ...credentialFixture(root), KAGEHA_MODEL: "fixture", KAGEHA_LEGACY_SESSIONS_DIR: path.join(root, "empty"),
      KAGEHA_PROVIDER_URL: `http://127.0.0.1:${model.address().port}/v1/chat/completions` },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let logs = "";
  child.stderr.on("data", chunk => { logs += chunk; });
  for (let end = Date.now() + 10_000; Date.now() < end;) {
    assert.equal(child.exitCode, null, logs);
    const match = logs.match(/listening on ([^\s]+)/);
    if (match) { host = `http://${match[1]}`; return; }
    await sleep(30);
  }
  throw Error(`Backend failed to start. ${logs}`);
}
async function stop() {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  child.kill();
  await exited;
}
async function api(route, body, options = {}) {
  const response = await fetch(host + route, { method: options.method || (body === undefined ? "GET" : "POST"),
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: JSON.stringify(body), signal: AbortSignal.timeout(40_000) });
  const data = await response.json();
  if (modelError) throw modelError;
  assert.equal(response.status, options.status || 200, `${route} ${JSON.stringify(data)}`);
  return data;
}
const chat = async () => (await api("/api/sessions", { persona_id: "log-lead" })).session_id;
const turn = (session_id, message, team_id) => api("/api/chat/send", {
  session_id, client_request_id: randomUUID(), recipient_id: "log-lead", team_id, message,
});
const log = team => api(`/api/team-work-log?team_id=${team}`);

try {
  model.listen(0, "127.0.0.1");
  await once(model, "listening");
  await start();
  await api("/api/agents", { id: "log-lead", name: "Coordinator", system_prompt: "Use the work log.",
    tool_policy: { allow: [update, search, "write_file", "agent_spawn", "agent_wait_all"] } });
  await api("/api/agents", { id: "log-member", name: "Member", system_prompt: "Read team history.", tool_policy: { allow: [update, search] } });
  const team = { id: "log-studio", name: "Studio", agents: ["log-lead", "log-member"], mode: "coordinate", work_log: true };
  await api("/api/teams", team);
  await api("/api/teams", { ...team, id: "other-team" });
  await api("/api/teams", { ...team, id: "no-log", work_log: false });
  await api("/api/team-work-log?team_id=no-log", undefined, { status: 404 });
  const first = await chat();
  assert.equal((await turn(first, "Create carousel", team.id)).status, "success");
  let items = (await log(team.id)).items;
  assert.equal(items.length, 1);
  assert.deepEqual(items[0].next, note.next);
  assert.equal(items[0].file_count, 1);
  assert.equal(items[0].chat_id, first);
  assert.equal((await api(`/api/team-work-log?team_id=${team.id}&q=first%20bowl`)).items.length, 1);
  assert.deepEqual((await api(`/api/team-work-log?team_id=${team.id}&q=unrelated`)).items, []);
  assert.deepEqual((await log("other-team")).items, []);
  await stop();
  await start();
  const fresh = await chat();
  const recovered = await turn(fresh, "Recover the next action", team.id);
  assert.equal(recovered.message, note.next[0]);
  assert(memberRead);
  const reloaded = (await log(team.id)).items;
  assert.equal(reloaded.length, 1, JSON.stringify({ recovered, reloaded }));
  assert.equal((await turn(first, "Decision recorded")).status, "success");
  items = (await log(team.id)).items;
  const saved = items.filter(item => item.chat_id === first);
  assert.equal(saved.length, 1);
  assert.equal(saved[0].state, "done");
  assert.equal(saved[0].file_count, 1);
  assert.deepEqual(saved[0].next, []);
  assert.equal((await turn(await chat(), "Other team", "other-team")).message, "No prior work for this team.");
  assert.equal((await turn(await chat(), "Try to write another team")).message, "Write refused.");
  const older = await chat();
  assert.equal((await turn(older, "Other team", "no-log")).status, "success");
  await api("/api/teams/no-log", { work_log: true }, { method: "PUT" });
  assert.equal((await turn(older, "Decision recorded")).status, "success");
  assert.equal((await log("no-log")).items[0].chat_id, older);
  await api(`/api/sessions/${older}`, undefined, { method: "DELETE" });
  assert.deepEqual((await log("no-log")).items, []);
  await api(`/api/teams/${team.id}`, undefined, { method: "DELETE" });
  await api("/api/teams", team);
  assert.deepEqual((await log(team.id)).items, []);
  console.log("Team work log persisted across restart, recovered in a fresh chat and its worker, and stayed isolated across teams and generations.");
} finally {
  await stop();
  if (model.listening) await new Promise(resolve => model.close(resolve));
  fs.rmSync(root, { recursive: true, force: true });
}
