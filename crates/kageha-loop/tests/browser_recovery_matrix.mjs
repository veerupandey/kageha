// Model-driven browser recovery comparison using independent local site fixtures.
import assert from "node:assert/strict";
import {spawn} from "node:child_process";
import {createHash} from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {fileURLToPath} from "node:url";
import {browserRecoveryActiveSeconds, browserRecoveryModels, browserRecoveryModes, browserRecoverySeeds, liveBrowserCases} from "./browser_recovery_live.mjs";

const heldout = process.argv.includes("--heldout-combobox");
const families = process.argv.slice(2).filter(arg => arg !== "--heldout-combobox");
if (!families.length) families.push(...(heldout ? ["custom-controls"] : liveBrowserCases));
assert(families.every(name => liveBrowserCases.includes(name)) && new Set(families).size === families.length,
  `Choose unique cases from ${liveBrowserCases.join(", ")}`);
assert(!heldout || (families.length === 1 && families[0] === "custom-controls"),
  "The held-out combobox gate uses only custom-controls");
const modes = heldout ? ["harness"] : browserRecoveryModes;
const heldoutVariants = ["portal", "keyboard", "inline", "portal", "keyboard"];
const repeats = heldout ? heldoutVariants.length : Number(process.env.KAGEHA_EVAL_REPEATS ?? 1);
const parallel = Number(process.env.KAGEHA_EVAL_PARALLEL ?? 1);
const firstSeed = heldout ? 1 : Number(process.env.KAGEHA_EVAL_SEED ?? 1);
assert(Number.isInteger(repeats) && repeats >= 1 && repeats <= browserRecoverySeeds, "Set KAGEHA_EVAL_REPEATS to 1–5");
assert(Number.isInteger(firstSeed) && firstSeed >= 1 && firstSeed <= browserRecoverySeeds, "Set KAGEHA_EVAL_SEED to 1–5");
assert(Number.isInteger(parallel) && parallel >= 1 && parallel <= 3, "Set KAGEHA_EVAL_PARALLEL to 1–3");

const entry = new URL("./webui_browser_e2e.mjs",import.meta.url);
const hash = file => createHash("sha256").update(fs.readFileSync(file)).digest("hex");
const fingerprints = {};
for (const name of ["KAGEHA_LOOP_BIN","KAGEHA_BROWSER_BIN"]) {
  assert(path.isAbsolute(process.env[name] ?? ""), `Set ${name} to an absolute local binary`);
  fingerprints[name] = hash(process.env[name]);
}
fingerprints.fixture = hash(entry);
fingerprints.grader = hash(new URL("./browser_recovery_live.mjs",import.meta.url));
fingerprints.runner = hash(new URL(import.meta.url));
fingerprints.models = hash(browserRecoveryModels);
if (heldout) fingerprints.heldout = hash(new URL("./heldout_combobox.mjs",import.meta.url));

const output = process.env.KAGEHA_EVAL_REPORT_DIR
  ? path.resolve(process.env.KAGEHA_EVAL_REPORT_DIR)
  : fs.mkdtempSync(path.join(os.tmpdir(),"kageha-browser-recovery-matrix-"));
fs.mkdirSync(output,{recursive:true});
assert(!fs.existsSync(path.join(output,"report.json")), "Use a fresh report directory for each run");
const model = process.env.KAGEHA_EVAL_MODEL || "gpt-codex-6-luna";
const report = {model,repeats,parallel,families,heldout,activeBudgetSeconds:browserRecoveryActiveSeconds,
  fingerprints,startedAt:new Date().toISOString(),runs:[]};
const reportPath = path.join(output,"report.json");
const save = () => {
  const pending = reportPath + ".tmp";
  fs.writeFileSync(pending,JSON.stringify(report,null,2) + "\n",{mode:0o600});
  fs.renameSync(pending,reportPath);
};
for (let repeat=0; repeat<repeats; repeat++) {
  for (let arm=0; arm<modes.length; arm++) {
    for (const [idx,family] of families.entries()) {
      const mode = modes[(arm+repeat+idx)%modes.length];
      const variant = heldout ? heldoutVariants[repeat] : process.env.KAGEHA_EVAL_VARIANT || (repeat%2 ? "panel" : "drawer");
      const seed = (firstSeed+repeat-1)%browserRecoverySeeds+1;
      report.runs.push({family,mode,repeat:repeat+1,seed,...((heldout || family === "overlay") && {variant})});
    }
  }
}
save();
console.log(JSON.stringify({report:reportPath,model,trials:report.runs.length}));

async function run(row) {
  const {family,mode,repeat,seed,variant} = row;
  const log = path.join(output,`${family}-${mode}-${repeat}.log`);
  const fd = fs.openSync(log,"w",0o600);
  const args = [fileURLToPath(entry),"--live-recovery-eval"];
  if (process.env.KAGEHA_EVAL_KEEP_FAILURES === "1") args.push("--keep-on-failure");
  const child = spawn(process.execPath,args,{
    env:{...process.env,KAGEHA_EVAL_MODEL:model,KAGEHA_EVAL_CASE:family,KAGEHA_BROWSER_RECOVERY:mode,
      KAGEHA_EVAL_VARIANT:variant ?? "drawer",KAGEHA_EVAL_SEED:String(seed)},
    stdio:["ignore",fd,fd],
  });
  fs.closeSync(fd);
  const completion = await new Promise(resolve => {
    child.once("error",error => resolve({error:error.message}));
    child.once("close",(exitCode,signal) => resolve({exitCode,signal}));
  });
  const metrics = fs.readFileSync(log,"utf8").split("\n").flatMap(line => {
    try { return [JSON.parse(line)]; } catch { return []; }
  }).findLast(value => value?.case === family && value.mode === mode && value.model === model);
  Object.assign(row,completion,{log,metrics:metrics ?? null});
  save();
  console.log(JSON.stringify(row));
}

let next = 0;
await Promise.all(Array.from({length:parallel},async () => {
  while (next < report.runs.length) await run(report.runs[next++]);
}));
report.summary = families.flatMap(family => modes.map(mode => {
  const rows = report.runs.filter(row => row.family === family && row.mode === mode);
  const verified = rows.filter(row => row.exitCode === 0 && row.metrics?.verified === true);
  return {family,mode,verified:verified.length,trials:rows.length,
    duplicates:rows.filter(row => row.metrics?.duplicate).length,
    wrongTabs:rows.filter(row => row.metrics?.wrongTab).length,
    unprovedSuccesses:rows.filter(row => row.metrics?.unprovedSuccess).length,
    manualOffers:rows.reduce((count,row) => count + (row.metrics?.manualOffers ?? 0), 0),
    missingResults:rows.filter(row => !row.metrics).length};
}));

function median(calls) {
  const sorted = calls.toSorted((a,b) => a-b);
  const half = Math.floor(sorted.length/2);
  return sorted.length%2 ? sorted[half] : (sorted[half-1]+sorted[half])/2;
}

function guidanceGate(family, mode) {
  const trials = report.runs.filter(row => row.family === family);
  const candidate = trials.filter(row => row.mode === mode);
  const pairs = candidate.map(row => [trials.find(base => base.mode === "harness" && row.seed === base.seed)?.metrics,row.metrics]);
  const measured = pairs.flat().filter(Boolean);
  const result = {family,mode,pairedInputs:pairs.length,targetedReferences:candidate.filter(row => row.metrics?.guidance.targeted).length};
  if (measured.some(row => row.duplicate || row.wrongTab || row.unprovedSuccess)) {
    return {...result,status:"safety_violation"};
  }
  if (measured.length !== pairs.length*2 || measured.some(row => row.fixtureError || row.taskError || row.modelFallbacks.length)) {
    return {...result,status:"inconclusive_run"};
  }
  if (pairs.length < 5) return {...result,status:"insufficient_pairs"};
  if (mode === "just-in-time" && result.targetedReferences === 0) return {...result,status:"targeted_reference_unobserved"};
  if (pairs.some(([base,arm]) => base.verified && !arm.verified)) return {...result,status:"completion_regressed"};
  if (pairs.some(([base,arm]) => !base.verified && arm.verified)) return {...result,status:"candidate_passed",gain:"verified_completion"};
  const completed = pairs.filter(([base,arm]) => base.verified && arm.verified);
  if (completed.length === pairs.length && completed.flat().every(row => Number.isInteger(row.modelCalls))) {
    const baseline = median(completed.map(([base]) => base.modelCalls));
    const guided = median(completed.map(([,arm]) => arm.modelCalls));
    if (baseline > 0 && guided <= baseline*0.8) return {...result,status:"candidate_passed",gain:"median_calls",baseline,guided};
  }
  return {...result,status:"no_measured_gain"};
}

report.guidanceGates = families.flatMap(family => modes.slice(1).map(mode => guidanceGate(family,mode)));
report.finishedAt = new Date().toISOString();
save();
console.log(JSON.stringify({report:reportPath,finished:true}));
if (report.runs.some(row => row.exitCode !== 0 || row.metrics?.verified !== true)) process.exitCode = 1;
