import { strict as assert } from 'node:assert';
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs';
import { randomBytes } from 'node:crypto';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import { DatabaseSync } from 'node:sqlite';
const root=mkdtempSync('/tmp/kageha-goal-mode-');
const workspace=join(root,'workspace');mkdirSync(workspace);
writeFileSync(join(workspace,'first.txt'),'First verified result.');
writeFileSync(join(workspace,'second.txt'),'Second verified result.');
writeFileSync(join(root,'key'),randomBytes(32),{mode:0o600});
writeFileSync(join(root,'models.yaml'),'models: []\nroles: {}\n');
const token=randomBytes(24).toString('hex');
const calls=[];
let base;
const binary = process.env.KAGEHA_LOOP_BIN || fileURLToPath(new URL('../../../target/debug/kageha-loop', import.meta.url));
const standalone = process.argv.includes('--standalone');
const runtimeBinary = process.env.KAGEHA_RUNTIME_BIN || fileURLToPath(new URL('../../../target/debug/kageha-runtime-service', import.meta.url));
const runtimeToken = join(root, 'runtime-token');
let runtime, runtimeUrl;
function call(name, args, id) { return {content:null,tool_calls:[{id,type:'function',function:{name,arguments:JSON.stringify(args)}}]}; }
const provider=createServer(async (req,res)=>{
  const parts=[];for await(const part of req) parts.push(part);
  const body=JSON.parse(Buffer.concat(parts));
  const messages=body.messages;
  const last=messages.at(-1);
  const planning=messages.some(m=>String(m.content).includes('Plan this task without executing it'));
  const approvedPlan=messages.some(m=>String(m.content).includes('Execute this approved plan.'));
  const goal=messages.some(m=>String(m.content).includes('Pursue the durable goal'));
  const continuation=messages.some(m=>String(m.content).includes('Continue the active goal from the verified checkpoint'));
  const blocked=messages.some(m=>String(m.content).includes('Blocked goal fixture'));
  const prompt = messages.filter(message => message.role === "user").map(message => message.content).join("\n");
  const continuedPlanFixture = prompt.includes('Plan continuation fixture');
  const autoPlanFixture = prompt.includes('Suggest Plan fixture');
  const goalPlanFixture = prompt.includes('Goal replanning fixture');
  const handoffFixture = goal && prompt.includes('Verify both fixture files.');
  const checkpointResult = handoffFixture && messages.find(message => message.tool_call_id === 'decision-first');
  const checkpointRequest = checkpointResult && messages.find(message =>
    message.tool_calls?.some(tool => tool.id === 'decision-first'));
  const omitDecision = prompt.includes('Omit the progress decision fixture.');
  const proposal = prompt.includes("Use a new scope.") ? null
    : prompt.includes("Suggest Plan fixture") ? "plan"
    : prompt.includes("Suggest Goal fixture") ? "goal"
    : prompt.includes("Extend fixture") || prompt.includes("Access blocker fixture") ? "extend"
    : null;
  const id=continuation?'second':'first';
  let reply;
  if(planning) {
    const first={id:'read',title:'Read first fixture',depends_on:[],acceptance_criteria:['Fixture read']};
    const plan={objective:'Review fixture',steps:[first]};
    if (continuedPlanFixture) {
      plan.steps.push({id:'verify',title:'Verify second fixture',depends_on:['read'],acceptance_criteria:['Second fixture checked']});
      plan.outcomes=[{id:'both',text:'Both fixture results verified',required:true}];
    }
    reply={content:JSON.stringify(plan)};
  }
  else if(approvedPlan && autoPlanFixture) {
    if (last.tool_call_id === 'switch-proof') {
      reply=call('task_plan_update',{step_id:'read',status:'completed',evidence:['switch-proof']},'switch-complete');
    } else if (last.tool_call_id === 'switch-complete') {
      reply={content:'The first fixture was verified against its source.'};
    } else reply=call('read_file',{path:'first.txt'},'switch-proof');
  }
  else if(approvedPlan && continuedPlanFixture) {
    if (prompt.includes('CONTINUE BABES')) {
      if (last.tool_call_id === 'plan-second') reply=call('task_plan_update',{step_id:'verify',status:'completed',evidence:['plan-second'],outcome_ids:['both']},'complete-plan');
      else if (last.tool_call_id === 'complete-plan') reply={content:'Both fixtures verified against the approved plan.'};
      else reply=call('read_file',{path:'second.txt'},'plan-second');
    } else if(last.tool_call_id === 'plan-first') {
      reply=call('task_plan_update',{step_id:'read',status:'completed',evidence:['plan-first']},'checkpoint-plan');
    } else if(messages.some(message => message.tool_call_id === 'checkpoint-plan')) {
      reply={content:'First fixture verified. The second fixture still needs checking.'};
    } else reply=call('read_file',{path:'first.txt'},'plan-first');
  }
  else if(goal && messages.some(m=>String(m.content).includes('Pause fixture'))) { await sleep(1200); reply={content:'Paused fixture.'}; }
  else if (goal && goalPlanFixture) {
    if (last.tool_call_id === 'strategy-contract') {
      reply=call('propose_run_change',{kind:'plan',reason:'The read has distinct verification steps.',next_action:'Draft a working strategy.'},'strategy');
    } else if (last.tool_call_id === 'strategy') {
      assert.equal(JSON.parse(last.content).status,'planned');
      reply=call('read_file',{path:'first.txt'},'strategy-proof');
    } else if (last.tool_call_id === 'strategy-proof') {
      reply=call('goal_update',{status:'progress',reason:'The first source is verified; check the second.'},'strategy-checkpoint');
    } else if (last.tool_call_id === 'strategy-checkpoint') {
      reply={content:'The first fixture is verified. The second fixture is still pending.'};
    } else if (last.tool_call_id === 'strategy-second') {
      reply=call('goal_update',{status:'completed',reason:'Both sources are verified.'},'strategy-done');
    } else if (last.tool_call_id === 'strategy-done') {
      reply={content:'Both fixture sources were verified using the working plan.'};
    } else if (continuation) {
      assert(messages.some(message => String(message.content).includes('Saved working plan for this Goal')));
      reply=call('read_file',{path:'second.txt'},'strategy-second');
    } else {
      reply=call('record_required_outcomes',{outcomes:[{
        id:'both',description:'Verify both source fixtures',kind:'answer',verify:'Read each fixture and report its result.',
      }]},'strategy-contract');
    }
  }
  else if (!goal && proposal) {
    if (prompt.includes("I accepted Extend execution budget")) {
      reply = { content: "The approved extra turn finished." };
    } else if (last.role === "tool" && last.tool_call_id === "proposal") {
      reply = String(last.content).includes('"status":"continuing"')
        ? call("read_file", {path: "second.txt"}, "continued-read")
        : {content: "The verified result and next step are saved."};
    } else if (last.tool_call_id === "continued-read") {
      reply = {content: "Verified both files in the original turn."};
    } else if (autoPlanFixture && !messages.some(m => m.tool_call_id === 'switch-contract')) {
      reply=call('record_required_outcomes',{outcomes:[{
        id:'source',description:'Verify the first fixture',kind:'answer',verify:'Confirm its contents from a successful read.',
      }]},'switch-contract');
    } else if (proposal === "extend" && last.role !== "tool") {
      reply = call("read_file", { path: "first.txt" }, "extension-evidence");
    } else if (prompt.includes("Access blocker fixture") && last.tool_call_id === "extension-evidence") {
      reply = call("integration_read", { integration: "gmail", operation: "status" }, "access");
    } else {
      reply = call("propose_run_change", {
        kind: proposal,
        reason: "Review the next step from the checkpoint.",
        next_action: "Verify the remaining fixture.",
        completion_condition: "Both fixture files have been verified.",
        evidence: proposal === "extend" ? ["extension-evidence"] : [],
      }, "proposal");
    }
  }
  else if (prompt.includes('Resume checkpoint fixture.')) {
    reply = prompt.includes('Continue from the saved checkpoint.')
      ? { content: messages.some(message => message.tool_call_id === 'resume-read') ? 'Checkpoint retained.' : 'Checkpoint lost.' }
      : last.role === 'tool' ? { content: 42 } : call('read_file', { path: 'first.txt' }, 'resume-read');
  }
  else if(!goal) reply={content:'Normal mode result.'};
  else if (prompt.includes('Deliver proof across goal turns.')) {
    if (String(last.content).includes('Conclude this turn')) {
      reply = {content: continuation ? 'The proof file is verified.' : 'The source is read. Writing proof is next.'};
    } else if (!continuation && omitDecision && messages.some(message => message.tool_call_id === 'source-read')) {
      reply = {content:'The source is verified. The proof artifact still needs to be written.'};
    } else if (!continuation && last.role !== 'tool') {
      reply = call('record_required_outcomes', {outcomes: [
        {id: 'proof', description: 'Deliver the proof file', kind: 'artifact', verify: 'Registered proof artifact exists'},
      ]}, 'record-proof');
    } else if (last.tool_call_id === 'record-proof') {
      reply = call('read_file', {path: 'first.txt'}, 'source-read');
    } else if (last.tool_call_id === 'source-read') {
      reply = call('goal_update', {status: 'completed', reason: 'The source was read.'}, 'premature-proof');
    } else if (last.tool_call_id === 'premature-proof') {
      assert(String(last.content).includes('Attach verified proof'));
      reply = call('goal_update', {status: 'progress', reason: 'Source read. Write the proof file next.', evidence: ['source-read']}, 'source-verified');
    } else if (last.tool_call_id === 'proof-file') {
      reply = call('record_outcome_evidence', {outcome_id: 'proof', reference: JSON.parse(last.content).artifact_path}, 'attach-proof');
    } else if (last.tool_call_id === 'attach-proof' && JSON.parse(last.content).verified_reference) {
      reply = call('goal_update', {status: 'completed', reason: 'Proof artifact verified.', evidence: ['proof-file']}, 'proof-verified');
    } else {
      reply = call('write_file', {path: 'outputs/goal-proof.txt', content: 'Source checked.'}, 'proof-file');
    }
  }
  else if (handoffFixture && !continuation && checkpointResult) {
    // Let older runtimes finish so the explicit assertion below catches the extra model call.
    reply={content:'First result verified. The second is next.'};
  }
  else if (handoffFixture && !continuation && last.tool_call_id === 'goal-contract') {
    reply=call('goal_update',{status:'progress',reason:'Try saving progress before reading either source.'},'rejected-checkpoint');
    reply.tool_calls.push(...call('read_file',{path:'first.txt'},'first').tool_calls);
  }
  else if(last.role==='tool' && String(last.content).includes('Conclude this turn')) reply={content:blocked?'Waiting for the missing fixture.':continuation?'Both results are verified.':'First result verified. The second is next.'};
  else if (blocked && last.tool_call_id === 'missing-prerequisite') {
    reply=call('report_blocker',{outcome_id:'answer', category:'missing_input',
      reason:'The required source file is missing. Supply the source file.',references:['missing-prerequisite']},'prove-blocker');
  }
  else if (blocked && last.tool_call_id === 'prove-blocker') reply=call('goal_update',{status:'blocked',reason:'The required source file is unavailable.'},'decision-blocked');
  else if (last.tool_call_id === 'goal-contract') reply=call('read_file',
    {path:blocked?'missing-fixture.txt':id+'.txt'},blocked?'missing-prerequisite':id);
  else if(last.role==='tool') {
    reply=call('goal_update',{status:continuation?'completed':'progress',reason:continuation?'Both fixture files verified.':'First file read. Read the second file next.',evidence:[id]},'decision-'+id);
    if (handoffFixture && !continuation) {
      assert.equal(last.tool_call_id,'first', 'a rejected checkpoint must leave its trailing source read running');
      assert(messages.some(message => message.tool_call_id === 'rejected-checkpoint'
        && String(message.content).includes('no new verified task result')));
      reply.tool_calls.push(...call('read_file',{path:'second.txt'},'after-goal-checkpoint').tool_calls);
    }
  }
  else if (!continuation) reply=call('record_required_outcomes',{outcomes:[
    {id:'answer',description:blocked?'Answer with facts from the required source file':'Verify and summarize both fixture files',kind:'answer',verify:'Final answer includes the source facts.'},
  ]},'goal-contract');
  else reply=call('read_file',{path:id+'.txt'},id);
  calls.push({planning,goal,continuation,autoPlanFixture,goalPlanFixture,handoffFixture,
    savedHandoff: Boolean(checkpointResult && String(checkpointResult.content).includes('"status":"progress"')
      && messages.some(message => message.tool_call_id === 'first' && String(message.content).includes('First verified result.'))),
    checkpointToolsPaired: Boolean(checkpointRequest?.tool_calls?.every(tool =>
      messages.some(message => message.tool_call_id === tool.id))),
    tools:body.tools?.length || 0,tool:reply.tool_calls?.[0]?.function.name});
  res.setHeader('Content-Type','application/json');
  res.end(JSON.stringify({choices:[{message:{role:'assistant',...reply},finish_reason:reply.tool_calls?'tool_calls':'stop'}]}));
});
await new Promise(resolve=>provider.listen(0,'127.0.0.1',resolve));
let child;
let startupLog = "";
function startBackend() {
  base = undefined;
  startupLog = "";
  child = spawn(binary, ["serve", workspace, join(root, "state"), "127.0.0.1:0"], {
    env: {
      HOME: root,
      PATH: process.env.PATH,
      KAGEHA_SERVER_TOKEN: token,
      KAGEHA_CREDENTIAL_KEY_FILE: join(root, "key"),
      KAGEHA_MODELS_FILE: join(root, "models.yaml"),
      KAGEHA_LEGACY_SESSIONS_DIR: join(root, "no-legacy"),
      KAGEHA_PROVIDER_URL: `http://127.0.0.1:${provider.address().port}/v1/chat/completions`,
      KAGEHA_MODEL: "goal-fixture",
      ...(runtimeUrl ? {KAGEHA_RUNTIME_SERVICE_URL:runtimeUrl,KAGEHA_RUNTIME_SERVICE_TOKEN_FILE:runtimeToken} : {}),
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.stderr.on("data", chunk => {
    startupLog += chunk;
    const address = startupLog.match(/Rust chat service listening on (127\.0\.0\.1:\d+)/)?.[1];
    if (address) base = `http://${address}`;
  });
}
async function stopBackend() {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const exited = new Promise(resolve => child.once("exit", resolve));
  child.kill();
  await exited;
}
async function api(path,body) {
  const response=await fetch(base+path,{method:body?'POST':'GET',headers:{Authorization:'Bearer '+token,'Content-Type':'application/json'},body:body?JSON.stringify(body):undefined,signal:AbortSignal.timeout(10000)});
  const data=await response.json();
  assert(response.ok,JSON.stringify(data));
  return data;
}
async function until(fn) {
  for(let i=0;i<100;i++){try{const result=await fn();if(result)return result;}catch{} await sleep(100);}
  throw Error('Timed out: '+JSON.stringify(calls)+'\n'+startupLog);
}
async function session(){return (await api('/api/sessions',{})).session_id;}
async function run(chat,mode,message,path='/api/chat/send',extra={}) {
  return api(path,{session_id:chat,client_request_id:randomBytes(12).toString('hex'),agent_mode:mode,message,...extra});
}
try{
  if (standalone) {
    writeFileSync(runtimeToken, randomBytes(32).toString('hex'), {mode:0o600});
    runtime = spawn(runtimeBinary,['bridge','--state',join(root,'runtime'),'--token-file',runtimeToken,'--bind','127.0.0.1:0'],{
      env:{PATH:process.env.PATH},stdio:['ignore','pipe','pipe'],
    });
    let log = '';
    const record = chunk => {log += chunk;};
    runtime.stderr.on('data', record);
    runtime.stdout.on('data', record);
    runtimeUrl = await until(() => {
      const address = log.match(/runtime bridge listening on (127\.0\.0\.1:\d+)/)?.[1];
      return address && `http://${address}`;
    });
  }
  startBackend();
  await until(()=>api('/health'));
  const normal=await session();await run(normal,'normal','Give a normal answer.');
  assert.equal((await api('/api/sessions/'+normal+'/goal')).goal,null);
  assert(!calls.some(c=>c.planning));
  const goal=await session();
  const checkpoint=await run(goal,'goal','Verify both fixture files.');
  assert.equal(checkpoint.status,'unverified');
  const completed=await until(async()=>{
    const {goal:state}=await api('/api/sessions/'+goal+'/goal');
    return state?.state==='completed'&&state;
  });
  assert.equal(completed.turns,2);
  assert.deepEqual(calls.filter(c=>c.goal&&c.tool==='read_file').map(c=>c.continuation),[true]);
  const handoffCalls=calls.filter(c=>c.handoffFixture);
  assert.deepEqual(handoffCalls.filter(c=>!c.continuation).map(c=>c.tool),
    ['record_required_outcomes','goal_update','goal_update'], 'the saved checkpoint must end the source turn without another model request');
  const successorCall=handoffCalls.find(c=>c.continuation);
  assert(successorCall?.savedHandoff, 'the successor must receive the saved proof and checkpoint result');
  assert(successorCall.checkpointToolsPaired, 'the checkpoint batch must remain valid in the successor provider transcript');
  const {events:handoffEvents}=await api(`/api/sessions/${goal}/events`);
  const sourceDispatches=handoffEvents.filter(event=>event.turn_id===completed.id && event.tool_card?.status==='pending');
  assert.deepEqual(sourceDispatches.map(event=>event.tool_card.id), ['goal-contract','rejected-checkpoint','first','decision-first'],
    'a sibling call after a saved checkpoint must never dispatch in the source turn');
  assert(!handoffEvents.some(event=>event.tool_card?.id==='after-goal-checkpoint'),
    'undispatched siblings must not appear as tool attempts');
  const savedCheckpoint=handoffEvents.find(event=>event.turn_id===completed.id
    && event.tool_card?.id==='decision-first' && event.tool_card.status==='done');
  const nextRead=handoffEvents.find(event=>event.turn_id===completed.turn
    && event.tool_card?.id==='second' && event.tool_card.status==='pending');
  assert(savedCheckpoint && nextRead && savedCheckpoint.sequence<nextRead.sequence,
    'the successor must run only after the original progress is saved');
  const proofGoal = await session();
  await run(proofGoal, 'goal', 'Deliver proof across goal turns.');
  const proofCompleted = await until(async () => {
    const { goal: state } = await api(`/api/sessions/${proofGoal}/goal`);
    return state?.state === 'completed' && state;
  });
  assert.equal(proofCompleted.turns, 2);
  const omittedGoal = await session();
  const omittedCheckpoint = await run(omittedGoal, 'goal', 'Deliver proof across goal turns. Omit the progress decision fixture.');
  assert.equal(omittedCheckpoint.status, 'unverified');
  const omittedCompleted = await until(async () => {
    const { goal: state } = await api(`/api/sessions/${omittedGoal}/goal`);
    return state?.state === 'completed' && state;
  });
  assert.equal(omittedCompleted.turns, 2);
  const beforeRestart = calls.length;
  await stopBackend();
  startBackend();
  await until(() => api("/health"));
  assert.equal((await api(`/api/sessions/${goal}/goal`)).goal.state, "completed");
  await sleep(750);
  assert.equal(calls.length, beforeRestart, "restart must not replay a completed goal");
  const blocked=await session();await run(blocked,'goal','Blocked goal fixture.');
  await until(async()=> (await api('/api/sessions/'+blocked+'/goal')).goal?.state==='blocked');
  await sleep(700);
  assert.equal((await api('/api/sessions/'+blocked+'/goal')).goal.turns,1);
  const paused=await session();
  await run(paused,'goal','Pause fixture.','/api/chat/stream',{event_stream:'session'});
  await until(async()=> (await api('/api/sessions/'+paused+'/goal')).goal?.state==='active');
  assert.equal((await api('/api/sessions/'+paused+'/goal',{action:'pause'})).goal.state,'paused');
  await sleep(750);
  assert.equal((await api('/api/sessions/'+paused+'/goal')).goal.turns,1);
  async function pending(chat) {
    return until(async () => (await api(`/api/sessions/${chat}/run-change`)).proposal);
  }
  const promotedPlan = await session();
  const switchResult = await run(promotedPlan, "normal", "Suggest Plan fixture.");
  assert.equal(switchResult.status, 'unverified');
  await until(async () => (await api(`/api/sessions/${promotedPlan}/design`)).awaiting_build);
  const draftApproval = await until(async () => (await api(`/api/sessions/${promotedPlan}`)).pending_approval);
  assert.equal(draftApproval.action, 'approve_plan');
  assert.equal((await api(`/api/sessions/${promotedPlan}/run-change`)).proposal, null);
  assert(calls.some(c=>c.autoPlanFixture && c.planning && c.tools===0));
  assert(!calls.some(c=>c.autoPlanFixture && c.tool==='read_file'));
  await api('/api/approvals',{approval_id:draftApproval.approval_id,approved:true});
  await until(async () => (await api(`/api/sessions/${promotedPlan}/design`)).todo_board.complete);
  assert.equal(calls.filter(c=>c.autoPlanFixture && c.planning).length,1);
  const replanning = await session();
  await run(replanning,'goal','Goal replanning fixture. Verify the first and second fixtures.');
  const replanned = await until(async () => {
    const {goal} = await api(`/api/sessions/${replanning}/goal`);
    return goal?.state === 'completed' && goal;
  });
  assert.equal(replanned.turns,2);
  assert.equal((await api(`/api/sessions/${replanning}`)).pending_approval,null);
  assert.equal((await api(`/api/sessions/${replanning}/run-change`)).proposal,null);
  assert(calls.some(c=>c.goalPlanFixture && c.planning && c.tools===0));
  const promotedGoal = await session();
  await run(promotedGoal, "normal", "Suggest Goal fixture.");
  const goalProposal = await pending(promotedGoal);
  await api(`/api/sessions/${promotedGoal}/run-change`, { action: "accept", turn: goalProposal.turn });
  const goalState = await until(async () => {
    const { goal } = await api(`/api/sessions/${promotedGoal}/goal`);
    return goal?.state === "completed" && goal;
  });
  assert(goalState.objective.includes("Both fixture files have been verified."));

  const previousPolicy = (await api("/api/settings/persistence")).policy;
  await api("/api/settings/persistence", {...previousPolicy, enabled: true});
  const autonomous = await session();
  await run(autonomous, "normal", "Extend fixture.");
  const detail = await api(`/api/sessions/${autonomous}`);
  assert(detail.messages.some(message => message.text === "Verified both files in the original turn."));
  assert.equal((await api(`/api/sessions/${autonomous}/run-change`)).proposal, null);
  // Requests pinned to legacy mode still use a reviewed successor.
  await api("/api/settings/persistence", {...previousPolicy, enabled: false});
  const extended = await session();
  await run(extended, "normal", "Extend fixture.");
  const extension = await pending(extended);
  assert.equal(extension.model_calls, 128);
  await stopBackend();
  startBackend();
  await until(() => api("/health"));
  assert.equal((await pending(extended)).turn, extension.turn);
  const decision = { action: "accept", turn: extension.turn };
  const [firstAcceptance, secondAcceptance] = await Promise.all([
    api(`/api/sessions/${extended}/run-change`, decision),
    api(`/api/sessions/${extended}/run-change`, decision),
  ]);
  assert.equal(firstAcceptance.proposal.successor, secondAcceptance.proposal.successor);
  await until(async () => {
    const result = await api(`/api/sessions/${extended}/events`);
    return result.events?.some(event => event.turn_id === firstAcceptance.proposal.successor && event.kind === "done");
  });

  await api("/api/settings/persistence", previousPolicy);
  const dismissed = await session();
  await run(dismissed, "normal", "Suggest Goal fixture.");
  const dismissal = await pending(dismissed);
  await api(`/api/sessions/${dismissed}/run-change`, { action: "dismiss", turn: dismissal.turn });
  assert.equal((await api(`/api/sessions/${dismissed}/run-change`)).proposal, null);
  assert.equal((await api(`/api/sessions/${dismissed}/goal`)).goal, null);

  const superseded = await session();
  await run(superseded, "normal", "Suggest Goal fixture.");
  const stale = await pending(superseded);
  await run(superseded, "normal", "Use a new scope.");
  await assert.rejects(
    api(`/api/sessions/${superseded}/run-change`, { action: "accept", turn: stale.turn }),
    /no longer pending/,
  );
  assert.equal((await api(`/api/sessions/${superseded}/goal`)).goal, null);

  const missingAccess = await session();
  await run(missingAccess, "normal", "Access blocker fixture.");
  assert.equal((await api(`/api/sessions/${missingAccess}/run-change`)).proposal, null);
  const plan=await session();
  await run(plan,'plan','Make a plan to read the first fixture.','/api/chat/stream',{event_stream:'session'});
  await until(async()=> (await api('/api/sessions/'+plan+'/design')).awaiting_build===true);
  assert.equal((await api('/api/sessions/'+plan+'/goal')).goal,null);
  assert.equal(calls.filter(c=>c.planning).length,3);
  const continuedPlan = await session();
  await run(continuedPlan,'plan','Plan continuation fixture. Verify both results.', '/api/chat/stream',{event_stream:'session'});
  const build = await until(async () => (await api(`/api/sessions/${continuedPlan}`)).pending_approval);
  assert.equal(build.action, 'approve_plan');
  await api('/api/approvals', {approval_id:build.approval_id, approved:true});
  await until(async () => (await api(`/api/sessions/${continuedPlan}/events`)).events?.some(event => event.kind === 'done'));
  assert.equal((await api(`/api/sessions/${continuedPlan}/design`)).todo_board.complete, false);
  const plannerCalls = calls.filter(c=>c.planning).length;
  const continuedPlanResult = await run(continuedPlan, 'plan','CONTINUE BABES');
  assert.equal(continuedPlanResult.status, 'success');
  assert.equal((await api(`/api/sessions/${continuedPlan}/design`)).todo_board.complete, true);
  assert.equal(calls.filter(c=>c.planning).length, plannerCalls, 'follow-up reused the approved revision');
  const resumeChat = await session();
  await run(resumeChat, 'normal', 'Resume checkpoint fixture.');
  const saved = await until(async () => {
    const detail = await api(`/api/sessions/${resumeChat}`);
    return detail.messages?.find(message => message.resume?.allowed);
  });
  const resumeBody = {
    session_id: resumeChat, client_request_id: 'resume-fixture', message: 'Resume task',
    resume_turn_id: saved.turn_id,
  };
  const journal = new DatabaseSync(join(root, 'state', 'native-chats.sqlite'));
  try {
    journal.exec('PRAGMA busy_timeout = 5000');
    const setPhase = journal.prepare('UPDATE ui_turn_checkpoints SET phase=? WHERE turn_id=?');
    setPhase.run('unverified', saved.turn_id);
    await assert.rejects(api('/api/chat/send', resumeBody), /original receipt/);
    setPhase.run('ready', saved.turn_id);
  } finally { journal.close(); }
  await api('/api/chat/send', resumeBody);
  await api('/api/chat/send', resumeBody);
  const resumed = await api(`/api/sessions/${resumeChat}`);
  assert.equal(resumed.messages.filter(message => message.text === 'Checkpoint retained.').length, 1);
  console.log(`PASS (${standalone ? 'standalone' : 'embedded'}): Normal direct, autonomous Plan draft, approval-gated Plan execution, direct Goal checkpoint handoff, Goal replanning, restart, blocker, pause, and budget extensions`);
} finally {
  await stopBackend();
  if (runtime && runtime.exitCode === null && runtime.signalCode === null) {
    const exited = new Promise(resolve => runtime.once('exit',resolve));
    runtime.kill();
    await exited;
  }
  provider.closeAllConnections();provider.close();
  rmSync(root,{recursive:true,force:true});
}
