import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { spawn } from "node:child_process";

const app = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const browserBin = process.env.KAGEHA_BROWSER_BIN || path.resolve("target/debug/kageha-browser");
const chrome = process.env.KAGEHA_CHROMIUM || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

const root = fs.mkdtempSync("/tmp/kageha-ws-script-e2e-");
const token = "regression-test-authentication-token-32plus-chars";
const children = [];
const pageEvents = [];

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, timeout = 20000) {
  const end = Date.now() + timeout;
  let last;
  while (Date.now() < end) {
    try {
      const v = await fn();
      if (v) return v;
    } catch (e) {
      last = e;
    }
    await sleep(80);
  }
  throw last || new Error("Timed out");
}

function start(bin, args, env = process.env) {
  const idx = children.length;
  const child = spawn(bin, args, {
    env,
    stdio: [
      "ignore",
      fs.openSync(path.join(root, `${idx}.out`), "a"),
      fs.openSync(path.join(root, `${idx}.err`), "a"),
    ],
  });
  children.push(child);
  return child;
}

function openRawWebSocket(baseUrl, wsPath, authToken) {
  const url = new URL(baseUrl);
  const key = randomBytes(16).toString("base64");
  const expectedAccept = createHash("sha1")
    .update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
    .digest("base64");

  return new Promise((resolve, reject) => {
    const req = http.request({
      hostname: url.hostname,
      port: url.port,
      path: wsPath,
      headers: {
        Authorization: `Bearer ${authToken}`,
        Connection: "Upgrade",
        Upgrade: "websocket",
        "Sec-WebSocket-Key": key,
        "Sec-WebSocket-Version": "13",
      },
    });
    req.on("upgrade", (res, socket) => {
      assert.equal(res.statusCode, 101);
      assert.equal(res.headers["sec-websocket-accept"], expectedAccept);
      let buf = Buffer.alloc(0);
      const waiters = [];
      const frames = [];
      const pump = () => {
        while (buf.length >= 2) {
          const opcode = buf[0] & 0x0f;
          const len7 = buf[1] & 0x7f;
          let off = 2;
          let len = len7;
          if (len7 === 126) {
            if (buf.length < 4) return;
            len = buf.readUInt16BE(2);
            off = 4;
          }
          if (buf.length < off + len) return;
          const payload = buf.subarray(off, off + len);
          buf = buf.subarray(off + len);
          if (opcode === 0x1) {
            const msg = JSON.parse(payload.toString("utf8"));
            if (waiters.length) waiters.shift()(msg);
            else frames.push(msg);
          }
        }
      };
      socket.on("data", (chunk) => {
        buf = Buffer.concat([buf, chunk]);
        pump();
      });
      socket.on("error", reject);
      const sendJson = (obj) => {
        const data = Buffer.from(JSON.stringify(obj), "utf8");
        const mask = randomBytes(4);
        const header = data.length <= 125
          ? Buffer.from([0x81, 0x80 | data.length])
          : Buffer.from([0x81, 0x80 | 126, (data.length >> 8) & 0xff, data.length & 0xff]);
        const masked = Buffer.alloc(data.length);
        for (let i = 0; i < data.length; i++) masked[i] = data[i] ^ mask[i & 3];
        socket.write(Buffer.concat([header, mask, masked]));
        return new Promise((resMsg) => {
          if (frames.length) resMsg(frames.shift());
          else waiters.push(resMsg);
        });
      };
      resolve({ sendJson, close: () => socket.end() });
    });
    req.on("error", reject);
    req.end();
  });
}

let server, hostBase;
try {
  server = http.createServer(async (req, res) => {
    if (req.url === "/v1/chat/completions" && req.method === "POST") {
      let raw = "";
      for await (const c of req) raw += c;
      const body = JSON.parse(raw);
      const msgs = body.messages || [];
      const last = msgs.at(-1);
      const intent = [...msgs].reverse().find((m) => m.role === "user")?.content || "";
      let call = null;
      let answer = "done";
      if (last.role === "tool") {
        answer = last.content;
      } else if (intent === "open stage") {
        call = { name: "browser_open", arguments: { url: fixtureBase + "/stage" } };
      } else if (intent === "script allowed") {
        call = {
          name: "browser_script",
          arguments: {
            code: `
              const found = browser.inspect("#note");
              browser.scroll(240);
              browser.mouse.down(40, 40, "left");
              browser.mouse.move(120, 40);
              browser.mouse.up(120, 40, "left");
              browser.mouse.click(120, 120);
              browser.type("cdp-ok");
              browser.press("Enter");
              const val = browser.evaluate("document.getElementById('note').value");
              const doc = browser.cdp("DOM.getDocument", {depth: 1});
              return { count: found.matches.count, val: val.value, hasRoot: Boolean(doc.result.root.nodeId) };
            `,
          },
        };
      } else if (intent === "script forbidden") {
        call = {
          name: "browser_script",
          arguments: { code: `return browser.cdp("Network.getCookies", {});` },
        };
      } else if (intent === "script navigate") {
        call = {
          name: "browser_script",
          arguments: { code: `return browser.cdp("Page.navigate", { url: "${fixtureBase}/next" });` },
        };
      }
      const message = call
        ? {
            role: "assistant",
            content: null,
            tool_calls: [{ id: `call-${msgs.length}`, type: "function", function: { name: call.name, arguments: JSON.stringify(call.arguments) } }],
          }
        : { role: "assistant", content: answer };
      res.setHeader("Content-Type", "application/json");
      res.end(JSON.stringify({ choices: [{ message }] }));
      return;
    }
    if (req.url.startsWith("/ev/")) {
      pageEvents.push(req.url);
      res.writeHead(204).end();
      return;
    }
    if (req.url === "/stage") {
      res.setHeader("Content-Type", "text/html");
      res.end(`<!doctype html><style>body{margin:0}#box{width:200px;height:100px;background:#ccc}#note{position:fixed;left:40px;top:110px;width:180px;height:30px}</style>
        <div id="box">drag</div>
        <input id="note" type="text" />
        <div style="height:2400px"></div>
        <script>
          const b = document.getElementById("box");
          b.addEventListener("mousedown", () => fetch("/ev/down"));
          b.addEventListener("mousemove", () => fetch("/ev/move"));
          b.addEventListener("mouseup", () => fetch("/ev/up"));
          document.getElementById("note").addEventListener("keydown", (e) => {
            if (e.key === "Enter") fetch("/ev/enter");
          });
          addEventListener("scroll", () => fetch("/ev/scroll-" + Math.round(scrollY)));
        </script>`);
      return;
    }
    if (req.url === "/next") {
      res.setHeader("Content-Type", "text/html");
      res.end(`<title>Next Stage</title><h1>Next Stage</h1>`);
      return;
    }
    res.writeHead(404).end();
  });

  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  var fixtureBase = `http://127.0.0.1:${server.address().port}`;

  fs.mkdirSync(path.join(root, "workspace"));
  fs.mkdirSync(path.join(root, "state"));
  const daemonDir = path.join(root, "browser");
  fs.mkdirSync(daemonDir, { mode: 0o700 });
  start(browserBin, [
    "--state-dir", daemonDir, "--instance-id", "ws-e2e", "--application-id", "ws-e2e",
    "--chromium", chrome, "--standalone", "on",
  ]);
  await until(() => fs.existsSync(path.join(daemonDir, "daemon.json")));

  const loopIdx = children.length;
  start(app, ["serve", path.join(root, "workspace"), path.join(root, "state"), "127.0.0.1:0"], {
    PATH: process.env.PATH,
    KAGEHA_SERVER_TOKEN: token,
    KAGEHA_MODEL: "fixture",
    KAGEHA_PROVIDER_URL: fixtureBase + "/v1/chat/completions",
    KAGEHA_BROWSER_STATE_DIR: daemonDir,
  });
  hostBase = await until(() => {
    const errFile = path.join(root, `${loopIdx}.err`);
    if (!fs.existsSync(errFile)) return null;
    const txt = fs.readFileSync(errFile, "utf8");
    const m = txt.match(/^Rust chat service listening on (127\.0\.0\.1:\d+)\r?\n/m);
    if (m) return `http://${m[1]}`;
    throw new Error(`Waiting for kageha-loop listener. stderr=${txt}`);
  });

  const api = async (route, body) => {
    const r = await fetch(hostBase + route, {
      method: body ? "POST" : "GET",
      headers: { Authorization: `Bearer ${token}`, ...(body ? { "Content-Type": "application/json" } : {}) },
      body: body ? JSON.stringify(body) : undefined,
    });
    return { status: r.status, data: await r.json() };
  };
  const ok = async (route, body) => {
    const r = await api(route, body);
    assert.equal(r.status, 200, JSON.stringify(r));
    return r.data;
  };

  const chat = (await ok("/api/sessions", {})).session_id;
  await ok("/api/permissions", { session_id: chat, profile: "full", confirm_full: true });
  await ok("/api/chat/send", { session_id: chat, client_request_id: "open-1", message: "open stage" });

  let st = await ok(`/api/sessions/${chat}/browser/state`);
  await ok(`/api/sessions/${chat}/browser/layout`, { mode: "panel", width: 800, height: 600, bindingId: st.bindingId });
  st = await ok(`/api/sessions/${chat}/browser/state`);

  // Verify live stream + /paint cache
  const abortStream = new AbortController();
  const streamRes = await fetch(
    `${hostBase}/api/sessions/${chat}/browser/stream?binding=${encodeURIComponent(st.bindingId)}`,
    { headers: { Authorization: `Bearer ${token}` }, signal: abortStream.signal },
  );
  assert.equal(streamRes.status, 200);
  const reader = streamRes.body.getReader();
  const firstChunk = await reader.read();
  assert(!firstChunk.done && firstChunk.value.length > 0, "stream yields initial bytes");

  const painted = await ok(`/api/sessions/${chat}/browser/paint`, { bindingId: st.bindingId, displayed: true });
  assert.equal(painted.displayed, true);

  // Verify manual control via bidirectional WebSocket /browser/ws
  st = await ok(`/api/sessions/${chat}/browser/lease`, { action: "take", bindingId: st.bindingId });
  const ws = await openRawWebSocket(hostBase, `/api/sessions/${chat}/browser/ws`, token);
  const ack1 = await ws.sendJson({ id: 1, action: "mousedown", x: 50, y: 50, button: "left", bindingId: st.bindingId, controlGeneration: st.controlGeneration });
  assert.equal(ack1.ok, true);
  const ack2 = await ws.sendJson({ id: 2, action: "move", x: 100, y: 50, buttons: 1, bindingId: st.bindingId, controlGeneration: st.controlGeneration });
  assert.equal(ack2.ok, true);
  const ack3 = await ws.sendJson({ id: 3, action: "mouseup", x: 100, y: 50, button: "left", bindingId: st.bindingId, controlGeneration: st.controlGeneration });
  assert.equal(ack3.ok, true);
  const ack4 = await ws.sendJson({ id: 4, action: "wheel", x: 200, y: 200, deltaX: 0, deltaY: 300, bindingId: st.bindingId, controlGeneration: st.controlGeneration });
  assert.equal(ack4.ok, true);
  ws.close();

  await until(() => pageEvents.includes("/ev/down") && pageEvents.includes("/ev/move") && pageEvents.includes("/ev/up"));
  await until(() => pageEvents.some((e) => e.startsWith("/ev/scroll-")));
  await ok(`/api/sessions/${chat}/browser/lease`, { action: "return", bindingId: st.bindingId, controlGeneration: st.controlGeneration });

  // Verify browser_script in Ask mode (requires approval) & allowed CDP / evaluate / mouse / scroll
  await ok("/api/permissions", { session_id: chat, profile: "ask" });
  const scriptTurn = ok("/api/chat/send", { session_id: chat, client_request_id: "script-1", message: "script allowed" });
  const approval = await until(async () => (await ok(`/api/sessions/${chat}`)).pending_approval);
  assert.equal(approval.action, "browser_script");
  const approvalInInbox = async () => (await ok("/api/work-inbox")).attention.find(item => item.session === chat);
  const inboxApproval = await approvalInInbox();
  assert.equal(inboxApproval.id, approval.approval_id);
  assert.equal(inboxApproval.turn, approval.turn_id);
  assert.equal(inboxApproval.kind, "approval");
  await ok("/api/approvals", { approval_id: approval.approval_id, approved: true, scope: "once" });
  const scriptRes = await scriptTurn;
  assert.equal(await approvalInInbox(), undefined);
  const parsed = JSON.parse(scriptRes.message);
  assert.equal(parsed.status, "completed", scriptRes.message);
  assert.equal(parsed.result.count, 1);
  assert.equal(parsed.result.val, "cdp-ok");
  assert.equal(parsed.result.hasRoot, true);
  await until(() => pageEvents.includes("/ev/enter"));

  // Verify forbidden CDP method is rejected
  await ok("/api/permissions", { session_id: chat, profile: "full", confirm_full: true });
  const forbiddenRes = await ok("/api/chat/send", { session_id: chat, client_request_id: "script-2", message: "script forbidden" });
  assert(forbiddenRes.message.includes("cdp_method_forbidden"), forbiddenRes.message);

  // Verify navigation via CDP syncs state cleanly
  const navRes = await ok("/api/chat/send", { session_id: chat, client_request_id: "script-3", message: "script navigate" });
  const navParsed = JSON.parse(navRes.message);
  assert.equal(navParsed.status, "completed");
  await until(async () => (await ok(`/api/sessions/${chat}/browser/state`)).url.endsWith("/next"));

  abortStream.abort();
  console.log(JSON.stringify({ status: "passed", wsEvents: pageEvents.slice(0, 8), scriptResult: parsed.result }));
  fs.rmSync(root, { recursive: true, force: true });
} finally {
  for (const child of children) child.kill("SIGTERM");
  server?.close();
}
