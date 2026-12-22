// Exercise an archive or macOS app as a new user without a paid provider.
import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { credentialFixture } from '../crates/kageha-loop/tests/credential_fixture.mjs';

const source = path.resolve(process.argv[2]);
const onMac = process.platform === 'darwin';
const macApp = source.endsWith('.app');
assert(!macApp || onMac, 'Run the macOS app check on macOS');
const home = fs.mkdtempSync(path.join(os.tmpdir(), 'kageha release '));
const bundle = macApp ? path.join(source, 'Contents', 'Resources') : path.join(home, path.basename(source, '.tar.gz'));
const appLauncher = path.join(source, 'Contents', 'MacOS', 'Kageha');
const reply = 'Your first Kageha chat is ready.';
const firstPrompt = 'Create a short getting-started checklist in first-run.md.';
const firstFile = 'outputs/first-run.md';
const checklist = '# Getting started\n\n- [ ] Connect a model\n- [ ] Open the Files panel\n';
let writeProposals = 0;
const provider = http.createServer(async (request, response) => {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  const payload = chunks.length ? JSON.parse(Buffer.concat(chunks)) : {};
  const messages = payload.messages ?? [];
  const promptIndex = messages.findLastIndex(message => message.role === 'user' && message.content === firstPrompt);
  const wantsFile = promptIndex >= 0 && payload.tools?.some(tool => tool.function?.name === 'write_file');
  const wroteFile = messages.slice(promptIndex + 1).some(message => message.role === 'tool' && message.tool_call_id === 'first-checklist');
  const message = wantsFile && !wroteFile ? {
    role: 'assistant', content: null, tool_calls: [{id: 'first-checklist', type: 'function', function: {
      name: 'write_file', arguments: JSON.stringify({path: firstFile, content: checklist}),
    }}],
  } : {role: 'assistant', content: reply};
  if (message.tool_calls) writeProposals++;
  response.writeHead(200, {'Content-Type': 'application/json'});
  response.end(JSON.stringify({choices: [{message}]}));
});
const env = {
  HOME: home,
  PATH: '/usr/bin:/bin',
  KAGEHA_WEBUI_PORT: '0',
  KAGEHA_NODE_BIN: process.execPath,
  KAGEHA_DISABLE_LOCAL_CODEX: '1',
};
if (macApp) {
  env.KAGEHA_RESOURCE_DIR = path.join(bundle, 'share', 'kageha');
  env.KAGEHA_APP_FOREGROUND = '1';
}
const testTls = process.env.KAGEHA_TEST_HTTPS === '1';
const gui = path.join(home, 'desktop fixtures');
const openedUrl = path.join(gui, 'opened-url');
const clipboard = path.join(gui, 'clipboard');
const desktopLauncher = onMac ? 'Start Kageha.command' : 'start';
const desktopArgs = onMac ? [] : ['open'];
const desktopEnv = {
  PATH: `${gui}:${env.PATH}`,
  WAYLAND_DISPLAY: 'kageha-test-display',
  KAGEHA_TEST_OPENED_URL: openedUrl,
  KAGEHA_TEST_CLIPBOARD: clipboard,
};
let child, done, appProcess, base, cookie, proxy, ca;

async function transport(url, options = {}) {
  if (!testTls) return fetch(url, options);
  const { body, headers, method, signal } = new Request(url, options);
  const payload = body ? Buffer.from(await new Response(body).arrayBuffer()) : undefined;
  const requestHeaders = Object.fromEntries(headers);
  if (payload) requestHeaders['content-length'] = payload.length;
  return new Promise((resolve, reject) => {
    const request = https.request(url, {method, headers: requestHeaders, ca,
      signal: options.signal ? signal : AbortSignal.timeout(15000)}, response => {
      const chunks = [];
      response.on('data', chunk => chunks.push(chunk));
      response.on('error', reject);
      response.on('end', () => resolve(new Response(Buffer.concat(chunks), {status:response.statusCode,headers:response.headers})));
    });
    request.on('error', reject);
    request.end(payload);
  });
}

async function startProxy(upstream) {
  const listener = http.createServer();
  listener.listen(0, '127.0.0.1');
  await once(listener, 'listening');
  const port = listener.address().port;
  await new Promise(resolve => listener.close(resolve));
  const proxyRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'kageha-nginx-'));
  const cert = path.join(proxyRoot, 'certificate.pem');
  const key = path.join(proxyRoot, 'key.pem');
  execFileSync('openssl',['req','-x509','-newkey','rsa:2048','-nodes','-days','1','-subj','/CN=127.0.0.1',
    '-addext','subjectAltName=IP:127.0.0.1','-out',cert,'-keyout',key],{stdio:'ignore'});
  ca = fs.readFileSync(cert);
  const template = fs.readFileSync(path.join(bundle, 'share/kageha/linux/kageha.nginx.conf'), 'utf8')
    .replace('listen 443 ssl;', `listen 127.0.0.1:${port} ssl;`)
    .replace('kageha.example.org','127.0.0.1')
    .replace('/etc/ssl/kageha/fullchain.pem',cert).replace('/etc/ssl/kageha/privkey.pem',key)
    .replace('127.0.0.1:8788',upstream);
  fs.writeFileSync(path.join(proxyRoot,'nginx.conf'), `pid nginx.pid; error_log stderr; events {} http {
    client_body_temp_path client_body; proxy_temp_path proxy_temp; fastcgi_temp_path fastcgi_temp;
    uwsgi_temp_path uwsgi_temp; scgi_temp_path scgi_temp; access_log off; ${template} }`);
  const nginx = process.env.KAGEHA_NGINX || 'nginx';
  const args = ['-p',proxyRoot,'-c','nginx.conf'];
  try {
    execFileSync(nginx,[...args,'-t'],{stdio:'pipe'});
    const worker = spawn(nginx,[...args,'-g','daemon off;'],{stdio:['ignore','ignore','inherit']});
    proxy = {worker,done:once(worker,'exit'),root:proxyRoot};
    const url = `https://127.0.0.1:${port}`;
    for (let i = 0; i < 60; i++) {
      try { if ((await transport(url + '/login')).ok) return url; } catch {}
      await sleep(50);
    }
    throw new Error('Packaged nginx HTTPS proxy failed to start');
  } catch (error) {
    if (!proxy) fs.rmSync(proxyRoot,{recursive:true,force:true});
    throw error;
  }
}
async function start({desktop = false, copyToken = desktop} = {}) {
  let log = '';
  const launchApp = macApp && desktop;
  const executable = launchApp ? appLauncher : path.join(bundle, desktop ? desktopLauncher : 'start');
  child = spawn(executable, desktop && !launchApp ? desktopArgs : [], {
    cwd: home, env: desktop ? {...env, ...desktopEnv} : env, stdio: ['ignore', 'pipe', 'pipe'], detached: true,
  });
  done = once(child, 'exit');
  appProcess = launchApp;
  for (const stream of [child.stdout, child.stderr]) stream.on('data', b => { log += b; });
  for (let i = 0; i < 400; i++) {
    const opened = desktop && fs.existsSync(openedUrl) ? fs.readFileSync(openedUrl, 'utf8') : '';
    const match = launchApp
      ? opened.match(/^http:\/\/(127\.0\.0\.1:\d+)\/$/)
      : log.match(/Rust chat service listening on (127\.0\.0\.1:\d+)/);
    const desktopReady = opened && (copyToken
      ? fs.existsSync(clipboard)
      : log.includes('To sign in, run ./start token'));
    if (match && (!desktop || desktopReady)) {
      const address = 'http://' + match[1];
      if (desktop) {
        assert.equal(opened, address + '/');
        const token = fs.readFileSync(path.join(home, '.kageha-local/state/server.token'), 'utf8').trim();
        if (copyToken) {
          const copied = fs.readFileSync(clipboard, 'utf8');
          if (copied.length < token.length) {
            await sleep(25);
            continue;
          }
          assert.ok(copied === token, 'Desktop launcher must copy the access token');
        } else {
          assert.ok(!fs.existsSync(clipboard), 'Desktop launcher must offer manual sign-in when clipboard copy fails');
        }
        assert.ok(!log.includes(token), 'Desktop launcher must keep the token out of startup output');
      }
      base = testTls ? await startProxy(match[1]) : address;
      return;
    }
    if (child.exitCode !== null || child.signalCode) break;
    await sleep(25);
  }
  throw Error('Release failed to start: ' + log);
}

function verifyBusyPort() {
  fs.rmSync(openedUrl);
  fs.rmSync(clipboard);
  const result = spawnSync(path.join(bundle, macApp ? 'start' : desktopLauncher), macApp ? ['open'] : desktopArgs, {
    cwd: home,
    env: {
      ...env,
      ...desktopEnv,
      KAGEHA_DATA_DIR: path.join(home, 'busy-port'),
      KAGEHA_WEBUI_PORT: String(provider.address().port),
      KAGEHA_BROWSER_STATE_DIR: path.join(home, 'unused-browser'),
    },
    encoding: 'utf8',
    timeout: 15000,
  });
  assert.ifError(result.error);
  assert.notEqual(result.status, 0, 'Release must refuse to use a port held by a different service');
  assert.match(result.stderr, /address already in use/i);
  assert.ok(!fs.existsSync(openedUrl), 'An occupied port must never trigger browser opening');
  assert.ok(!fs.existsSync(clipboard), 'An occupied port must never copy the access token');
  assert.ok(!fs.readdirSync(path.join(home, 'busy-port')).some(name => name.startsWith('.launch.')),
    'Failed desktop launch must clean up the readiness directory');
}
async function stop() {
  if (proxy) {
    if (proxy.worker.exitCode === null && !proxy.worker.signalCode) { proxy.worker.kill(); await proxy.done; }
    fs.rmSync(proxy.root,{recursive:true,force:true});
    proxy = undefined;
  }
  if (child && child.exitCode === null && !child.signalCode) {
    const descriptor = path.join(home,'.kageha-local/browser/daemon.json');
    const browserPid = fs.existsSync(descriptor) ? JSON.parse(fs.readFileSync(descriptor,'utf8')).pid : undefined;
    child.kill();
    const exit = await Promise.race([done, sleep(15000, null, {ref: false})]);
    if (!exit) {
      try { process.kill(-child.pid, 'SIGKILL'); } catch (error) {
        if (error.code !== 'ESRCH') throw error;
      }
      await done;
      assert.fail('The launcher did not stop within 15 seconds');
    }
    if (appProcess) assert.deepEqual(exit, [0, null], 'Quit must close the macOS app cleanly');
    if (browserPid) {
      assert.throws(()=>process.kill(browserPid,0), error=>error.code === 'ESRCH', 'Packaged browser must stop with its launcher');
    }
  }
}
async function api(route, body, method = body ? 'POST' : 'GET') {
  const res = await transport(base + route, {
    method,
    headers: { Cookie: cookie, 'Content-Type': 'application/json', Origin: base },
    body: body && JSON.stringify(body), signal: AbortSignal.timeout(30000)
  });
  const value = await res.json();
  assert.equal(res.status, 200, JSON.stringify(value));
  return value;
}
async function signIn() {
  const token = execFileSync(path.join(bundle, 'start'), ['token'], {env, encoding: 'utf8'}).trim();
  const login = await transport(base + '/login', {
    method: 'POST', body: new URLSearchParams({token}), redirect: 'manual',
    headers: {'Content-Type':'application/x-www-form-urlencoded'}
  });
  assert.equal(login.status, 303);
  if (testTls) assert.match(login.headers.get('set-cookie'), /;\s*secure/i);
  cookie = login.headers.get('set-cookie').split(';')[0];
}
try {
  if (macApp) execFileSync('codesign', ['--verify', '--deep', '--strict', source]);
  else {
    execFileSync(onMac ? 'shasum' : 'sha256sum',
      [...(onMac ? ['-a', '256'] : []), '-c', path.basename(source) + '.sha256'], {cwd: path.dirname(source)});
    execFileSync('tar', ['-xzf', source, '-C', home]);
  }
  const [revision, tag, target, checkout] = fs.readFileSync(path.join(bundle, 'RELEASE-INFO'), 'utf8').split('\n');
  const expectedTarget = macApp ? 'macos-arm64' : path.basename(bundle).replace(/^kageha-/, '');
  assert.match(revision, /^revision=(?:[0-9a-f]{40}|[0-9a-f]{64})$/, 'Release info must record the source revision');
  assert.match(tag, /^tag=\S*$/, 'Release info must record the exact source tag or an empty value');
  assert.match(target, /^target=(macos|linux)-(arm64|x64)$/, 'Release info must record a supported target');
  assert.equal(target, `target=${expectedTarget}`, 'Release info must match the package target');
  assert.match(checkout, /^checkout=(clean|dirty)$/, 'Release info must record the checkout state');
  if (process.env.KAGEHA_REQUIRE_CLEAN_RELEASE === '1') {
    assert.equal(checkout, 'checkout=clean', 'Tagged release archive must be built from a clean checkout');
    assert.match(tag, /^tag=v\S+$/, 'Tagged release archive must record its release tag');
  }
  const doctor = execFileSync(macApp ? appLauncher : path.join(bundle, 'start'),
    [macApp ? '--doctor' : 'doctor'], {cwd: home, env, encoding: 'utf8'});
  assert.equal(JSON.parse(doctor).ready, true, 'The packaged doctor must find its binaries and resources');
  assert(fs.existsSync(path.join(bundle, 'docs/SETUP.md')), 'Package the first-run setup guide');
  assert(fs.existsSync(path.join(bundle, 'docs/CODEX_RUNTIME.md')), 'The setup guide must link to the packaged Codex guide');
  assert(fs.existsSync(path.join(bundle, 'docs/LINUX_DEPLOYMENT.md')), 'Packaged README must link to the Linux deployment guide');
  assert(fs.existsSync(path.join(bundle, 'docs/BROWSER.md')), 'Packaged README must link to the browser guide');
  assert(fs.existsSync(path.join(bundle, 'docs/PERSISTENCE.md')), 'Packaged README must link to the persistence guide');
  assert(fs.existsSync(path.join(bundle, 'docs/KNOWN_LIMITATIONS.md')), 'Packaged README must link to the known limitations guide');
  if (!onMac) {
    assert(fs.existsSync(path.join(bundle, 'bin/kageha-computer')), 'Linux archive must include kageha-computer');
    if (process.env.KAGEHA_REQUIRE_LINUX_OVERLAY === '1') {
      assert(fs.existsSync(path.join(bundle, 'bin/kageha-linux-overlay')), 'Linux release archive must include kageha-linux-overlay');
    }
  }
  assert(fs.existsSync(path.join(bundle, 'docs/assets/kageha-system-map.svg')), 'Packaged README must include its system map');
  assert(fs.existsSync(path.join(bundle, 'THIRD_PARTY_NOTICES.md')), 'Package notices for the compiled components');
  assert(fs.existsSync(path.join(bundle, 'SECURITY.md')), 'Packaged README must include its security policy');
  // Isolate from the tester's macOS Keychain. Linux exercises first-run key generation.
  if (onMac) Object.assign(env, credentialFixture(home));
  fs.mkdirSync(gui);
  // Keep browser and clipboard activity away from the developer's desktop.
  fs.writeFileSync(path.join(gui, onMac ? 'open' : 'xdg-open'),
    '#!/bin/sh\nprintf "%s" "$1" > "$KAGEHA_TEST_OPENED_URL"\n', {mode: 0o700});
  fs.writeFileSync(path.join(gui, onMac ? 'pbcopy' : 'wl-copy'),
    '#!/bin/sh\ncat > "$KAGEHA_TEST_CLIPBOARD"\n', {mode: 0o700});
  provider.listen(0, '127.0.0.1');
  await once(provider, 'listening');
  await start({desktop: true});
  const browserDescriptor = path.join(home,'.kageha-local/browser/daemon.json');
  for (let i=0; i<200 && !fs.existsSync(browserDescriptor); i++) await sleep(25);
  assert(fs.existsSync(browserDescriptor), 'Packaged browser service must be ready');
  await signIn();
  const html = await (await transport(base, {headers: {Cookie: cookie}})).text();
  const assets = new Set(Array.from(html.matchAll(/(?:src|href)="(\/assets\/[^"]+)"/g), match => match[1]));
  assert.ok([...assets].some(asset => asset.endsWith('.js')), 'Signed-in page must load the compiled web interface');
  await Promise.all([...assets].map(async (asset) => {
    const response = await transport(new URL(asset, base), {signal: AbortSignal.timeout(5000)});
    assert.equal(response.status, 200, asset);
    assert.ok((await response.arrayBuffer()).byteLength > 0, asset);
  }));
  const importedMcp = 'release-mcp-fixture';
  const imported = await api('/api/mcp', {json: JSON.stringify({mcpServers: {
    [importedMcp]: {command: '/usr/bin/false', env: {FIXTURE_TOKEN: 'release-mcp-private-fixture'}}
  }})});
  assert.equal(imported.servers.find(server => server.name === importedMcp)?.enabled, false);
  assert.doesNotMatch(JSON.stringify(imported), /release-mcp-private-fixture/);
  await api('/api/provider-setup/connect', {
    provider_name: 'release-check', protocol: 'openai_compat',
    base_url: 'http://127.0.0.1:' + provider.address().port + '/v1',
    model: 'fixture', model_id: 'release-check/fixture'
  });
  const catalog = await api('/api/models');
  assert.equal(catalog.default_model, 'release-check/fixture', 'A fresh install must select its only configured model');
  const chat = (await api('/api/sessions', {})).session_id;
  const firstTurn = await api('/api/chat/send', {session_id: chat, client_request_id: 'first-chat',
    message: firstPrompt});
  async function firstChatFailure(expectation) {
    const {events} = await api(`/api/sessions/${chat}/events?limit=200`);
    const lowDisk = events.find(event => event.kind === 'disk_low');
    if (lowDisk) {
      const gib = bytes => (bytes / 1024 ** 3).toFixed(1);
      const {free_bytes, threshold_bytes} = lowDisk.payload;
      return `${expectation}. Kageha paused workspace writes with ${gib(free_bytes)} GiB free. The minimum is ${gib(threshold_bytes)} GiB.`;
    }
    const detail = [firstTurn.status, firstTurn.failure_code, firstTurn.failure_cause || firstTurn.message]
      .filter(part => typeof part === 'string' && part).join(' · ').slice(0, 240);
    return detail ? `${expectation} (${detail})` : expectation;
  }
  const expectReply = 'First chat must get the fixture reply';
  if (firstTurn.status !== 'success') assert.fail(await firstChatFailure(expectReply));
  async function hasReply() {
    return (await api('/api/sessions/' + chat)).messages.some(m => m.text === reply);
  }
  for (let i = 0; i < 200 && !await hasReply(); i++) await sleep(50);
  if (!await hasReply()) assert.fail(await firstChatFailure(expectReply));
  assert.equal(writeProposals, 1, 'First chat must request one checklist write');
  async function assertChecklist() {
    const file = `workspace/${firstFile}`;
    const artifacts = await api(`/api/sessions/${chat}/artifacts`);
    if (!artifacts.artifacts.some(artifact => artifact.path === file)) {
      assert.fail(await firstChatFailure('The Files panel must list the checklist'));
    }
    const result = await transport(`${base}/api/sessions/${chat}/files/${file}`, {headers: {Cookie: cookie}});
    assert.equal(result.status, 200);
    assert.equal(await result.text(), checklist);
  }
  await assertChecklist();
  const savedAcct = await api('/api/provider-setup/connections', {
    provider: 'command_code', label: 'Release Vault Smoke', api_key: 'sk-release-vault-secret-0001'
  });
  assert.ok(savedAcct.id, 'Named provider account must save into encrypted credential vault');
  const setupAfterSave = await api('/api/provider-setup');
  assert.ok(setupAfterSave.named_connections.some(c => c.id === savedAcct.id), 'Saved account must appear in provider setup');
  assert.doesNotMatch(JSON.stringify(setupAfterSave), /sk-release-vault-secret-0001/, 'Saved API key must never leak');
  await stop();
  verifyBusyPort();
  if (!onMac) fs.writeFileSync(path.join(gui, 'wl-copy'), '#!/bin/sh\nexit 1\n', {mode: 0o700});
  await start({desktop: !onMac, copyToken: false});
  assert.ok(await hasReply(), 'Login and chat must survive a restart');
  if (!onMac) await signIn();
  await assertChecklist();
  assert.equal((await api(`/api/mcp/${importedMcp}`)).enabled, false);
  assert.ok((await api('/api/provider-setup')).named_connections.some(c => c.id === savedAcct.id), 'Saved vault account must survive restart');
  await api(`/api/provider-setup/connections/${savedAcct.id}`, undefined, 'DELETE');
  if (macApp) execFileSync('codesign', ['--verify', '--deep', '--strict', source]);
  console.log('Release passed doctor, desktop launch, occupied-port handling, login, web assets, MCP import, provider setup, first checklist, and restart.');
} finally {
  try { await stop(); } finally {
    provider.close();
    fs.rmSync(home, {recursive: true, force: true});
  }
}
