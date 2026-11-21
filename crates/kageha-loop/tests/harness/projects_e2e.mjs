import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createHost, fixtureEnv, loopBinary, until, listen, closeServer, mockModel } from "../shared_harness.mjs";
const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-projects-"));
const bin = loopBinary();
const state = path.join(root, "state"),
  workspace = path.join(root, "workspace"),
  empty = path.join(root, "empty");
fs.mkdirSync(workspace);
fs.mkdirSync(empty);
const requests = [];
const model = mockModel(requests, async (request, intent) => {
  const message = { role: "assistant", content: "Project fixture answered" };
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

try {
  await start();
  let p = (
    await api("/api/projects", "POST", {
      name: "Bare & Fair",
      description: "Project evidence",
      color: "emerald",
      expected_revision: 0,
    })
  ).project;
  assert.equal(p.id, "bare-fair");
  assert.equal(p.revision, 1);
  const chat = (await api("/api/sessions", "POST", { project: p.id }))
    .session_id;
  assert.equal((await api("/api/sessions/" + chat)).project_id, p.id);
  assert.equal(
    (await api("/api/projects?q=evidence")).projects[0].session_count,
    1,
  );
  await api(
    "/api/projects",
    "POST",
    { name: "Bare & Fair", description: "Stale write", expected_revision: 0 },
    409,
  );
  await api("/api/chat/send", "POST", {
    session_id: chat,
    client_request_id: "answer",
    message: "Retain this evidence",
  });
  await api("/api/sessions/" + chat + "/messages/0/tag", "POST", {
    project: p.id,
    tag: "reviewed",
  });
  let state = await api("/api/sessions/" + chat);
  assert.equal(state.tagged_turns["0"].tag, "reviewed");
  assert.equal(
    (await api("/api/projects")).projects[0].tagged_message_count,
    1,
  );
  await api(
    "/api/sessions/missing/project",
    "POST",
    { project: "Must not be created" },
    404,
  );
  await api(
    "/api/sessions/" + chat + "/messages/99/tag",
    "POST",
    { project: p.id },
    404,
  );
  await api("/api/sessions/" + chat + "/project", "POST", {
    project: "Kageha",
  });
  assert.equal((await api("/api/sessions/" + chat)).project.name, "Kageha");
  await stop();
  await start();
  state = await api("/api/sessions/" + chat);
  assert.equal(state.project_id, "kageha");
  assert.equal(state.tagged_turns["0"].tag, "reviewed");
  assert(state.messages.some((m) => m.text === "Project fixture answered"));
  const sessions = await api("/api/sessions");
  assert.equal(
    sessions.sessions.find((s) => s.session_id === chat).project_id,
    "kageha",
  );
  await api("/api/sessions/" + chat + "/project", "POST", { project: null });
  assert.equal((await api("/api/sessions/" + chat)).project_id, null);
  await api("/api/sessions/" + chat + "/messages/0/tag", "POST", {
    project: "",
  });
  assert.equal(
    (await api("/api/projects?q=bare")).projects[0].tagged_message_count,
    0,
  );
  await api("/api/sessions/" + chat + "/project", "POST", {
    project: "kageha",
  });
  await api("/api/sessions/" + chat, "DELETE");
  assert.equal(
    (await api("/api/projects?q=kageha")).projects[0].session_count,
    0,
  );
  console.log(
    JSON.stringify({
      passed: true,
      python_backend: false,
      project_crud: true,
      chat_assignment: true,
      message_tags: true,
      counts: true,
      revision_conflicts: true,
      unknown_chat_isolation: true,
      restart_history_preserved: true,
    }),
  );
} finally {
  await stop();
  await closeServer(model);
}
