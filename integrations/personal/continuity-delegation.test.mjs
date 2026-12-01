import assert from "node:assert/strict";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity, conversationFollowup, workRun } from "./continuity.mjs";
import { advance } from "./runtime.mjs";
import { bindTopicSession, topicReceiver } from "./topic-routing.mjs";

const channel = "imessage";
const cfg = {personalContinuity:"imessage",personalTopicRouting:"imessage"};

function fixture(t) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,cfg.personalContinuity);
  initActions(db);
  const receiveMessage = topicReceiver(db,cfg,()=>assert.fail("These topics have explicit local evidence"),receive);
  const run = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:" + id));
  const send = (id,text,quotedReceipt) => receiveMessage({id:"linq:" + id,channel,text,quotedReceipt});
  function start(id, name = id) {
    const row = run(id);
    bindTopicSession(db,workRun(db,row.id).id,name);
    db.prepare("UPDATE tasks SET state='working',session=?,turn=? WHERE id=?").run(name,id + "-turn",row.id);
    return run(id);
  }
  function finish(id, text) {
    const row = start(id,id + "-session");
    db.prepare("UPDATE tasks SET state='success',progress=? WHERE id=?").run(text,row.id);
    const result = "result:" + row.id;
    notice(db,result,channel,text);
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(id + "-receipt",result);
    return run(id);
  }
  return {db,run,send,start,finish};
}

test("delegated research queues on the working topic across a model-settings aside", async t => {
  const {db,run,send,start,finish} = fixture(t);
  await send("other","/new Compare hotel options for a trip called Lisbon Getaway.");
  const other = finish("other","The hotel comparison covers Lisbon and Porto.");
  await send("matcha","/new Prepare an image brief called Winter Matcha with a cream bowl and the branded tin.");
  const matcha = start("matcha","matcha-session");
  await send("model","Which model are you using?");
  finish("model","The settings show the current model.");
  assert.equal(db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel).work,matcha.id);

  const text = "Use two subagents to research.";
  assert.equal(conversationFollowup(db,channel,text)?.task.id,matcha.id);
  await send("research",text);
  const research = run("research");
  assert.equal(research.session,matcha.session);
  assert.equal(workRun(db,research.id).id,matcha.id);
  assert.equal(workRun(db,research.id).run_revision,workRun(db,matcha.id).run_revision);
  assert.equal(run("matcha").state,"working");
  assert.equal(run("other").progress,other.progress);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
  assert.match(await send("duplicate",text),/already working on that research/);
  assert.equal(run("duplicate"),undefined);

  finish("matcha","Use a modern cream bowl with the actual branded tin.");
  let admitted;
  const api = async (route,data) => {
    if (route.includes("/requests/")) throw Object.assign(Error("New turn"),{status:404});
    if (route === "/api/chat/stream") {admitted = data; return {turn_id:"research-turn"};}
    if (route.includes("/events?")) return {events:[],next_after:0};
    assert.equal(route,"/api/permissions");
    return {};
  };
  await advance(db,research,api,assert.fail,cfg);
  assert.equal(admitted.session_id,matcha.session);
  assert.equal(admitted.personal_context.read_only_research,true);
  assert.equal(admitted.personal_context.research_worker_limit,2);
  assert.match(admitted.personal_context.objective,/cream bowl and the branded tin/);
  assert.doesNotMatch(admitted.message,/hotel comparison|settings show/);
});

test("an explicitly named queued brief and an exact quote override the implicit research focus", async t => {
  const {db,run,send,finish} = fixture(t);
  await send("prior","/new Compare trains for a trip called Alpine Weekend.");
  const prior = finish("prior","I compared the coastal and alpine rail routes.");
  await send("story","/new Write a story called Paper Lantern.");
  const story = run("story");
  assert.equal(story.session,null);
  await send("focus","/new Prepare a matcha shoot called Winter Matcha.");
  const text = "Back to Paper Lantern. Use subagents to research.";
  assert.equal(conversationFollowup(db,channel,text)?.task.id,story.id);
  await send("named",text);
  const named = run("named");
  assert.equal(workRun(db,named.id).id,story.id);
  assert.equal(run("story").state,"queued");
  assert.equal(run("focus").state,"queued");

  await send("quoted","Use subagents to research","prior-receipt");
  const quoted = run("quoted");
  assert.equal(quoted.session,prior.session);
  assert.equal(workRun(db,quoted.id).id,prior.id);
});

test("an older side conversation cannot win research selection after focus was polluted", async t => {
  const {db,run,send,start,finish} = fixture(t);
  await send("matcha","/new Design a shoot called Winter Matcha.");
  const matcha = start("matcha");
  await send("aside","/new Tell me one thing that made you smile today.");
  const aside = finish("aside","I enjoyed seeing people share ideas.");
  db.prepare("UPDATE personal_topic_routes SET reason='side-conversation' WHERE work=?").run(aside.id);
  assert.equal(db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel).work,aside.id);

  const text = "Use subagents to research";
  assert.equal(conversationFollowup(db,channel,text)?.task.id,matcha.id);
  await send("story","/new Write a story called Paper Lantern.");
  db.prepare("UPDATE personal_topic_focus SET work=? WHERE channel=?").run(aside.id,channel);
  const reply = await send("unclear",text);
  assert.match(reply,/Which topic did you mean/);
  assert.match(reply,/Winter Matcha/);
  assert.match(reply,/Paper Lantern/);
  assert.doesNotMatch(reply,/smile/);
  assert.equal(run("unclear"),undefined);
});
