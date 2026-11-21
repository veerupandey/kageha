import assert from "node:assert/strict";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { createWorkspaceKnowledgeFixture } from "./fixtures/workspace_knowledge.mjs";

let releaseStale;
let staleSeen;
const seen = new Promise((resolve) => (staleSeen = resolve));
const { root, state, records, until, start, stop, close, api, upload, session, turn, result } =
  await createWorkspaceKnowledgeFixture(async (intent) => {
    if (intent === "stale-live") {
      staleSeen();
      await new Promise((resolve) => (releaseStale = resolve));
    }
  });

try {
  await start();
  await api(
    "/api/knowledge-bases",
    "POST",
    { id: "notes", chunking: "hierarchical" },
    201,
  );
  await api("/api/knowledge-bases", "POST", { id: "secret" }, 201);
  await api("/api/knowledge-bases", "POST", { id: "agent-private" }, 400);
  await upload(
    "notes",
    "runbook.md",
    "# Recovery\nUse the violet checkpoint.\n## Ownership\nOperations owns rollback.",
  );
  await upload(
    "secret",
    "private.txt",
    "UNATTACHED_PRIVATE_WORKSPACE_DATA violet checkpoint",
  );
  await upload("notes", "unsupported.pdf", "%PDF fixture", 415);
  const list = await api("/api/knowledge-bases");
  assert.equal(list.items.length, 2);
  assert(list.items.every((b) => b.engine === "rust-lexical"));
  const source = await api("/api/knowledge-bases/notes/sources/runbook.md");
  await api(
    "/api/knowledge-bases/notes/sources/runbook.md",
    "PUT",
    { content: "wrong", expected_revision: 0 },
    409,
  );
  const chunks = await api("/api/knowledge-bases/notes/chunks?limit=1");
  assert.equal(chunks.items.length, 1);
  assert.equal(chunks.total, 2);
  assert(chunks.next_cursor);
  const page2 = await api(
    "/api/knowledge-bases/notes/chunks?limit=1&cursor=" + chunks.next_cursor,
  );
  assert.equal(page2.items[0].heading, "Recovery / Ownership");
  assert.equal(page2.next_cursor, null);
  assert(
    (await api("/api/knowledge-bases/notes/search?q=violet")).items[0]
      .sha256 === source.sha256,
  );
  assert(
    (
      await api("/api/knowledge-bases/notes/query", "POST", {
        query: "violet checkpoint",
      })
    ).answer.includes("violet"),
  );
  await api("/api/knowledge-bases/notes/sources/runbook.md", "PUT", {
    content:
      "# Recovery\nUse the violet checkpoint, updated.\n## Ownership\nOperations owns rollback.",
    expected_revision: source.revision,
  });
  await api(
    "/api/knowledge-bases/notes/chunks?limit=1&cursor=1&snapshot=" +
      encodeURIComponent(chunks.snapshot),
    "GET",
    undefined,
    409,
  );
  await api("/api/agents", "POST", {
    id: "extra",
    name: "Extra reader",
    knowledge: { inherit_workspace: true, extra_kb_ids: ["notes"] },
  });
  await api("/api/agents", "POST", {
    id: "private",
    name: "Private reader",
    knowledge: { inherit_workspace: false, extra_kb_ids: ["notes"] },
  });
  await api("/api/agents", "POST", {
    id: "worker",
    name: "Worker",
    knowledge: { inherit_workspace: true, extra_kb_ids: ["secret"] },
  });
  // Main sees every shared base. Use a specialist for explicit attachment scope.
  await api("/api/agents", "POST", {
    id: "scoped",
    name: "Scoped coordinator",
    knowledge: { inherit_workspace: true, extra_kb_ids: [] },
    tool_policy: { allow: ["knowledge_list", "knowledge_search", "read_file", "agent_spawn"] },
  });
  const scoped = await session("scoped");
  await turn(scoped, "query-notes", ["notes"]);
  assert(result("query-notes").includes("violet"));
  assert(!result("query-notes").includes("UNATTACHED_PRIVATE_WORKSPACE_DATA"));
  const count = records.length;
  await turn(scoped, "query-notes", ["notes"]);
  assert.equal(records.length, count);
  await api(
    "/api/chat/send",
    "POST",
    {
      session_id: scoped,
      client_request_id: "query-notes",
      message: "query-notes",
      knowledge_bases: ["secret"],
    },
    409,
  );
  await turn(scoped, "filter-secret", ["notes"]);
  assert(
    !result("filter-secret").includes("UNATTACHED_PRIVATE_WORKSPACE_DATA"),
  );
  assert(result("filter-secret").includes("outside"));
  await turn(scoped, "read-notes", ["notes"]);
  assert(result("read-notes").includes("violet"));
  await turn(scoped, "list-notes", ["notes"]);
  assert(result("list-notes").includes("notes"));
  assert(!result("list-notes").includes("secret"));
  const extra = await session("extra");
  await turn(extra, "extra-query");
  assert(result("extra-query").includes("violet"));
  const privateChat = await session("private");
  await turn(privateChat, "private-query", ["notes"]);
  assert.equal(JSON.parse(result("private-query")).hits.length, 0);
  await api(
    "/api/chat/send",
    "POST",
    {
      session_id: scoped,
      client_request_id: "forged-private",
      message: "forged-private",
      knowledge_bases: ["agent-private"],
    },
    400,
  );
  await turn(scoped, "delegate-notes", ["notes"]);
  const job = await until(() => {
    const db = new DatabaseSync(path.join(state, "native-chats.sqlite"), {
      readOnly: true,
    });
    const row = db
      .prepare("SELECT id,child_chat,state FROM ui_jobs WHERE parent_chat=?")
      .get(scoped);
    db.close();
    return row;
  });
  await until(async () =>
    ["succeeded", "failed"].includes(
      (await api("/api/jobs/" + job.id)).job.state,
    ),
  );
  assert(result("worker-query").includes("violet"));
  assert(!result("worker-query").includes("UNATTACHED_PRIVATE_WORKSPACE_DATA"));
  const db = new DatabaseSync(path.join(state, "native-chats.sqlite"), {
    readOnly: true,
  });
  const spec = JSON.parse(
    db
      .prepare(
        "SELECT spec FROM ui_run_specs WHERE chat_id=? AND request_id='job'",
      )
      .get(job.child_chat).spec,
  );
  db.close();
  assert.deepEqual(
    spec.knowledge_scope.shared.map((b) => b.id),
    ["notes"],
  );
  const stale = turn(scoped, "stale-live", ["notes"]);
  await seen;
  await api("/api/knowledge-bases/notes", "DELETE");
  await api("/api/knowledge-bases", "POST", { id: "notes" }, 201);
  await upload(
    "notes",
    "runbook.md",
    "NEW_GENERATION_MUST_NOT_LEAK violet checkpoint",
  );
  releaseStale();
  await stale;
  assert(!result("stale-live").includes("NEW_GENERATION_MUST_NOT_LEAK"));
  assert(/changed|unavailable/i.test(result("stale-live")));
  await turn(scoped, "new-generation", ["notes"]);
  assert(result("new-generation").includes("NEW_GENERATION_MUST_NOT_LEAK"));
  await stop();
  await start();
  assert.equal((await api("/api/knowledge-bases/notes")).generation, 2);
  assert(
    (
      await api("/api/knowledge-bases/notes/sources/runbook.md")
    ).content.includes("NEW_GENERATION"),
  );
  await api("/api/knowledge-bases/notes/sources/runbook.md", "DELETE");
  assert.equal(
    (await api("/api/knowledge-bases/notes/search?q=violet")).items.length,
    0,
  );
  console.log(
    JSON.stringify({
      passed: true,
      python_backend: false,
      shared_ui_crud: true,
      snapshot_paging: true,
      unsupported_ingest_rejected: true,
      workspace_pins: true,
      extra_kb_inheritance: true,
      private_mode: true,
      worker_scope_narrowing: true,
      immutable_retry_scope: true,
      generation_fencing: true,
      restart_and_deletions: true,
      owned_component_store: true,
      fixture: root,
    }),
  );
} finally {
  releaseStale?.();
  await close();
}
