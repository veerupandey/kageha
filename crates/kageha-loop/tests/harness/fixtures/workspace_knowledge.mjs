// Run shared and imported knowledge against separate disposable hosts.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createHost, fixtureEnv, loopBinary, until, listen, closeServer, mockModel } from "../../shared_harness.mjs";

export async function createWorkspaceKnowledgeFixture(beforeTool) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-shared-knowledge-"));
  const bin = loopBinary();
  const state = path.join(root, "state"),
    workspace = path.join(root, "workspace"),
    empty = path.join(root, "empty");
  fs.mkdirSync(workspace);
  fs.mkdirSync(empty);
  const records = [];
  const model = mockModel(records, async (request, intent) => {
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
    return message;
  });
  await listen(model);
  const token = "shared-knowledge-fixture-access-token";
  const env = fixtureEnv(root, {
    PATH: empty,
    KAGEHA_SERVER_TOKEN: token,
    KAGEHA_PROVIDER_URL: `http://127.0.0.1:${model.address().port}/v1/chat/completions`,
    KAGEHA_MODEL: "fixture",
  });
  const host = createHost({ root, workspace, state, binary: bin, env });
  const { start, stop, api } = host;
  async function upload(id, name, text, status = 200) {
    const form = new FormData();
    form.append("file", new Blob([text]), name);
    const response = await fetch(
      host.base + "/api/knowledge-bases/" + id + "/upload",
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
    await closeServer(model);
  }
  return {
    root, bin, state, workspace, env, records, until, start, stop, close,
    api, upload, session, turn, result,
  };
}
