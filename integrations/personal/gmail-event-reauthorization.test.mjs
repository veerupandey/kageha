import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { atomic, journal } from "./assistant.mjs";
import { eventFollows } from "./event-follows.mjs";

const origin = "https://desk.example.test";
const organizer = "studio@example.test";
const uid = "studio-reauth@example.test";
const minute = 60_000;
const opening = "What should I bring to my Studio appointment? Remind me one minute before it starts.";
const originalGrant = "gmail-initial-authorization";
const currentGrant = "gmail-renewed-authorization";
const differentGrant = "gmail-different-authorization";

function organizerMail(id,revision,start,{eventUid=uid,preparationAttachment=false}={}) {
  return {id,sender:organizer,preparationAttachment,calendar:Buffer.from([
    "BEGIN:VCALENDAR","VERSION:2.0","METHOD:REQUEST","BEGIN:VEVENT","UID:"+eventUid,
    "ORGANIZER:mailto:"+organizer,"SEQUENCE:"+revision,"SUMMARY:Studio appointment",
    "DTSTART:"+new Date(start).toISOString().replace(/[-:]/g,"").replace(".000",""),
    "END:VEVENT","END:VCALENDAR",
  ].join("\r\n")).toString("base64url")};
}

test("only exact same-mailbox reauthorization updates the saved Gmail invitation and its reminder",async t=>{
  const dir = mkdtempSync(join(tmpdir(),"personal-gmail-event-reauth-"));
  const file = join(dir,"gateway.sqlite");
  let db, follows;
  t.after(()=>{db?.close();rmSync(dir,{recursive:true,force:true});});
  const now = Math.floor(Date.now()/minute)*minute;
  const obsoleteStart = now+40*minute, revisedStart = now+120*minute;
  const originalPdf = organizerMail("original-pdf",1,now+35*minute,{preparationAttachment:true});
  const oldTime = organizerMail("original-time",2,obsoleteStart);
  const newTime = organizerMail("revised-time",3,revisedStart);
  const otherUid = organizerMail("wrong-uid",12,revisedStart+minute,{eventUid:"other@example.test",preparationAttachment:true});
  const differentMailbox = organizerMail("different-mailbox",99,revisedStart+minute,{preparationAttachment:true});
  const calls = [];
  let phase = "initial";
  const reject = ()=>{throw Object.assign(Error("Gmail authorization changed during the invitation lookup."),{status:409});};
  const api = async (route,query)=>{
    assert.equal(route,"/api/integrations/gmail/invitation-mail");
    calls.push({phase,query});
    if (phase === "initial") return {authorizationId:originalGrant,messages:[oldTime,originalPdf]};
    if (phase === "different") {
      if (query.authorizationId === originalGrant) return reject();
      return {authorizationId:differentGrant,messages:[differentMailbox]};
    }
    if (query.mode !== "followed_invitation") {
      if (query.authorizationId === originalGrant) return reject();
      return {authorizationId:currentGrant,messages:[newTime,originalPdf]};
    }
    assert.equal(query.authorizationId,originalGrant);
    assert.equal(query.uid,uid);
    assert.equal(query.sender,organizer);
    assert.deepEqual(query.includeMessageIds,[oldTime.id,originalPdf.id]);
    const messages = phase === "wrong-uid" ? [otherUid] : phase === "older" ? [originalPdf] : [newTime,originalPdf];
    return {authorizationId:currentGrant,reboundFromAuthorizationId:originalGrant,messages};
  };
  function reopen() {
    db?.close();
    db = journal(file);
    follows = eventFollows(db,{timezone:"UTC",hosted:{origin}},api);
  }
  const event = ()=>db.prepare("SELECT * FROM followed_events").get();
  const state = ()=>JSON.parse(event().event);
  const grant = ()=>db.prepare("SELECT authorization FROM event_gmail_bindings WHERE event=?").get(event().id).authorization;
  const scheduled = ()=>db.prepare("SELECT due,rev FROM event_alerts WHERE event=?").get(event().id);
  const reminders = ()=>db.prepare("SELECT id,text FROM outbox WHERE id GLOB 'event:*:due:*'").all();

  reopen();
  const {candidates:[candidate]} = await follows.discoverPreparation({text:opening,now});
  assert.ok(candidate);
  const prepared = atomic(db,()=>follows.prepareInbox(candidate,opening,now));
  assert.equal(prepared.invitation,"https://mail.google.com/mail/u/0/#all/"+oldTime.id);
  assert.deepEqual(prepared.preparationSource,{id:originalPdf.id,revision:1});
  assert.equal(grant(),originalGrant);
  assert.deepEqual({...scheduled()},{due:obsoleteStart-minute,rev:2});

  phase = "different";
  reopen();
  await follows.poll(obsoleteStart-minute,true);
  const wrongGrantCalls = calls.filter(call=>call.phase === "different");
  assert.ok(wrongGrantCalls.some(({query})=>query.mode === "followed_invitation"),"Try the exact saved invitation when the primary grant changes");
  assert.ok(wrongGrantCalls.every(({query})=>query.authorizationId === originalGrant),"Never read another mailbox without the original authorization pin");
  assert.equal(grant(),originalGrant);
  assert.equal(state().rev,2);
  assert.equal(reminders().length,0);

  for (const badPhase of ["wrong-uid","older"]) {
    phase = badPhase;
    await follows.poll(obsoleteStart,true);
    assert.equal(grant(),originalGrant,badPhase);
    assert.equal(state().rev,2,badPhase);
    assert.equal(scheduled().due,obsoleteStart-minute,badPhase);
    assert.equal(reminders().length,0,badPhase);
  }

  phase = "rebound";
  reopen();
  await follows.poll(obsoleteStart+minute,true);
  assert.equal(event().id,prepared.event);
  assert.equal(grant(),currentGrant);
  assert.equal(state().rev,3);
  assert.equal(event().source,"https://mail.google.com/mail/u/0/#all/"+newTime.id);
  assert.deepEqual(follows.preparationSource(prepared.event),{id:originalPdf.id,revision:1});
  assert.deepEqual({...scheduled()},{due:revisedStart-minute,rev:3});

  phase = "ready";
  reopen();
  await follows.poll(revisedStart-minute,true);
  await follows.poll(revisedStart,true);
  assert.equal(grant(),currentGrant);
  assert.equal(scheduled(),undefined);
  assert.deepEqual(reminders().map(note=>note.id),[`event:${prepared.event}:due:${revisedStart-minute}`]);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM followed_events").get().n,1);
});
