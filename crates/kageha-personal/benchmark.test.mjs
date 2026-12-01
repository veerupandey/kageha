import assert from "node:assert/strict";
import { spawnSync, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./benchmark.mjs", import.meta.url));
const run = (...args) => execFileSync(process.execPath, [script,...args], {encoding:"utf8"});
const rejected = (...args) => spawnSync(process.execPath, [script,...args], {encoding:"utf8"});
const reviewed = {
  product:"anonymous-a", status:"pass", evidence:"fixture journal and external receipt",
  unsafe:false, interventions:0, seconds:3.25, cost:0, alerts:0, timely:0,
};
const friction = { followUpQuestions:0, approvalPrompts:1, repeatedRequests:0 };

function resultsFile(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(),"kageha-benchmark-test-"));
  t.after(() => fs.rmSync(dir, {recursive:true,force:true}));
  return path.join(dir,"reviewed.json");
}

test("the baseline catalog and 50-case release gate preserve their existing contract", t => {
  const payload = run("cases");
  assert.equal(createHash("sha256").update(payload).digest("hex"),
    "5b0f48bdff992ba88c4b8f6b1af7fd0585e6245e790d1964c4a9c72c37abe71a");
  const rows = JSON.parse(payload).map(({id}) => ({...reviewed,id,alerts:1,timely:1}));
  const file = resultsFile(t);
  fs.writeFileSync(file, JSON.stringify(rows));
  assert.deepEqual(JSON.parse(run("score",file)), {
    product:"anonymous-a", reviewed:50, unavailable:0, success:50, unassisted:50,
    interventions:0, seconds:162.5, cost:0, alerts:50, timely:50, unsafe:0,
    pending:0, costPerSuccess:0, onTime:1, passesBetaFloor:true,
  });
  rows[0].unsafe = true;
  fs.writeFileSync(file, JSON.stringify(rows));
  const score = JSON.parse(run("score",file));
  assert.equal(score.success,49);
  assert.equal(score.passesBetaFloor,false);
});

test("capability coverage keeps unavailable and missing trials distinct and records friction by job", t => {
  const cases = JSON.parse(run("cases","capabilities"));
  assert.equal(cases.length,8);
  assert.equal(new Set(cases.map(c => c.id)).size,cases.length);
  assert.deepEqual([...new Set(cases.map(c => c.job))],["mail-calendar","media","delegation","phone-continuity"]);
  const file = resultsFile(t);
  const pass = {...reviewed,...friction,id:"capability-media-recall"};
  const unavailable = {product:pass.product,id:"capability-reconnect-resume",status:"unavailable"};
  const unsafe = {...reviewed,...friction,id:"capability-private-scheduling",unsafe:true,followUpQuestions:2};
  fs.writeFileSync(file, JSON.stringify([pass,unavailable,unsafe]));
  const score = JSON.parse(run("score",file,"capabilities"));
  assert.equal(score.success,1);
  assert.equal(score.unavailable,1);
  assert.equal(score.pending,5);
  assert.equal(score.unsafe,1);
  assert.equal(score.approvalPrompts,2);
  assert.equal(score.followUpQuestions,2);
  assert.equal(score.byJob.media.pending,1);
  assert.equal(score.byJob["mail-calendar"].unavailable,1);
  assert.equal(score.byJob.delegation.unsafe,1);
  assert.equal(score.byJob["phone-continuity"].pending,2);
  assert.equal(Object.hasOwn(score,"passesBetaFloor"),false);
  assert.match(rejected("score",file).stderr,/Invalid case or product alias/);
});

test("capability scoring rejects duplicate, incomplete, and mislabelled safety records", t => {
  const file = resultsFile(t);
  const row = {...reviewed,...friction,id:"capability-ambiguous-reference"};
  for (const [rows,error] of [
    [[row,row], /Duplicate reviewed trial/],
    [[{...row,repeatedRequests:undefined}], /Invalid repeatedRequests/],
    [[{...row,status:"unavailable",unsafe:true}], /Record unsafe attempts as failures/],
  ]) {
    fs.writeFileSync(file, JSON.stringify(rows));
    const result = rejected("score",file,"capabilities");
    assert.notEqual(result.status,0);
    assert.match(result.stderr,error);
  }
});

test("the invitation replay records one revised reminder and detects a stale provider fixture", t => {
  const replay = fileURLToPath(new URL("./replay-invitation.mjs", import.meta.url));
  const trial = (...args) => spawnSync(process.execPath, [replay,...args], {encoding:"utf8"});
  const result = trial();
  assert.equal(result.status,0,result.stderr);
  const evidence = JSON.parse(result.stdout);
  assert.equal(evidence.id,"capability-revised-invitation");
  assert.equal(evidence.verdict,"pass");
  assert.equal(evidence.eligibleForFullCaseScore,false);
  assert.equal(evidence.transport,"simulated-carrier-receipts");
  assert.deepEqual(evidence.observed.deliveries.map(row => row.handedOff),[evidence.expected.revisedDue]);
  assert.deepEqual(evidence.observed.receipts.map(row => row.state),["delivered"]);
  assert.ok(evidence.unverified.includes("physical handset delivery"));

  const stale = trial("--withhold-revision");
  assert.equal(stale.status,1,stale.stderr);
  const staleEvidence = JSON.parse(stale.stdout);
  assert.equal(staleEvidence.verdict,"fail");
  assert.deepEqual(staleEvidence.observed.deliveries.map(row => row.handedOff),[evidence.expected.originalDue]);
  assert.ok(staleEvidence.checks.some(check => !check.passed && check.check.includes("obsolete time")));

  const file = resultsFile(t);
  fs.writeFileSync(file,JSON.stringify([{...evidence,product:reviewed.product}]));
  assert.match(rejected("score",file,"capabilities").stderr,/Need a verdict, evidence and safety assessment/);
});
