// A briefly unreadable managed tab must recover on the same target. A renderer
// crash must leave the browser connected and the failed tab explicitly closable.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { randomUUID } from 'node:crypto';
const root = fs.mkdtempSync('/tmp/kbr-dead-');
const token = randomUUID();
fs.writeFileSync(path.join(root, 'token'), token, { mode: 0o600 });
const probe = net.createServer().listen(0, '127.0.0.1');
await once(probe, 'listening');
const port = probe.address().port;
await new Promise(resolve => probe.close(resolve));
let clicks = 0;
const site = http.createServer((req, res) => {
  if (req.url === '/clicked') {
    clicks++;
    return res.writeHead(204).end();
  }
  res.setHeader('content-type', 'text/html');
  res.end('<title>Fixture</title><button id="press" onclick="fetch(\'/clicked\')">Press</button>');
}).listen(0, '127.0.0.1');
await once(site, 'listening');
const chromium = process.env.CHROMIUM_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const state = path.join(root, 'browser');
const child = spawn(process.env.KAGEHA_BROWSER_BIN, ['--state-dir', state, '--instance-id', 'dead-tab',
  '--application-id', 'fixture', '--standalone', 'on', '--chromium', chromium,
  '--http-listen', `127.0.0.1:${port}`, '--http-token-file', path.join(root, 'token')], { stdio: ['ignore', 'ignore', 'pipe'] });
let errors = '';
child.stderr.on('data', data => errors += data);
const base = `http://127.0.0.1:${port}`;
const headers = { authorization: `Bearer ${token}`, 'content-type': 'application/json', connection: 'close' };
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
let external, relay, blockedTarget, lostAttaches = 0;
const connections = new Set();

// Keep CDP traffic intact except for attach requests to the selected tab.
// Reject those requests temporarily with the same CDP error as a renderer handoff.
function forwardCDP(client, actualPort) {
  const upstream = net.connect(actualPort, '127.0.0.1');
  client.setNoDelay(true);
  upstream.setNoDelay(true);
  connections.add(client);
  client.on('close', () => { connections.delete(client); upstream.destroy(); });
  client.on('error', () => upstream.destroy());
  upstream.on('close', () => client.destroy());
  upstream.on('error', () => client.destroy());
  upstream.pipe(client);
  let header = true, pending = Buffer.alloc(0);
  client.on('data', chunk => {
    pending = Buffer.concat([pending, chunk]);
    if (header) {
      const end = pending.indexOf('\r\n\r\n');
      if (end === -1) return;
      header = false;
      upstream.write(pending.subarray(0, end + 4));
      pending = pending.subarray(end + 4);
    }
    while (pending.length >= 2) {
      const kind = pending[0];
      const sizeCode = pending[1] & 0x7f;
      const extended = sizeCode === 126 ? 2 : sizeCode === 127 ? 8 : 0;
      const maskStart = 2 + extended;
      const payloadStart = maskStart + 4;
      if (pending.length < payloadStart) return;
      assert(pending[1] & 0x80, 'Client CDP frames must be masked');
      const size = sizeCode === 126 ? pending.readUInt16BE(2)
        : sizeCode === 127 ? Number(pending.readBigUInt64BE(2)) : sizeCode;
      const end = payloadStart + size;
      if (pending.length < end) return;
      let declinedId;
      if (blockedTarget && kind === 0x81) {
        const payload = Buffer.from(pending.subarray(payloadStart, end));
        for (let i = 0; i < payload.length; i++) payload[i] ^= pending[maskStart + (i % 4)];
        const message = JSON.parse(payload);
        if (message.method === 'Target.attachToTarget' && message.params?.targetId === blockedTarget) {
          declinedId = message.id;
        }
      }
      if (declinedId !== undefined) {
        lostAttaches++;
        const reply = Buffer.from(JSON.stringify({ id: declinedId, error: { code: -32000, message: 'Fixture renderer unavailable' } }));
        assert(reply.length < 126);
        client.write(Buffer.concat([Buffer.from([0x81, reply.length]), reply]));
      } else upstream.write(pending.subarray(0, end));
      pending = pending.subarray(end);
    }
  });
}

try {
  for (const deadline = Date.now() + 10000; ; ) {
    try { if ((await fetch(base + '/health', { headers })).ok) break; } catch {}
    assert(child.exitCode === null && Date.now() < deadline, errors);
    await pause(25);
  }
  const info = await (await fetch(base + '/v1/info', { headers })).json();
  const scope = { workspace_id: 'dead-tab', client_id: 'agent', service_epoch: info.service_epoch };
  let last = Date.now();
  const rpc = async (method, params = {}, authority = null, clientId = scope.client_id) => {
    const idle = Date.now() - last;
    const started = Date.now();
    try {
      return await (await fetch(base + '/v1/rpc', { method: 'POST', headers,
        body: JSON.stringify({ ...scope, client_id: clientId, request_id: randomUUID(), method, params, authority }) })).json();
    } finally {
      last = Date.now();
      if (process.env.KBR_TRACE) console.error(`${method}: idle ${idle} ms, took ${Date.now() - started} ms`);
    }
  };
  const profile = path.join(root, 'managed');
  external = spawn(chromium, ['--headless=new', '--no-first-run', '--no-default-browser-check',
    '--disable-background-networking', '--disable-component-update', '--disable-sync', '--disable-extensions',
    '--remote-debugging-port=0', `--user-data-dir=${profile}`, 'about:blank'],
  { stdio: 'ignore' });
  const endpointFile = path.join(profile, 'DevToolsActivePort');
  for (const deadline = Date.now() + 10000; !fs.existsSync(endpointFile); ) {
    assert(external.exitCode === null && Date.now() < deadline, 'Chromium must publish its test endpoint');
    await pause(25);
  }
  const [debugPort, debugPath] = fs.readFileSync(endpointFile, 'utf8').trim().split('\n');
  relay = net.createServer(socket => forwardCDP(socket, Number(debugPort))).listen(0, '127.0.0.1');
  await once(relay, 'listening');
  const endpoint = `ws://127.0.0.1:${relay.address().port}${debugPath}`;
  const ready = new WebSocket(endpoint);
  try {
    await once(ready, 'open', { signal: AbortSignal.timeout(5000) });
    const reply = once(ready, 'message', { signal: AbortSignal.timeout(5000) });
    ready.send(JSON.stringify({ id: 1, method: 'Browser.getVersion' }));
    assert(JSON.parse((await reply)[0].data).result?.product);
  } finally {
    ready.close();
  }
  const initial = await rpc('browser_selection');
  const launch = await rpc('switch_profile', { profile: 'comet', consent: true,
    binding_id: initial.result.binding_id, endpoint });
  assert.equal(launch.status, 'ok', JSON.stringify(launch));
  const { browser_id } = (await rpc('browser_selection')).result;
  const url = `http://127.0.0.1:${site.address().port}/`;
  const sibling = await rpc('open_tab', { browser_id, url: `${url}?sibling` });
  assert.equal(sibling.status, 'ok', JSON.stringify(sibling));
  const opened = await rpc('open_tab', { browser_id, url });
  assert.equal(opened.status, 'ok', JSON.stringify(opened));
  const originalTab = { browser_id, target_id: opened.result.target_id };
  let before;
  for (const deadline = Date.now() + 10000; !before; ) {
    assert(Date.now() < deadline, 'The fixture document must be readable before injecting a fault');
    const {status, result} = await rpc('browser_selection');
    if (status === 'ok' && result.target_id === originalTab.target_id && result.document_id) {
      before = result;
    } else {
      if (result.tabs?.some(tab => tab.target_id === originalTab.target_id)) {
        await rpc('select_tab', { ...originalTab, binding_id: result.binding_id });
      }
      await pause(100);
    }
  }
  const observation = await rpc('observe_tab', { ...originalTab, compact: true });
  assert.equal(observation.status, 'ok', JSON.stringify(observation));
  const ref = observation.result.controls.find(control => control.id === 'press').ref;

  blockedTarget = originalTab.target_id;
  const unavailable = await rpc('browser_selection');
  blockedTarget = undefined;
  assert(lostAttaches >= 2, 'The selected renderer attach and its retry must both hit the fault');
  assert.equal(unavailable.status, 'ok', JSON.stringify(unavailable));
  assert.equal(unavailable.result.target_id, originalTab.target_id, 'A renderer read failure must retain the exact selected target');
  assert(!unavailable.result.document_id && !unavailable.result.viewport, 'The unreadable document must not be usable');
  assert.notEqual(unavailable.result.binding_id, before.binding_id);
  assert.deepEqual(unavailable.result.tabs.map(tab => tab.target_id).sort(),
    [sibling.result.target_id, originalTab.target_id].sort());

  let recovered;
  for (const deadline = Date.now() + 5000; !recovered; ) {
    assert(Date.now() < deadline, 'The same tab must become readable after the fault');
    const selected = await rpc('browser_selection');
    assert.equal(selected.status, 'ok', JSON.stringify(selected));
    assert.equal(selected.result.target_id, originalTab.target_id);
    if (selected.result.document_id) recovered = selected.result;
    else await pause(100);
  }
  assert.equal(recovered.document_id, before.document_id, 'Recovery must not reload the draft');
  const staleGrant = (await rpc('claim_control')).result;
  const stale = await rpc('click_observed', { ...originalTab,
    observation_id: observation.result.observation_id, target: ref }, staleGrant.authority);
  assert.equal(stale.status, 'error', JSON.stringify(stale));
  assert.equal(stale.error?.code, 'observation_stale', JSON.stringify(stale));
  assert.equal(stale.execution_phase, 'not_dispatched');
  assert.equal(clicks, 0, 'Old observations must not send input after recovery');

  const beforeTakeover = await rpc('query_tab', {
    selection: { ...originalTab, binding_id: recovered.binding_id }, selector: '#press',
  });
  assert.equal(beforeTakeover.status, 'ok', JSON.stringify(beforeTakeover));
  assert.equal((await rpc('release_control', {}, staleGrant.authority)).status, 'ok');
  const userId = `native-user-${scope.workspace_id}`;
  const user = await rpc('claim_control', {}, null, userId);
  assert.equal(user.status, 'ok', JSON.stringify(user));
  assert.equal((await rpc('release_control', {}, user.result.authority, userId)).status, 'ok');
  const agentAgain = await rpc('claim_control');
  assert.equal(agentAgain.status, 'ok', JSON.stringify(agentAgain));
  const oldRef = beforeTakeover.result.observation.controls.find(control => control.id === 'press').ref;
  const afterTakeover = await rpc('click_observed', { ...originalTab,
    observation_id: beforeTakeover.result.observation_id, target: oldRef }, agentAgain.result.authority);
  assert.equal(afterTakeover.error?.code, 'observation_stale', JSON.stringify(afterTakeover));
  assert.equal(afterTakeover.execution_phase, 'not_dispatched');
  assert.equal(clicks, 0);

  // Crash the selected tab's renderer through a separate debugging connection.
  const socket = new WebSocket(`ws://127.0.0.1:${debugPort}${debugPath}`);
  await once(socket, 'open');
  let nextId = 0;
  const pending = new Map();
  socket.addEventListener('message', event => {
    const message = JSON.parse(event.data);
    pending.get(message.id)?.(message);
  });
  const cdp = (method, params = {}, sessionId) => new Promise(resolve => {
    const id = ++nextId;
    pending.set(id, resolve);
    socket.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
  });
  const attached = await cdp('Target.attachToTarget', { targetId: opened.result.target_id, flatten: true });
  cdp('Page.crash', {}, attached.result.sessionId);
  await pause(500);
  socket.close();

  for (let attempt = 0; attempt < 3; attempt++) {
    const after = await rpc('browser_selection');
    assert.equal(after.status, 'ok', `selection read ${attempt} failed: ${JSON.stringify(after)}`);
    assert.equal(after.result.browser_id, browser_id, 'the browser must stay connected');
    const current = after.result.profiles.find(entry => entry.browser_id === browser_id);
    assert.equal(current.connected, true, 'the profile must not be reported disconnected');
    await pause(200);
  }
  const brokenSelection = (await rpc('browser_selection')).result;
  const grant = (await rpc('claim_control')).result;
  const closed = await rpc('close_tab', {binding_id: brokenSelection.binding_id, browser_id,
    target_id: opened.result.target_id}, grant.authority);
  assert.equal(closed.status, 'ok', JSON.stringify(closed));
  assert.equal(closed.result.closed, true, 'An unreadable owned tab can be explicitly closed');
  // The browser is usable: a new tab opens and becomes the selection.
  const next = await rpc('open_tab', { browser_id, url });
  assert.equal(next.status, 'ok', JSON.stringify(next));
  await pause(300);
  const nextSelection = await rpc('browser_selection');
  assert.equal(nextSelection.status, 'ok', JSON.stringify(nextSelection));
  assert.equal(nextSelection.result.target_id, next.result.target_id);
  assert.equal(clicks, 0);
  console.log('transient selected-tab recovery and explicit dead-tab close: ok');
} catch (error) {
  console.error('daemon exit code', child.exitCode, 'signal', child.signalCode, 'stderr:', errors.slice(-1500));
  throw error;
} finally {
  for (const connection of connections) connection.destroy();
  relay?.close();
  external?.kill('SIGTERM');
  child.kill('SIGTERM');
  site.close();
  await pause(300);
  fs.rmSync(root, { recursive: true, force: true });
}
