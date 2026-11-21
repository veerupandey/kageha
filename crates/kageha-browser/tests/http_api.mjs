// Run with KAGEHA_BROWSER_BIN=/absolute/binary node tests/http_api.mjs.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import net from 'node:net';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { randomBytes, randomUUID } from 'node:crypto';

const binary = process.env.KAGEHA_BROWSER_BIN;
assert(binary && path.isAbsolute(binary), 'Set KAGEHA_BROWSER_BIN');
const chromium = process.env.CHROMIUM_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kbr-http-'));
const token = randomBytes(32).toString('hex');
const tokenFile = path.join(root, 'http.token');
fs.writeFileSync(tokenFile, token, { mode: 0o600 });
const portProbe = net.createServer();
portProbe.listen(0, '127.0.0.1');
await once(portProbe, 'listening');
const port = portProbe.address().port;
await new Promise(resolve => portProbe.close(resolve));
const base = `http://127.0.0.1:${port}`;

const child = spawn(binary, [
  '--state-dir', path.join(root, 'state'),
  '--instance-id', 'http-test',
  '--application-id', 'independent-agent',
  '--chromium', chromium,
  '--standalone', 'on',
  '--http-listen', `127.0.0.1:${port}`,
  '--http-token-file', tokenFile,
], { stdio: ['ignore', 'ignore', 'pipe'] });
let stderr = '';
child.stderr.on('data', chunk => { stderr = (stderr + chunk).slice(-8192); });
const headers = { authorization: `Bearer ${token}`, connection: 'close' };

const page = http.createServer((req, res) => {
  res.setHeader('content-type', 'text/html');
  res.end('<title>Standalone HTTP API</title><label>Name <input id="name" value="Initial"></label><button id="go" onclick="document.querySelector(\'#out\').textContent=document.querySelector(\'#name\').value">Apply</button><p id="out"></p>');
});
page.listen(0, '127.0.0.1');
await once(page, 'listening');

try {
  const deadline = Date.now() + 5000;
  while (true) {
    try { if ((await fetch(base + '/health', { headers })).ok) break; } catch {}
    assert(child.exitCode === null, stderr);
    assert(Date.now() < deadline, 'HTTP startup timed out');
    await new Promise(r => setTimeout(r, 25));
  }
  assert.equal((await fetch(base + '/health')).status, 401);
  assert.equal((await fetch(base + '/health', { headers: { authorization: 'Bearer wrong-token' } })).status, 401);
  assert.equal((await fetch(base + '/health', { headers: { ...headers, origin: 'https://example.com' } })).status, 403);

  const info = await (await fetch(base + '/v1/info', { headers })).json();
  assert(info.service_epoch);
  assert(!info.methods.includes('shutdown'));

  async function rpc(method, params = {}, extra = {}) {
    const response = await fetch(base + '/v1/rpc', {
      method: 'POST',
      headers: { ...headers, 'content-type': 'application/json' },
      body: JSON.stringify({
        workspace_id: 'http-demo',
        client_id: 'agent-one',
        request_id: randomUUID(),
        service_epoch: info.service_epoch,
        method,
        params,
        ...extra,
      }),
    });
    return { status: response.status, body: await response.json() };
  }

  const stale = await rpc('health', {}, { service_epoch: 'wrong' });
  assert.equal(stale.body.status, 'error');
  assert.equal(stale.body.error.code, 'stale_service_epoch');

  const browser = await rpc('launch_browser');
  assert.equal(browser.status, 200, JSON.stringify(browser));
  const browser_id = browser.body.result.browser_id;
  const tab = (await rpc('direct_exec', { browser_id, action: 'tab', tab_op: 'open', url: `http://127.0.0.1:${page.address().port}/` })).body.result;
  assert(tab.tab_handle, JSON.stringify(tab));

  const obs = await rpc('direct_exec', { browser_id, target_id: tab.tab_handle, action: 'observe' });
  assert.equal(obs.status, 200, JSON.stringify(obs));
  assert.equal(obs.body.result.title, 'Standalone HTTP API');

  const js = await rpc('direct_exec', {
    browser_id,
    target_id: tab.tab_handle,
    action: 'run',
    js: 'document.querySelector("#name").value = "Updated"; document.querySelector("#go").click(); return document.querySelector("#out").textContent;',
  });
  assert.equal(js.status, 200, JSON.stringify(js));
  assert.equal(js.body.result.ok, true, JSON.stringify(js.body));
  assert.equal(js.body.result.value, 'Updated');

  assert.equal((await rpc('close_browser', { browser_id })).status, 200);
  console.log('Standalone HTTP API passed auth, origin check, epoch fencing, and lean direct_exec.');
} finally {
  if (child.exitCode === null) {
    child.kill('SIGINT');
    await Promise.race([once(child, 'exit'), new Promise(resolve => setTimeout(resolve, 2000))]);
    if (child.exitCode === null) child.kill('SIGKILL');
  }
  page.closeAllConnections();
  await new Promise(resolve => page.close(resolve));
  fs.rmSync(root, { recursive: true, force: true });
}
