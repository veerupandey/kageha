import { credentialFixture } from './credential_fixture.mjs';
// Kill the actual harness between its adapter commit and runtime receipt publication.
// The backend gets no Python or Node executables in PATH.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import { spawn, execFileSync } from "node:child_process";
import { DatabaseSync } from "node:sqlite";
const binary =
  process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const root = fs.mkdtempSync("/tmp/kageha-supervision-");
const token = "disposable-supervision-test-token";
const pause = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn) {
  for (let end = Date.now() + 15000; Date.now() < end; ) {
    const v = await fn();
    if (v) return v;
    await pause(20);
  }
  throw Error("Condition timed out");
}
let child,
  base,
  release,
  requests = [],
  logs = [];
const fixture = http.createServer(async (req, res) => {
  let data = "";
  for await (const b of req) data += b;
  const value = JSON.parse(data);
  requests.push(value);
  const intent = value.messages
    .filter((m) => m.role === "user")
    .at(-1)?.content;
  const reply = (content) =>
    res.end(
      JSON.stringify({
        choices: [{ message: { role: "assistant", content } }],
      }),
    );
  if (
    intent === "hold for crash" ||
    intent === "hold for steering" ||
    intent === "hold for cancel"
  ) {
    release = () => {
      if (intent === "hold for steering")
        res.end(
          JSON.stringify({
            choices: [
              {
                message: {
                  role: "assistant",
                  content: null,
                  tool_calls: [
                    {
                      id: "obsolete-input",
                      type: "function",
                      function: {
                        name: "read_file",
                        arguments: JSON.stringify({ path: "obsolete.txt" }),
                      },
                    },
                  ],
                },
              },
            ],
          }),
        );
      else reply("Original result");
    };
    return;
  }
  const intentText = Array.isArray(intent)
    ? intent.filter((p) => p.type === "text").map((p) => p.text).join("\n")
    : String(intent ?? "");
  reply(
    intentText.includes("Use revised criteria") ? "Revised result" : "Continued result",
  );
});
await new Promise((r) => fixture.listen(0, "127.0.0.1", r));
async function start() {
  const log = path.join(root, `server-${logs.length}.log`);
  logs.push(log);
  child = spawn(
    binary,
    [
      "serve",
      path.join(root, "workspace"),
      path.join(root, "state"),
      "127.0.0.1:0",
    ],
    {
      env: {
        PATH: path.join(root, "bin"),
        ...credentialFixture(root),
        KAGEHA_SERVER_TOKEN: token,
        KAGEHA_MODEL: "fixture",
        KAGEHA_PROVIDER_URL: `http://127.0.0.1:${fixture.address().port}/chat/completions`,
      },
      stdio: ["ignore", fs.openSync(log, "a"), fs.openSync(log, "a")],
    },
  );
  base = await until(() => {
    if (child.exitCode !== null) throw Error(fs.readFileSync(log, "utf8"));
    const match = fs.readFileSync(log, "utf8").match(/listening on ([^\s]+)/);
    return match && "http://" + match[1];
  });
}
async function api(route, body, method) {
  const res = await fetch(base + route, {
    method: method || (body ? "POST" : "GET"),
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  const data = await res.json();
  assert.equal(res.status, 200, JSON.stringify(data));
  return data;
}
async function stop() {
  if (child && child.exitCode === null) {
    child.kill("SIGKILL");
    await new Promise((r) => child.once("exit", r));
  }
}

function verifyMigratedEffects() {
  const source = new DatabaseSync(path.join(root, "state/native-chats.sqlite"), { readOnly: true });
  const legacyTable = source.prepare("SELECT 1 FROM sqlite_schema WHERE name='ui_effects'").get();
  source.close();
  assert.equal(legacyTable, undefined);
  const runtime = new DatabaseSync(path.join(root, "state/components/runtime.sqlite"), { readOnly: true });
  const receipts = runtime.prepare("SELECT scope,state,result FROM effects WHERE id='legacy-fixture-call' ORDER BY scope").all();
  const erased = runtime.prepare("SELECT 1 FROM scope_tombstones WHERE scope='legacy-erased'").get();
  runtime.close();
  assert.deepEqual(receipts.map(row => [row.scope, row.state, row.result]), [
    ["legacy-completed", "completed", '{"message":"Saved receipt"}'],
    ["legacy-unverified", "dispatched", null],
  ]);
  assert.ok(erased);
}

const legacyWorkers = [
  { id: "legacy-finished", state: "succeeded", result: { message: "Saved specialist result", chat_reply: { attachments: ["artifacts/result.md"] } } },
  { id: "legacy-unfinished", state: "running", checkpoint: true },
  { id: "legacy-committed", state: "running", receipt: { message: "Committed specialist receipt" } },
  { id: "legacy-imported", state: "running", journal: { message: "Already imported specialist receipt" } },
];

function seedLegacyWorkers(parent) {
  const source = new DatabaseSync(path.join(root, "state/native-chats.sqlite"));
  const runtime = new DatabaseSync(path.join(root, "state/components/runtime.sqlite"));
  try {
    for (const { id, state, result, receipt, journal, checkpoint } of legacyWorkers) {
      const child = "child-" + id;
      const turn = createHash("sha256").update(child + ":job").digest("hex").slice(0, 32);
      const objective = "Saved specialist request for " + id;
      source.prepare("INSERT INTO ui_sessions VALUES (?,?,1,1)").run(child, objective);
      source.prepare("INSERT INTO ui_internal_sessions VALUES (?)").run(child);
      source.prepare("INSERT INTO ui_jobs VALUES (?,?,?,?,?,?,4,2,?,?,1)").run(
        id, parent, child, "main", objective, state, result ? JSON.stringify(result) : null, id,
      );
      source.prepare("INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES (?,'job',?,'running')")
        .run(child, objective);
      if (receipt) {
        source.prepare("INSERT INTO ui_runtime_results VALUES (?,'completed',?)").run(turn, JSON.stringify(receipt));
      }
      if (checkpoint) {
        source.prepare("INSERT INTO ui_turn_checkpoints(turn_id,messages,calls,phase,updated) VALUES (?,'[]','[]','ready',2)").run(turn);
      }
      if (journal) {
        const record = {
          spec: { id, session: child, turn, request: "job", parent, parent_run: null, agent: "main", objective,
            depth: 1, input: { workspace: ".", messages: [], configuration: { legacy: true }, max_model_calls: 128 } },
          revision: 9, state: "succeeded", lease: null, completion: { state: "succeeded", result: journal }, cancel_requested: false,
        };
        runtime.prepare("INSERT INTO runs(id,session,depth,state,body,revision,published) VALUES (?,?,1,'succeeded',?,9,9)")
          .run(id, child, JSON.stringify(record));
      }
    }
  } finally {
    runtime.close();
    source.close();
  }
}

async function verifyLegacyWorkers() {
  const states = await Promise.all(legacyWorkers.map(({ id }) => api("/api/jobs/" + id)));
  const [finished, interrupted, committed, imported] = states.map(row => row.job);
  assert.equal(finished.state, "succeeded");
  assert.equal(finished.result.message, "Saved specialist result");
  assert.deepEqual(finished.result.chat_reply.attachments, ["artifacts/result.md"]);
  assert.equal(interrupted.state, "interrupted");
  assert.equal(interrupted.can_resume, false);
  assert.match(interrupted.resume_blocker, /no saved execution setup/);
  assert.equal(committed.state, "succeeded");
  assert.equal(committed.result.message, "Committed specialist receipt");
  assert.equal(imported.state, "succeeded");
  assert.equal(imported.result.message, "Already imported specialist receipt");
  const source = new DatabaseSync(path.join(root, "state/native-chats.sqlite"), { readOnly: true });
  try {
    const bound = source.prepare("SELECT state,projected_revision FROM ui_runtime_runs WHERE id=?");
    for (const { id } of legacyWorkers) {
      const binding = bound.get(id);
      assert.equal(binding?.state, "submitted");
      assert(binding.projected_revision > 0);
    }
  } finally {
    source.close();
  }
  return states.map(({ job }) => job.revision);
}

let journal, native;
try {
  fs.mkdirSync(path.join(root, "workspace"));
  fs.mkdirSync(path.join(root, "bin"));
  fs.symlinkSync(
    execFileSync("/usr/bin/which", ["curl"], { encoding: "utf8" }).trim(),
    path.join(root, "bin/curl"),
  );
  fs.mkdirSync(path.join(root, "state"), { mode: 0o700 });
  {
    const source = new DatabaseSync(path.join(root, "state/native-chats.sqlite"));
    source.exec(`CREATE TABLE ui_effects(
      turn_id TEXT,call_id TEXT,digest TEXT,state TEXT,result TEXT,PRIMARY KEY(turn_id,call_id));
      INSERT INTO ui_effects VALUES
        ('legacy-completed','legacy-fixture-call','fixture','completed','{"message":"Saved receipt"}'),
        ('legacy-unverified','legacy-fixture-call','fixture','dispatched',NULL),
        ('legacy-erased','legacy-fixture-call','fixture','deleted',NULL);`);
    source.close();
  }
  await start();
  verifyMigratedEffects();
  const parent = (await api("/api/sessions", {})).session_id;
  await stop();
  seedLegacyWorkers(parent);
  await start();
  const originalWorkerRevisions = await verifyLegacyWorkers();
  assert.equal(requests.length, 0, "Historical adoption must not start a worker");
  const replay = await fetch(base + "/api/jobs/legacy-unfinished/resume", {
    method: "POST", headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: JSON.stringify({ confirmed: true, client_request_id: "legacy-resume" }),
  });
  assert.equal(replay.status, 409);
  assert.match((await replay.json()).error, /no saved execution setup/);
  const session = (await api("/api/sessions", {})).session_id;
  const send = (id, message) =>
    api("/api/chat/send", {
      session_id: session,
      client_request_id: id,
      message,
    });
  let response = send("steer", "hold for steering");
  await until(() => release);
  const active = await api(`/api/sessions/${session}`);
  const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=", "base64");
  const form = new FormData();
  form.append("file", new Blob([png], { type: "image/png" }), "steer.png");
  const upRes = await fetch(`${base}/api/sessions/${session}/upload`, { method: "POST", headers: { Authorization: `Bearer ${token}` }, body: form });
  assert.equal(upRes.status, 200);
  const uploaded = await upRes.json();
  const steering = {
    session_id: session,
    turn_id: active.active_turn.turn_id,
    message_id: "direction-one",
    message: "Use revised criteria",
    attachments: [uploaded.path],
  };
  await api("/api/chat/steer", steering);
  await api("/api/chat/steer", steering); // same key must not apply twice
  const reply = release;
  release = null;
  reply();
  const steered = await response;
  assert.equal(steered.status, "success", JSON.stringify(steered));
  let stored = await api(`/api/sessions/${session}`);
  assert.equal(stored.messages.at(-1).text, "Revised result");
  const steeredHistory = stored.messages.filter((m) => m.steering && m.text === "Use revised criteria");
  assert.equal(steeredHistory.length, 1);
  assert.deepEqual(steeredHistory[0].attachments, [uploaded.path]);
  assert(!JSON.stringify(stored.messages).includes("data:image/"), "UI history must not inline base64 images");
  assert.equal(
    requests.at(-1).messages.filter((m) => (typeof m.content === "string" ? m.content : JSON.stringify(m.content)).includes("Use revised criteria")).length,
    1,
  );
  assert(
    JSON.stringify(requests.at(-1).messages).includes(uploaded.path),
    "Steered attachment must reach provider request",
  );
  assert(
    !requests.some((r) => r.messages.some((m) => m.role === "tool")),
    "Obsolete tool request must not execute",
  );
  await send("followup", "Continue with that direction");
  assert(
    requests.at(-1).messages.some((m) => typeof m.content === "string" && m.content.includes("Use revised criteria") && m.content.includes(uploaded.path)),
    "Steering and attachment reference survive the turn boundary",
  );
  response = send("cancel", "hold for cancel");
  await until(() => release);
  const cancelTurn = (await api(`/api/sessions/${session}`)).active_turn
    .turn_id;
  assert.equal(
    (
      await api("/api/chat/cancel", {
        session_id: session,
        turn_id: cancelTurn,
      })
    ).cancelled,
    true,
  );
  await response;
  assert.equal(
    (await api(`/api/sessions/${session}`)).turns.at(-1).status,
    "cancelled",
  );
  release();
  release = null;
  response = send("crash", "hold for crash").catch(() => null);
  await until(() => release);
  journal = new DatabaseSync(
    path.join(root, "state/components/runtime.sqlite"),
  );
  native = new DatabaseSync(path.join(root, "state/native-chats.sqlite"));
  journal.exec("BEGIN IMMEDIATE");
  const crashReply = release;
  release = null;
  crashReply();
  await until(() =>
    native
      .prepare(
        "SELECT 1 FROM ui_runtime_results r JOIN native_chat_turns t ON r.turn=(SELECT json_extract(spec,'$.turn') FROM ui_runtime_runs WHERE json_extract(spec,'$.session')=t.chat_id AND json_extract(spec,'$.request')=t.request_id) WHERE t.request_id='crash'",
      )
      .get(),
  );
  assert.equal(
    journal
      .prepare(
        "SELECT state FROM runs WHERE json_extract(body,'$.spec.request')='crash'",
      )
      .get().state,
    "running",
  );
  await stop();
  journal.exec("ROLLBACK");
  journal.close();
  journal = null;
  native.close();
  native = null;
  await response;
  journal = new DatabaseSync(path.join(root, "state/components/runtime.sqlite"));
  assert.equal(journal.prepare("DELETE FROM runs WHERE id='legacy-finished'").run().changes, 1);
  journal.close();
  journal = null;
  const before = requests.length;
  await start();
  const restartedWorkerRevisions = await verifyLegacyWorkers();
  assert.deepEqual(restartedWorkerRevisions.slice(1), originalWorkerRevisions.slice(1));
  stored = await api(`/api/sessions/${session}`);
  assert.equal(stored.turns.at(-1).status, "success", JSON.stringify(stored));
  assert.equal(stored.messages.at(-1).text, "Original result");
  assert.equal(
    requests.length,
    before,
    "Recovered committed result must not call the model again",
  );
  await send("after-restart", "Continue after restart");
  assert(requests.at(-1).messages.some((m) => m.content === "Original result"));
  // Duplicate accepted request must return the existing result after restart.
  const count = requests.length;
  await send("crash", "hold for crash");
  assert.equal(requests.length, count);
  // An admitted run without a committed outcome or a usable checkpoint is interrupted.
  response = send("unknown", "hold for crash").catch(() => null);
  await until(() => release);
  const unknownRelease = release;
  release = null;
  await stop();
  await response;
  unknownRelease();
  native = new DatabaseSync(path.join(root, "state/native-chats.sqlite"));
  const checkpoint = native.prepare(`DELETE FROM ui_turn_checkpoints WHERE turn_id IN (
    SELECT json_extract(spec,'$.turn') FROM ui_runtime_runs WHERE json_extract(spec,'$.request')='unknown'
  )`).run();
  native.close();
  native = null;
  assert.equal(checkpoint.changes, 1, "The fixture must remove the waiting run's saved checkpoint");
  const unknownCalls = requests.length;
  await start();
  stored = await until(async () => {
    const snapshot = await api(`/api/sessions/${session}`);
    return snapshot.turns.at(-1)?.status !== "running" && snapshot;
  });
  assert.equal(stored.turns.at(-1).status, "interrupted");
  assert.equal(stored.active, false);
  assert.equal(requests.length, unknownCalls);
  await send("resumed", "Continue after interruption");
  verifyMigratedEffects();
  console.log(
    JSON.stringify({
      passed: true,
      python_backend: false,
      steering: "in-flight and retained",
      cancellation: "durable",
      crash: "saved result before receipt publication",
      replayed_model_calls: 0,
      unknown_execution: "interrupted without replay",
      legacy_effect_journal: "retired after verified migration",
      legacy_workers: "stored locally, read through Jobs, and recovered without replay",
      fixture: root,
    }),
  );
} catch (error) {
  console.error(error);
  for (const log of logs) console.error(fs.readFileSync(log, "utf8"));
  process.exitCode = 1;
} finally {
  if (journal) {
    try {
      journal.exec("ROLLBACK");
    } catch {}
    journal.close();
  }
  native?.close();
  await stop();
  fixture.closeAllConnections();
  await new Promise((r) => fixture.close(r));
}
