// Run after cargo build -p kageha-loop --bin kageha-loop.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";

const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-named-connections-"));
const binary = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const workspace = path.join(root, "workspace");
const state = path.join(root, "state");
const codex = path.join(root, "fixture-codex");
const legacyHome = path.join(root, "legacy-codex");
const catalog = path.join(root, "models.yaml");
const token = "disposable-named-connection-test-token";
const connections = "/api/provider-setup/connections";
let child;
let origin;
let log;

fs.mkdirSync(workspace);
fs.mkdirSync(legacyHome);
fs.writeFileSync(catalog, `providers:
  commandcode:
    protocol: openai_compat
    base_url: https://api.commandcode.ai/provider/v1
    api_key_env: CMD_API_KEY
  commandcode-messages:
    protocol: anthropic_compat
    base_url: https://api.commandcode.ai/provider
    api_key_env: CMD_API_KEY
models:
  - id: fixture-completions
    provider: commandcode
    model: completions-fixture
  - id: fixture-messages
    provider: commandcode-messages
    model: messages-fixture
`);
fs.writeFileSync(codex, `#!${process.execPath}
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");
const home = process.env.CODEX_HOME;
const account = path.basename(home);
const signedIn = path.join(home, "fixture-sign-in");
const send = value => console.log(JSON.stringify(value));
readline.createInterface({input: process.stdin}).on("line", line => {
  const {id, method, params} = JSON.parse(line);
  if (method === "initialized") return;
  let result = {};
  if (method === "account/read") result = {account: fs.existsSync(signedIn) ? {type: "chatgpt"} : null};
  if (method === "model/list") result = {data: [{model: "fixture-model", displayName: "Fixture model", isDefault: true}]};
  if (method === "thread/start") result = {model: params.model, thread: {id: "thread-1"}};
  if (method === "turn/start") result = {turn: {id: "turn-1"}};
  if (method === "account/login/start") result = {type: "chatgpt", loginId: account, authUrl: "https://auth.openai.com/oauth/authorize?state=" + account};
  send({id, result});
  if (method === "account/login/start") {
    fs.writeFileSync(signedIn, account);
    send({method: "account/login/completed", params: {loginId: account, success: true}});
  }
  if (method === "turn/start") {
    send({method: "item/completed", params: {threadId: "thread-1", turnId: "turn-1", item: {type: "agentMessage", text: "Fixture account " + account}}});
    send({method: "turn/completed", params: {threadId: "thread-1", turn: {id: "turn-1", status: "completed"}}});
  }
});
`, { mode: 0o700 });

async function until(check, label) {
  const end = Date.now() + 20000;
  while (Date.now() < end) {
    const result = await check();
    if (result) return result;
    await delay(75);
  }
  throw Error(`Timed out waiting for ${label}`);
}

async function start() {
  log = "";
  child = spawn(binary, ["serve", workspace, state, "127.0.0.1:0"], {
    env: { PATH: process.env.PATH, HOME: root, KAGEHA_SERVER_TOKEN: token,
      KAGEHA_CODEX_BIN: codex, CODEX_HOME: legacyHome, ...credentialFixture(root),
      KAGEHA_MODELS_FILE: catalog },
    stdio: ["ignore", "pipe", "pipe"],
  });
  for (const pipe of [child.stdout, child.stderr]) pipe.on("data", data => { log += data; });
  origin = await until(() => {
    if (child.exitCode !== null) throw Error(log);
    const address = log.match(/listening on ([^\s]+)/)?.[1];
    return address && `http://${address}`;
  }, "server startup");
}

async function stop() {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  child.kill("SIGTERM");
  await exited;
}

async function api(route, method = "GET", body, status = 200) {
  const response = await fetch(origin + route, {
    method, headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(30000),
  });
  const result = await response.json();
  assert.equal(response.status, status, JSON.stringify(result));
  return result;
}

async function send(chat, request, account, model) {
  await api("/api/chat/send", "POST", { session_id: chat, client_request_id: request,
    message: "Reply with the fixture account", model });
  await until(async () => (await api(`/api/sessions/${chat}`)).messages.some(message =>
    message.role === "assistant" && message.text === `Fixture account ${account}`), `chat on ${account}`);
}

try {
  await start();
  const { id: firstKey } = await api(connections, "POST", { provider: "commandcode", api_key: "first-disposable-fixture-key" });
  const { id: secondKey } = await api(connections, "POST", { provider: "commandcode", label: "Work", api_key: "second-disposable-fixture-key" });
  const setup = await api("/api/provider-setup");
  assert.equal(setup.named_connections.find(row => row.id === firstKey).label, "Command Code 1");
  assert.equal(setup.named_connections.find(row => row.id === secondKey).label, "Work");
  assert(!JSON.stringify(setup).includes("disposable-fixture-key"));
  const firstRoute = setup.models.find(row => row.connection_id === firstKey && row.ready);
  const secondRoute = setup.models.find(row => row.connection_id === secondKey && row.model === firstRoute?.model);
  assert(firstRoute && secondRoute?.ready && firstRoute.id !== secondRoute.id);
  assert(setup.models.some(row => row.connection_id === firstKey && row.id.endsWith("/fixture-messages") && row.ready));
  await api(`${connections}/${firstKey}`, "PATCH", { label: "Personal", api_key: "rotated-disposable-fixture-key" });
  assert.equal((await api("/api/models")).all.find(row => row.id === firstRoute.id)?.connection_label, "Personal");

  const { id: work } = await api(connections, "POST", { provider: "openai-codex-app", label: "Work" });
  const { id: personal } = await api(connections, "POST", { provider: "openai-codex-app", label: "Personal" });
  const model = id => `connection/${id}/openai-codex-app/fixture-model`;
  for (const profile of [work, personal]) {
    const login = `${connections}/${profile}/codex/login`;
    assert.equal(new URL((await api(login, "POST", {})).authorization_url).searchParams.get("state"), profile);
    await until(async () => (await api(login)).login_state === "completed", "profile sign-in");
  }
  const { session_id: chat } = await api("/api/sessions", "POST", {});
  assert.equal((await api(`/api/sessions/${chat}`)).model_override_set, false);
  await send(chat, "first", work, model(work));
  assert.equal((await api(`/api/sessions/${chat}`)).model_override, model(work));
  await stop();
  await start();
  assert.equal((await api(`/api/sessions/${chat}`)).model_override, model(work));
  await send(chat, "after-restart", work);
  const saved = await api(`/api/sessions/${chat}`);
  assert.equal(saved.messages.filter(message => message.text === `Fixture account ${work}`).length, 2);

  await api(`${connections}/${work}`, "DELETE");
  const rejected = await api("/api/chat/send", "POST", { session_id: chat, client_request_id: "removed",
    message: "Do not reroute me" }, 404);
  assert.match(rejected.error, /connection was removed/);
  await api(`/api/sessions/${chat}/model`, "POST", { model: model(personal) });
  await send(chat, "personally", personal);
  await api(`/api/sessions/${chat}/model`, "POST", { model: null });
  const cleared = await api(`/api/sessions/${chat}`);
  assert.equal(cleared.model_override, null);
  assert.equal(cleared.model_override_set, true);
  const stale = await api("/api/chat/send", "POST", { session_id: chat, client_request_id: "stale-selection",
    message: "This is an old tab", model: model(personal) }, 409);
  assert.match(stale.error, /provider connection has changed/);
  console.log("Named Command Code keys and isolated Codex chat routing passed");
} catch (error) {
  console.error(log);
  throw error;
} finally {
  await stop();
  fs.rmSync(root, { recursive: true, force: true });
}
