// Shared process/HTTP plumbing only; each suite owns its behavioral assertions.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import { spawn } from "node:child_process";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

export const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
export async function until(check, timeout = 15000, { retry = false, interval = 25 } = {}) {
  let last;
  for (const end = Date.now() + timeout; Date.now() < end; ) {
    try {
      const value = await check();
      if (value) return value;
    } catch (error) {
      if (!retry) throw error;
      last = error;
    }
    await pause(interval);
  }
  throw last || Error(`Acceptance timed out after ${timeout}ms`);
}

export function fixtureEnv(root, overrides = {}) {
  return { HOME: root, ...credentialFixture(root), ...isolatedModelFixture(root), ...overrides };
}
export const loopBinary = () => path.resolve(
  process.env.KAGEHA_LOOP_BIN || path.join(process.env.CARGO_TARGET_DIR || "target/migration-acceptance", "debug/kageha-loop"),
);

export async function listen(server) {
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      server.off("error", reject);
      resolve();
    });
  });
  return `http://127.0.0.1:${server.address().port}`;
}
export async function closeServer(server) {
  server.closeAllConnections();
  await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  if (server.fixtureError) throw server.fixtureError;
}
export function mockModel(records, answer) {
  const server = http.createServer(async (req, res) => {
    try {
      let text = "";
      for await (const chunk of req) text += chunk;
      const request = JSON.parse(text);
      records.push(request);
      const intent = request.messages.filter((m) => m.role === "user").at(-1)?.content || "";
      const message = await answer(request, intent);
      res.setHeader("Content-Type", "application/json");
      res.end(JSON.stringify({ choices: [{ message }] }));
    } catch (error) {
      server.fixtureError = error;
      res.writeHead(500).end(JSON.stringify({ error: String(error) }));
    }
  });
  return server;
}

export async function stopChild(child) {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  let timer;
  const exited = new Promise((resolve) => child.once("exit", resolve));
  child.kill("SIGTERM");
  timer = setTimeout(() => child.kill("SIGKILL"), 1000);
  try { await exited; } finally { clearTimeout(timer); }
}

export async function requestJson(base, token, route, { method = "GET", body, status = 200, timeout = 20000 } = {}) {
  const response = await fetch(base + route, {
    method,
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeout),
  });
  const text = await response.text();
  if (status !== null) assert.equal(response.status, status, text);
  return { status: response.status, data: text ? JSON.parse(text) : null };
}

export function createHost({ root, workspace = path.join(root, "workspace"), state = path.join(root, "state"), binary = loopBinary(), env, token = env?.KAGEHA_SERVER_TOKEN, args, tokenFile }) {
  let child, base, log = "";
  return {
    get child() { return child; },
    get log() { return log; },
    get base() { return base; },
    get token() { return token; },
    async start(serveRoot = workspace, serveState = state) {
      log = "";
      let spawnError;
      child = spawn(binary, args || ["serve", serveRoot, serveState, "127.0.0.1:0"], {
        cwd: root, env, stdio: ["ignore", "pipe", "pipe"],
      });
      child.once("error", (error) => { spawnError = error; });
      child.stdout.on("data", (chunk) => { log += chunk; });
      child.stderr.on("data", (chunk) => { log += chunk; });
      try {
        base = await until(() => {
          if (spawnError) throw spawnError;
          if (child.exitCode !== null || child.signalCode !== null) throw Error(log || "Host exited before listening");
          const match = log.match(/listening on (127\.0\.0\.1:\d+)/);
          return match && `http://${match[1]}`;
        });
        if (tokenFile) token = fs.readFileSync(tokenFile, "utf8").trim();
      } catch (error) {
        await stopChild(child);
        throw Error(`${error.message}\n${log}`);
      }
    },
    async stop() { await stopChild(child); },
    async api(route, method = "GET", body, status = 200) {
      return (await requestJson(base, token, route, { method, body, status })).data;
    },
  };
}

export function spawnLogged(root, children, binary, args, env) {
  const log = path.join(root, `${children.length}.log`), fd = fs.openSync(log, "a", 0o600);
  const child = spawn(binary, args, { env, stdio: ["ignore", fd, fd] });
  fs.closeSync(fd);
  child.once("error", (error) => fs.appendFileSync(log, String(error)));
  children.push(child);
  return log;
}
