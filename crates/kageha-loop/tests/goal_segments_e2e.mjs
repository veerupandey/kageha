import { strict as assert } from "node:assert";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const directory = mkdtempSync(join(tmpdir(), "kageha-goal-segments-"));
const workspace = join(directory, "workspace");
const state = join(directory, "state");
const home = join(directory, "home");
mkdirSync(workspace);
mkdirSync(home);
writeFileSync(join(directory, "key"), randomBytes(32), { mode: 0o600 });

const sourceCount = 70;
const sourceIds = Array.from({ length: sourceCount }, (_, index) => index + 1);
const sourceName = index => `segment-source-${index}.txt`;
const sourceText = index => `Source ${index} verified with value ${index * 3 + 41}.`;
for (const index of sourceIds) writeFileSync(join(workspace, sourceName(index)), sourceText(index));

const objective = "Read all 70 numbered Goal segment sources in order, save the checked text, and report the final count.";
const reportPath = "outputs/goal-segment-report.txt";
const finalMessage = "Verified all 70 sources. The full report is saved.";
const expectedReport = sourceIds.map(sourceText).join("\n") + "\n";
const outcomes = [
  { id: "report", kind: "artifact", description: "Deliver the verified text from every source", verify: "The saved report contains all 70 exact source results in order." },
  { id: "count", kind: "answer", description: "Report the verified source count", verify: "The final reply reports the verified count of 70." },
];
const browserConstraints = { read_only_tabs: ["segment-fixture"] };
const sharedPolicy = { enabled: true, max_duration_seconds: 21_600, max_model_calls: 150 };
const expectedFirstSegmentCalls = 64;
const continuationNote = "Continue the active goal from the verified checkpoint.";

const providerAttempts = [];
const requestedReads = [];
let fixtureError;
let firstSuccessorInput;

function tool(name, args, id) {
  return { content: null, tool_calls: [{
    id, type: "function", function: { name, arguments: JSON.stringify(args) },
  }] };
}

function readResults(messages) {
  return messages.flatMap(message => {
    const match = /^segment-read-(\d+)$/.exec(message.tool_call_id ?? "");
    if (message.role !== "tool" || !match) return [];
    const index = Number(match[1]);
    assert.equal(message.content.trim(), sourceText(index), `read ${index} must return its source text`);
    return [index];
  });
}

function answerGoal(messages, tools) {
  const system = messages.filter(message => message.role === "system").map(message => message.content).join("\n");
  const continued = messages.some(message => message.role === "user" &&
    String(message.content).includes(continuationNote));
  const observed = readResults(messages);
  const last = messages.findLast(message => message.role === "tool");
  assert.ok(system.includes("Pursue the durable goal"), "every execution request must retain Goal mode");
  assert.ok(messages.some(message => message.role === "user" && message.content === objective));
  assert.ok(tools.some(item => item.function?.name === "goal_update"));
  assert.deepEqual(observed, sourceIds.slice(0, requestedReads.length), "restore every earlier source result before requesting another");
  providerAttempts.push({ continued, checked: observed.length });

  if (continued && !firstSuccessorInput) {
    firstSuccessorInput = { checked: observed.length, modelCalls: providerAttempts.length - 1 };
    assert.equal(firstSuccessorInput.modelCalls, expectedFirstSegmentCalls);
    assert(observed.length > 0 && observed.length < sourceCount);
    assert(system.includes("New task evidence was saved."));
  }
  if (system.includes("This is the final model call, so no tool will run.")) {
    assert.equal(continued, false, "only the first segment should reach its call boundary");
    assert(observed.length > 0 && observed.length < sourceCount);
    return { content: `Verified ${observed.length} of the 70 sources. The remaining source checks and report are unfinished.` };
  }
  if (last?.tool_call_id === "segment-complete") {
    assert.equal(JSON.parse(last.content).status, "completed");
    return { content: finalMessage };
  }
  if (last?.tool_call_id === "segment-attach") {
    assert.equal(JSON.parse(last.content).verified_reference, "workspace/" + reportPath);
    return tool("goal_update", { status: "completed", reason: "All 70 source reads and the report are verified." }, "segment-complete");
  }
  if (last?.tool_call_id === "segment-write") {
    assert.equal(JSON.parse(last.content).artifact_path, "workspace/" + reportPath);
    return tool("record_outcome_evidence", { outcome_id: "report", reference: "workspace/" + reportPath }, "segment-attach");
  }
  if (observed.length === sourceCount) {
    assert.equal(continued, true, "the initial segment cannot finish the original task");
    const exactResults = messages.filter(message => message.role === "tool" &&
      /^segment-read-\d+$/.test(message.tool_call_id ?? ""));
    return tool("write_file", {
      path: reportPath, content: exactResults.map(message => message.content.trim()).join("\n") + "\n",
    }, "segment-write");
  }
  if (!continued && !last) {
    return tool("record_required_outcomes", { outcomes }, "segment-contract");
  }
  if (last?.tool_call_id === "segment-contract") {
    assert.deepEqual(JSON.parse(last.content).accepted, outcomes.map(outcome => outcome.id));
  }
  const next = observed.length + 1;
  requestedReads.push(next);
  return tool("read_file", { path: sourceName(next) }, `segment-read-${next}`);
}

const provider = createServer(async (request, response) => {
  try {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    const { messages, tools = [] } = JSON.parse(Buffer.concat(chunks));
    const reflecting = messages.some(message => message.role === "system" && String(message.content)
      .includes("You review the journal of a request an autonomous agent has finished"));
    const reply = reflecting ? { content: '{"lessons":[]}' } : answerGoal(messages, tools);
    response.writeHead(200, { "Content-Type": "application/json" });
    response.end(JSON.stringify({ choices: [{
      message: { role: "assistant", ...reply }, finish_reason: reply.tool_calls ? "tool_calls" : "stop",
    }] }));
  } catch (error) {
    fixtureError ??= error;
    response.writeHead(500, { "Content-Type": "application/json" });
    response.end(JSON.stringify({ error: { message: error.message } }));
  }
});

const binary = process.env.KAGEHA_LOOP_BIN ??
  fileURLToPath(new URL("../../../target/debug/kageha-loop", import.meta.url));
const token = randomBytes(24).toString("hex");
await new Promise(resolve => provider.listen(0, "127.0.0.1", resolve));
const backend = spawn(binary, ["serve", workspace, state, "127.0.0.1:0"], {
  env: {
    HOME: home, PATH: process.env.PATH,
    ...isolatedModelFixture(directory),
    KAGEHA_SERVER_TOKEN: token,
    KAGEHA_CREDENTIAL_KEY_FILE: join(directory, "key"),
    KAGEHA_LEGACY_SESSIONS_DIR: join(directory, "no-legacy"),
    KAGEHA_PROVIDER_URL: `http://127.0.0.1:${provider.address().port}/v1/chat/completions`,
    KAGEHA_MODEL: "goal-segment-fixture",
  },
  stdio: ["ignore", "ignore", "pipe"],
});
let backendLog = "";
backend.stderr.on("data", chunk => { backendLog += chunk; });

async function until(label, check) {
  for (let attempt = 0; attempt < 200; attempt++) {
    if (fixtureError) throw fixtureError;
    const value = await check();
    if (value) return value;
    await sleep(50);
  }
  throw Error(`Timed out waiting for ${label}\n${backendLog}`);
}

try {
  const address = await until("backend", () => backendLog.match(/Rust chat service listening on (127\.0\.0\.1:\d+)/)?.[1]);
  function fetchLocal(path, body) {
    return fetch(`http://${address}${path}`, {
      method: body ? "POST" : "GET",
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body ? JSON.stringify(body) : undefined,
      signal: AbortSignal.timeout(5_000),
    });
  }
  async function api(path, body) {
    const response = await fetchLocal(path, body);
    const data = await response.json();
    assert.ok(response.ok, JSON.stringify(data));
    return data;
  }

  await api("/api/settings/persistence", sharedPolicy);
  const { session_id: chat } = await api("/api/sessions", {});
  const requestId = "goal-segment-root";
  await api("/api/chat/stream", {
    session_id: chat, client_request_id: requestId, agent_mode: "goal",
    browser_constraints: browserConstraints, event_stream: "session", message: objective,
  });
  const goal = await until("Goal completion", async () => {
    const { goal: value } = await api(`/api/sessions/${chat}/goal`);
    assert(!value || ["active", "completed"].includes(value.state), JSON.stringify(value));
    return value?.state === "completed" && value;
  });
  assert(firstSuccessorInput);
  assert.equal(goal.turns, 2);
  assert.equal(goal.objective, objective);
  assert.deepEqual(requestedReads, sourceIds);
  assert.equal(providerAttempts.filter(attempt => !attempt.continued).length, expectedFirstSegmentCalls);
  assert(providerAttempts.length > expectedFirstSegmentCalls);
  assert.equal(providerAttempts.at(-1).checked, sourceCount);

  const db = new DatabaseSync(join(state, "native-chats.sqlite"), { readOnly: true });
  try {
    const runs = db.prepare("SELECT id, spec FROM ui_runtime_runs WHERE json_extract(spec,'$.session')=?")
      .all(chat).map(row => ({ ...row, spec: JSON.parse(row.spec) }));
    assert.equal(runs.length, 2);
    const original = runs.find(run => run.spec.request === requestId);
    const successor = runs.find(run => run.id === goal.turn);
    assert.equal(goal.id, original.id);
    assert.notEqual(successor.id, original.id);
    assert.equal(successor.spec.input.configuration.resumed_from_turn, original.id);
    const statuses = db.prepare("SELECT status FROM native_chat_turns WHERE chat_id=? ORDER BY sequence").all(chat);
    assert.deepEqual(statuses.map(row => row.status), ["unverified", "completed"]);
    for (const run of runs) {
      assert.equal(run.spec.objective, objective);
      assert.equal(run.spec.input.configuration.agent_mode, "goal");
      assert.deepEqual(run.spec.input.configuration.browser_constraints.read_only_tabs, browserConstraints.read_only_tabs);
      assert.equal(run.spec.input.configuration.request_budget_id, original.id);
    }
    const getDocument = db.prepare("SELECT body FROM ui_documents WHERE kind=? AND id=?");
    assert.equal(JSON.parse(getDocument.get("task-scope", successor.id).body).root, original.id);
    const contract = JSON.parse(getDocument.get("task-completion", `${chat}/${original.id}`).body);
    const outcomeById = entries => Object.fromEntries(entries.map(({ id, kind, description, verify }) => [
      id, { kind, description, verify },
    ]));
    assert.deepEqual(outcomeById(contract.outcomes), outcomeById(outcomes));
    assert(contract.evidence.some(evidence => evidence.outcome_id === "report" && evidence.turn === successor.id));
    const budget = db.prepare("SELECT max_duration_ms, max_model_calls, used_model_calls FROM ui_request_budgets WHERE id=?").get(original.id);
    assert.equal(budget.max_duration_ms, sharedPolicy.max_duration_seconds * 1000);
    assert.equal(budget.max_model_calls, sharedPolicy.max_model_calls);
    assert.equal(budget.used_model_calls, providerAttempts.length);
    assert.equal(db.prepare("SELECT count(*) AS total FROM ui_request_budgets").get().total, 1);
    const cards = db.prepare(`SELECT turn_id, json_extract(payload,'$.id') AS id
      FROM ui_events WHERE chat_id=? AND event='tool_card' AND json_extract(payload,'$.status')='done'
      AND json_extract(payload,'$.name')='read_file' ORDER BY sequence`).all(chat);
    assert.deepEqual(cards.map(card => card.id), sourceIds.map(index => `segment-read-${index}`));
    assert.equal(cards.filter(card => card.turn_id === original.id).length, firstSuccessorInput.checked);
    const checkpoints = db.prepare(`SELECT json_extract(payload,'$.id') AS id
      FROM ui_events WHERE chat_id=? AND event='tool_card' AND json_extract(payload,'$.status')='done'
      AND json_extract(payload,'$.name')='goal_update' ORDER BY sequence`).all(chat);
    assert.deepEqual(checkpoints.map(card => card.id), ["segment-complete"]);
  } finally {
    db.close();
  }
  const report = await fetchLocal(`/api/sessions/${chat}/files/workspace/${reportPath}`);
  assert.equal(report.status, 200);
  assert.equal(await report.text(), expectedReport);
  assert((await api(`/api/sessions/${chat}`)).messages.some(message => message.text?.startsWith(finalMessage)));
  console.log(`PASS: ${providerAttempts.length} model calls across two Goal segments, 70 unique reads, one preserved request budget and a verified artifact.`);
} catch (error) {
  console.error("Provider attempts:", providerAttempts.length, "Requested reads:", requestedReads.length, backendLog);
  throw fixtureError ?? error;
} finally {
  if (backend.exitCode === null && backend.signalCode === null) {
    const exited = once(backend, "exit");
    backend.kill();
    await exited;
  }
  provider.closeAllConnections();
  provider.close();
  rmSync(directory, { recursive: true, force: true });
}
