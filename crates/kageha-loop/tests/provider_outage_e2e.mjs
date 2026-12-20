// Exercise actual model retry timers against a loopback provider. Restore the
// provider only after the service has journaled a new recovery turn.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { fixtureEnv, createHost, listen, closeServer, until } from './shared_harness.mjs';
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kg-outage-'));
fs.mkdirSync(root + '/workspace');
let db,
  failures = 0,
  successes = 0;
const server = http.createServer(async (req, res) => {
  let text = '';
  for await (const chunk of req) text += chunk;
  const chat = JSON.parse(text).tools?.length;
  if (chat && !db.prepare("select 1 from native_chat_turns where request_id like 'recover-%'").get()) {
    failures++;
    res.writeHead(503, { 'content-type': 'application/json' }).end('{"error":{"code":"unavailable"}}');
    return;
  }
  if (chat) successes++;
  res
    .writeHead(200, { 'content-type': 'application/json' })
    .end(
      JSON.stringify({
        choices: [{ message: { role: 'assistant', content: chat ? 'service restored' : '{}' } }],
      }),
    );
});
const env = fixtureEnv(root, {
  PATH: process.env.PATH,
  KAGEHA_SERVER_TOKEN: crypto.randomUUID(),
  KAGEHA_MODEL: 'fixture',
  KAGEHA_PROVIDER_URL: (await listen(server)) + '/v1/chat/completions',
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
    max_model_calls: 24,
    max_duration_seconds: 3600,
    route_limits: { codex: 0, loopback: 24, remote: 0 },
  });
  const session_id = (await host.api('/api/sessions', 'POST', {})).session_id;
  const body = {
    session_id,
    client_request_id: 'outage',
    execution_mode: 'persistent',
    message: 'Report service readiness',
  };
  await host.api('/api/chat/stream', 'POST', { ...body, event_stream: 'session' });
  await until(() => !db.prepare("select 1 from native_chat_turns where status='running'").get(), 150000, {
    interval: 300,
  });
  const result = await host.api('/api/chat/send', 'POST', body);
  assert.equal(result.message, 'service restored');
  assert(failures > 0);
  assert.equal(successes, 1);
  assert.equal(db.prepare('select count(*) n from ui_request_budgets').get().n, 1);
  console.log('Recovered after', failures, 'HTTP 503 responses with one successful call');
} catch (e) {
  console.error(
    db?.prepare('select status,substr(result,1,500) from ui_runtime_results').all(),
    failures,
    successes,
  );
  throw e;
} finally {
  db?.close();
  await host.stop();
  await closeServer(server);
  fs.rmSync(root, { recursive: true, force: true });
}
