import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { cancelAck, journal, notice, requestId } from "./assistant.mjs";
import { setPreference } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { chooseTapback } from "./tapbacks.mjs";

const ownerPhone = "+16045550101";
function fixture(t, file = ":memory:") {
  const db = journal(file);
  t.after(() => { if (db.isOpen) db.close(); });
  initActions(db);
  const hosted = hostedDesk(db, {
    ownerPhone,
    imessageTapbacks: true,
    hosted: {token:randomUUID(),origin:"https://example.test",instance:"http://127.0.0.1:1"},
  });
  return {db, hosted};
}

async function task({db,hosted}, text) {
  const id = randomUUID();
  const incoming = {id,sender:ownerPhone,text};
  await assert.rejects(hosted.inbox({...incoming,sender:"+16045550102"}), /Unknown sender/);
  await hosted.inbox(incoming);
  await hosted.inbox(incoming);
  const {id:job} = db.prepare("SELECT id FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const ack = "task-ack:" + job;
  const get = () => db.prepare("SELECT * FROM outbox WHERE id=?").get(ack);
  assert.equal(get().retry - get().created,2000);
  const due = () => db.prepare("UPDATE outbox SET state='pending',retry=0 WHERE id=?").run(ack);
  return {id,job,ack,get,due};
}

test("chooses a natural reaction only when the message warrants it", () => {
  assert.deepEqual(chooseTapback("Draft a short note for my neighbour."),{type:"like"});
  assert.deepEqual(chooseTapback("Can you research matcha guides?"),{type:"custom",custom_emoji:"👀"});
  assert.deepEqual(chooseTapback("I got the job! Help me draft a thank-you."),{type:"love"});
  assert.deepEqual(chooseTapback("Guess what! The tickets came through."),{type:"custom",custom_emoji:"😮"});
  for (const text of ["Yes, go ahead.", "Cancel the request.", "Urgent, I’m at the hospital.", "Can you do that?", "Draft an update without emojis.", "/status"])
    assert.equal(chooseTapback(text),null);
});

test("fast answers and decision requests cancel the reaction, even after it is offered", async t => {
  const f = fixture(t);
  const fast = await task(f,"How many millilitres are in a litre?");
  assert.deepEqual(f.hosted.outbox(true,true).messages,[]);
  cancelAck(f.db,fast.job);
  notice(f.db,"result:"+fast.job,"imessage","1,000 mL.");
  assert.equal(fast.get(),undefined);
  const approval = await task(f,"Find an appointment for Friday.");
  approval.due();
  assert.equal(f.hosted.outbox(true,true).messages[0].reaction.message,approval.id);
  cancelAck(f.db,approval.job);
  notice(f.db,"decision:"+approval.job+":specific","imessage","Should I book Friday at 4 pm?");
  assert.deepEqual(f.hosted.tapback({id:approval.ack,op:"claim"}),{claimed:false});
  assert.equal(f.hosted.outbox(false,true).messages.length,2);
});

test("honors emoji and final-only preferences while work is underway", async t => {
  const f = fixture(t);
  const noEmoji = await task(f,"Compare three matcha guides.");
  noEmoji.due();
  f.db.prepare("INSERT INTO meta VALUES('phone-emoji:imessage','off')").run();
  assert.deepEqual(f.hosted.outbox(true,true).messages,[]);
  assert.equal(noEmoji.get().state,"cancelled");
  assert.deepEqual(f.hosted.tapback({id:noEmoji.ack,op:"claim"}),{claimed:false});
  f.db.prepare("UPDATE tasks SET state=\x27done\x27 WHERE id=?").run(noEmoji.job);
  const quiet = await task(f,"Draft a short meeting agenda for tomorrow.");
  quiet.due();
  f.db.prepare("DELETE FROM meta WHERE id=\x27phone-emoji:imessage\x27").run();
  setPreference(f.db,"updates","final only",{kind:"message",id:"owner-update"});
  assert.equal(f.hosted.outbox(true,true).messages.some(row => row.id===quiet.ack),false);
  assert.equal(quiet.get().state,"cancelled");
});

test("an unresolved claim remains reconciliation-only after reopening the journal", async t => {
  const dir = mkdtempSync(path.join(tmpdir(),"kageha-tapback-"));
  t.after(() => rmSync(dir,{recursive:true,force:true}));
  const file = path.join(dir,"delivery.sqlite");
  const first = fixture(t,file);
  const slow = await task(first,"Research three reliable matcha brewing guides.");
  slow.due();
  const offered = first.hosted.outbox(true,true).messages[0];
  assert.deepEqual(offered.reaction,{message:slow.id,type:"custom",custom_emoji:"👀"});
  assert.equal(first.hosted.tapback({id:slow.ack,op:"claim"}).claimed,true);
  assert.equal(first.hosted.tapback({id:slow.ack,op:"claim"}).claimed,false);
  first.db.prepare("UPDATE outbox SET retry=0 WHERE id=?").run(slow.ack);
  first.db.close();
  const next = fixture(t,file);
  const seen = next.hosted.outbox(true,true).messages[0];
  assert.deepEqual(seen.reaction,{...offered.reaction,reconcile:true});
  assert.equal(next.hosted.tapback({id:slow.ack,op:"claim"}).claimed,false);
  next.hosted.tapback({id:slow.ack,op:"accepted"});
  next.hosted.tapback({id:slow.ack,op:"rejected"});
  assert.deepEqual(next.hosted.outbox(true,true).messages,[]);
  assert.equal(next.db.prepare("SELECT outcome FROM imessage_tapbacks WHERE ack=?").get(slow.ack).outcome,"accepted");
});

test("only a definitive rejection can fall back, and the final result can still win", async t => {
  const f = fixture(t);
  const slow = await task(f,"Research three reliable matcha brewing guides.");
  slow.due();
  assert.equal(f.hosted.tapback({id:slow.ack,op:"claim"}).claimed,true);
  assert.equal(f.hosted.tapback({id:slow.ack,op:"recheck"}).ok,true);
  assert.deepEqual(f.hosted.outbox(true,true).messages,[]);
  assert.equal(f.hosted.tapback({id:slow.ack,op:"rejected"}).ok,true);
  assert.equal(slow.get().text,"I’ll take a look.");
  assert.equal(slow.get().state,"pending");
  assert.equal(f.hosted.tapback({id:slow.ack,op:"claim"}).claimed,false);
  assert.equal(f.hosted.outbox(true,true).messages[0].monitored,1);
  notice(f.db,"result:"+slow.job,"imessage","I found three guides.");
  assert.deepEqual(f.hosted.allowDelivery(slow.ack),{allowed:false});
  assert.deepEqual(f.hosted.outbox(true,true).messages,[]);
});
