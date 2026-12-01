import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { journal, notice, requestId } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, linkWork, recordFinal, revisionForSavedSlides, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { queueResults } from "./results.mjs";
import { worker } from "./runtime.mjs";
import { recordTopic } from "./topic-routing.mjs";

const channel = "imessage";
const sender = "+16045550109";
const cfg = {ownerPhone:sender,hosted:{instance:"http://127.0.0.1:9",
  origin:"https://desk.example.test",token:"local-fixture-token-never-used".repeat(2)}};
const priorReceipt = "original-carousel-receipt";
const correction = "When I say Go, remake the final slides with a blue bowl. Keep the approved preview unchanged. For now, confirm the plan and wait.";
const native = () => assert.fail("A saved slide resend should use only the journal's frozen bytes");

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(),"final-slides-dispatch-"));
  const database = join(dir,"journal.sqlite");
  let db,desk;
  const restart = () => {
    db?.close();
    db = journal(database);
    configureContinuity(db,"imessage");
    desk = hostedDesk(db,cfg,native);
  };
  restart();
  t.after(() => { db.close(); rmSync(dir,{recursive:true,force:true}); });
  const insert = (request,text,progress) => Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,progress)
    VALUES(?,?,'imessage','matcha-session',?,'success',?)`).run(requestId(request),text,request+"-turn",progress).lastInsertRowid);
  const original = insert("original","Create three slides for the matcha carousel.","Here are the final slides.");
  linkWork(db,original,"Matcha carousel");
  recordTopic(db,{id:"original",channel},original,original,{label:"Matcha",reason:"named"},"matcha-session");
  const files = [2,1,3].map(i => {
    const name = `final-slide-${i}.png`;
    const bytes = Buffer.from(`frozen slide ${i}`);
    return {ref:"artifacts/"+name,name,mime:"image/png",bytes,hash:createHash("sha256").update(bytes).digest("hex")};
  });
  const caption = "The original caption. ".repeat(72).trim();
  recordFinal(db,original,{files,caption,evidence:[]},"verified");
  queueResults(db,original,channel,files,"file:"+original,cfg,notice);
  db.prepare("UPDATE outbox SET state='delivered',receipt=id WHERE id GLOB ?").run("file:"+original+":*");
  notice(db,"result:"+original,channel,"Here are the final slides.");
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(priorReceipt,"result:"+original);
  const side = () => {
    const text = "Why did we choose green?";
    const task = insert("side",text,"The green bowl works with the lighting.");
    linkTopicTurn(db,task,original,text);
    recordTopic(db,{id:"side",channel},task,original,{label:"Matcha",reason:"named"},"matcha-session");
    notice(db,"result:"+task,channel,"The green bowl works with the lighting.");
    db.prepare("UPDATE outbox SET state='delivered',receipt='side-carrier-receipt' WHERE id=?").run("result:"+task);
  };
  const send = async (id,text,reply) => (await desk.inbox({id,sender,text,reply,files:[]})).reply;
  const lookup = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const request = () => db.prepare("SELECT * FROM result_requests WHERE id='linq:resend'").get();
  const queue = async () => {
    worker(db,native,assert.fail,cfg)();
    for (let i=0;i<50 && request()?.state!=="done";i++) await delay(10);
    assert.equal(request()?.state,"done");
  };
  const offer = () => desk.outbox().messages.map(row=>row.id);
  const state = id => db.prepare("SELECT state FROM outbox WHERE id=?").get(id)?.state;
  const ids = files.map(file => "resend:linq:resend:"+file.ref);
  const captions = () => db.prepare("SELECT id FROM outbox WHERE id GLOB 'caption:linq:resend*' ORDER BY rowid").all().map(row=>row.id);
  const edit = async (text,revision) => {
    await send("edit",text,priorReceipt);
    const task = lookup("edit"), work = workRun(db,task.id);
    assert.equal(task.session,"matcha-session");
    assert.equal(work.id,original);
    assert.equal(work.revision,2);
    assert.equal(revisionForSavedSlides(db,work),revision);
    return task;
  };
  return {get db() { return db; },get desk() { return desk; },restart,original,ids,side,send,request,queue,offer,state,captions,edit};
}

test("a correction after a side answer withdraws an offered final-slide resend, its caption, and its fallback", async t => {
  const f = fixture(t);
  f.side();
  assert.match(await f.send("resend","Give me the final slides"),/send the saved final slides/i);
  assert.equal(f.request().task,f.original);
  await f.queue();
  assert.deepEqual(f.offer().filter(id=>f.ids.includes(id)),f.ids);
  assert(f.ids.every(id=>f.desk.allowDelivery(id).allowed));
  const captions = f.captions();
  assert(captions.length > 1);
  assert(captions.every(id=>f.desk.allowDelivery(id).allowed));
  f.desk.messageReceipt({id:f.ids[1],receipt:"failed-resend",state:"sent"});
  f.desk.messageReceipt({receipt:"failed-resend",state:"failed"});
  const fallback = "download:"+f.ids[1];
  assert(f.offer().includes(fallback));
  assert(f.desk.allowDelivery(fallback).allowed);
  f.desk.messageReceipt({id:f.ids[2],receipt:"in-flight-resend",state:"sent"});

  await f.edit(correction,2);
  const cancelled = [f.ids[0],fallback,...captions];
  assert(cancelled.every(id=>f.state(id)==="cancelled"));
  assert.equal(f.state("result:"+f.original),"delivered");
  assert.equal(f.state(f.ids[2]),"sent");
  f.desk.messageReceipt({receipt:"in-flight-resend",state:"failed"});
  assert.equal(f.state("download:"+f.ids[2]),undefined);

  // Already committed rows can survive an interrupted process, while the
  // carrier may still hold an earlier offer. Exercise each last-hop fence.
  f.db.prepare("UPDATE outbox SET state='pending' WHERE id IN (SELECT value FROM json_each(?))").run(JSON.stringify(cancelled));
  f.restart();
  assert.deepEqual(f.desk.allowDelivery(f.ids[0]),{allowed:false});
  assert.deepEqual(f.desk.allowDelivery(captions.at(-1)),{allowed:false});
  assert.deepEqual(f.offer().filter(id=>cancelled.includes(id)),[]);
  assert(cancelled.every(id=>f.state(id)==="cancelled"));
  assert.match(await f.send("resend","Give me the final slides"),/send the saved final slides/i);
  assert.equal(f.request().state,"done");
  assert.deepEqual(f.offer().filter(id=>cancelled.includes(id)),[]);
});

test("a motion-only revision keeps the saved carousel resend and allows an inline delivery fallback", async t => {
  const f = fixture(t);
  assert.match(await f.send("resend","Give me the final slides"),/send the saved final slides/i);
  await f.queue();
  assert.deepEqual(f.offer().filter(id=>f.ids.includes(id)),f.ids);
  await f.edit("Make a five-second moving matcha clip from the first saved final slide. Keep the final slides exactly unchanged.",1);
  f.restart();
  assert.deepEqual(f.offer().filter(id=>f.ids.includes(id)),f.ids);
  assert([...f.ids,...f.captions()].every(id=>f.desk.allowDelivery(id).allowed));
  f.desk.messageReceipt({id:f.ids[0],state:"failed"});
  const fallback = "download:"+f.ids[0];
  assert(f.offer().includes(fallback));
  assert(f.desk.allowDelivery(fallback).allowed);
});

test("a slide revision arriving before the resend worker cannot enqueue replaced slides", async t => {
  const f = fixture(t);
  f.side();
  assert.match(await f.send("resend","Give me the final slides"),/send the saved final slides/i);
  assert.equal(f.request().state,"pending");
  const edit = await f.edit(correction,2);
  f.db.prepare("UPDATE tasks SET retry=? WHERE id=?").run(Date.now()+60000,edit.id);
  f.restart();
  await f.queue();
  assert(f.ids.every(id=>f.state(id)===undefined));
  assert.deepEqual(f.captions(),[]);
});
