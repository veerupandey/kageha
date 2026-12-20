// A deterministic request that needs exactly one more call than Standard allows.
// No provider credentials or remote traffic.
import { strict as assert } from 'node:assert';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fixtureEnv, createHost, mockModel, listen, closeServer, requestJson } from './shared_harness.mjs';

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kageha-long-'));
fs.mkdirSync(root + '/workspace');
let calls = 0,
  deadline = 0;
const model = mockModel([], async (req) => {
  if (!req.tools?.length) return { role: 'assistant', content: '{}' };
  calls++;
  if (deadline) {
    await host.api('/api/persistence/pause', 'POST', {});
  }
  if (calls === 129) return { role: 'assistant', content: 'verified end' };
  return {
    role: 'assistant',
    content: null,
    tool_calls: [
      {
        id: 'read_' + calls,
        type: 'function',
        function: { name: 'read_file', arguments: JSON.stringify({ path: 'test.txt' }) },
      },
    ],
  };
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
  await host.api('/api/settings/persistence', 'POST', {
    enabled: true,
    max_model_calls: 130,
    max_duration_seconds: 3600,
    route_limits: { codex: 0, loopback: 130, remote: 0 },
  });
  await host.api('/api/persistence/pause', 'POST', {});
  await host.stop();
  await host.start();
  assert.equal((await host.api('/api/persistence/status')).paused, true);
  await host.api('/api/persistence/resume', 'POST', {});
  for (const mode of ['standard', 'persistent']) {
    const session_id = (await host.api('/api/sessions', 'POST', {})).session_id;
    const dir = path.join(root, 'state', 'sessions', session_id, 'workspace');
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    fs.writeFileSync(path.join(dir, 'test.txt'), 'fixture');
    calls = 0;
    const { data } = await requestJson(host.base, host.token, '/api/chat/send', {
      method: 'POST',
      body: {
        session_id,
        client_request_id: 'test-' + mode,
        execution_mode: mode,
        message: 'Review test.txt',
      },
      timeout: 180000,
    });
    console.log(mode, calls, data.status, data.message?.slice(0, 120));
    assert.equal(calls, mode === 'standard' ? 128 : 129);
    assert.equal(data.status, mode === 'standard' ? 'unverified' : 'success');
    assert.equal(data.message === 'verified end', mode === 'persistent');
  }
  const session_id = (await host.api('/api/sessions', 'POST', {})).session_id;
  calls = 0;
  deadline = Date.now() + 2000;
  const pending = host.api('/api/chat/send', 'POST', {
    session_id,
    client_request_id: 'stop-at',
    execution_mode: 'persistent',
    message: 'Review test.txt',
    stop_at_ms: deadline,
  });
  await new Promise((resolve) => setTimeout(resolve, Math.max(0, deadline - Date.now()) + 150));
  assert.equal((await host.api('/api/persistence/status')).paused, true);
  await host.api('/api/persistence/resume', 'POST', {});
  const data = await pending;
  console.log('deadline', calls, data.status, data.message?.slice(0, 120));
  assert.equal(calls, 1);
  assert.equal(data.status, 'unverified');
  assert.match(data.message, /explicit stop time/);
} finally {
  await host.stop();
  await closeServer(model);
  fs.rmSync(root, { recursive: true, force: true });
}
