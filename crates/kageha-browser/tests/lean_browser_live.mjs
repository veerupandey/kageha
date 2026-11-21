// Real Chromium E2E test for lean browser runtime:
// - headless_exec ephemeral BrowserContext pool (zero panel impact, cookie isolation across workspaces)
// - direct_exec on private profile (multi-statement/async JS, inline same-origin iframe, fill/click + nav settle)
// - dynamic signed-in Chromium CDP profile ("brave") preserving pre-existing user tabs
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { BrowserClient } from '../sdk/client.mjs';

const CHROMIUM = process.env.CHROMIUM_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const BIN = process.env.KAGEHA_BROWSER_BIN;
assert(BIN, 'Set KAGEHA_BROWSER_BIN');

const root = fs.mkdtempSync('/tmp/kageha-lean-live-');
const token = 'disposable-lean-browser-live-test-token';
fs.writeFileSync(root + '/token', token, { mode: 0o600 });

const site = http.createServer((req, res) => {
  res.setHeader('Content-Type', 'text/html; charset=utf-8');
  if (req.url === '/iframe') {
    res.end('<title>Inner Frame</title><button id="frame-btn" onclick="this.textContent=\'Frame Clicked\'">Inside Frame</button>');
  } else if (req.url === '/done') {
    res.end('<title>Done Page</title><h1 id="heading">Submitted OK</h1>');
  } else if (req.url === '/user-tab') {
    res.end('<title>User Personal Tab</title><p id="secret-note">Existing signed-in work</p>');
  } else {
    res.end(`<!doctype html>
      <title>Lean Fixture</title>
      <h1 id="title">Hello Lean</h1>
      <input id="name" placeholder="Your name" />
      <button id="go" onclick="location.href='/done'">Submit</button>
      <iframe name="child" src="/iframe"></iframe>
      <script>document.cookie = "site=loaded; path=/";</script>
    `);
  }
});
await new Promise(resolve => site.listen(0, '127.0.0.1', resolve));
const base = `http://127.0.0.1:${site.address().port}`;

async function freePort() {
  const probe = net.createServer().listen(0, '127.0.0.1');
  await once(probe, 'listening');
  const p = probe.address().port;
  await new Promise(resolve => probe.close(resolve));
  return p;
}

const httpPort = await freePort();
const bravePort = await freePort();
const braveProfile = root + '/brave-profile';
fs.mkdirSync(braveProfile, { recursive: true });

const daemon = spawn(
  BIN,
  [
    '--state-dir', root + '/state',
    '--instance-id', 'lean-live',
    '--application-id', 'fixture',
    '--standalone', 'on',
    '--chromium', CHROMIUM,
    '--http-listen', '127.0.0.1:' + httpPort,
    '--http-token-file', root + '/token',
  ],
  { stdio: ['ignore', 'ignore', 'pipe'] },
);
let daemonErr = '';
daemon.stderr.on('data', d => (daemonErr += d));

// Launch a second headless Chromium simulating an external signed-in Brave browser with an existing tab.
const externalChrome = spawn(
  CHROMIUM,
  [
    '--headless',
    '--no-first-run',
    '--no-default-browser-check',
    `--remote-debugging-port=${bravePort}`,
    '--remote-debugging-address=127.0.0.1',
    `--user-data-dir=${braveProfile}`,
    `${base}/user-tab`,
  ],
  { stdio: 'ignore' },
);

const sleep = ms => new Promise(r => setTimeout(r, ms));
const checked = reply => {
  assert.equal(reply.status, 'ok', JSON.stringify(reply));
  return reply.result;
};

const clientA = new BrowserClient({ baseUrl: `http://127.0.0.1:${httpPort}`, token, workspaceId: 'chat-a', clientId: 'agent' });
const clientB = new BrowserClient({ baseUrl: `http://127.0.0.1:${httpPort}`, token, workspaceId: 'chat-b', clientId: 'agent' });

try {
  for (let i = 0; ; i++) {
    try { await clientA.connect(); break; } catch {
      assert(i < 200 && daemon.exitCode === null, daemonErr);
      await sleep(50);
    }
  }
  await clientB.connect();

  assert(clientA.info.methods.includes('headless_exec'), 'headless_exec advertised');
  assert(clientA.info.methods.includes('direct_exec'), 'direct_exec advertised');

  // 1. Headless mode: observe with inline iframe + multi-statement/async JS + zero panel impact.
  const obs = checked(await clientA.call('headless_exec', { action: 'observe', url: base + '/' }));
  assert.equal(obs.title, 'Lean Fixture');
  assert(obs.controls.some(c => c.selector === '#name'), 'found main frame input');
  assert(obs.controls.some(c => c.selector === '#frame-btn' && c.in_iframe === 'child'), 'found inline same-origin iframe button');
  assert(Array.isArray(obs.frames) && obs.frames.length >= 1, 'child frames listed');

  // Multi-statement + async JS evaluation without needing manual IIFE wrapping.
  const jsRes = checked(await clientA.call('headless_exec', {
    action: 'run',
    js: 'document.cookie = "who=chatA; path=/"; const h = document.querySelector("#title").textContent; await Promise.resolve(); return { h, cookie: document.cookie };',
  }));
  assert.equal(jsRes.ok, true);
  assert.equal(jsRes.value.h, 'Hello Lean');
  assert(jsRes.value.cookie.includes('who=chatA'));

  // Parallel workspace B has completely isolated ephemeral BrowserContext cookies.
  checked(await clientB.call('headless_exec', { action: 'observe', url: base + '/' }));
  const jsB = checked(await clientB.call('headless_exec', { action: 'run', js: 'document.cookie' }));
  assert.equal(jsB.ok, true);
  assert(!String(jsB.value).includes('who=chatA'), 'ephemeral BrowserContext isolates cookies across chats');

  // Verify BrowserPanel private state was completely untouched by headless_exec.
  const selBefore = checked(await clientA.call('browser_selection'));
  assert.equal(selBefore.browser_id, null);
  assert.equal(selBefore.tabs.length, 0);

  // 2. Private mode direct_exec: zero observation_id ceremony, fill + click with nav settle.
  checked(await clientA.call('switch_profile', { profile: 'private', binding_id: selBefore.binding_id }));
  const opened = checked(await clientA.call('direct_exec', { action: 'tab', tab_op: 'open', url: base + '/' }));
  assert(opened.tab_handle);

  const fill = checked(await clientA.call('direct_exec', {
    action: 'run',
    input: { fill: { target: '#name', text: 'Ada Lovelace' } },
  }));
  assert.equal(fill.ok, true);
  assert.equal(fill.value, 'Ada Lovelace');

  const click = checked(await clientA.call('direct_exec', {
    action: 'run',
    input: { click: '#go' },
  }));
  assert.equal(click.ok, true);
  assert.equal(click.title, 'Done Page');
  assert(click.url.endsWith('/done'), `expected /done, got ${click.url}`);

  // 3. Dynamic signed-in Chromium CDP profile ("brave") preserving pre-existing user tabs.
  for (let i = 0; i < 100; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${bravePort}/json/version`);
      if (r.ok) break;
    } catch {}
    await sleep(50);
  }
  const selPriv = checked(await clientA.call('browser_selection'));
  checked(await clientA.call('switch_profile', {
    profile: 'brave',
    binding_id: selPriv.binding_id,
    consent: true,
    endpoint: `http://127.0.0.1:${bravePort}`,
  }));

  // Opening a new tab in signed-in Brave must NOT clobber the user's pre-existing /user-tab.
  const braveTab = checked(await clientA.call('direct_exec', { action: 'tab', tab_op: 'open', url: base + '/done' }));
  assert(braveTab.tab_handle);

  const userTabs = checked(await clientA.call('list_user_tabs'));
  const existingUserTab = userTabs.tabs.find(t => t.url.endsWith('/user-tab'));
  assert(existingUserTab, `pre-existing user tab preserved: ${JSON.stringify(userTabs)}`);

  // Explicitly targeting the user's existing tab adopts and observes it cleanly.
  const userObs = checked(await clientA.call('direct_exec', { action: 'observe', tab: existingUserTab.tabHandle }));
  assert.equal(userObs.title, 'User Personal Tab');
  assert(userObs.text.includes('Existing signed-in work'));

  console.log(JSON.stringify({
    passed: true,
    headlessIsolated: true,
    inlineIframeObserved: true,
    multiStatementAsyncJs: true,
    privateDirectFillClickSettle: true,
    dynamicBraveSignedInPreservedUserTab: true,
  }));
} finally {
  daemon.kill('SIGTERM');
  externalChrome.kill('SIGTERM');
  await sleep(300);
  if (daemon.exitCode === null && daemon.signalCode === null) daemon.kill('SIGKILL');
  if (externalChrome.exitCode === null && externalChrome.signalCode === null) externalChrome.kill('SIGKILL');
  await new Promise(resolve => site.close(resolve));
  fs.rmSync(root, { recursive: true, force: true });
}
