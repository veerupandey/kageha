import { strict as assert } from 'node:assert';
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { credentialFixture } from './credential_fixture.mjs';
import { isolatedModelFixture } from './isolated_model_fixture.mjs';

const root = mkdtempSync(join(tmpdir(), 'kageha-goal-endurance-'));
const workspace = join(root, 'project');
const state = join(root, 'state');
const fixtureEnv = { ...credentialFixture(root), ...isolatedModelFixture(root) };
const token = randomBytes(24).toString('hex');
const binary = process.env.KAGEHA_LOOP_BIN
  || fileURLToPath(new URL('../../../target/debug/kageha-loop', import.meta.url));
const standalone = process.argv.includes('--standalone');
const runtimeBinary = process.env.KAGEHA_RUNTIME_BIN
  || fileURLToPath(new URL('../../../target/debug/kageha-runtime-service', import.meta.url));
const runtimeToken = join(root, 'runtime-token');
const hourMs = 3_600_000;
const elapsedActiveMs = 4 * hourMs;
const longPolicy = { enabled: true, max_duration_seconds: 21_600, max_model_calls: 256 };
const browserConstraints = {
  read_only_tabs: ['fixture-report'], read_script_tabs: ['fixture-report'], blocked_control_names: ['Save'],
};
const readCount = 12;
const restartAfter = 10;
const objective = 'Goal endurance fixture. Verify 12 separate source files and summarize the checked results.';
const duplicateObjective = 'Goal duplicate fixture. Verify the source and produce the still-required proof file.';
const budgetObjective = 'Goal capped fixture. Verify the source within the configured execution budget.';
const dispatchObjective = 'Goal dispatched fixture. Ask for the required edition choice.';
const answerText = 'All 12 independent source observations were confirmed.';
const sourceText = index => `Verified endurance source ${index}.`;
const seenReads = [];
let heldResponse;
let resumedInput;
let duplicateRejected = false;
let cappedCalls = 0;
let questionCalls = 0;
let backend;
let base;
let backendLog = '';
let fixtureError;
let runtime;
let runtimeBase;

mkdirSync(workspace);
mkdirSync(join(root, 'home'));
for (let index = 1; index <= readCount; index++) {
  writeFileSync(join(workspace, `source-${index}.txt`), sourceText(index));
}

function tool(name, args, id) {
  const fn = { name, arguments: JSON.stringify(args) };
  return { content: null, tool_calls: [{ id, type: 'function', function: fn }] };
}

function requiredProof(kind = 'artifact') {
  return tool('record_required_outcomes', { outcomes: [{
    id: 'proof', kind,
    description: kind === 'artifact' ? 'Deliver the verified proof file' : 'Summarize all verified sources',
    verify: kind === 'artifact' ? 'Check registered file evidence.' : 'Check all 12 sources and state the count.',
  }] }, 'register-proof');
}

function enduranceReply(messages, response) {
  const last = messages.at(-1);
  const sourceResults = messages.filter(message => /^source-\d+$/.test(message.tool_call_id ?? ''));
  const completed = sourceResults.length;
  if (last.tool_call_id === 'complete-goal') return { content: answerText };
  if (last.tool_call_id === `progress-${completed}`) {
    assert.equal(JSON.parse(last.content).status, 'progress');
    return { content: `Verified source ${completed}. Final verification is still in progress.` };
  }
  if (last.tool_call_id === `source-${completed}`) {
    assert.equal(last.content.trim(), sourceText(completed));
    return tool('goal_update', { status: 'progress', reason: `Verified source ${completed}.` }, `progress-${completed}`);
  }
  if (last.role !== 'tool' && completed === 0) return requiredProof('answer');
  if (completed === restartAfter && !heldResponse) {
    heldResponse = response;
    return null;
  }
  if (completed === restartAfter) {
    resumedInput = messages;
    const recoveryNote = standalone ? 'Continue the active goal from the verified checkpoint'
      : 'Continue this task from the saved checkpoint';
    assert(messages.some(message => String(message.content).includes(recoveryNote)));
    assert.deepEqual(sourceResults.map(message => message.content.trim()),
      Array.from({ length: restartAfter }, (_, index) => sourceText(index + 1)));
  }
  if (completed === readCount) {
    return tool('goal_update', { status: 'completed', reason: answerText }, 'complete-goal');
  }
  const next = completed + 1;
  seenReads.push(next);
  return tool('read_file', { path: `source-${next}.txt` }, `source-${next}`);
}

function duplicateReply(messages) {
  const last = messages.at(-1);
  switch (last.tool_call_id) {
    case 'register-proof':
      return tool('read_file', { path: 'source-1.txt' }, 'original-read');
    case 'original-read':
      return tool('goal_update', { status: 'progress', reason: 'The source is verified.' }, 'original-progress');
    case 'original-progress':
      assert.equal(JSON.parse(last.content).status, 'progress');
      return { content: 'The source is verified. The requested proof artifact remains incomplete.' };
    case 'duplicate-read':
      return tool('goal_update', { status: 'progress', reason: 'I read the same source again.' }, 'duplicate-progress');
    case 'duplicate-progress':
      assert.match(last.content, /no new verified task result/i);
      duplicateRejected = true;
      return { content: 'The proof artifact remains incomplete.' };
    default:
      if (messages.some(message => message.tool_call_id === 'duplicate-progress')) {
        return { content: 'The proof artifact remains incomplete.' };
      }
      return messages.some(message => message.tool_call_id === 'original-read')
        ? tool('read_file', { path: 'source-1.txt', refresh: true }, 'duplicate-read')
        : requiredProof();
  }
}

const provider = createServer(async (request, response) => {
  try {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    const { messages } = JSON.parse(Buffer.concat(chunks));
    const userMessages = messages.filter(message => message.role === 'user');
    const duplicate = userMessages.some(message => String(message.content).includes(duplicateObjective));
    const capped = userMessages.some(message => String(message.content).includes(budgetObjective));
    const dispatched = userMessages.some(message => String(message.content).includes(dispatchObjective));
    const isGoal = messages.some(message => String(message.content).includes('Pursue the durable goal'));
    let reply = { content: 'Goal endurance verification' };
    if (isGoal && capped) {
      cappedCalls++;
      reply = requiredProof('answer');
    } else if (isGoal && duplicate) {
      reply = duplicateReply(messages);
    } else if (isGoal && dispatched) {
      if (messages.at(-1).tool_call_id === 'register-proof') {
        questionCalls++;
        reply = tool('ask_human', { question: 'Which fixture edition should be used?' }, 'edition-question');
      } else {
        reply = requiredProof('answer');
      }
    } else if (isGoal) {
      assert(userMessages.some(message => String(message.content).includes(objective)));
      reply = enduranceReply(messages, response);
    }
    if (reply === null) return;
    response.setHeader('Content-Type', 'application/json');
    response.end(JSON.stringify({ choices: [{
      message: { role: 'assistant', ...reply }, finish_reason: reply.tool_calls ? 'tool_calls' : 'stop',
    }] }));
  } catch (error) {
    fixtureError ??= error;
    response.writeHead(500).end('Unexpected fixture conversation');
  }
});

provider.listen(0, '127.0.0.1');
await once(provider, 'listening');

function startBackend() {
  base = undefined;
  backend = spawn(binary, ['serve', workspace, state, '127.0.0.1:0'], {
    env: {
      HOME: join(root, 'home'), PATH: process.env.PATH,
      ...fixtureEnv,
      KAGEHA_SERVER_TOKEN: token, KAGEHA_LEGACY_SESSIONS_DIR: join(root, 'no-legacy'),
      KAGEHA_PROVIDER_URL: `http://127.0.0.1:${provider.address().port}/v1/chat/completions`,
      KAGEHA_MODEL: 'goal-endurance-fixture',
      ...(runtimeBase ? {
        KAGEHA_RUNTIME_SERVICE_URL: runtimeBase, KAGEHA_RUNTIME_SERVICE_TOKEN_FILE: runtimeToken,
      } : {}),
    },
    stdio: ['ignore', 'ignore', 'pipe'],
  });
  let startup = '';
  backend.stderr.on('data', chunk => {
    startup += chunk;
    backendLog += chunk;
    const address = startup.match(/Rust chat service listening on (127\.0\.0\.1:\d+)/)?.[1];
    if (address) base = `http://${address}`;
  });
}

async function stopProcess(child, signal = 'SIGTERM') {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, 'exit');
  child.kill(signal);
  await exited;
}

async function startRuntime() {
  const runtimeSecret = randomBytes(24).toString('hex');
  writeFileSync(runtimeToken, runtimeSecret, { mode: 0o600 });
  runtime = spawn(runtimeBinary, [
    'bridge', '--state', join(root, 'runtime'), '--token-file', runtimeToken, '--bind', '127.0.0.1:0',
  ], { env: { PATH: '' }, stdio: ['ignore', 'pipe', 'pipe'] });
  let log = '';
  const read = chunk => { log += chunk; };
  runtime.stderr.on('data', read);
  runtime.stdout.on('data', read);
  const address = await until('standalone runtime bridge', () => {
    if (runtime.exitCode !== null) throw Error(log);
    return log.match(/runtime bridge listening on (127\.0\.0\.1:\d+)/)?.[1];
  });
  runtimeBase = `http://${address}`;
  const response = await fetch(`${runtimeBase}/v1/info`, {
    headers: { Authorization: `Bearer ${runtimeSecret}` }, signal: AbortSignal.timeout(4_000),
  });
  assert(response.ok);
  const info = await response.json();
  assert.equal(info.mode, 'standalone-client-ports');
  assert.equal(info.pid, runtime.pid);
}

function journal(readOnly, query) {
  const db = new DatabaseSync(join(state, 'native-chats.sqlite'), { readOnly });
  try {
    return query(db);
  } finally {
    db.close();
  }
}

async function api(path, body) {
  assert(base, 'backend is not listening');
  const response = await fetch(base + path, {
    method: body ? 'POST' : 'GET',
    headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(8_000),
  });
  const data = await response.json();
  assert(response.ok, `${response.status} at ${path}: ${JSON.stringify(data)}`);
  return data;
}

async function until(label, check) {
  const deadline = Date.now() + 45_000;
  while (Date.now() < deadline) {
    if (fixtureError) throw fixtureError;
    try {
      const result = await check();
      if (result) return result;
    } catch (error) {
      const transientPollError = error.name === 'TimeoutError'
        || ['ECONNREFUSED', 'ECONNRESET', 'UND_ERR_SOCKET'].includes(error.cause?.code);
      if (!transientPollError) throw error;
    }
    await sleep(30);
  }
  throw Error(`Timed out waiting for ${label}\n${backendLog}`);
}

async function startSession(message) {
  const { session_id: chat } = await api('/api/sessions', {});
  await api('/api/chat/stream', {
    session_id: chat, client_request_id: randomBytes(12).toString('hex'),
    event_stream: 'session', agent_mode: 'goal', browser_constraints: browserConstraints, message,
  });
  return chat;
}

async function goal(chat) {
  return (await api(`/api/sessions/${chat}/goal`)).goal;
}

function budget(id) {
  return journal(true, db => db.prepare(`
    SELECT active_ms, max_duration_ms, used_model_calls, max_model_calls
    FROM ui_request_budgets WHERE id=?`).get(id));
}

try {
  if (standalone) await startRuntime();
  startBackend();
  await until('initial backend', () => base && api('/health'));
  await api('/api/settings/persistence', longPolicy);
  const chat = await startSession(objective);
  await until('provider request after ten verified checkpoints', () => heldResponse);
  const before = await goal(chat);
  assert.equal(before.state, 'active');
  assert.equal(before.turns, restartAfter + 1);
  assert.equal(before.objective, objective);
  const checkpoint = journal(true, db => db.prepare(`
    SELECT phase, step FROM ui_turn_checkpoints WHERE turn_id=?
  `).get(before.turn));
  assert.equal(checkpoint?.phase, 'ready');
  assert.equal(checkpoint?.step, 'model');
  const pinned = budget(before.id);
  assert.equal(pinned.max_duration_ms, 6 * hourMs);
  assert.equal(pinned.max_model_calls, longPolicy.max_model_calls);
  assert(pinned.used_model_calls > restartAfter);

  await stopProcess(backend, 'SIGKILL');
  heldResponse.destroy();
  // Advance the fixture's durable active-time journal instead of waiting four hours.
  // An additional three simulated hours of downtime makes the old wall deadline stale.
  journal(false, db => {
    const started = Date.now() - 7 * hourMs;
    const changed = db.prepare(`
      UPDATE ui_request_budgets SET active_ms=?, started_at_ms=?, deadline_ms=? WHERE id=?
    `).run(elapsedActiveMs, started, started + pinned.max_duration_ms, before.id).changes;
    assert.equal(changed, 1);
  });
  startBackend();
  await until('restarted backend', () => base && api('/health'));
  const complete = await until('durable Goal completion', async () => {
    const current = await goal(chat);
    assert(['active', 'completed'].includes(current?.state), JSON.stringify(current));
    return current?.state === 'completed' && current;
  });
  assert(resumedInput);
  assert.equal(complete.id, before.id);
  assert.equal(complete.objective, objective);
  const totalTurns = readCount + 1 + Number(standalone);
  assert.equal(complete.turns, totalTurns);
  assert.deepEqual(seenReads, Array.from({ length: readCount }, (_, index) => index + 1));
  const updated = budget(before.id);
  assert.equal(updated.max_model_calls, pinned.max_model_calls);
  assert.equal(updated.max_duration_ms, pinned.max_duration_ms);
  assert(updated.used_model_calls > pinned.used_model_calls);
  assert(updated.active_ms >= elapsedActiveMs && updated.active_ms < elapsedActiveMs + 30_000, JSON.stringify(updated));
  journal(true, db => {
    const runs = db.prepare(`
      SELECT r.id, r.spec, t.status FROM ui_runtime_runs r JOIN native_chat_turns t
      ON t.chat_id=json_extract(r.spec,'$.session') AND t.request_id=json_extract(r.spec,'$.request')
      WHERE t.chat_id=?
    `).all(chat);
    assert.equal(runs.length, totalTurns);
    if (standalone) {
      const interrupted = runs.find(run => run.id === before.turn);
      assert.equal(interrupted?.status, 'interrupted');
      assert.equal(runs.filter(run => run.status === 'interrupted').length, 1);
      const recovered = runs.filter(entry => JSON.parse(entry.spec).input.configuration.goal_restart_attempts === 1);
      assert.equal(recovered.length, 1);
      assert.notEqual(recovered[0].id, before.turn);
      const bridgeJournal = new DatabaseSync(join(root, 'runtime', 'turns.sqlite'), { readOnly: true });
      try {
        const bridgeRun = bridgeJournal.prepare('SELECT state FROM runs WHERE id=?');
        assert(['cancelled', 'interrupted'].includes(bridgeRun.get(before.turn)?.state));
        assert(bridgeRun.get(recovered[0].id));
      } finally {
        bridgeJournal.close();
      }
    }
    const taskScope = db.prepare("SELECT json_extract(body,'$.root') AS root FROM ui_documents WHERE kind='task-scope' AND id=?");
    for (const entry of runs) {
      const run = JSON.parse(entry.spec);
      assert.equal(run.input.configuration.request_budget_id, before.id);
      assert.equal(run.input.configuration.agent_mode, 'goal');
      assert.deepEqual(run.input.configuration.browser_constraints, browserConstraints);
      if (run.turn !== before.id) assert.equal(taskScope.get(run.turn)?.root, before.id);
    }
  });
  const detail = await api(`/api/sessions/${chat}`);
  assert(detail.messages.some(message => message.text === answerText));

  const duplicate = await startSession(duplicateObjective);
  const blocked = await until('duplicate-evidence stop', async () => {
    const current = await goal(duplicate);
    return current?.state === 'blocked' && current;
  });
  assert(duplicateRejected);
  assert.equal(blocked.turns, 2);
  assert.match(blocked.reason, /without new verified progress/i);

  await api('/api/settings/persistence', { ...longPolicy, max_model_calls: 1 });
  const capped = await startSession(budgetObjective);
  const exhausted = await until('user-set call budget exhaustion', async () => {
    const current = await goal(capped);
    return current?.state !== 'active' && current;
  });
  assert.equal(exhausted.turns, 1);
  const cap = budget(exhausted.id);
  assert.equal(cap.max_model_calls, 1);
  assert.equal(cap.used_model_calls, 1);
  assert.equal(cappedCalls, 1);
  assert.equal(exhausted.state, 'budget_limited', JSON.stringify(exhausted));
  assert.match(exhausted.reason, /execution budget/i);

  if (standalone) {
    await api('/api/settings/persistence', longPolicy);
    const dispatched = await startSession(dispatchObjective);
    const waiting = await until('dispatched human-input tool', () => journal(true, db => db.prepare(`
      SELECT q.turn FROM ui_questions q JOIN ui_turn_checkpoints c ON c.turn_id=q.turn
      WHERE q.chat=? AND q.response IS NULL AND c.step='tools_dispatched'
    `).get(dispatched)));
    assert.equal(questionCalls, 1);
    await stopProcess(backend, 'SIGKILL');
    startBackend();
    await until('backend restarted after tool dispatch', () => base && api('/health'));
    const paused = await until('dispatch remains fenced', async () => {
      const current = await goal(dispatched);
      return current?.state !== 'active' && current;
    });
    assert.equal(paused.state, 'paused', JSON.stringify(paused));
    assert.equal(paused.turns, 1);
    assert.equal(paused.turn, waiting.turn);
    assert.equal(questionCalls, 1);
  }

  console.log(`PASS (${standalone ? 'standalone runtime' : 'embedded runtime'}): Goal completed over ${totalTurns} turns with 4 simulated active hours, survived a forced host restart beyond the old wall deadline, rejected duplicate-only progress, and honored an explicit one-call budget.`);
  if (standalone) console.log('PASS: standalone restart left the dispatched human-input turn paused and did not replay it.');
} finally {
  await stopProcess(backend);
  await stopProcess(runtime);
  provider.closeAllConnections();
  await new Promise(resolve => provider.close(resolve));
  rmSync(root, { recursive: true, force: true });
}
