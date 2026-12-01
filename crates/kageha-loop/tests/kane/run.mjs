import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs, { constants } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { startFixture } from "./fixture.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const repo = path.resolve(here, "../../../..");
const cargoTarget = path.resolve(process.env.CARGO_TARGET_DIR || path.join(repo, "target"));
const appBinary = path.resolve(process.env.KAGEHA_LOOP_BIN || path.join(cargoTarget, "debug/kageha-loop"));
const runtimeBinary = path.resolve(process.env.KAGEHA_RUNTIME_BIN || path.join(cargoTarget, "debug/kageha-runtime-service"));
const webui = path.resolve(process.env.KAGEHA_WEBUI_DIST || path.join(repo, "frontend/dist"));
const scenarios = new Map([
  ["stream_refresh", undefined],
  ["approval_refresh_allow", true],
  ["approval_refresh_deny", false],
]);

async function runKane(directory, testFile, url) {
  const stdout = await fs.open(path.join(directory, "kane.ndjson"), "w");
  const stderr = await fs.open(path.join(directory, "kane.log"), "w");
  try {
    const child = spawn("kane-cli", ["testmd", "run", testFile,
      "--override-start-url", url, "--agent", "--headless", "--timeout", "115", "--max-steps", "22",
      "--assertion-failure-mode", "stop", "--bug-detection", "off", "--no-adaptive-heal"],
    { cwd: directory, stdio: ["ignore", stdout.fd, stderr.fd], timeout: 180000 });
    return await new Promise((resolve, reject) => {
      child.once("error", reject);
      child.once("close", (code, signal) => resolve({ code, signal }));
    });
  } finally {
    await stdout.close();
    await stderr.close();
  }
}

function verify(evidence, fixture, approved) {
  const { proof, documents } = evidence;
  const before = proof.find(({ stage }) => stage === "before_reload");
  const after = proof.find(({ stage }) => stage === "completed");
  const reload = documents.find((document) => document.reload && document.sameSession);
  assert.deepEqual(evidence.errors, [], "fixture requests must succeed");
  assert.equal(evidence.submissions, 1, "the browser must submit exactly one turn");
  assert.equal(evidence.modelToolRequests, 1, "Kageha must run the scripted model action once");
  assert.deepEqual(evidence.userMessages, [fixture.prompt]);
  assert(before?.waiting && reload, "the browser must reload while the operation is pending");
  assert.equal(before.session, evidence.session);
  assert.equal(after?.navigation, "reload");
  assert.equal(after.session, evidence.session);
  assert.equal(after.matches, 1, "the completed reply must appear exactly once");
  assert.equal(evidence.pending, null);

  const expectedReply = fixture.replies[approved === false ? 1 : 0];
  assert.equal(after.reply, expectedReply);
  assert.deepEqual(evidence.assistantMessages, [expectedReply]);
  if (approved === undefined) {
    assert(reload.heldStream, "the model must still be streaming at reload");
    assert(evidence.finished && evidence.reconnects >= 1, "the reloaded browser must reconnect and finish");
    assert.deepEqual(after.fragments, [1, 1]);
    return;
  }

  const restored = proof.find(({ stage }) => stage === "restored");
  assert(reload.pending?.id && reload.pending?.turn, "the original approval must be pending at reload");
  assert.equal(restored?.navigation, "reload");
  assert.equal(restored.session, evidence.session);
  assert.deepEqual(before.pending, reload.pending);
  assert.deepEqual(restored.pending, reload.pending);
  assert.deepEqual([before.executions, reload.executions, restored.executions], [0, 0, 0]);
  assert.deepEqual(evidence.decisions, [{
    id: reload.pending.id, approved, scope: "once", pending: reload.pending, executions: 0, status: 200,
  }]);
  assert.equal(after.pending, null);
  assert.equal(after.executions, approved ? 1 : 0);
  assert.deepEqual(evidence.mutations, approved ? [fixture.marker] : []);
}

const selected = process.argv.slice(2);
if (selected.includes("--help")) {
  console.log("Usage: node crates/kageha-loop/tests/kane/run.mjs [" + [...scenarios.keys()].join(" | ") + "] …");
  process.exit(0);
}
for (const name of selected) assert(scenarios.has(name), "Unknown Kane scenario: " + name);
await Promise.all([
  fs.access(appBinary, constants.X_OK),
  fs.access(runtimeBinary, constants.X_OK),
  fs.access(path.join(webui, "index.html"), constants.R_OK),
]);

const artifactParent = path.join(cargoTarget, "kane-recovery");
await fs.mkdir(artifactParent, { recursive: true });
const artifactRoot = await fs.mkdtemp(path.join(artifactParent, "run-"));
console.log("Kane run artifacts: " + artifactRoot);

for (const name of new Set(selected.length ? selected : scenarios.keys())) {
  const approved = scenarios.get(name);
  const directory = path.join(artifactRoot, name);
  await fs.mkdir(directory);
  const testFile = name + "_test.md";
  await fs.copyFile(path.join(here, testFile), path.join(directory, testFile));
  const fixture = await startFixture({
    root: path.join(directory, "fixture"), appBinary, runtimeBinary, webui, streaming: approved === undefined,
  });
  console.log("Running " + name);
  try {
    const result = await runKane(directory, testFile, fixture.url);
    const evidence = await fixture.evidence();
    const evidencePath = path.join(directory, "verification.json");
    await fs.writeFile(evidencePath, JSON.stringify({ result, evidence }, null, 2) + "\n");
    assert.equal(result.code, 0, "Kane failed; see " + path.join(directory, "kane.log") + " and kane.ndjson");
    verify(evidence, fixture, approved);
    await fs.writeFile(evidencePath, JSON.stringify({ passed: true, result, evidence }, null, 2) + "\n");
    console.log("PASS " + name);
  } catch (error) {
    process.exitCode = 1;
    console.error("FAIL " + name + ": " + error.message);
  } finally {
    await fixture.close();
  }
}
