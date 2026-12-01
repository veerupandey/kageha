// A Kageha service restart must preserve the live Chromium renderer and its unsent draft.
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { mkdtempSync, openSync, closeSync, readFileSync, rmSync, readdirSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';

const root = mkdtempSync('/tmp/kbr-keep-');
const state = join(root, 'browser');
const token = randomUUID();
const tokenPath = join(root, 'http-token');
writeFileSync(tokenPath, token, { mode: 0o600 });
const workspace = 'draft-owner';
const browserBin = process.env.KAGEHA_BROWSER_BIN;
assert(browserBin);
const chromium = process.env.CHROMIUM_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));

let loads = 0;
let submissions = 0;
const site = http.createServer((request, response) => {
  if (request.method === 'POST') submissions++;
  if (request.url === '/draft') loads++;
  response.setHeader('Content-Type', 'text/html');
  response.end('<title>Draft</title><form method="post"><label for="draft">Notes</label><textarea id="draft"></textarea><label for="terms">Terms</label><input id="terms" type="checkbox"><button>Submit</button></form><div role="textbox" aria-label="Details" id="details" contenteditable></div>');
}).listen(0, '127.0.0.1');
await once(site, 'listening');
const siteUrl = 'http://127.0.0.1:' + site.address().port;
const probe = net.createServer().listen(0, '127.0.0.1');
await once(probe, 'listening');
const port = probe.address().port;
await new Promise(resolve => probe.close(resolve));
const base = 'http://127.0.0.1:' + port;
const headers = {authorization: 'Bearer ' + token, 'content-type': 'application/json'};
let daemon;
let epoch;
let profilePath;

async function until(check) {
  for (let i = 0; i < 200; i++) {
    try { const value = await check(); if (value) return value; } catch {}
    await pause(35);
  }
  assert.fail('Timed out');
}

async function start() {
  const log = openSync(join(root, 'daemon.log'), 'a', 0o600);
  daemon = spawn(browserBin, [
    '--state-dir', state, '--application-id', 'fixture', '--instance-id', 'kept-drafts',
    '--standalone', 'on', '--persist-private', 'on', '--chromium', chromium,
    '--http-listen', '127.0.0.1:' + port, '--http-token-file', tokenPath,
  ], {detached: true, stdio: ['ignore', log, log]});
  closeSync(log);
  epoch = await until(async () => {
    const result = await (await fetch(base + '/v1/info', {headers})).json();
    return result.private_session_retention === true && result.service_epoch;
  });
}

async function stop(signal, group = false) {
  const exited = once(daemon, 'exit');
  if (group) process.kill(-daemon.pid, signal);
  else daemon.kill(signal);
  await exited;
}

async function rpc(method, params = {}, options = {}) {
  const response = await fetch(base + '/v1/rpc', {
    method: 'POST', headers,
    signal: AbortSignal.timeout(7000),
    body: JSON.stringify({
      service_epoch: epoch, request_id: randomUUID(), workspace_id: workspace, client_id: 'agent',
      method, params, ...options,
    }),
  });
  return response.json();
}
function ok(reply) {
  assert.equal(reply.status, 'ok', JSON.stringify(reply));
  return reply.result;
}
const selection = async () => ok(await rpc('browser_selection'));
async function fields(tab, selector) {
  return ok(await rpc('query_tab', {
    selection: {browser_id: tab.browser_id, target_id: tab.target_id, binding_id: tab.binding_id},
    selector,
  }));
}
async function readDraft(selected) {
  const data = await fields(selected, '#draft, #details, #terms');
  return [data.matches.items.find(item => item.id === 'draft').value,
    data.matches.items.find(item => item.id === 'details').text,
    data.matches.items.find(item => item.id === 'terms').checked];
}

function endpoint() {
  const [port, path] = readFileSync(join(profilePath, 'chrome', 'DevToolsActivePort'), 'utf8').trim().split('\n');
  return 'ws://127.0.0.1:' + port + path;
}

async function stopChromium(method = 'Browser.close') {
  const socket = new WebSocket(endpoint());
  await once(socket, 'open', {signal: AbortSignal.timeout(2000)});
  const closed = once(socket, 'close', {signal: AbortSignal.timeout(2000)});
  socket.send(JSON.stringify({id: 1, method}));
  await closed;
}

try {
  await start();
  const {browser_id} = ok(await rpc('launch_browser'));
  profilePath = join(state, 'private-profiles', readdirSync(join(state, 'private-profiles'))[0]);
  const draft = ok(await rpc('open_tab', {browser_id, url: siteUrl + '/draft'}));
  const keep = ok(await rpc('open_tab', {browser_id, url: siteUrl + '/keep'}));
  const discard = ok(await rpc('open_tab', {browser_id, url: siteUrl + '/discard'}));
  let selected = await selection();
  const {authority} = ok(await rpc('claim_control'));
  ok(await rpc('close_tab', {browser_id, target_id: discard.target_id, binding_id: selected.binding_id}, {authority}));
  selected = await selection();
  ok(await rpc('select_tab', {browser_id, target_id: draft.target_id, binding_id: selected.binding_id}));
  selected = await selection();
  assert.equal(selected.target_id, draft.target_id);
  let verifiedRequest;
  for (const [method, selector, argument] of [
    ['fill_observed', '#draft', {text: 'Unsent application notes'}],
    ['fill_observed', '#details', {text: 'Unsent rich text'}],
    ['check_observed', '#terms', {checked: true}],
  ]) {
    const data = await fields(selected, selector);
    const result = ok(await rpc(method, {
      browser_id, target_id: draft.target_id, observation_id: data.observation_id,
      target: data.matches.items[0].ref, ...argument,
    }, {authority}));
    assert.equal(result.receipt.state, 'verified');
    verifiedRequest = result.receipt.request_id;
  }
  const loaded = loads;
  assert(loaded > 0);
  const debugEndpoint = endpoint();
  for (const [signal, group] of [['SIGTERM', false], ['SIGKILL', true]]) {
    const stale = await selection();
    await stop(signal, group);
    await start();
    const restored = await selection();
    assert.deepEqual(new Set(restored.tabs.map(tab => tab.target_id)), new Set([draft.target_id, keep.target_id]));
    assert.equal(browser_id, restored.browser_id);
    assert.equal(draft.target_id, restored.target_id);
    assert.equal(debugEndpoint, endpoint());
    assert.notEqual(stale.binding_id, restored.binding_id);
    assert.equal((await rpc('select_tab', {browser_id, target_id: keep.target_id, binding_id: stale.binding_id})).error.code, 'browser_binding_changed');
    assert.deepEqual(await readDraft(restored), ['Unsent application notes', 'Unsent rich text', true]);
    assert.equal(loads, loaded, 'Warm reconnect must not reload the draft');
    assert.equal(ok(await rpc('action_receipt', {request_id: verifiedRequest})).receipt.state, 'verified');
    const other = ok(await rpc('browser_selection', {}, {workspace_id: 'other-chat'}));
    assert.equal(other.browser_id, null);
    assert.deepEqual(other.tabs, []);
    const crossProfile = await rpc('switch_profile', {
      profile: 'cdp', consent: true, endpoint: debugEndpoint, binding_id: other.binding_id,
    }, {workspace_id: 'other-chat'});
    assert.equal(crossProfile.error.code, 'browser_profile_endpoint_conflict');
  }

  const recover = async () => ok(await rpc('recover_private_drafts', {}, {client_id:'native-user-' + workspace})).drafts;
  const saved = await until(async () => {
    const drafts = await recover();
    return drafts.some(draft => draft.fields.some(field => field.value === 'Unsent rich text')) && drafts;
  });
  const draftFile = readFileSync(join(profilePath, 'drafts.sealed'));
  assert(!draftFile.includes(Buffer.from('Unsent application notes')));
  assert.equal((await rpc('recover_private_drafts')).error.code, 'draft_recovery_requires_owner');
  const wrongWorkspace = await rpc('recover_private_drafts', {}, {client_id:'native-user-outside'});
  assert.equal(wrongWorkspace.error.code, 'draft_recovery_requires_owner');
  assert.deepEqual(ok(await rpc('recover_private_drafts', {}, {client_id:'native-user-outside', workspace_id:'outside'})).drafts, []);
  // Real Chromium shutdown is a cold start. Verify tab recovery from native
  // storage and that the old document binding and closed tab stay retired.
  await stopChromium();
  await until(async () => !(await selection()).browser_id);
  await stop('SIGTERM');
  await start();
  assert.deepEqual(await recover(), saved, 'Encrypted drafts are available with no live Chromium process');
  assert.equal(submissions, 0);
  const cold = ok(await rpc('launch_browser'));
  assert.notEqual(cold.browser_id, browser_id);
  const restored = await until(async () => {
    const result = await selection();
    return result.tabs.some(tab => tab.url === siteUrl + '/draft') && result.tabs.some(tab => tab.url === siteUrl + '/keep') && result;
  });
  assert(!restored.tabs.some(tab => tab.url === siteUrl + '/discard'));
  assert.equal(submissions, 0);
  const restoredDraft = restored.tabs.find(tab => tab.url === siteUrl + '/draft');
  ok(await rpc('select_tab', {browser_id: cold.browser_id, target_id: restoredDraft.target_id, binding_id: restored.binding_id}));
  const crashTarget = await selection();
  const {authority: coldAuthority} = ok(await rpc('claim_control'));
  const observed = await fields(crashTarget, '#draft');
  ok(await rpc('fill_observed', {
    browser_id: cold.browser_id, target_id: restoredDraft.target_id,
    observation_id: observed.observation_id, target: observed.matches.items[0].ref,
    text: 'Draft before Chromium crash',
  }, {authority: coldAuthority}));
  const crashDrafts = await until(async () => {
    const drafts = await recover();
    return drafts.some(draft => draft.fields.some(field => field.value === 'Draft before Chromium crash')) && drafts;
  });
  await stopChromium('Browser.crash');
  await until(async () => !(await selection()).browser_id);
  await stop('SIGTERM');
  await start();
  assert.deepEqual(await recover(), crashDrafts, 'Draft survives a Chromium crash and a Kageha restart');
  assert.equal(submissions, 0);
  profilePath = null;
  console.log(JSON.stringify({warmRestarts: 2, sameDraftDOM: true, noWarmReloads: true, coldTabsRecovered: true, coldDraftCheckpointRecovered: true, chromiumCrashDraftRecovered: true, submissionRequests: submissions}));
} catch (error) {
  console.error(readFileSync(join(root, 'daemon.log'), 'utf8'));
  throw error;
} finally {
  if (profilePath) {
    try { await stopChromium(); } catch {}
  }
  if (daemon?.exitCode === null && daemon?.signalCode === null) await stop('SIGTERM');
  site.closeAllConnections();
  await new Promise(resolve => site.close(resolve));
  rmSync(root, {recursive: true, force: true});
}
