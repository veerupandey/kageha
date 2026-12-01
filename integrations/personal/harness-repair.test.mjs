import assert from "node:assert/strict";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal,receive,notice } from "./assistant.mjs";
import { configureContinuity } from "./continuity.mjs";
import { harnessRepair } from "./harness-repair.mjs";
import { worker } from "./runtime.mjs";

test("a pending question can resume its own topic while another topic stays active", async () => {
  const db = journal(":memory:");
  try {
    initActions(db);
    configureContinuity(db,true);
    const bare = {reason:"new",label:"Bare & Fair"};
    const matcha = {reason:"new",label:"Matcha"};
    receive(db,{id:"linq:bare",channel:"imessage",text:"Prepare Bare & Fair slides",topicChoice:bare});
    const task = db.prepare("SELECT id FROM tasks").get().id;
    const pending = {action:"ask_human",approval_id:"oil-question",question:"What can I use as the oil color reference?"};
    db.prepare("UPDATE tasks SET session='bare',turn='first',state='waiting',decision=? WHERE id=?").run(JSON.stringify(pending),task);
    notice(db,"decision:"+task+":oil-question","imessage",pending.question);
    db.prepare("UPDATE outbox SET state='delivered',receipt='question-message' WHERE id=?").run("decision:"+task+":oil-question");
    receive(db,{id:"linq:matcha",channel:"imessage",text:"Create Matcha slides",topicChoice:matcha});
    receive(db,{id:"linq:oil",channel:"imessage",text:"Use the product photo on our website.",topicChoice:{...bare,reason:"classified",work:task}});
    const answer = db.prepare("SELECT task,kind,text FROM commands WHERE id='linq:oil'").get();
    assert.deepEqual({...answer},{task,kind:"answer",text:"Use the product photo on our website."});
    assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,2);
    assert.match(receive(db,{id:"linq:status",channel:"imessage",text:"??"}),/Matcha/);
  } finally { db.close(); }
});

test("bounded admission recovery dispatches one fixture-only review job without blocking other chats", async () => {
  const db = journal(":memory:");
  try {
    initActions(db);
    configureContinuity(db,true);
    const jobs = [];
    const build = "a".repeat(40);
    const repair = harnessRepair(db,{build,session:"maintenance"},async (route,parameters)=>{
      assert.equal(route,"/api/jobs");
      jobs.push(parameters);
      return {id:"review-job"};
    });
    receive(db,{id:"linq:a",channel:"imessage",text:"Work on a private project called Weekend Plan"});
    receive(db,{id:"linq:b",channel:"imessage",text:"What is the time?"});
    db.prepare("UPDATE tasks SET attempts=2,session='busy' WHERE id=1").run();
    const api = async (path,args) => {
      if (path === "/api/sessions") return {session_id:"other"};
      if (path.includes("/requests/")) throw Object.assign(Error("Missing"),{status:404});
      if (path === "/api/permissions") return {};
      if (path === "/api/chat/stream") {
        if (args.session_id === "busy") throw Object.assign(Error("Chat is already running"),{status:409});
        return {turn_id:"other"};
      }
      if (path.includes("/events?")) return {events:[]};
      assert.fail(path);
    };
    worker(db,api,assert.fail,{reportHarnessDefect:repair.report})();
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(db.prepare("SELECT state FROM tasks WHERE id=2").get().state,"working");
    assert.equal(db.prepare("SELECT state FROM tasks WHERE id=1").get().state,"failed");
    assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id='failure:1'").get().n,1);
    repair.report("topic_admission_conflict");
    repair.report("arbitrary tool output from another chat");
    await repair.tick();
    await repair.tick();
    assert.equal(jobs.length,1);
    assert.equal(jobs[0].base_ref,build);
    assert.equal(jobs[0].isolation,"worktree");
    assert.equal(jobs[0].review_patch,true);
    assert.ok(!JSON.stringify(jobs[0]).includes("Weekend Plan"));
    assert.ok(!JSON.stringify(jobs[0]).includes("busy"));
  } finally { db.close(); }
});
