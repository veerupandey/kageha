// A widget consumes FileList immediately. Verify or reconcile without sending input twice.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import http from 'node:http';
import { once } from 'node:events';
import { createHash } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { runtime, checked, until } from './support.mjs';

const baseline = process.argv.includes('--baseline');
const workspace = 'benchmark';
const filename = 'resume.pdf';
const source = `inputs/${filename}`;
const bytes = Buffer.from('exact approved bytes');
const arrivals = [];
const server = http.createServer(async (req, res) => {
  if (req.method === 'POST' && req.url.startsWith('/attached/')) {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    arrivals.push({ route: req.url.slice('/attached'.length), body: Buffer.concat(chunks), events: req.headers['x-upload-events'] });
    res.end('ok');
    return;
  }
  const miss = req.url.endsWith('/capture-miss');
  res.setHeader('content-type', 'text/html');
  res.end(`<section><label>Resume<input type="file" style="display:none"></label></section>
    <section><label>Cover Letter<input type="file" style="display:none"></label></section>
    <span id="attachment"></span><script>
    const input = document.querySelector('input[type=file]');
    const events = [];
    window.addEventListener('input', event => {
      if (event.target !== input) return;
      events.push('input:' + event.isTrusted);
      if (${miss}) event.stopImmediatePropagation();
    }, true);
    function consume(event) {
      if (event.target !== input) return;
      events.push('change:' + event.isTrusted + ':' + event.eventPhase);
      if (${miss}) event.stopImmediatePropagation();
      const file = input.files[0];
      document.querySelector('#attachment').textContent = file.name;
      input.value = '';
      fetch(${JSON.stringify('/attached' + req.url)}, {method:'POST', headers:{'x-upload-events':events.join(',')}, body:file});
    }
    // Registered at load, before the daemon can add its own window capture listener.
    if (${miss}) window.addEventListener('change', consume, true);
    else input.addEventListener('change', consume);
    </script>`);
});
server.listen(0, '127.0.0.1');
await once(server, 'listening');
const origin = `http://127.0.0.1:${server.address().port}`;

async function checkLegacyReceipt(engine, receiptId, reconcile) {
  // Only mutate the exact synthetic fixture receipt, never another tab or workspace.
  const db = new DatabaseSync(path.join(engine.stateDir, 'action-journal.sqlite'));
  try {
    const row = db.prepare('SELECT payload FROM receipts WHERE workspace_id=? AND request_id=?').get(workspace, receiptId);
    const legacy = { ...JSON.parse(row.payload), state: 'returned' };
    delete legacy.upload_evidence;
    const update = db.prepare('UPDATE receipts SET state=?,payload=? WHERE workspace_id=? AND request_id=?');
    const save = receipt => assert.equal(update.run(receipt.state, JSON.stringify(receipt), workspace, receiptId).changes, 1);
    save({ ...legacy, state: 'dispatching' });
    assert.equal((await reconcile([filename])).error?.code, 'upload_dispatch_not_acknowledged');
    save({ ...legacy, document_id: 'changed-document' });
    assert.equal((await reconcile([filename])).error?.code, 'receipt_document_changed');
    save(legacy);
    assert.equal((await reconcile()).error?.code, 'upload_evidence_missing');
    assert.equal((await reconcile(['absent.pdf'])).error?.code, 'upload_attachment_unobserved');
    const retired = checked(await reconcile([filename]));
    assert.equal(retired.receipt.state, 'reconciled');
    assert.equal(retired.legacy_metadata, true);
    assert.equal(retired.input_sent, false);
    assert.equal(retired.server_bytes_verified, false);
  } finally {
    db.close();
  }
}

async function exercise(engine, browser_id, transport, scenario) {
  const route = `/${transport}/${scenario}`;
  const target_id = checked(await engine.call('open_tab', {browser_id, url: origin + route})).target_id;
  const scope = {browser_id, target_id};
  const authority = checked(await engine.call('claim_control', {ttl_ms: 60000})).authority;
  await until(async () => {
    const selection = checked(await engine.call('browser_selection'));
    return selection.target_id === target_id && selection.document_id
      && selection.tabs.some(tab => tab.target_id === target_id && tab.url === origin + route);
  });
  let selection;
  const inspect = async selector => {
    // Opening a tab can still be publishing its binding. Retry only this read.
    const answer = await until(async () => {
      selection = checked(await engine.call('browser_selection'));
      const reply = await engine.call('query_tab', {selection: {...scope, binding_id: selection.binding_id}, selector, limit: 2});
      const starting = reply.execution_phase === 'not_dispatched'
        && ['browser_binding_changed', 'cdp_invalid_reply', 'document_changed'].includes(reply.error?.code);
      if (starting) throw Error(`Initial read has no stable document: ${reply.error.code}`);
      return reply;
    });
    return checked(answer);
  };
  const {items} = (await inspect('input[type=file]')).matches;
  assert.equal(items.length, 2);
  assert.equal(items[0].visible, false);
  assert.notEqual(items[0].unique_selector, items[1].unique_selector);
  for (const {unique_selector} of items) {
    assert(unique_selector);
    assert.equal((await inspect(unique_selector)).matches.count, 1);
  }
  const destination = {url: origin + route, document_id: selection.document_id};
  const files = [{path: source, sha256: createHash('sha256').update(bytes).digest('hex')}];
  const upload = (requestId, approved = destination) => engine.call('run_script', {
    version: 3, ...scope, binding_id: selection.binding_id,
    code: `return browser.upload(${JSON.stringify(items[0].unique_selector)}, [${JSON.stringify(source)}]);`,
    upload: {origin, files, ...(!baseline && {destination: approved})},
  }, {authority, requestId}).then(checked);
  const lookupReceipt = requestId => engine.call('action_receipt', {request_id: `${requestId}:upload:0`});

  if (!baseline && scenario === 'immediate-clear') {
    assert.equal(typeof destination.document_id, 'string');
    assert(destination.document_id.length > 0);
    const before = arrivals.length;
    // Isolate each approval field while keeping the actual tab and binding fixed.
    for (const [reason, approved] of [
      ['wrong-document', {...destination, document_id: `${destination.document_id}-other`}],
      ['wrong-url', {...destination, url: `${destination.url}/other`}],
    ]) {
      const requestId = `upload-${scenario}-${reason}`;
      const rejected = await upload(requestId, approved);
      assert.equal(rejected.status, 'stopped', JSON.stringify(rejected));
      assert.equal(rejected.error_code, 'script_upload_destination_mismatch');
      assert.equal(rejected.input_dispatched, false);
      const missing = await lookupReceipt(requestId);
      assert.equal(missing.status, 'error');
      assert.equal(missing.error?.code, 'action_receipt_missing');
      assert.equal(arrivals.length, before, 'Rejected upload must not reach the fixture server');
    }
  }

  const requestId = `upload-${scenario}`;
  const receiptId = `${requestId}:upload:0`;
  const report = await upload(requestId);
  const delivered = await until(() => arrivals.find(attachment => attachment.route === route));
  assert.deepEqual(delivered.body, bytes);
  assert.equal(delivered.events, `input:true,change:true:${scenario === 'capture-miss' ? 1 : 2}`);
  assert.equal(report.input_dispatched, true);
  assert.deepEqual(report.upload_receipt_ids, [receiptId]);
  const {receipt: recordedReceipt} = checked(await lookupReceipt(requestId));
  const unconfirmed = baseline || scenario === 'capture-miss';
  if (unconfirmed) {
    assert.equal(report.status, 'stopped');
    assert.equal(report.error_code, 'script_upload_unconfirmed');
    assert.equal(recordedReceipt.state, 'returned');
    const reconcile = async attachment_names => {
      const {observation_id} = checked(await engine.call('observe_tab', scope));
      return engine.call('reconcile_upload', {...scope, observation_id, request_id: receiptId, attachment_names}, {authority});
    };
    assert.equal((await reconcile(['other.pdf'])).error?.code, 'upload_evidence_mismatch');
    const verified = checked(await reconcile());
    assert.equal(verified.receipt.state, 'verified');
    assert.equal(verified.verification, 'visible_attachment_name');
    assert.equal(verified.input_sent, false);
    assert.equal(verified.server_bytes_verified, false);
    assert.equal(verified.application_submitted, false);
    await checkLegacyReceipt(engine, receiptId, reconcile);
  } else {
    assert.equal(report.status, 'completed', JSON.stringify(report));
    assert.equal(report.error_code, null);
    assert.equal(recordedReceipt.state, 'verified');
    assert.equal(report.result.tab_handle, target_id);
    assert.deepEqual(report.result.files, [{name: filename, size: bytes.length}]);
  }
  assert.equal(checked(await engine.call('pending_actions', scope)).receipts.length, 0);
  assert.equal(arrivals.filter(attachment => attachment.route === route).length, 1);
  console.log(JSON.stringify({transport, scenario, baseline, receipt: recordedReceipt.state, exact_fixture_bytes: true, reconciled_read_only: unconfirmed}));
}

try {
  const scenarios = baseline ? ['immediate-clear'] : ['immediate-clear', 'capture-miss'];
  for (const transport of ['http', 'mcp']) {
    const engine = await runtime(transport);
    try {
      const {browser_id} = checked(await engine.call('launch_browser'));
      const owner = Buffer.from(workspace).toString('base64url');
      const dir = path.join(engine.stateDir, 'inputs', owner);
      fs.mkdirSync(dir, {recursive: true, mode: 0o700});
      fs.writeFileSync(path.join(dir, filename), bytes, {mode: 0o600});
      for (const scenario of scenarios) await exercise(engine, browser_id, transport, scenario);
    } finally {
      await engine.close();
    }
  }
  assert.equal(arrivals.length, 2 * scenarios.length, 'Exactly one upload per case, never a recovery replay');
} finally {
  await new Promise(resolve => server.close(resolve));
}
