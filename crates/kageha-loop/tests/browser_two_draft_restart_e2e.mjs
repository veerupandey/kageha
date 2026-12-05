// Local Comet + HTTP runtime bridge + standalone browser restart qualification.
// Requires KAGEHA_LOOP_BIN, KAGEHA_RUNTIME_BIN, and KAGEHA_BROWSER_BIN.
// Set KAGEHA_TEST_MANAGED_BROWSER to qualify another Chromium executable.
// --observe-baseline records a failed restoration as evidence and still exits zero.
// --reject-form-reload verifies that a form handoff cannot outlive its document.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import fs from "node:fs/promises";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const repo = fileURLToPath(new URL("../../../", import.meta.url));
const managedBrowser = process.env.KAGEHA_TEST_MANAGED_BROWSER ??
  "/Applications/Comet.app/Contents/MacOS/Comet";
const bin = Object.fromEntries(["LOOP", "RUNTIME", "BROWSER"].map(name => {
  const value = process.env[`KAGEHA_${name}_BIN`];
  assert(path.isAbsolute(value ?? ""), `Set KAGEHA_${name}_BIN to an absolute executable`);
  return [name, value];
}));
const root = await fs.mkdtemp(path.join(process.env.KAGEHA_TEST_TMP_ROOT || "/tmp", "kgdraft-"));
const token = randomUUID();
const children = new Set();
const servers = [];
const proxySockets = new Set();
const stateRoot = path.join(root, "state");
const daemonRoot = path.join(root, "daemon");
const runtimeRoot = path.join(root, "runtime");
const workspace = path.join(root, "workspace");
const profile = path.join(root, "managed");
const runtimeToken = path.join(root, "runtime-token");
const descriptor = path.join(daemonRoot, "daemon.json");
const drafts = {
  city: { name: "City fixture draft", role: "Architect", file: "city-resume.txt" },
  clover: { name: "Clover fixture draft", role: "Engineer", file: "clover-resume.txt" },
};
const draftLoads = [];
const pageEvents = [];
const browserRequests = [];
const report = { browserExecutable: managedBrowser, metricWindows: {}, manualTypeRefreshes: 0 };
let hostUrl, siteUrl, cdpUrl;

async function until(label, check, timeout = 15_000) {
  const deadline = Date.now() + timeout;
  let last;
  do {
    try {
      const result = await check();
      if (result) return result;
    } catch (error) {
      last = error;
    }
    await delay(80);
  } while (Date.now() < deadline);
  throw new Error(`Timed out waiting for ${label}`, { cause: last });
}

function start(name, binary, args, env) {
  const child = spawn(binary, args, { env, stdio: ["ignore", "pipe", "pipe"] });
  const result = { name, child, log: "" };
  children.add(result);
  const save = chunk => { result.log = (result.log + chunk).slice(-12_000); };
  child.stdout.on("data", save);
  child.stderr.on("data", save);
  child.on("error", save);
  return result;
}

async function stop(process, signal = "SIGKILL") {
  if (process.child.exitCode === null && process.child.signalCode === null && process.child.pid) {
    const exited = once(process.child, "exit");
    process.child.kill(signal);
    await exited;
  }
  children.delete(process);
}

async function listen(handler) {
  const server = http.createServer((req, res) => {
    Promise.resolve(handler(req, res)).catch(error => {
      console.error(error);
      if (!res.headersSent) res.writeHead(500);
      res.end(String(error));
    });
  });
  servers.push(server);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return `http://127.0.0.1:${server.address().port}`;
}

async function readBody(stream) {
  const chunks = [];
  for await (const chunk of stream) chunks.push(chunk);
  return Buffer.concat(chunks);
}

function browserTool(name, arguments_ = {}) {
  return { name, arguments: JSON.stringify(arguments_) };
}

function toolFailure(raw) {
  try {
    const result = JSON.parse(raw?.replace(/^Tool failed: /, ""));
    return {
      code: result.error_code,
      phase: result.execution_phase,
      dispatched: result.input_dispatched,
      summary: typeof result.summary === "string" ? result.summary.slice(0, 240) : undefined,
    };
  } catch {
    return {};
  }
}

function replyFor(payload) {
  const userIndex = payload.messages.findLastIndex(message => message.role === "user");
  const intent = payload.messages[userIndex]?.content;
  const match = /^Fixture (prepare|probe|finish) (city|clover)(?: (inputs\/[^ ]+))?$/.exec(intent);
  assert(match, `Unexpected mock prompt ${intent}`);
  const [, phase, id, uploadPath] = match;
  const draft = drafts[id];
  const results = payload.messages.slice(userIndex + 1).filter(message => message.role === "tool");
  const result = results.length ? JSON.parse(results.at(-1).content.replace(/^Tool failed: /, "")) : {};
  const step = results.length;
  if (phase === "prepare" && step === 3 && result.error_code) {
    const failure = toolFailure(results.at(-1)?.content);
    return { role: "assistant", content: `Fixture ${phase} ${id} blocked at fill: ${JSON.stringify(failure)}.` };
  }
  const expectedControl = phase === "prepare" ? { 2: "draft-name", 4: "role" }[step] : undefined;
  const needsSnapshot = expectedControl || phase === "finish" && step === 1;
  const controls = Array.isArray(result.controls) ? result.controls : null;
  const control = expectedControl && controls?.find(item => item.id === expectedControl);
  if (needsSnapshot && (!controls || (expectedControl && !control))) {
    const failure = toolFailure(results.at(-1)?.content);
    if (controls && !control) {
      failure.summary = `Expected #${expectedControl} in the snapshot with ${controls.length} controls. `
        + `Fixture page requested: ${draftLoads.some(load => load.id === id)}.`;
    }
    return { role: "assistant", content: `Fixture ${phase} ${id} blocked at snapshot: ${JSON.stringify(failure)}.` };
  }
  let call;
  if (phase === "prepare") {
    if (step === 0) call = browserTool("browser_open", { url: `${siteUrl}/draft/${id}`, profile: "comet" });
    if (step === 1) call = browserTool("browser_snapshot");
    if (step === 2) call = browserTool("browser_fill", {
      target: control.ref,
      observation_id: result.observation_id, text: draft.name,
    });
    if (step === 3) call = browserTool("browser_snapshot");
    if (step === 4) call = browserTool("browser_select", {
      target: control.ref,
      observation_id: result.observation_id, option: draft.role,
    });
    if (step === 5) assert.equal(result.manual_handoff?.kind, "form", results.at(-1).content);
  } else if (phase === "probe") {
    const selectors = ["#draft-name", "#draft-id", "#role-selected"];
    if (step < selectors.length) call = browserTool("browser_inspect", { selector: selectors[step] });
  } else {
    if (step === 0) call = browserTool("browser_snapshot");
    if (step === 1) {
      assert.equal(result.url, `${siteUrl}/draft/${id}`, "Upload must target the original application");
      call = browserTool("browser_upload", { target: "#resume", path: uploadPath });
    }
    if (step === 2) {
      if (result.status !== "completed" || result.error_code || result.upload_receipt_ids?.length !== 1) {
        const failure = toolFailure(results.at(-1)?.content);
        return { role: "assistant", content: `Fixture ${phase} ${id} stopped at upload: ${JSON.stringify(failure)}.` };
      }
      call = browserTool("browser_inspect", { selector: "#file-status" });
    }
    if (step === 3) assert(result.matches.items.some(item => item.text === `bytes-${id}`));
  }
  return call ? {
    role: "assistant", content: null,
    tool_calls: [{ id: `${phase}-${id}-${step}`, type: "function", function: call }],
  } : { role: "assistant", content: `Fixture ${phase} ${id} complete.` };
}

function draftPage(id, nonce) {
  return `<!doctype html><title>Application draft: ${id}</title>
  <label>Draft name <input id="draft-name"></label>
  <span id="draft-id">${nonce}</span>
  <label style="position:fixed;left:5px;top:65px">
    <input id="role" aria-label="Role" role="combobox" aria-autocomplete="list" aria-expanded="false">
  </label>
  <div id="options" role="listbox" hidden></div><span id="role-selected">Empty</span>
  <label>Résumé <input type="file" id="resume"></label><span id="file-status"></span>
  <script>
    const role = document.querySelector('#role');
    const selected = document.querySelector('#role-selected');
    const options = document.querySelector('#options');
    const roleLabel = ${JSON.stringify(drafts[id]?.role ?? "Decoy")};
    const event = (kind, value) => fetch(location.pathname + '/event', {
      method: 'POST', headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({kind, value, nonce: ${JSON.stringify(nonce)}}),
    });
    role.oninput = () => {
      role.setAttribute('aria-expanded', 'true');
      options.hidden = false;
      options.replaceChildren();
      if (role.value !== roleLabel) return;
      const item = document.createElement('div');
      item.textContent = roleLabel;
      item.id = 'offered-role';
      item.setAttribute('role', 'option');
      options.append(item);
    };
    role.onkeydown = key => {
      if (key.key === 'ArrowDown' && options.firstElementChild) {
        key.preventDefault();
        role.setAttribute('aria-activedescendant', 'offered-role');
      } else if (key.key === 'Enter' && role.getAttribute('aria-activedescendant') === 'offered-role') {
        key.preventDefault();
        selected.textContent = roleLabel;
        options.hidden = true;
        role.setAttribute('aria-expanded', 'false');
        event('role', roleLabel);
      }
    };
    document.querySelector('#resume').onchange = async e => {
      const file = e.target.files[0];
      // Consume the file immediately, as widgets do when they replace the input state.
      e.target.value = '';
      const bytes = await file.text();
      document.querySelector('#file-status').textContent = bytes;
      await event('upload', { name: file.name, bytes });
    };
  </script>`;
}

const hostEnv = {
  PATH: "/usr/bin:/bin",
  KAGEHA_SERVER_TOKEN: token,
  KAGEHA_MODEL: "fixture",
  KAGEHA_BROWSER_STATE_DIR: daemonRoot,
  KAGEHA_RUNTIME_SERVICE_TOKEN_FILE: runtimeToken,
  KAGEHA_RESOURCE_DIR: process.env.KAGEHA_TEST_RESOURCE_DIR ?? path.join(repo, "resources"),
};

async function startHost() {
  const process = start("host", bin.LOOP, ["serve", workspace, stateRoot, "127.0.0.1:0"], hostEnv);
  hostUrl = await until("host startup", () => {
    const address = process.log.match(/^Rust chat service listening on (127\.0\.0\.1:\d+)/m)?.[1];
    return address && `http://${address}`;
  });
  return process;
}

async function startRuntime() {
  const process = start("runtime", bin.RUNTIME, [
    "bridge", "--state", runtimeRoot, "--token-file", runtimeToken, "--bind", "127.0.0.1:0",
  ], { PATH: "/usr/bin:/bin" });
  hostEnv.KAGEHA_RUNTIME_SERVICE_URL = await until("runtime startup", () => {
    const address = process.log.match(/runtime bridge listening on (127\.0\.0\.1:\d+)/)?.[1];
    return address && `http://${address}`;
  });
  return process;
}

async function startDaemon() {
  const process = start("browser daemon", bin.BROWSER, [
    "--state-dir", daemonRoot, "--instance-id", "draft-test", "--application-id", "fixture",
    "--standalone", "on", "--chromium", managedBrowser,
  ], { PATH: "/usr/bin:/bin" });
  const state = await until("browser daemon startup", async () => {
    const value = JSON.parse(await fs.readFile(descriptor, "utf8"));
    return value.pid === process.child.pid && value;
  });
  // Count the methods that actually reach the daemon, including preflight reads.
  const socket = path.join(root, `count-${process.child.pid}.sock`);
  const proxy = net.createServer(client => {
    const upstream = net.createConnection(state.socket);
    for (const socket of [client, upstream]) {
      proxySockets.add(socket);
      socket.once("close", () => proxySockets.delete(socket));
    }
    client.on("error", () => upstream.destroy());
    upstream.on("error", () => client.destroy());
    client.on("close", () => upstream.destroy());
    upstream.on("close", () => client.destroy());
    client.setEncoding("utf8");
    let pending = "";
    client.on("data", chunk => {
      const lines = (pending + chunk).split("\n");
      pending = lines.pop();
      for (const line of lines) browserRequests.push(JSON.parse(line).method);
    });
    client.pipe(upstream).pipe(client);
  });
  servers.push(proxy);
  proxy.listen(socket);
  await once(proxy, "listening");
  await fs.chmod(socket, 0o600);
  await fs.writeFile(descriptor, JSON.stringify({ ...state, socket }));
  return { process, epoch: state.service_epoch };
}

async function api(route, body) {
  const response = await fetch(hostUrl + route, {
    method: body ? "POST" : "GET",
    headers: {
      Authorization: `Bearer ${token}`,
      ...(body && { "Content-Type": "application/json" }),
    },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(55_000),
  }).catch(error => {
    throw new Error(`Fixture ${body ? "POST" : "GET"} ${route} failed`, { cause: error });
  });
  return { status: response.status, value: await response.json() };
}

async function ok(route, body) {
  const result = await api(route, body);
  assert.equal(result.status, 200, JSON.stringify(result));
  return result.value;
}

async function main() {
  await Promise.all([workspace, daemonRoot].map(dir => fs.mkdir(dir, { mode: 0o700 })));
  await fs.writeFile(runtimeToken, token, { mode: 0o600 });

  siteUrl = await listen(async (req, res) => {
    const url = new URL(req.url, "http://fixture");
    const route = /^\/draft\/(city|clover|decoy)(\/event)?$/.exec(url.pathname);
    if (route) {
      const [, id, event] = route;
      if (!event && req.method === "GET") {
        const nonce = randomUUID();
        draftLoads.push({ id, nonce });
        res.writeHead(200, { "Content-Type": "text/html", "Cache-Control": "no-store" });
        res.end(draftPage(id, nonce));
      } else if (event && req.method === "POST") {
        pageEvents.push({ id, ...JSON.parse(await readBody(req)) });
        res.writeHead(204).end();
      } else res.writeHead(405).end();
    } else if (url.pathname === "/v1/chat/completions") {
      const message = replyFor(JSON.parse(await readBody(req)));
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ choices: [{ message }] }));
    } else res.writeHead(404).end();
  });

  const managed = start("managed browser", managedBrowser, [
    "--headless=new", "--no-first-run", "--no-default-browser-check",
    "--disable-background-networking", "--disable-component-update", "--disable-sync",
    "--disable-extensions", "--disable-crash-reporter", "--no-proxy-server",
    "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
    "--remote-debugging-port=0", `--user-data-dir=${profile}`, "about:blank",
  ]);
  cdpUrl = await until("disposable browser debugging endpoint", async () => {
    const [port] = (await fs.readFile(path.join(profile, "DevToolsActivePort"), "utf8")).split("\n");
    assert(/^\d+$/.test(port));
    return `http://127.0.0.1:${port}`;
  });
  const browser = await (await fetch(`${cdpUrl}/json/version`)).json();
  report.browserVersion = browser.Browser;
  report.managedBrowserPid = managed.child.pid;

  hostEnv.KAGEHA_PROVIDER_URL = `${siteUrl}/v1/chat/completions`;
  hostEnv.KAGEHA_COMET_CDP_ENDPOINT = cdpUrl;
  let runtime = await startRuntime();
  let daemon = await startDaemon();
  let host = await startHost();
  const chat = (await ok("/api/sessions", {})).session_id;
  await ok("/api/permissions", { session_id: chat, profile: "full", confirm_full: true });

  const scoped = `/api/sessions/${chat}`;
  const readState = () => ok(scoped + "/browser/state");
  const panel = async (operation, body) => ok(scoped + "/browser/" + operation, {
    bindingId: (await readState()).bindingId, ...body,
  });
  const turn = (phase, id, suffix = "", args = "") => ok("/api/chat/send", {
    session_id: chat, client_request_id: `${phase}-${id}${suffix}`,
    message: `Fixture ${phase} ${id}${args ? " " + args : ""}`,
  });
  const readTargets = async () => (await fetch(cdpUrl + "/json/list")).json();
  const fixtureTargetIds = async () => (await readTargets())
    .filter(tab => tab.url.startsWith(`${siteUrl}/draft/`)).map(tab => tab.id).sort();
  const inspect = async (id, includeFocus = false) => {
    const target = (await readTargets()).find(tab => tab.id === id);
    assert(target, `Original Chromium target was closed: ${id}`);
    const ws = new WebSocket(target.webSocketDebuggerUrl);
    try {
      await once(ws, "open", { signal: AbortSignal.timeout(5000) });
      const message = once(ws, "message", { signal: AbortSignal.timeout(5000) });
      ws.send(JSON.stringify({
        id: 1, method: "Runtime.evaluate",
        params: { expression: `({
          url: location.href, nonce: document.querySelector('#draft-id').textContent,
          name: document.querySelector('#draft-name').value,
          role: document.querySelector('#role-selected').textContent,
          ...(${includeFocus} ? { focus: document.activeElement.id, query: document.querySelector('#role').value } : {}),
        })`, returnByValue: true },
      }));
      const [response] = await message;
      return JSON.parse(response.data).result.result.value;
    } finally {
      ws.close();
    }
  };
  const currentTab = state => state.tabs.find(tab => tab.active)?.tabHandle;
  async function probeWindow(name) {
    const first = browserRequests.length;
    const started = performance.now();
    const result = await turn("probe", "clover", `-${name}`);
    const requests = browserRequests.slice(first);
    const elapsedMs = Math.round(performance.now() - started);
    const events = await ok(scoped + `/events?turn_id=${result.turn_id}`);
    const reads = events.events.filter(event => event.tool_card?.name === "browser_inspect");
    const failures = reads.filter(event => ["failed", "blocked"].includes(event.tool_card.status));
    report.metricWindows[name] = {
      elapsedMs,
      browserRequests: requests.length,
      methods: Object.fromEntries([...new Set(requests)].sort()
        .map(method => [method, requests.filter(item => item === method).length])),
      inspectDone: reads.filter(event => event.tool_card.status === "done").length,
      inspectFailed: failures.length,
      inspectFailureDetails: failures.map(({tool_card}) => ({
        status: tool_card.status, ...toolFailure(tool_card.result_preview),
      })),
    };
    return result;
  }

  const originals = {};
  for (const [id, draft] of Object.entries(drafts)) {
    const result = await turn("prepare", id);
    assert(result.message.startsWith(`Fixture prepare ${id} complete.`), result.message);
    const state = await readState();
    assert.equal(state.selectedProfile, "comet");
    assert.equal(state.manualHandoff?.tabHandle, currentTab(state));
    assert.equal(state.manualHandoff?.kind, "form");
    const document = await inspect(currentTab(state));
    assert.equal(document.name, draft.name);
    assert.equal(document.role, "Empty");
    originals[id] = { handoff: state.manualHandoff.id, tab: currentTab(state), document };
  }
  assert.notEqual(originals.city.tab, originals.clover.tab);
  assert.notEqual(originals.city.handoff, originals.clover.handoff);
  const decoy = await (await fetch(`${cdpUrl}/json/new?${siteUrl}/draft/decoy`, { method: "PUT" })).json();
  assert(decoy.id);
  await until("fixture decoy loaded", async () => (await fixtureTargetIds()).includes(decoy.id));
  const beforeTargetIds = [originals.city.tab, originals.clover.tab, decoy.id].sort();
  assert.deepEqual(await fixtureTargetIds(), beforeTargetIds);
  await probeWindow("beforeRestart");
  assert.equal(report.metricWindows.beforeRestart.inspectDone, 3);
  const beforeProcesses = [host.child.pid, runtime.child.pid, daemon.process.child.pid];
  const beforeEpoch = daemon.epoch;

  await stop(host);
  await stop(runtime);
  await stop(daemon.process);
  runtime = await startRuntime();
  daemon = await startDaemon();
  host = await startHost();
  report.restartedProcesses = {
    before: beforeProcesses,
    after: [host.child.pid, runtime.child.pid, daemon.process.child.pid],
    browserEpochChanged: beforeEpoch !== daemon.epoch,
  };
  assert(report.restartedProcesses.browserEpochChanged);
  assert.equal(managed.child.exitCode, null);
  for (const original of Object.values(originals)) {
    assert.deepEqual(await inspect(original.tab), original.document, "The browser retained the exact unsaved document");
  }

  const restarted = await readState();
  report.restart = {
    selectedProfile: restarted.selectedProfile,
    selectedExactTab: currentTab(restarted) === originals.clover.tab,
    recoveredHandoff: restarted.manualHandoff?.id === originals.clover.handoff,
    handoffState: restarted.manualHandoff?.state ?? null,
    bothOriginalDocumentsRetained: true,
  };
  await probeWindow("afterRestart");
  const afterTargetIds = await fixtureTargetIds();
  report.restart.fixtureTargetCountBefore = beforeTargetIds.length;
  report.restart.fixtureTargetCountAfter = afterTargetIds.length;
  assert.deepEqual(afterTargetIds, beforeTargetIds, "Restart preserves the exact fixture tabs");
  if (process.argv.includes("--observe-baseline") && !report.restart.selectedExactTab) {
    return;
  }
  assert.equal(report.restart.selectedProfile, "comet");
  assert(report.restart.selectedExactTab, "The last selected original Comet tab must reconnect");
  assert(report.restart.recoveredHandoff, "The original handoff ID must remain attached");
  assert.equal(report.metricWindows.afterRestart.inspectDone, 3);
  if (!process.argv.includes("--observe-baseline")) {
    for (const metrics of Object.values(report.metricWindows)) {
      assert(metrics.methods.browser_selection <= 6, "Three inspections need at most six selection lookups");
      assert(metrics.methods.handshake < metrics.methods.browser_selection, "Inspection dispatch should reuse authenticated preflight connections");
    }
  }
  await ok("/api/permissions", { session_id: chat, profile: "ask" });

  for (const id of ["clover", "city"]) {
    const expected = originals[id];
    if (currentTab(await readState()) !== expected.tab) {
      await panel("action", { action: "tab_select", tabHandle: expected.tab });
    }
    const state = await readState();
    assert.equal(currentTab(state), expected.tab);
    assert.equal(state.manualHandoff?.id, expected.handoff);
    assert.equal(state.manualHandoff.tabHandle, expected.tab);
    let taken;
    for (let attempt = 0; attempt < 3 && !taken; attempt++) {
      // The live panel reports each new binding as it paints. An old paint can
      // expire or be superseded between reading state and taking control.
      const preview = await readState();
      assert.equal(currentTab(preview), expected.tab);
      assert.equal(preview.manualHandoff?.id, expected.handoff);
      await ok(scoped + "/browser/paint", { bindingId: preview.bindingId, displayed: true });
      const take = await api(scoped + "/browser/lease", {
        bindingId: preview.bindingId, action: "take", handoffId: expected.handoff,
      });
      if (take.status === 409 && take.value.error === "Wait for the live preview of this tab") continue;
      assert.equal(take.status, 200, JSON.stringify(take));
      taken = take.value;
    }
    assert(taken, `${id} never rendered a current preview for handoff`);
    const controlGeneration = taken.controlGeneration;
    if (id === "clover") {
      await panel("action", { action: "tab_select", tabHandle: originals.city.tab, controlGeneration });
      const switched = await readState();
      assert.equal(currentTab(switched), originals.city.tab);
      const rejected = await api(scoped + "/browser/lease", {
        bindingId: switched.bindingId, action: "return", controlGeneration,
      });
      assert.equal(rejected.status, 409, "A taken handoff cannot be returned from another tab without its ID");
      await panel("action", { action: "tab_select", tabHandle: expected.tab, controlGeneration });
      assert.equal((await readState()).controlGeneration, controlGeneration);
      report.wrongTabHandbackRejected = true;
      if (process.argv.includes("--reject-form-reload")) {
        await panel("action", { action: "reload", controlGeneration });
        const replacement = await until("reloaded form", async () => {
          const current = await inspect(expected.tab);
          return current?.url === expected.document.url && current.nonce !== expected.document.nonce && await readState();
        });
        assert.equal(currentTab(replacement), expected.tab);
        const rejected = await api(scoped + "/browser/lease", {
          bindingId: replacement.bindingId, action: "return", handoffId: expected.handoff, controlGeneration,
        });
        assert.equal(rejected.status, 409, JSON.stringify(rejected));
        const active = await readState();
        assert.equal(active.manualHandoff?.id, expected.handoff);
        assert.equal(active.manualHandoff.state, "document-changed");
        assert.equal(active.controlGeneration, controlGeneration);
        await ok(scoped + "/browser/lease", { action: "defer-handoff", handoffId: expected.handoff });
        await panel("lease", { action: "return", controlGeneration });
        assert.equal((await readState()).lockedBy, null);
        assert.equal(pageEvents.filter(event => event.kind === "upload").length, 0);
        report.formReloadHandoffRejected = true;
        report.passed = true;
        return;
      }
    }
    await panel("action", { action: "click", x: 30, y: 75, button: "left", controlGeneration });
    const type = { action: "type", text: drafts[id].role, controlGeneration };
    const preview = await readState();
    const typed = await api(scoped + "/browser/action", { bindingId: preview.bindingId, ...type });
    const failure = toolFailure(typed.value?.error);
    if (typed.status === 409 && failure.code === "browser_binding_changed"
        && failure.phase === "not_dispatched" && failure.dispatched !== true) {
      // Model a fresh human attempt after a rejected input and a repainted preview.
      const refreshed = await readState();
      assert.equal(currentTab(refreshed), expected.tab);
      assert.equal(refreshed.targetIdentity, preview.targetIdentity);
      assert.equal(refreshed.url, expected.document.url);
      assert.equal(refreshed.lockedBy, "user");
      assert.equal(refreshed.controlGeneration, controlGeneration);
      assert.equal(refreshed.manualHandoff?.id, expected.handoff);
      assert.equal(refreshed.manualHandoff?.state, "taken");
      assert(refreshed.connected && refreshed.viewport && refreshed.inputStatus?.ready !== false);
      assert.deepEqual(await inspect(expected.tab, true), { ...expected.document, focus: "role", query: "" });
      await ok(scoped + "/browser/paint", { bindingId: refreshed.bindingId, displayed: true });
      report.manualTypeRefreshes++;
      await ok(scoped + "/browser/action", { bindingId: refreshed.bindingId, ...type });
    } else {
      assert.equal(typed.status, 200, JSON.stringify(typed));
    }
    await panel("action", { action: "press", key: "ArrowDown", controlGeneration });
    await panel("action", { action: "press", key: "Enter", controlGeneration });
    await until(`${id} manual option`, () => pageEvents.some(item => item.id === id && item.kind === "role"));
    await panel("lease", { action: "return", handoffId: expected.handoff, controlGeneration });

    const fileForm = new FormData();
    fileForm.append("file", new Blob([`bytes-${id}`]), drafts[id].file);
    const attachment = await fetch(hostUrl + scoped + "/upload", {
      method: "POST", headers: { Authorization: `Bearer ${token}` }, body: fileForm,
    });
    assert.equal(attachment.status, 200);
    const { path: uploadPath } = await attachment.json();
    const finish = turn("finish", id, "", uploadPath);
    const approval = await Promise.race([
      until(`${id} upload approval`, async () => (await ok(scoped)).pending_approval),
      finish.then(result => assert.fail(`Upload finished without approval: ${JSON.stringify(result)}`)),
    ]);
    assert(approval.detail.includes("SHA-256"));
    await ok("/api/approvals", { approval_id: approval.approval_id, approved: true, scope: "once" });
    assert.equal((await finish).message, `Fixture finish ${id} complete.`);
    assert.deepEqual(await inspect(expected.tab), { ...expected.document, role: drafts[id].role });
  }
  assert.deepEqual(draftLoads.map(entry => entry.id).sort(), ["city", "clover", "decoy"]);
  for (const [id, draft] of Object.entries(drafts)) {
    assert.deepEqual(pageEvents.filter(event => event.id === id), [
      { id, kind: "role", nonce: originals[id].document.nonce, value: draft.role },
      { id, kind: "upload", nonce: originals[id].document.nonce, value: { name: draft.file, bytes: `bytes-${id}` } },
    ]);
  }
  assert(!pageEvents.some(event => event.id === "decoy"));
  assert.deepEqual(await fixtureTargetIds(), beforeTargetIds, "Handbacks preserve the exact fixture tabs");
  report.originalDrafts = Object.keys(originals);
  report.uploads = pageEvents.filter(event => event.kind === "upload").map(event => event.id);

  await stop(host);
  await stop(daemon.process);
  const city = originals.city;
  assert((await fetch(cdpUrl + "/json/close/" + city.tab)).ok);
  const replacement = await (await fetch(`${cdpUrl}/json/new?${city.document.url}`, { method: "PUT" })).json();
  assert(replacement.id && replacement.id !== city.tab);
  await until("fixture replacement loaded", async () => (await fixtureTargetIds()).includes(replacement.id));
  daemon = await startDaemon();
  host = await startHost();
  const missing = await readState();
  assert.equal(missing.selectedProfile, "comet");
  assert(!currentTab(missing), "A missing original must not bind to another tab, including the same URL");
  const reconnected = await panel("connect", { consent: true });
  assert(!currentTab(reconnected), "An explicit reconnect must not silently select another tab");
  assert(reconnected.tabs.some(tab => tab.tabHandle === originals.clover.tab));
  assert(!reconnected.tabs.some(tab => tab.tabHandle === replacement.id));
  await panel("action", { action: "tab_select", tabHandle: originals.clover.tab });
  assert.equal(currentTab(await readState()), originals.clover.tab);
  assert.equal((await inspect(originals.clover.tab)).nonce, originals.clover.document.nonce);
  assert.deepEqual(await fixtureTargetIds(), [originals.clover.tab, decoy.id, replacement.id].sort());
  report.sameUrlReplacementRejected = true;
  report.passed = true;
}

try {
  await main();
} catch (error) {
  report.error = String(error.stack ?? error);
  if (error.cause) report.errorCause = String(error.cause);
  report.observedUploads = pageEvents.filter(event => event.kind === "upload").map(event => event.id);
  for (const process of children) {
    if (process.name !== "managed browser" && process.log) console.error(process.name, process.log.slice(-1800));
  }
  process.exitCode = 1;
} finally {
  console.log(JSON.stringify(report));
  for (const process of [...children].reverse()) await stop(process);
  for (const socket of proxySockets) socket.destroy();
  await Promise.all(servers.map(server => {
    server.closeAllConnections?.();
    return new Promise(resolve => server.close(resolve));
  }));
  await fs.rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
}
