import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { DatabaseSync } from "node:sqlite";
import { createWorkspaceKnowledgeFixture } from "./fixtures/workspace_knowledge.mjs";

const { root, bin, state, workspace, env, start, stop, close, api, upload, session, turn, result } =
  await createWorkspaceKnowledgeFixture();

const source = path.join(root, "legacy-knowledge"),
  kb = path.join(source, "runbooks");
fs.mkdirSync(path.join(kb, "raw"), { recursive: true });
fs.writeFileSync(
  path.join(kb, "manifest.yaml"),
  JSON.stringify({
    id: "runbooks",
    engine: "zvec",
    chunking: "hierarchical",
    sources: ["manual.pdf", "notes.md"],
  }),
);
fs.writeFileSync(path.join(kb, "raw", "manual.pdf"), "%PDF retained original");
fs.writeFileSync(path.join(kb, "raw", "notes.md"), "Legacy text source");
fs.writeFileSync(
  path.join(kb, "chunks.jsonl"),
  [
    {
      id: "pdf-17",
      source: "/old/machine/manual.pdf",
      text: "The violet checkpoint is the retained PDF rollback procedure",
      heading: "Recovery",
      parent_id: "pdf-parent",
    },
    {
      id: "md-18",
      source: "notes.md",
      text: "The violet checkpoint has written operator approval",
      heading: "Notes",
    },
    {
      id: "orphan",
      source: "removed.txt",
      text: "REMOVED_KNOWLEDGE_MUST_NOT_RETURN",
    },
  ]
    .map(JSON.stringify)
    .join("\n"),
);
fs.mkdirSync(path.join(source, "agent-private", "raw"), { recursive: true });
fs.writeFileSync(
  path.join(source, "agent-private", "manifest.yaml"),
  JSON.stringify({
    id: "agent-private",
    scope: "persona",
    persona_id: "private",
    sources: [],
  }),
);
function migrate(success = true) {
  const r = spawnSync(
    path.join(path.dirname(bin), "kageha"),
    [
      "migrate",
      "--legacy-workspace-knowledge",
      source,
      "--workspace",
      workspace,
      "--state-dir",
      state,
    ],
    { env, cwd: root, encoding: "utf8", timeout: 15000 },
  );
  if (success) {
    assert.equal(r.status, 0, r.stderr);
    return JSON.parse(r.stdout).report;
  }
  assert.notEqual(r.status, 0);
}
try {
  assert.equal(migrate().imported, 1);
  assert.equal(migrate().already_present, 1);
  const journalName = fs
    .readdirSync(state)
    .find((n) => n.startsWith("document-import-workspace-knowledge-v1-"));
  assert(journalName);
  const journal = new DatabaseSync(
    path.join(state, journalName, "migration.sqlite"),
  );
  journal.exec("UPDATE history_import_v1 SET state='prepared'");
  journal.close();
  assert.equal(migrate().imported, 1);
  await start();
  let list = await api("/api/knowledge-bases");
  assert.deepEqual(
    list.items.map((b) => b.id),
    ["runbooks"],
  );
  assert.equal(list.items[0].stats.chunks, 2);
  let hits = (await api("/api/knowledge-bases/runbooks/search?q=violet")).items;
  assert(hits.some((h) => h.id === "pdf-17"));
  assert(!JSON.stringify(hits).includes("REMOVED_KNOWLEDGE"));
  let chunks = (await api("/api/knowledge-bases/runbooks/chunks")).items;
  assert(chunks.some((c) => c.id === "pdf-17" && c.parent_id === "pdf-parent"));
  const id = await session();
  await turn(id, "migrated-search", ["runbooks"]);
  assert(result("migrated-search").includes("pdf-17"));
  await api("/api/knowledge-bases/runbooks/sources/notes.md", "PUT", {
    content: "New native operator edit",
  });
  await api("/api/knowledge-bases/runbooks/sources/manual.pdf", "DELETE");
  await upload("runbooks", "new.txt", "Native added source");
  await stop();
  assert.equal(migrate().already_present, 1);
  await start();
  assert(
    (
      await api("/api/knowledge-bases/runbooks/sources/notes.md")
    ).content.includes("New native"),
  );
  await api(
    "/api/knowledge-bases/runbooks/sources/manual.pdf",
    "GET",
    undefined,
    404,
  );
  assert(
    (await api("/api/knowledge-bases/runbooks")).sources.includes("new.txt"),
  );
  fs.renameSync(source, source + "-hidden");
  assert(
    (await api("/api/knowledge-bases/runbooks/search?q=native")).items.length >
      0,
  );
  fs.renameSync(source + "-hidden", source);
  await stop();
  fs.writeFileSync(path.join(kb, "raw", "notes.md"), "Changed original source");
  migrate(false);
  fs.writeFileSync(path.join(kb, "raw", "notes.md"), "Legacy text source");
  await start();
  await api("/api/knowledge-bases/runbooks", "DELETE");
  await stop();
  migrate();
  await start();
  await api("/api/knowledge-bases/runbooks", "GET", undefined, 404);
  await stop();
  const db = new DatabaseSync(
    path.join(state, "components", "knowledge", "knowledge.sqlite"),
  );
  db.exec(
    "UPDATE source_history SET body=X'626164' WHERE kb='runbooks' AND name='manual.pdf'",
  );
  db.close();
  migrate(false);
  console.log(
    JSON.stringify({
      passed: true,
      python_backend: false,
      workspace_knowledge_import: true,
      original_chunk_ids: true,
      binary_extraction_retained: true,
      lost_ack_recovery: true,
      native_edits_preserved: true,
      deleted_base_not_resurrected: true,
      private_stores_not_shared: true,
      source_independent: true,
      changed_source_and_tamper_rejected: true,
      fixture: root,
    }),
  );
} finally {
  await close();
}
