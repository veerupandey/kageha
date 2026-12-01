import assert from "node:assert/strict";
import {test} from "node:test";
import {setTimeout as delay} from "node:timers/promises";
import {initActions} from "./actions.mjs";
import {journal,receive} from "./assistant.mjs";
import {configureContinuity} from "./continuity.mjs";
import {advance,worker} from "./runtime.mjs";

const origin = "https://personal.example";
const draft = {id:"11111111-1111-4111-8111-111111111111",state:"draft",version:"v1",count:5,
  caption:"Clumps trying to ruin the plot?",review:origin+"/personal/#instagram=11111111-1111-4111-8111-111111111111"};
const cfg = {hosted:{origin},personalContinuity:"imessage"};
const question = {action:"ask_human",approval_id:"question-caption",session_id:"session-caption",turn_id:"turn-caption",
  question:"Could you share the Personal desk draft link so I can save the caption?"};
const edit = "Please edit the caption on that Instagram draft.";

function fixture(t, state = "working", pending = question, brief = edit) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,"imessage");
  receive(db,{id:"linq:original-caption-edit",channel:"imessage",text:brief});
  const decision = state === "waiting" ? JSON.stringify(pending) : null;
  db.prepare("UPDATE tasks SET state=?,session=?,turn=?,decision=?").run(state,question.session_id,question.turn_id,decision);
  const task = () => db.prepare("SELECT * FROM tasks").get();
  const calls = [];
  const api = async (route, payload) => {
    calls.push({route,payload});
    if (route.includes("/events?")) return {events:[],next_after:3,live:{pending_approval:pending}};
    assert.equal(route,"/api/sessions/session-caption/questions/question-caption");
    return {ok:true};
  };
  const answers = () => calls.filter(row=>row.route.includes("/questions/"));
  const prompts = () => db.prepare("SELECT text FROM outbox WHERE id GLOB 'decision:*'").all();
  return {db,task,api,answers,prompts};
}

test("a new caption link question continues on its original turn when the gateway can identify the exact draft", async t=>{
  const {task,db,api,answers,prompts} = fixture(t);
  await advance(db,task(),api,assert.fail,{...cfg,instagramCaptionTarget:(selected,evidence)=>{
    assert.equal(selected.id,task().id);
    assert.deepEqual(evidence,{requireExactEvidence:true});
    return draft;
  }});
  assert.equal(answers().length,1);
  assert.ok(answers()[0].payload.answer.includes(draft.review));
  assert.ok(answers()[0].payload.answer.includes('"version":"v1"'));
  assert.match(answers()[0].payload.answer,/edit_caption/);
  assert.deepEqual(prompts(),[]);
});

test("existing or unresolved questions and compound instructions do not auto-answer", async t=>{
  for (const [label,state,pending,brief,found] of [
    ["already waiting","waiting",question,edit,draft],
    ["uncertain draft","working",question,edit,null],
    ["foreign turn","working",{...question,turn_id:"different-turn"},edit,draft],
    ["explicit choice","working",{...question,options:["Draft one","Draft two"]},edit,draft],
    ["publication permission","working",{...question,question:"Can you share the draft link and approve posting it?"},edit,draft],
    ["compound request","working",question,"Please edit the caption on that Instagram draft and publish it.",draft],
  ]) await t.test(label,async t=>{
    const {task,db,api,answers,prompts} = fixture(t,state,pending,brief);
    await advance(db,task(),api,assert.fail,{...cfg,instagramCaptionTarget:()=>found});
    assert.equal(answers().length,0);
    assert.equal(prompts().length,1);
    assert.equal(task().state,"waiting");
  });
});

test("a caption version change stops the queued answer before native or file dispatch", async t=>{
  const {db,task,api,answers} = fixture(t,"waiting");
  db.prepare("INSERT INTO commands(id,task,kind,text,decision) VALUES(?,?,'answer',?,?)")
    .run("linq:caption-confirmation",task().id,"Confirmed saved-draft reference: "+draft.review,task().decision);
  const command = () => db.prepare("SELECT state FROM commands WHERE id='linq:caption-confirmation'").get().state;
  api.file = assert.fail;
  worker(db,api,assert.fail,{...cfg,instagramCaptionTarget:()=>null})();
  for (let n=0; n<100 && !task().cursor; n++) await delay(10);
  assert.equal(task().cursor,3);
  assert.equal(command(),"failed");
  assert.equal(answers().length,0);
  assert.equal(task().state,"waiting");
  assert.match(db.prepare("SELECT text FROM outbox WHERE id='caption-changed:linq:caption-confirmation'").get().text,/saved draft changed/i);
});
