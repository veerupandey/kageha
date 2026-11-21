import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createHost, fixtureEnv, loopBinary, until, listen, closeServer, mockModel } from "../shared_harness.mjs";
const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-project-context-"));
const bin = loopBinary();
const state = path.join(root, "state"),
  workspace = path.join(root, "workspace"),
  empty = path.join(root, "empty");
fs.mkdirSync(workspace);
fs.mkdirSync(empty);
const requests = [];
let release, held;
const holding = new Promise((r) => (held = r));
const model = mockModel(requests, async (request, intent) => {
  let message = {
    role: "assistant",
    content: "Project context fixture answered",
  };
  if (intent === "held-turn" && request.messages.at(-1)?.role !== "tool") {
    held();
    await new Promise((r) => (release = r));
    message = {
      role: "assistant",
      content: null,
      tool_calls: [
        {
          id: "delegate-one",
          type: "function",
          function: {
            name: "agent_spawn",
            arguments: JSON.stringify({
              agent_id: "worker",
              objective: "child-fixture",
            }),
          },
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

fs.mkdirSync(path.join(workspace, ".kageha/rules"), { recursive: true });
fs.mkdirSync(path.join(workspace, ".kageha/commands"), { recursive: true });
fs.writeFileSync(path.join(workspace, "AGENTS.md"), "ORIGINAL_PROJECT_CONTEXT");
fs.writeFileSync(
  path.join(workspace, "CLAUDE.md"),
  "SECONDARY_SHOULD_NOT_DUPLICATE",
);
fs.writeFileSync(
  path.join(workspace, ".kageha/rules/rust.md"),
  "---\nglobs: ['*.rs']\n---\nRETAINED_RUST_RULE",
);
fs.writeFileSync(
  path.join(workspace, ".kageha/commands/check.md"),
  "EXPLICIT_RECIPE_BODY",
);
async function send(chat, id, message, status = 200) {
  return api(
    "/api/chat/send",
    "POST",
    { session_id: chat, client_request_id: id, message },
    status,
  );
}
const prompt = (r) =>
  JSON.stringify(r.messages.filter((m) => m.role === "system"));
try {
  await start();
  const inspection=await api("/api/project");assert.equal(inspection.brain.root_file,"AGENTS.md");assert(inspection.brain.rendered.includes("RETAINED_RUST_RULE"));
  const chat = (await api("/api/sessions", "POST", {})).session_id;
  await send(chat, "recipe", "/project:check evidence");
  const recipe = requests.find((r) =>
    r.messages.some(
      (m) => m.role === "user" && m.content === "/project:check evidence",
    ),
  );
  assert(prompt(recipe).includes("ORIGINAL_PROJECT_CONTEXT"));
  assert(prompt(recipe).includes("RETAINED_RUST_RULE"));
  assert(prompt(recipe).includes("EXPLICIT_RECIPE_BODY"));
  assert(!prompt(recipe).includes("SECONDARY_SHOULD_NOT_DUPLICATE"));
  await api("/api/agents", "POST", { id: "worker", name: "Context worker" });
  const other = (await api("/api/sessions", "POST", {})).session_id;
  const turn = send(other, "held", "held-turn");
  await holding;
  fs.writeFileSync(path.join(workspace, "AGENTS.md"), "NEW_PROJECT_CONTEXT");
  release();
  await turn;
  await until(() =>
    requests.some((r) =>
      r.messages.some(
        (m) => m.role === "user" && m.content === "child-fixture",
      ),
    ),
  );
  const child = requests.find((r) =>
    r.messages.some((m) => m.role === "user" && m.content === "child-fixture"),
  );
  assert(prompt(child).includes("ORIGINAL_PROJECT_CONTEXT"));
  assert(!prompt(child).includes("NEW_PROJECT_CONTEXT"));
  const count = requests.length;
  await send(chat, "recipe", "/project:check evidence");
  assert.equal(requests.length, count);
  const fresh = (await api("/api/sessions", "POST", {})).session_id;
  await send(fresh, "fresh", "fresh-context");
  assert(
    prompt(
      requests.find((r) =>
        r.messages.some(
          (m) => m.role === "user" && m.content === "fresh-context",
        ),
      ),
    ).includes("NEW_PROJECT_CONTEXT"),
  );
  await send(fresh, "missing", "/project:missing", 400);
  fs.unlinkSync(path.join(workspace, "AGENTS.md"));
  fs.symlinkSync("/etc/passwd", path.join(workspace, "AGENTS.md"));
  await send(fresh, "outside", "outside-context", 400);
  await stop();
  console.log(
    JSON.stringify({
      passed: true,
      python_backend: false,
      project_instruction_precedence: true,
      bounded_rule_context: true,
      explicit_recipe: true,
      immutable_retry_context: true,
      worker_inherits_original_context: true,
      new_turn_gets_updated_context: true,
      outside_instructions_denied: true,
    }),
  );
} finally {
  release?.();
  await stop();
  await closeServer(model);
}
