import { strict as assert } from "node:assert";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const root = mkdtempSync(join(tmpdir(), "kageha-normal-plan-"));
const workspace = join(root, "workspace");
const home = join(root, "home");
mkdirSync(workspace);
mkdirSync(home);
const source = "Verified fixture value is 37.";
writeFileSync(join(workspace, "source.txt"), source);
writeFileSync(join(workspace, "confirmation.txt"), "Independently confirmed fixture value is 37.");
writeFileSync(join(root, "key"), randomBytes(32), { mode: 0o600 });
const binary = process.env.KAGEHA_LOOP_BIN ??
  fileURLToPath(new URL("../../../target/debug/kageha-loop", import.meta.url));
const token = randomBytes(24).toString("hex");
const requests = [];
const providerErrors = [];

function tool(name, args, id) {
  return { content: null, tool_calls: [{
    id, type: "function", function: { name, arguments: JSON.stringify(args) },
  }] };
}

const files = {
  normal: "normal-verification.txt",
  plan: "approved-plan.txt",
  declined: "declined-plan.txt",
  invalid: "planner-must-not-write.txt",
};

const planDraft = {
  objective: "Verify and deliver the fixture value",
  steps: [
    { id: "verify", title: "Read source", depends_on: [], acceptance_criteria: ["Source value read"] },
    { id: "deliver", title: "Confirm and save the verified value", depends_on: ["verify"], acceptance_criteria: ["The two sources agree and the verified value is saved"] },
  ],
  outcomes: [{ id: "result", text: "The verified value is saved", required: true }],
};

function normalReply(last) {
  switch (last.tool_call_id) {
    case "normal-outcomes":
      return tool("read_file", { path: "missing-fixture.txt" }, "normal-missing");
    case "normal-missing":
      assert.match(last.content, /missing|not found/i);
      return tool("read_file", { path: "source.txt" }, "normal-source");
    case "normal-source":
      assert.match(last.content, /Verified fixture value is 37/);
      return tool("write_file", { path: "outputs/" + files.normal, content: source }, "normal-write");
    case "normal-write":
      return tool("record_outcome_evidence", {
        outcome_id: "report", reference: JSON.parse(last.content).artifact_path,
      }, "normal-proof");
    case "normal-proof":
      assert.match(last.content, /verified_reference/);
      return { content: "The verified value is 37 and the report is saved." };
    default:
      return tool("record_required_outcomes", { outcomes: [{
        id: "report", kind: "artifact", description: "Deliver the verified value",
        verify: "A registered text artifact contains the source value.",
      }] }, "normal-outcomes");
  }
}

function planReply(last) {
  const complete = (step, evidence, revision, id, outcomeIds = []) => tool("task_plan_update", {
    step_id: step, status: "completed", evidence: [evidence],
    expected_revision: revision, outcome_ids: outcomeIds,
  }, id);
  switch (last.tool_call_id) {
    case "plan-source":
      assert.match(last.content, /Verified fixture value is 37/);
      return complete("deliver", "plan-source", 1, "plan-out-of-order", ["result"]);
    case "plan-out-of-order":
      assert.match(last.content, /dependencies first/);
      return complete("verify", "plan-source", 1, "plan-source-proof");
    case "plan-source-proof":
      assert.equal(JSON.parse(last.content).complete, false);
      return complete("deliver", "plan-source", 1, "plan-stale", ["result"]);
    case "plan-stale":
      assert.match(last.content, /"error_code":"plan_revision_conflict"/);
      assert.match(last.content, /"current_revision":2/);
      return tool("read_file", { path: "confirmation.txt" }, "plan-confirmation");
    case "plan-confirmation":
      assert.match(last.content, /Independently confirmed fixture value is 37/);
      return tool("write_file", { path: "outputs/" + files.plan, content: source }, "plan-write");
    case "plan-write":
      assert.match(last.content, /artifact_path/);
      return complete("deliver", "plan-write", 2, "plan-result-proof", ["result"]);
    case "plan-result-proof":
      assert.equal(JSON.parse(last.content).complete, true);
      return { content: "Both plan steps are verified. The two sources confirm the value is 37 and the report is saved." };
    default:
      return tool("read_file", { path: "source.txt" }, "plan-source");
  }
}

const provider = createServer(async (req, res) => {
  try {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const { messages, tools = [] } = JSON.parse(Buffer.concat(chunks));
    const userText = messages.filter(({ role }) => role === "user").map(({ content }) => content).join("\n");
    const fixture = Object.keys(files).find(name => userText.includes(`fixture:${name}.`));
    const system = messages.filter(({ role }) => role === "system").map(({ content }) => content).join("\n");
    const drafting = system.includes("Plan this task without executing it.");
    const approved = system.includes("Execute this approved plan.");
    let reply;
    if (system.includes("You review the journal of a request an autonomous agent has finished")) {
      reply = { content: '{"lessons":[]}' };
    } else {
      requests.push({ fixture, drafting, approved, toolNames: tools.map(t => t.function?.name) });
      assert.ok(fixture, "unexpected provider context: " + JSON.stringify(messages.map(({ role, content }) => [
        role, String(content).slice(0, 140),
      ])));
      assert.equal(system.includes("Pursue the durable goal"), false);
      if (drafting) {
        assert.equal(tools.length, 0, "draft planning must have no executable tools");
        assert.equal(approved, false);
        reply = fixture === "invalid"
          ? tool("write_file", { path: "outputs/" + files.invalid, content: "Must not exist" }, "invalid-write")
          : { content: JSON.stringify(planDraft) };
      } else if (fixture === "normal") {
        assert.equal(approved, false);
        assert.equal(tools.some(t => t.function?.name === "goal_update"), false);
        reply = normalReply(messages.at(-1));
      } else {
        assert.equal(fixture, "plan", "this fixture must never reach execution");
        assert.equal(approved, true);
        reply = planReply(messages.at(-1));
      }
    }
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ choices: [{
      message: { role: "assistant", ...reply },
      finish_reason: reply.tool_calls ? "tool_calls" : "stop",
    }] }));
  } catch (error) {
    providerErrors.push(error);
    res.writeHead(500, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ error: { message: error.message } }));
  }
});

await new Promise(resolve => provider.listen(0, "127.0.0.1", resolve));
const child = spawn(binary, ["serve", workspace, join(root, "state"), "127.0.0.1:0"], {
  env: {
    HOME: home,
    PATH: process.env.PATH,
    ...isolatedModelFixture(root),
    KAGEHA_SERVER_TOKEN: token,
    KAGEHA_CREDENTIAL_KEY_FILE: join(root, "key"),
    KAGEHA_LEGACY_SESSIONS_DIR: join(root, "no-legacy"),
    KAGEHA_PROVIDER_URL: `http://127.0.0.1:${provider.address().port}/v1/chat/completions`,
    KAGEHA_MODEL: "normal-plan-fixture",
  },
  stdio: ["ignore", "ignore", "pipe"],
});
let log = "";
child.stderr.on("data", chunk => { log += chunk; });

async function until(check) {
  for (let attempt = 0; attempt < 100; attempt++) {
    if (providerErrors.length > 0) throw providerErrors[0];
    const value = await check();
    if (value) return value;
    await sleep(100);
  }
  throw Error("Fixture timed out\n" + log + "\n" + JSON.stringify(requests));
}

try {
  const address = await until(() => log.match(/Rust chat service listening on (127\.0\.0\.1:\d+)/)?.[1]);
  async function fetchLocal(path, body) {
    return fetch(`http://${address}${path}`, {
      method: body ? "POST" : "GET",
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body ? JSON.stringify(body) : undefined,
      signal: AbortSignal.timeout(20_000),
    });
  }

  async function api(path, body) {
    const response = await fetchLocal(path, body);
    const data = await response.json();
    assert.ok(response.ok, JSON.stringify(data));
    return data;
  }

  const newChat = async () => (await api("/api/sessions", {})).session_id;
  const run = (chat, mode, fixture) => api("/api/chat/send", {
    session_id: chat, client_request_id: `guard-${fixture}`, agent_mode: mode,
    message: `Use the isolated fixture:${fixture}. Verify the value in source.txt and save it to outputs/${files[fixture]}.`,
  });
  const approval = chat => until(async () => (await api(`/api/sessions/${chat}`)).pending_approval);
  const artifact = (chat, fixture) => fetchLocal(`/api/sessions/${chat}/files/workspace/outputs/${files[fixture]}`);
  function assertDraftOnly(fixture) {
    const fixtureCalls = requests.filter(request => request.fixture === fixture);
    assert.ok(fixtureCalls.length > 0, "expected at least one draft call");
    assert.ok(fixtureCalls.every(request => request.drafting), "the executor must wait for approval");
  }

  const normal = await newChat();
  const report = await run(normal, "normal", "normal");
  assert.equal(report.status, "success");
  assert.match(report.message, /verified value is 37/i);
  const normalArtifact = await artifact(normal, "normal");
  assert.equal(normalArtifact.status, 200);
  assert.equal(await normalArtifact.text(), source);
  assert.equal((await api(`/api/sessions/${normal}/design`)).agent_mode, "normal");
  assert.equal((await api(`/api/sessions/${normal}/goal`)).goal, null);
  assert.equal(requests.filter(r => r.fixture === "normal").some(r => r.drafting), false);

  const declined = await newChat();
  const waiting = run(declined, "plan", "declined");
  const rejected = await approval(declined);
  assert.equal(rejected.action, "approve_plan");
  assert.equal((await api(`/api/permissions?session_id=${declined}`)).profile, "full");
  assert.equal((await artifact(declined, "declined")).status, 404);
  await api("/api/approvals", { approval_id: rejected.approval_id, approved: false });
  assert.match((await waiting).message, /plan was declined/i);
  assertDraftOnly("declined");
  assert.equal((await artifact(declined, "declined")).status, 404);

  const invalid = await newChat();
  const invalidRun = await run(invalid, "plan", "invalid");
  assert.notEqual(invalidRun.status, "success");
  assert.equal((await artifact(invalid, "invalid")).status, 404);
  assert.equal((await api(`/api/sessions/${invalid}/design`)).awaiting_build, false);
  assertDraftOnly("invalid");

  const planned = await newChat();
  const executing = run(planned, "plan", "plan");
  const build = await approval(planned);
  assert.equal(build.action, "approve_plan");
  assertDraftOnly("plan");
  assert.equal((await artifact(planned, "plan")).status, 404);
  await api("/api/approvals", { approval_id: build.approval_id, approved: true });
  const result = await executing;
  assert.equal(result.status, "success");
  assert.match(result.message, /sources confirm the value is 37/);
  const planArtifact = await artifact(planned, "plan");
  assert.equal(planArtifact.status, 200);
  assert.equal(await planArtifact.text(), source);
  const design = await api(`/api/sessions/${planned}/design`);
  assert.equal(design.revision, 3);
  assert.equal(design.todo_board.complete, true);
  assert.equal(design.todo_board.outcomes[0].done, true);
  assert.equal((await api(`/api/sessions/${planned}/goal`)).goal, null);
  assert.deepEqual(providerErrors, []);
  console.log("PASS: Normal source recovery and artifact proof; Plan tool-free drafting, approval, decline, dependency and revision fencing.");
} catch (error) {
  throw providerErrors[0] ?? error;
} finally {
  if (child.exitCode === null && child.signalCode === null) {
    const exited = new Promise(resolve => child.once("exit", resolve));
    child.kill();
    await exited;
  }
  provider.closeAllConnections();
  provider.close();
  rmSync(root, { recursive: true, force: true });
}
