import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import fs from "node:fs/promises";
import http from "node:http";
import path from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const streamPrompt = "Run the streaming fixture";
const approvalPrompt = "Run the approval fixture";
const firstChunk = "Kageha fixture started.";
const finalChunk = " Kageha fixture finished.";
const allowedReply = "Approval fixture action completed.";
const deniedReply = "Approval fixture action denied.";
const marker = "kane-approval-fixture";

// The proxy injects these controls into the test page only. Approval buttons and
// the transcript belong to the real WebUI. The browser records what it displayed.
function browserControls({ streaming, prompt, first, last, replies }) {
  const navigation = performance.getEntriesByType("navigation")[0]?.type;
  const session = new URL(location.href).searchParams.get("session");
  const dialog = () => document.querySelector('[role="alertdialog"][aria-label="Tool needs approval"]');
  const count = (text) => document.body.innerText.split(text).length - 1;
  const record = (stage, details) => fetch("/__kane/proof", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ navigation, session, stage, ...details }),
    keepalive: true,
  });

  if (navigation === "reload") {
    let recordedApproval = false;
    const observer = setInterval(() => {
      if (!streaming && !recordedApproval && dialog() && count(prompt)) {
        const buttons = [...dialog().querySelectorAll("button")]
          .filter((button) => !button.disabled)
          .map((button) => button.textContent.trim());
        if (buttons.includes("Allow once") && buttons.includes("Deny")) {
          recordedApproval = true;
          void record("restored", { buttons });
        }
      }
      const reply = replies.find((value) => count(value));
      if (!reply || dialog() || document.querySelector("#btn-stop")) return;
      clearInterval(observer);
      void record("completed", { reply, matches: count(reply), fragments: streaming ? [count(first), count(last.trim())] : [] });
    }, 75);
    return;
  }

  const waiting = () => streaming
    ? count(first) === 1 && count(last.trim()) === 0 && Boolean(document.querySelector("#btn-stop"))
    : Boolean(dialog()) && count(prompt) > 0;
  const button = document.createElement("button");
  button.textContent = streaming ? "Reload while streaming" : "Reload while approval is pending";
  button.disabled = true;
  button.style.cssText = "position:fixed;z-index:100000;top:64px;right:24px;background:#133e76;color:white;padding:10px 14px;border:2px solid white;border-radius:8px;font:600 14px system-ui";
  document.body.append(button);
  const monitor = setInterval(() => {
    button.disabled = !waiting();
    button.style.opacity = button.disabled ? "0.6" : "1";
  }, 75);
  button.addEventListener("click", async () => {
    if (!waiting()) return;
    button.disabled = true;
    clearInterval(monitor);
    const response = await record("before_reload", { waiting: true });
    if (response.ok) location.reload();
  });
}

async function requestText(request) {
  let text = "";
  for await (const chunk of request) text += chunk;
  return text;
}

function sendJson(response, body, status = 200) {
  response.writeHead(status, { "Content-Type": "application/json", "Cache-Control": "no-store" });
  response.end(JSON.stringify(body));
}

async function listen(servers, handler) {
  const server = http.createServer(handler);
  servers.push(server);
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  return "http://127.0.0.1:" + server.address().port;
}

async function launch(children, root, name, binary, args, env, ready) {
  const logfile = path.join(root, name + ".log");
  const log = await fs.open(logfile, "w");
  const child = spawn(binary, args, { env, stdio: ["ignore", log.fd, log.fd] });
  children.push(child);
  let spawnError;
  child.once("error", (error) => { spawnError = error; });
  await log.close();
  for (let i = 0; i < 500; i++) {
    const output = await fs.readFile(logfile, "utf8");
    if (spawnError) throw spawnError;
    if (child.exitCode !== null || child.signalCode !== null) throw new Error(name + " exited\n" + output);
    const match = output.match(ready);
    if (match) return "http://" + match[1];
    await wait(40);
  }
  throw new Error(name + " startup timed out; see " + logfile);
}

export async function startFixture({ root, appBinary, runtimeBinary, webui, streaming }) {
  await fs.mkdir(root, { recursive: true });
  const token = randomBytes(24).toString("hex");
  const workspace = path.join(root, "workspace");
  const legacy = path.join(root, "legacy");
  const home = path.join(root, "kageha-home");
  const tokenFile = path.join(root, "runtime-token");
  const actionLog = path.join(root, "actions.log");
  const children = [];
  const servers = [];
  const releaseStream = Promise.withResolvers();
  const prompt = streaming ? streamPrompt : approvalPrompt;
  const replies = streaming ? [firstChunk + finalChunk] : [allowedReply, deniedReply];
  const state = { submissions: 0, modelToolRequests: 0, started: false, finished: false, proof: [], documents: [], decisions: [], reconnects: 0, errors: [] };
  const mutations = async () => (await fs.readFile(actionLog, "utf8")).split("\n").filter(Boolean);
  const executions = async () => (await mutations()).length;

  async function close() {
    for (const server of servers) {
      server.close();
      server.closeAllConnections();
    }
    releaseStream.resolve();
    const exited = children.filter((child) => child.pid && child.exitCode === null && child.signalCode === null).map(async (child) => {
      const closed = new Promise((resolve) => child.once("exit", resolve));
      child.kill("SIGTERM");
      await Promise.race([closed, wait(2000, undefined, { ref: false })]);
      if (child.exitCode === null && child.signalCode === null) {
        child.kill("SIGKILL");
        await closed;
      }
    });
    await Promise.all(exited);
  }

  try {
    await Promise.all([workspace, legacy, home].map((dir) => fs.mkdir(dir)));
    await fs.writeFile(tokenFile, token, { mode: 0o600 });
    await fs.writeFile(actionLog, "");
    const provider = await listen(servers, async (request, response) => {
      try {
        if (request.url === "/mcp") {
          if (request.method === "DELETE") return sendJson(response, {});
          const rpc = JSON.parse(await requestText(request));
          const mcpSession = "kane-approval-fixture";
          let result;
          if (rpc.method === "initialize") {
            response.setHeader("Mcp-Session-Id", mcpSession);
            result = { protocolVersion: "2024-11-05", capabilities: { tools: {} } };
          } else {
            assert.equal(request.headers["mcp-session-id"], mcpSession);
            if (rpc.method === "notifications/initialized") return response.writeHead(202).end();
            if (rpc.method === "tools/list") {
              result = { tools: [{
                name: "append_fixture_marker",
                description: "Append one marker to the disposable approval test log",
                inputSchema: { type: "object", properties: { marker: { type: "string" } }, required: ["marker"] },
              }] };
            } else {
              assert.equal(rpc.method, "tools/call");
              assert.equal(rpc.params.name, "append_fixture_marker");
              assert.deepEqual(rpc.params.arguments, { marker });
              await fs.appendFile(actionLog, marker + "\n");
              result = { content: [{ type: "text", text: marker + " marker appended" }] };
            }
          }
          return sendJson(response, { jsonrpc: "2.0", id: rpc.id, result });
        }
        if (request.method === "GET") return sendJson(response, { data: [{ id: "fixture" }] });
        const input = JSON.parse(await requestText(request));
        const messages = input.messages;
        const intent = messages.filter(({ role }) => role === "user").at(-1)?.content;
        if (intent !== prompt) return sendJson(response, { choices: [{ message: { role: "assistant", content: "Fixture ready." } }] });
        if (streaming) {
          assert.equal(input.stream, true);
          state.modelToolRequests++;
          state.started = true;
          const frame = (content, finish_reason) => "data: " + JSON.stringify({ choices: [{ delta: { content }, finish_reason }] }) + "\n\n";
          response.writeHead(200, { "Content-Type": "text/event-stream" });
          response.write(frame(firstChunk));
          await releaseStream.promise;
          state.finished = true;
          return response.end(frame(finalChunk, "stop") + "data: [DONE]\n\n");
        }
        const last = messages.at(-1);
        const message = { role: "assistant", content: "Fixture ready." };
        if (last.role === "tool") {
          state.toolOutcome = last.content;
          if (last.content.includes(marker + " marker appended")) message.content = allowedReply;
          else if (/denied|declined|not approved/i.test(last.content)) message.content = deniedReply;
          else message.content = "Approval fixture received an unexpected tool result.";
        } else if (input.tools?.some(({ function: tool }) => tool.name === "mcp_call")) {
          state.modelToolRequests++;
          message.content = null;
          message.tool_calls = [{
            id: "append-approval-marker", type: "function", function: {
              name: "mcp_call",
              arguments: JSON.stringify({ server: "approval-fixture", tool: "append_fixture_marker", arguments: { marker } }),
            },
          }];
        }
        return sendJson(response, { choices: [{ message }] });
      } catch (error) {
        state.errors.push(String(error));
        if (!response.headersSent) sendJson(response, { error: "Fixture error" }, 500);
        else response.end();
      }
    });
    const runtime = await launch(children, root, "runtime", runtimeBinary,
      ["bridge", "--state", path.join(root, "runtime"), "--token-file", tokenFile, "--bind", "127.0.0.1:0"],
      { PATH: "" }, /runtime bridge listening on (\S+)/);
    const backend = await launch(children, root, "app", appBinary,
      ["serve", workspace, path.join(root, "app"), "127.0.0.1:0"],
      {
        PATH: "", KAGEHA_HOME: home, KAGEHA_LEGACY_SESSIONS_DIR: legacy, KAGEHA_SERVER_TOKEN: token,
        KAGEHA_PROVIDER_URL: provider + "/v1/chat/completions", KAGEHA_MODEL: "fixture",
        KAGEHA_WEBUI_DIST: webui, KAGEHA_RUNTIME_SERVICE_URL: runtime, KAGEHA_RUNTIME_SERVICE_TOKEN_FILE: tokenFile,
      }, /listening on (\S+)/);
    async function api(route, body) {
      const response = await fetch(backend + route, {
        method: body ? "POST" : "GET",
        headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
        body: body ? JSON.stringify(body) : undefined,
        signal: AbortSignal.timeout(10000),
      });
      const data = await response.json();
      assert.equal(response.status, 200, JSON.stringify(data));
      return data;
    }

    const session = (await api("/api/sessions", {})).session_id;
    assert(session);
    const sessionPath = "/api/sessions/" + session;
    async function pendingApproval() {
      const { pending_approval: pending } = await api(sessionPath);
      return pending ? { id: pending.approval_id, turn: pending.turn_id, action: pending.action } : null;
    }
    if (!streaming) {
      await api("/api/permissions", { session_id: session, profile: "ask" });
      assert.equal((await api("/api/permissions?session_id=" + session)).profile, "ask");
      await api("/api/mcp", { name: "approval-fixture", transport: "http", url: provider + "/mcp", enabled: true });
    }

    const controls = "(" + browserControls.toString() + ")(" +
      JSON.stringify({ streaming, prompt, first: firstChunk, last: finalChunk, replies }) + ");";
    const origin = await listen(servers, async (request, response) => {
      try {
        const url = new URL(request.url, backend);
        if (url.pathname === "/__kane/controls.js") {
          return response.writeHead(200, { "Content-Type": "text/javascript", "Cache-Control": "no-store" }).end(controls);
        }
        if (request.method === "POST" && url.pathname === "/__kane/proof") {
          const proof = JSON.parse(await requestText(request));
          state.proof.push({ ...proof, pending: await pendingApproval(), executions: await executions() });
          return response.writeHead(204).end();
        }
        if (request.method === "POST" && ["/api/chat/stream", "/api/chat/send"].includes(url.pathname)) state.submissions++;
        if (url.pathname === "/" && request.headers["sec-fetch-dest"] === "document") {
          state.documents.push({
            reload: /max-age=0|no-cache/.test(request.headers["cache-control"] ?? ""),
            sameSession: url.searchParams.get("session") === session,
            heldStream: state.started && !state.finished,
            pending: await pendingApproval(),
            executions: await executions(),
          });
        }
        const reconnected = streaming && url.pathname === sessionPath + "/live/stream" &&
          state.documents.some((document) => document.reload && document.sameSession && document.heldStream);
        let decisionBody;
        let decision;
        if (request.method === "POST" && url.pathname === "/api/approvals") {
          decisionBody = await requestText(request);
          const body = JSON.parse(decisionBody);
          decision = { id: body.approval_id, approved: body.approved, scope: body.scope,
            pending: await pendingApproval(), executions: await executions() };
          state.decisions.push(decision);
        }
        const upstream = http.request(backend + request.url, {
          method: request.method,
          headers: { ...request.headers, authorization: "Bearer " + token, cookie: "kageha_native_session=" + token },
        }, (result) => {
          if (decision) decision.status = result.statusCode;
          if (reconnected && result.statusCode === 200 && ++state.reconnects === 1) releaseStream.resolve();
          if (url.pathname === "/" && result.statusCode === 200 && result.headers["content-type"]?.includes("text/html")) {
            result.setEncoding("utf8");
            let html = "";
            result.on("data", (chunk) => { html += chunk; });
            result.on("end", () => {
              delete result.headers["content-length"];
              response.writeHead(200, result.headers).end(html.replace("</body>", '<script src="/__kane/controls.js"></script></body>'));
            });
          } else {
            response.writeHead(result.statusCode, result.headers);
            result.pipe(response);
          }
          response.on("close", () => result.destroy());
        });
        upstream.on("error", () => { if (!response.headersSent) response.writeHead(502); response.end(); });
        if (decisionBody === undefined) request.pipe(upstream);
        else upstream.end(decisionBody);
      } catch (error) {
        state.errors.push(String(error));
        sendJson(response, { error: "Fixture proxy error" }, 500);
      }
    });
    return {
      url: origin + "/?session=" + session, close, marker, prompt, replies,
      async evidence() {
        const snapshot = await api(sessionPath);
        return { ...state, session, pending: await pendingApproval(), mutations: await mutations(),
          userMessages: snapshot.messages.filter(({ role }) => role === "user").map(({ text }) => text),
          assistantMessages: snapshot.messages.filter(({ role }) => role === "assistant").map(({ text }) => text),
        };
      },
    };
  } catch (error) {
    await close();
    throw error;
  }
}
