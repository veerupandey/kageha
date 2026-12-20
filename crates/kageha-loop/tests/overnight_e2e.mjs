// No desktop or provider credentials. Interrupt the same request three times,
// then leave a prepared retry offline past its due time.
import assert from 'node:assert/strict';
import { once } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { fixtureEnv, createHost, mockModel, listen, closeServer, until, pause } from './shared_harness.mjs';

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kg-overnight-'));
fs.mkdirSync(root + '/workspace');
let calls = 0,
  db;
const model = mockModel([], async (req) => {
  if (!req.tools?.length) return { role: 'assistant', content: '{}' };
  calls++;
  if (calls === 1)
    return {
      role: 'assistant',
      content: null,
      tool_calls: [
        {
          id: 'read_once',
          type: 'function',
          function: { name: 'read_file', arguments: JSON.stringify({ path: 'test.txt' }) },
        },
      ],
    };
  assert(JSON.stringify(req.messages).includes('saved evidence'));
  if (calls < 5) return new Promise(() => {});
  return { role: 'assistant', content: 'verified after wake' };
});
const env = fixtureEnv(root, {
  PATH: process.env.PATH,
  KAGEHA_SERVER_TOKEN: crypto.randomUUID(),
  KAGEHA_MODEL: 'fixture',
  KAGEHA_PROVIDER_URL: (await listen(model)) + '/v1/chat/completions',
});
const host = createHost({
  root,
  env,
  binary: path.resolve(process.env.KAGEHA_LOOP_BIN || 'target/debug/kageha-loop'),
});
try {
  await host.start();
  db = new DatabaseSync(root + '/state/native-chats.sqlite', { readOnly: true });
  db.exec('pragma busy_timeout=3000');
  await host.api('/api/settings/persistence', 'POST', {
    enabled: true,
    max_model_calls: 12,
    max_duration_seconds: 3600,
    route_limits: { codex: 0, loopback: 12, remote: 0 },
  });
  const session_id = (await host.api('/api/sessions', 'POST', {})).session_id;
  const dir = path.join(root, 'state', 'sessions', session_id, 'workspace');
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  fs.writeFileSync(path.join(dir, 'test.txt'), 'saved evidence');
  const body = {
    session_id,
    client_request_id: 'offline-test',
    execution_mode: 'persistent',
    message: 'Review test.txt',
  };
  const accepted = await host.api('/api/chat/stream', 'POST', { ...body, event_stream: 'session' });
  assert.equal(accepted.status, 'accepted');
  for (let i = 1; i <= 3; i++) {
    await until(() => calls === 1 + i, 20000);
    const exited = once(host.child, 'exit');
    host.child.kill('SIGKILL');
    await exited;
    await host.start();
    const cfg = await until(() => {
      const row = db.prepare("select spec from ui_runtime_runs where state='prepared'").get();
      return row && JSON.parse(row.spec).input.configuration;
    });
    assert.equal(cfg.auto_recovery_resumes, i);
    assert.equal(cfg.request_budget_id, accepted.turn_id);
    if (i === 3) {
      await host.stop();
      await pause(Math.max(0, cfg.resume_not_before * 1000 - Date.now()) + 100);
      await host.start();
    }
  }
  await until(() => db.prepare("select 1 from native_chat_turns where status='completed'").get());
  assert.equal(calls, 5);
  assert.equal(db.prepare('select count(*) n from ui_request_budgets').get().n, 1);
  const response = await host.api('/api/chat/send', 'POST', body);
  assert.equal(response.message, 'verified after wake');
  assert.equal(calls, 5);
  for (const action of ['cancel', 'expire']) {
    calls = 0;
    const chat = (await host.api('/api/sessions', 'POST', {})).session_id;
    const folder = path.join(root, 'state', 'sessions', chat, 'workspace');
    fs.mkdirSync(folder, { recursive: true, mode: 0o700 });
    fs.writeFileSync(path.join(folder, 'test.txt'), 'saved evidence');
    const request = { ...body, session_id: chat, client_request_id: action };
    if (action === 'expire') request.stop_at_ms = Date.now() + 4000;
    const admission = await host.api('/api/chat/stream', 'POST', { ...request, event_stream: 'session' });
    await until(() => calls === 2);
    await host.api('/api/persistence/pause', 'POST', {});
    const exited = once(host.child, 'exit');
    host.child.kill('SIGKILL');
    await exited;
    await host.start();
    const status = await host.api('/api/persistence/status');
    assert.equal(status.paused, true);
    assert.equal(status.recovering, 1);
    assert(status.next_retry_at > 0);
    if (action === 'cancel') {
      assert.equal(
        (await host.api('/api/chat/cancel', 'POST', { session_id: chat, turn_id: admission.turn_id }))
          .cancelled,
        true,
      );
    } else {
      await pause(Math.max(0, request.stop_at_ms - Date.now()) + 200);
    }
    await host.api('/api/persistence/resume', 'POST', {});
    await until(() =>
      db
        .prepare("select 1 from native_chat_turns where chat_id=? and status in ('cancelled','unverified')")
        .get(chat),
    );
    const result = await host.api('/api/chat/send', 'POST', request);
    assert.equal(result.status, action === 'cancel' ? 'cancelled' : 'unverified');
    if (action === 'expire') assert.match(result.message, /explicit stop time/);
    assert.equal(calls, 2);
    console.log(action, 'prevented retry during backoff');
  }
  console.log(
    'Verified detached recovery, three crashes, overdue restart, one budget and original request replay',
  );
} catch (e) {
  console.error(host.log.slice(-500), db?.prepare('select status from native_chat_turns').all(), calls);
  throw e;
} finally {
  db?.close();
  await host.stop();
  await closeServer(model);
  fs.rmSync(root, { recursive: true, mode: 0o700, force: true });
}
