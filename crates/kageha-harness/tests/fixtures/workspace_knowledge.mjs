// Run shared and imported knowledge against separate disposable hosts.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import { spawn } from "node:child_process";
import { credentialFixture } from "../../../kageha-loop/tests/credential_fixture.mjs";
import { isolatedModelFixture } from "../../../kageha-loop/tests/isolated_model_fixture.mjs";

export async function createWorkspaceKnowledgeFixture(beforeTool) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-shared-knowledge-"));
  const bin = path.resolve(
    process.env.CARGO_TARGET_DIR || "target/migration-acceptance",
    "debug/kageha-loop",
  );
  const state = path.join(root, "state"),
    workspace = path.join(root, "workspace"),
    empty = path.join(root, "empty");
  fs.mkdirSync(workspace);
  fs.mkdirSync(empty);
  const records = [];
  let child, base;
  const model = http.createServer(async (req, res) => {
    let text = "";
    for await (const b of req) text += b;
    const request = JSON.parse(text);
    records.push(request);
    const intent =
      request.messages.filter((m) => m.role === "user").at(-1)?.content || "";
    let message = { role: "assistant", content: "Fixture completed" };
    if (request.messages.at(-1)?.role !== "tool") {
      await beforeTool?.(intent);
      const delegate = intent === "delegate-notes";
      const list = intent === "list-notes";
      const read = intent === "read-notes";
      const name = delegate
        ? "agent_spawn"
        : list
          ? "knowledge_list"
          : read
            ? "read_file"
            : "knowledge_search";
      const args = delegate
        ? { agent_id: "worker", objective: "worker-query" }
        : list
          ? {}
          : read
            ? { path: "knowledge-bases/notes/sources/runbook.md" }
            : {
                query: "violet checkpoint",
                ...(intent === "filter-secret" ? { kb_id: "secret" } : {}),
              };
      message = {
        role: "assistant",
        content: null,
        tool_calls: [
          {
            id: "call-" + intent,
            type: "function",
            function: { name, arguments: JSON.stringify(args) },
          },
        ],
      };
    }
    res.end(JSON.stringify({ choices: [{ message }] }));
  });
  await new Promise((r) => model.listen(0, "127.0.0.1", r));
  const token = "shared-knowledge-fixture-access-token";
  const env = {
    PATH: empty,
    HOME: root,
    ...credentialFixture(root),
    ...isolatedModelFixture(root),
    KAGEHA_SERVER_TOKEN: token,
    KAGEHA_LEGACY_SESSIONS_DIR: empty,
    KAGEHA_PROVIDER_URL: `http://127.0.0.1:${model.address().port}/v1/chat/completions`,
    KAGEHA_MODEL: "fixture",
  };
  async function until(check) {
    for (let end = Date.now() + 15000; Date.now() < end; ) {
      const value = await check();
      if (value) return value;
      await new Promise((r) => setTimeout(r, 25));
    }
    throw Error("Acceptance timed out");
  }
  async function start() {
    let log = "";
    child = spawn(bin, ["serve", workspace, state, "127.0.0.1:0"], {
      env,
      cwd: root,
      stdio: ["ignore", "pipe", "pipe"],
    });
    child.stdout.on("data", (b) => (log += b));
    child.stderr.on("data", (b) => (log += b));
    await until(() => {
      if (child.exitCode !== null) throw Error(log);
      const m = log.match(/listening on (127\.0\.0\.1:\d+)/);
      if (m) {
        base = "http://" + m[1];
        return true;
      }
    });
  }
  async function stop() {
    if (child && child.exitCode === null && child.signalCode === null) {
      const exited = new Promise((r) => child.once("exit", r));
      child.kill("SIGTERM");
      await exited;
    }
  }
  async function api(route, method = "GET", body, status = 200) {
    const response = await fetch(base + route, {
      method,
      headers: {
        Authorization: "Bearer " + token,
        "Content-Type": "application/json",
      },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(20000),
    });
    const text = await response.text();
    assert.equal(response.status, status, text);
    return text ? JSON.parse(text) : null;
  }
  async function upload(id, name, text, status = 200) {
    const form = new FormData();
    form.append("file", new Blob([text]), name);
    const response = await fetch(
      base + "/api/knowledge-bases/" + id + "/upload",
      {
        method: "POST",
        headers: { Authorization: "Bearer " + token },
        body: form,
      },
    );
    assert.equal(response.status, status, await response.text());
  }
  async function session(persona_id = "main") {
    return (await api("/api/sessions", "POST", { persona_id })).session_id;
  }
  async function turn(id, intent, knowledge_bases = []) {
    return api("/api/chat/send", "POST", {
      session_id: id,
      client_request_id: intent,
      message: intent,
      knowledge_bases,
    });
  }
  function result(intent) {
    const request = records
      .filter((r) =>
        r.messages.some((m) => m.role === "user" && m.content === intent),
      )
      .at(-1);
    return (
      request.messages.filter((m) => m.role === "tool").at(-1)?.content || ""
    );
  }
  async function close() {
    await stop();
    model.closeAllConnections();
    await new Promise((r) => model.close(r));
  }
  return {
    root, bin, state, workspace, env, records, until, start, stop, close,
    api, upload, session, turn, result,
  };
}
