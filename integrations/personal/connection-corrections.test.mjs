import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import test from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, receive, requestId } from "./assistant.mjs";
import { deskConnections, recoveryLink } from "./connections.mjs";
import { configureContinuity, workContext, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";
import { topicReceiver } from "./topic-routing.mjs";

const origin = "https://desk.example.test";
const ownerPhone = "+16045550100";
const gmailFinding = "Gmail confirms pickup on April 14.";
const oldFinding = "The obsolete 2024 Drive inspection passed.";
const originalRequest = "Find the 2024 inspection report in Google Drive and the delivery date in Gmail for Cedar Inspection.";
const unrelated = "Explain how to freeze columns in a spreadsheet.";
const done = message => ({events:[{kind:"done",payload:{status:"success",message}}],next_after:1});

test("a private-read correction retires the old lookup and keeps the independent result", async t => {
  const desk = createServer((_req,res) => {
    res.writeHead(200,{"content-type":"application/json"});
    res.end('{"errands":[]}');
  });
  desk.listen(0,"127.0.0.1");
  await once(desk,"listening");
  t.after(()=>new Promise(resolve=>desk.close(resolve)));

  for (const [phase, correction] of [
    ["blocked", "Actually, I meant the 2025 inspection report, not the 2024 inspection report. Keep the Gmail delivery date."],
    ["working", "Actually, search Google Drive for the 2025 inspection report instead. Keep the Gmail delivery date."],
  ]) {
    await t.test(phase,async t => {
      const db = journal(":memory:");
      t.after(()=>db.close());
      initActions(db);
      configureContinuity(db,true);
      const cfg = {personalContinuity:true,personalTopicRouting:true,ownerPhone,hosted:{
        origin,token:"fixture".repeat(8),instance:`http://127.0.0.1:${desk.address().port}`,
      }};
      let ready = false, finishObsolete = false, nextSession = 0;
      let original;
      const admissions = [];
      const api = async (route, body) => {
        if (route === "/api/decide") {
          assert.equal(body.input.message,correction);
          return {ok:true,value:{route:"continue",work:original.id,label:"Cedar Inspection"}};
        }
        if (route === "/api/integrations/google-drive") return {configured:true,connected:ready};
        if (route === "/api/integrations/gmail") return {configured:true,connected:true};
        if (route === "/api/sessions") return {session_id:`session-${++nextSession}`};
        if (route === "/api/permissions") return {};
        if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
        if (route === "/api/chat/connector-recovery") {
          admissions.push({route,body});
          return {turn_id:"obsolete"};
        }
        if (route === "/api/chat/stream") {
          admissions.push({route,body});
          const turn = body.message.startsWith(originalRequest) ? "original" : body.message.startsWith(unrelated) ? "side" : "corrected";
          return {turn_id:turn};
        }
        if (route.includes("turn_id=original")) return done(gmailFinding);
        if (route.includes("turn_id=side")) return done("Use View, then Freeze panes.");
        if (route.includes("turn_id=corrected")) return done(`The 2025 report was found. ${gmailFinding}`);
        if (route.includes("turn_id=obsolete")) return finishObsolete ? done(oldFinding) : {events:[],next_after:0};
        assert.fail(`Unexpected request ${route}`);
      };
      const phone = hostedDesk(db,cfg,api,null,topicReceiver(db,cfg,api,receive));
      const send = (id,text) => phone.inbox({id,text,sender:ownerPhone,files:[]});
      const task = id => db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
      const input = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId(`linq:${id}`));
      const result = id => db.prepare("SELECT state,text FROM outbox WHERE id=?").get(`result:${id}`);
      const run = row => advance(db,row,api,assert.fail,cfg);
      const wait = () => db.prepare("SELECT * FROM personal_connection_waits WHERE task=? AND connector='google-drive'").get(original.id);
      const tick = worker(db,api,assert.fail,cfg);

      await send("original","/new " + originalRequest);
      original = input("original");
      await run(original);
      assert.equal(task(original.id).state,"unverified");
      assert.ok(result(original.id).text.includes(gmailFinding));
      const {token} = wait();
      const resume = {op:"resume_connection",connection:"google-drive",recovery:token};
      assert.ok(result(original.id).text.includes(`connection=google-drive&recovery=${token}`));
      phone.messageReceipt({id:`result:${original.id}`,receipt:"partial-result",state:"sent"});
      phone.messageReceipt({receipt:"partial-result",state:"delivered"});
      const partial = {...result(original.id)};

      await send("side","/new " + unrelated);
      await run(input("side"));
      assert.notEqual(workRun(db,input("side").id).id,original.id);
      assert.equal(workRun(db,original.id).revision,1);
      assert.ok(recoveryLink(db,token,"google-drive"));

      let obsolete;
      if (phase === "working") {
        ready = true;
        assert.deepEqual(await deskConnections(api,resume,db),{resume_requested:true});
        tick();
        for (let i=0;i<100 && !wait().continuation;i++) await pause(5);
        const child = wait().continuation;
        assert.ok(child);
        await run(task(child));
        obsolete = task(child);
        assert.equal(obsolete.state,"working");
        const scoped = admissions.at(-1);
        assert.equal(scoped.route,"/api/chat/connector-recovery");
        assert.equal(scoped.body.personal_connector_recovery,"google-drive");
        assert.ok(scoped.body.message.includes(originalRequest));
      }

      await send("correction",correction);
      const corrected = input("correction");
      assert.equal(workRun(db,corrected.id).id,original.id);
      assert.equal(corrected.session,task(original.id).session);
      ready = true;
      if (obsolete) {
        finishObsolete = true;
        await run(obsolete);
        assert.equal(result(obsolete.id),undefined,"a late obsolete Drive result must never be queued for iMessage");
        assert.equal(task(obsolete.id).state,"cancelled");
        assert.ok(db.prepare("SELECT 1 FROM monitor_cancellations WHERE task=?").get(obsolete.id));
      }
      await assert.rejects(deskConnections(api,resume,db),{status:404},"old link must never resume the 2024 lookup after correction");
      assert.equal(workRun(db,corrected.id).run_revision,2);
      assert.ok(workContext(db,corrected.id).next_step.includes(gmailFinding));
      assert.deepEqual({...result(original.id)},partial);

      await run(corrected);
      assert.equal(admissions.at(-1).route,"/api/chat/stream");
      assert.equal(admissions.at(-1).body.session_id,corrected.session);
      assert.ok(admissions.at(-1).body.message.includes(correction));
      assert.equal(result(corrected.id).text, `The 2025 report was found. ${gmailFinding}\n\nOpen your private Kageha task:\n` +
        `${origin}/workspace/?session=${corrected.session}&turn=corrected&workItem=corrected&focus=result`);
      assert.equal(admissions.filter(attempt=>attempt.route === "/api/chat/connector-recovery").length,obsolete ? 1 : 0);
    });
  }
});
