// Full-stack E2E test for the lean browser harness:
// Real kageha-loop WebUI server + real kageha-browser daemon + real Chromium + sandboxed shell CLI.
// Verifies:
// 1. Minimal tool surface: only `browser` advertised (no legacy browser_* tools, no browser_secret without vault/mailbox)
// 2. Autonomous 3-mode switching (`private` -> `headless` -> dynamic signed-in `brave`) with zero approval popups
// 3. Inline same-origin iframe observation + multi-statement/async JS evaluation + pre-existing signed-in user tab preservation
// 4. `kageha browser ...` CLI inside sandboxed `shell` over `.kageha/api.sock`
// 5. User takeover pauses visual mutations while allowing `observe` and `headless`, plus `handoff` state
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import net from "node:net";
import { once } from "node:events";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const crate = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const appBin = process.env.KAGEHA_LOOP_BIN || path.resolve(crate, "../../target/debug/kageha-loop");
const browserBin = process.env.KAGEHA_BROWSER_BIN;
const chromeBin = process.env.KAGEHA_CHROMIUM || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
assert(browserBin, "Set KAGEHA_BROWSER_BIN");

const root = fs.mkdtempSync("/tmp/kageha-lean-e2e-");
const token = "disposable-lean-browser-e2e-token";
const children = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function until(fn, timeout = 25000) {
  const end = Date.now() + timeout;
  let last;
  while (Date.now() < end) {
    try {
      const value = await fn();
      if (value) return value;
    } catch (err) {
      last = err;
    }
    await sleep(100);
  }
  throw last || new Error("Timed out");
}

function start(bin, args, env = process.env) {
  const idx = children.length;
  const child = spawn(bin, args, {
    env,
    stdio: [
      "ignore",
      fs.openSync(path.join(root, `${idx}.log`), "a"),
      fs.openSync(path.join(root, `${idx}.err`), "a"),
    ],
  });
  children.push(child);
  return child;
}

async function freePort() {
  const probe = net.createServer().listen(0, "127.0.0.1");
  await once(probe, "listening");
  const p = probe.address().port;
  await new Promise((r) => probe.close(r));
  return p;
}

// Scripted model plans keyed by user message.
const turnPlans = new Map();
let lastAdvertisedTools = [];

const server = http.createServer(async (req, res) => {
  if (req.url === "/v1/chat/completions" && req.method === "POST") {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const payload = JSON.parse(raw);
    lastAdvertisedTools = (payload.tools || []).map((t) => t.function?.name).filter(Boolean);

    let lastUserIdx = -1;
    let prompt = "";
    for (let i = payload.messages.length - 1; i >= 0; i--) {
      if (payload.messages[i].role === "user") {
        const text = (typeof payload.messages[i].content === "string"
          ? payload.messages[i].content
          : (payload.messages[i].content || []).map((p) => p.text || "").join("")).trim();
        if (turnPlans.has(text)) {
          lastUserIdx = i;
          prompt = text;
          break;
        }
      }
    }
    const toolResults = payload.messages
      .slice(lastUserIdx + 1)
      .filter((m) => m.role === "tool")
      .map((m) => ({ id: m.tool_call_id, content: m.content }));

    const planner = turnPlans.get(prompt);
    if (!planner) {
      res.setHeader("Content-Type", "application/json");
      res.end(JSON.stringify({ choices: [{ message: { role: "assistant", content: "resumed-ok" } }] }));
      return;
    }
    const step = await planner(toolResults, payload.tools || []);
    res.setHeader("Content-Type", "application/json");
    if (step.tool) {
      res.end(JSON.stringify({
        choices: [{
          message: {
            role: "assistant",
            content: null,
            tool_calls: [{
              id: `call_${toolResults.length + 1}`,
              type: "function",
              function: { name: step.tool, arguments: JSON.stringify(step.args) },
            }],
          },
        }],
      }));
    } else {
      res.end(JSON.stringify({
        choices: [{ message: { role: "assistant", content: step.done } }],
      }));
    }
    return;
  }

  res.setHeader("Content-Type", "text/html; charset=utf-8");
  if (req.url === "/iframe") {
    res.end('<title>Child Frame</title><button id="frame-btn">Inside Iframe</button>');
  } else if (req.url === "/done") {
    res.end('<title>Done Page</title><h1 id="done-heading">Submitted OK</h1>');
  } else if (req.url === "/user-tab") {
    res.end('<title>User Signed-In Tab</title><p id="secret">Existing signed-in work</p>');
  } else {
    res.end(`<!doctype html>
      <title>Lean Fixture</title>
      <h1 id="title">Hello Lean E2E</h1>
      <input id="name" placeholder="Name" />
      <button id="go" onclick="location.href='/done'">Go</button>
      <iframe name="child" src="/iframe"></iframe>
    `);
  }
});

await new Promise((r) => server.listen(0, "127.0.0.1", r));
const fixture = `http://127.0.0.1:${server.address().port}`;
const bravePort = await freePort();
const braveProfile = path.join(root, "brave-profile");
fs.mkdirSync(braveProfile, { recursive: true });
const daemonRoot = path.join(root, "browser");
fs.mkdirSync(daemonRoot, { mode: 0o700 });
fs.mkdirSync(path.join(root, "workspace"), { recursive: true });
fs.mkdirSync(path.join(root, "state"), { recursive: true });

let base;
async function api(route, body, method) {
  const r = await fetch(base + route, {
    method: method || (body ? "POST" : "GET"),
    headers: {
      Authorization: `Bearer ${token}`,
      ...(body ? { "Content-Type": "application/json" } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await r.text();
  let data;
  try { data = JSON.parse(text); } catch { data = text; }
  return { status: r.status, data };
}
async function ok(route, body, method) {
  const r = await api(route, body, method);
  assert.equal(r.status, 200, `${route} -> ${r.status}: ${JSON.stringify(r.data)}`);
  return r.data;
}

try {
  // Launch external Chromium simulating a running signed-in Brave instance with an open user tab.
  start(chromeBin, [
    "--headless=new",
    "--no-first-run",
    "--no-default-browser-check",
    `--remote-debugging-port=${bravePort}`,
    "--remote-debugging-address=127.0.0.1",
    `--user-data-dir=${braveProfile}`,
    `${fixture}/user-tab`,
  ]);
  await until(async () => (await fetch(`http://127.0.0.1:${bravePort}/json/version`)).ok);

  // Launch standalone kageha-browser daemon.
  start(browserBin, [
    "--state-dir", daemonRoot,
    "--instance-id", "lean-e2e",
    "--application-id", "lean-e2e",
    "--chromium", chromeBin,
    "--standalone", "on",
  ]);
  await until(() => fs.existsSync(path.join(daemonRoot, "daemon.json")));

  // Launch kageha-loop WebUI server with KAGEHA_BROWSER_ENDPOINTS pointing to brave.
  const appLog = path.join(root, `${children.length}.err`);
  start(appBin, [
    "serve", path.join(root, "workspace"), path.join(root, "state"), "127.0.0.1:0",
  ], {
    PATH: "/usr/bin:/bin",
    HOME: root,
    KAGEHA_SERVER_TOKEN: token,
    KAGEHA_MODEL: "fixture",
    KAGEHA_PROVIDER_URL: `${fixture}/v1/chat/completions`,
    KAGEHA_BROWSER_STATE_DIR: daemonRoot,
    KAGEHA_BROWSER_ENDPOINTS: `brave=http://127.0.0.1:${bravePort}`,
    KAGEHA_RESOURCE_DIR: path.resolve(crate, "../../resources"),
  });
  base = await until(() => {
    const match = fs.readFileSync(appLog, "utf8").match(/^Rust chat service listening on (127\.0\.0\.1:\d+)\r?\n/m);
    return match && `http://${match[1]}`;
  });

  const { session_id: chat } = await ok("/api/sessions", {});
  // Enable full access so shell runs without interactive approval prompts.
  await ok("/api/permissions", { session_id: chat, profile: "full", confirm_full: true });

  const sendTurn = (message, id) => ok("/api/chat/send", { session_id: chat, client_request_id: id, message });
  const browserState = () => ok(`/api/sessions/${chat}/browser/state`);

  // Turn 1: Autonomous 3-mode switch (private -> headless -> brave) with zero approvals!
  let observedUserTab = null;
  turnPlans.set("exercise-three-modes", (results) => {
    const step = results.length;
    if (step === 0) return { tool: "browser", args: { action: "tab", tab_op: "open", url: `${fixture}/` } };
    if (step === 1) return { tool: "browser", args: { action: "run", input: { fill: { target: "#name", text: "Ada" } } } };
    if (step === 2) return { tool: "browser", args: { action: "run", input: { click: "#go" } } };
    if (step === 3) {
      const clicked = JSON.parse(results[2].content);
      assert.equal(clicked.title, "Done Page", results[2].content);
      assert(clicked.url.endsWith("/done"), results[2].content);
      // Switch autonomously to headless without touching private panel.
      return { tool: "browser", args: { mode: "headless", action: "observe", url: `${fixture}/` } };
    }
    if (step === 4) {
      const obs = JSON.parse(results[3].content);
      assert.equal(obs.title, "Lean Fixture");
      assert(obs.controls.some((c) => c.selector === "#frame-btn" && c.in_iframe === "child"), "inline iframe observed");
      return {
        tool: "browser",
        args: {
          mode: "headless",
          action: "run",
          js: "const h = document.querySelector('#title').textContent; await Promise.resolve(); return h.toUpperCase();",
        },
      };
    }
    if (step === 5) {
      const jsOut = JSON.parse(results[4].content);
      assert.equal(jsOut.value, "HELLO LEAN E2E");
      // Switch autonomously to signed-in Brave and open a new tab without clobbering /user-tab.
      return { tool: "browser", args: { mode: "brave", action: "tab", tab_op: "open", url: `${fixture}/done` } };
    }
    if (step === 6) {
      return { tool: "browser", args: { mode: "brave", action: "tab", tab_op: "list" } };
    }
    if (step === 7) {
      const listed = JSON.parse(results[6].content);
      const userTab = (listed.user_tabs || []).find((t) => (t.url || "").endsWith("/user-tab"));
      assert(userTab, `Expected preserved /user-tab in ${results[6].content}`);
      observedUserTab = userTab.tabHandle || userTab.tab_handle;
      return { tool: "browser", args: { mode: "brave", action: "observe", tab: observedUserTab } };
    }
    const userObs = JSON.parse(results[7].content);
    assert.equal(userObs.title, "User Signed-In Tab");
    assert(userObs.text.includes("Existing signed-in work"));
    return { done: "three-modes-ok" };
  });

  const t1 = await sendTurn("exercise-three-modes", "t1");
  assert.equal(t1.status, "success", JSON.stringify(t1));
  assert.equal(t1.message, "three-modes-ok");

  // Verify lean tool surface: `browser` present, `browser_secret` absent, zero legacy `browser_*` tools.
  assert(lastAdvertisedTools.includes("browser"), `Expected browser in ${JSON.stringify(lastAdvertisedTools)}`);
  assert(!lastAdvertisedTools.includes("browser_secret"), "browser_secret must be hidden without vault/mailbox");
  for (const legacy of ["browser_open", "browser_click", "browser_snapshot", "browser_script", "browser_tabs"]) {
    assert(!lastAdvertisedTools.includes(legacy), `Legacy tool ${legacy} must not be advertised`);
  }

  // Verify zero approval_required events happened across all 3 modes.
  const ev1 = await ok(`/api/sessions/${chat}/events?turn_id=${t1.turn_id}`);
  assert(!ev1.events.some((e) => e.kind === "approval_required"), "Zero approval popups expected");

  // Verify panel state reports discoveredBrowsers including brave.
  const st1 = await browserState();
  assert(Array.isArray(st1.discoveredBrowsers), "discoveredBrowsers missing");
  assert(st1.discoveredBrowsers.some((b) => b.id === "brave" && b.ready), `Expected ready brave in ${JSON.stringify(st1.discoveredBrowsers)}`);

  // Turn 2: `kageha browser ...` from sandboxed `shell` over `.kageha/api.sock`!
  turnPlans.set("exercise-shell-cli", (results) => {
    const step = results.length;
    if (step === 0) {
      return {
        tool: "shell",
        args: {
          command: `kageha browser observe --mode headless --url ${fixture}/ && kageha browser run --mode headless --js "const t = document.title; return t.toUpperCase();"`,
        },
      };
    }
    const out = results[0].content;
    assert(out.includes("Lean Fixture"), `Expected observe output from kageha browser CLI, got: ${out}`);
    assert(out.includes("LEAN FIXTURE"), `Expected JS eval output from kageha browser CLI, got: ${out}`);
    return { done: "shell-cli-ok" };
  });

  const t2 = await sendTurn("exercise-shell-cli", "t2");
  assert.equal(t2.status, "success", JSON.stringify(t2));
  assert.equal(t2.message, "shell-cli-ok");

  // Turn 3: Switch back to private, request handoff, user takes control -> mutations pause while observe & headless keep working!
  const beforePrivate = await browserState();
  await ok(`/api/sessions/${chat}/browser/promote`, { bindingId: beforePrivate.bindingId, target: "profile:private" });
  const afterPrivate = await browserState();
  assert.equal(afterPrivate.selectedProfile, "private");
  assert(afterPrivate.tabs.some((t) => (t.url || "").endsWith("/done")), "Private tab preserved after headless & brave");

  turnPlans.set("exercise-handoff", (results) => {
    if (results.length === 0) {
      return { tool: "browser", args: { mode: "private", action: "handoff", reason: "Enter 2FA code" } };
    }
    return { done: "handoff-requested" };
  });
  const t3 = await sendTurn("exercise-handoff", "t3");
  assert.equal(t3.status, "success", JSON.stringify(t3));
  const stHandoff = await browserState();
  assert(stHandoff.manualHandoff && stHandoff.manualHandoff.reason === "Enter 2FA code", `Expected manualHandoff state: ${JSON.stringify(stHandoff.manualHandoff)}`);

  // Acknowledge live preview paint and verify handoff take succeeds cleanly.
  await ok(`/api/sessions/${chat}/browser/paint`, { bindingId: stHandoff.bindingId, displayed: true });
  const takenLease = await ok(`/api/sessions/${chat}/browser/lease`, {
    bindingId: stHandoff.bindingId,
    action: "take",
    handoffId: stHandoff.manualHandoff.id,
  });
  const stTaken = await browserState();
  assert.equal(stTaken.lockedBy, "user", JSON.stringify(stTaken));
  // Return control from handoff before starting the mid-turn takeover test.
  await ok(`/api/sessions/${chat}/browser/lease`, {
    bindingId: takenLease.bindingId,
    action: "return",
    handoffId: stHandoff.manualHandoff.id,
    controlGeneration: takenLease.controlGeneration,
  });

  // Mid-turn user takeover: user clicks "Take control" while the agent is mid-turn.
  // Visual mutations on `private` must pause with `browser_user_control`, while
  // `observe` on `private` AND `headless` execution continue unimpeded!
  let tookMidTurn = false;
  turnPlans.set("exercise-taken-gate", async (results) => {
    const step = results.length;
    if (step === 0) {
      if (!tookMidTurn) {
        tookMidTurn = true;
        const cur = await browserState();
        await ok(`/api/sessions/${chat}/browser/lease`, { bindingId: cur.bindingId, action: "take" });
      }
      return { tool: "browser", args: { mode: "private", action: "run", js: "1 + 1" } };
    }
    if (step === 1) {
      assert(results[0].content.includes("browser_user_control"),
        `Expected user takeover block, got: ${results[0].content}`);
      return { tool: "browser", args: { mode: "headless", action: "run", js: "return 21 * 2;" } };
    }
    if (step === 2) {
      assert.equal(JSON.parse(results[1].content).value, 42);
      return { tool: "browser", args: { mode: "private", action: "observe" } };
    }
    assert.equal(JSON.parse(results[2].content).title, "Done Page");
    return { done: "taken-gate-ok" };
  });
  const t4 = await sendTurn("exercise-taken-gate", "t4");
  assert.equal(t4.message, "taken-gate-ok", JSON.stringify(t4));

  // Exercise refresh-snapshot endpoint (safe no-op/error when not on AppleScript mode, must not 500).
  const refresh = await api(`/api/sessions/${chat}/browser/refresh-snapshot`, {});
  assert(refresh.status < 500, `refresh-snapshot must not 500: ${JSON.stringify(refresh)}`);

  console.log(JSON.stringify({
    passed: true,
    leanToolSurface: true,
    zeroApprovalsAcross3Modes: true,
    privateFillClickSettle: true,
    headlessInlineIframeAsyncJs: true,
    dynamicBravePreservedUserTab: true,
    sandboxedShellKagehaBrowserCli: true,
    userTakeoverHandoffGate: true,
  }));
} finally {
  for (const child of children) {
    try { child.kill("SIGTERM"); } catch {}
  }
  await sleep(300);
  for (const child of children) {
    if (child.exitCode === null && child.signalCode === null) {
      try { child.kill("SIGKILL"); } catch {}
    }
  }
  await new Promise((r) => server.close(r));
  fs.rmSync(root, { recursive: true, force: true });
}
