import assert from "node:assert/strict";
import test from "node:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const gateway = process.env.KAGEHA_PERSONAL_GATEWAY_DIR;
const load = name => import(gateway ? pathToFileURL(join(gateway,name)) : new URL(name,import.meta.url));
const [{journal,atomic,requestId},{eventFollows},{hostedDesk}] = await Promise.all([
  load("assistant.mjs"),load("event-follows.mjs"),load("hosted.mjs"),
]);
const minute = 60000;
const day = 24*60*minute;
const eventStart = Date.UTC(2027,0,15,16,30);
const oldReminderAt = eventStart-minute;
const originalMailAt = eventStart-20*day;
const revisionMailAt = eventStart-11*day;
const organizer = "organizer@example.test";
const uid = "nebula-archive-appointment";
const previousGrant = "gmail-fixture-prior";
const newGrant = "gmail-fixture-new";
const replacementGrant = "gmail-fixture-replacement";
const reminder = "What should I bring to the Nebula Archive appointment? Remind me 1 minute before it starts.";
const config = {timezone:"America/Vancouver",hosted:{origin:"https://owner.example.test"}};
const unix = time => Math.floor(time/1000);
const failure = status => Object.assign(Error("Fixture Gmail request rejected"),{status});

function invite(id, revision, received, start = null, identity) {
  const stamp = start && new Date(start).toISOString().replace(/[-:]/g,"").replace(".000","");
  const sender = identity?.sender ?? organizer;
  const lines = ["BEGIN:VCALENDAR","VERSION:2.0","METHOD:"+(start?"REQUEST":"CANCEL"),"BEGIN:VEVENT",
    "UID:"+(identity?.uid ?? uid),"SEQUENCE:"+revision,"ORGANIZER:mailto:"+sender,"SUMMARY:"+(identity?.title ?? "Nebula Archive appointment"),
    stamp&&"DTSTART:"+stamp,"END:VEVENT","END:VCALENDAR"].filter(Boolean);
  return {sender,id,received:unix(received),calendar:Buffer.from(lines.join("\r\n")).toString("base64url")};
}

async function interruptedFollow(t, revision) {
  const directory = mkdtempSync(join(tmpdir(),"gmail-rebind-coverage-"));
  const path = join(directory,"gateway.sqlite");
  let db = journal(path);
  t.after(()=>{ if(db.isOpen)db.close(); rmSync(directory,{recursive:true,force:true}); });
  const original = invite("nebula-v1",1,originalMailAt,eventStart);
  let connection = "original";
  let beforeExactRead;
  const attempts = [], providerReads = [];
  const api = async (route,query) => {
    assert.equal(route,"/api/integrations/gmail/invitation-mail","a different provider cannot verify a Gmail-bound appointment");
    attempts.push({connection,...query});
    if (connection === "disconnected") throw failure(403);
    const authorizationId = connection === "original" ? previousGrant : connection === "replacement" ? replacementGrant : newGrant;
    const changed = query.authorizationId && query.authorizationId !== authorizationId;
    if (changed && (!["same-account","replacement"].includes(connection) || query.mode !== "followed_invitation" ||
        query.page || query.authorizationId !== previousGrant)) throw failure(409);
    if (query.mode === "followed_invitation") {
      assert.equal(query.uid,uid);
      assert.equal(query.sender,organizer);
      assert.ok(query.before-query.after<=8*24*60*60,"native exact reads only accept windows up to eight days");
      beforeExactRead?.();
    }
    providerReads.push({connection,...query});
    const inbox = [original,...(connection === "original" ? [] : [revision])];
    const messages = inbox.filter(mail=>mail.received>query.after&&mail.received<query.before ||
      changed&&query.includeMessageIds?.includes(mail.id));
    return {authorizationId,messages,...(changed&&{reboundFromAuthorizationId:previousGrant})};
  };
  let follows = eventFollows(db,config,api);
  const {candidates:[candidate]} = await follows.discoverPreparation({text:reminder,now:originalMailAt+minute});
  assert.equal(candidate.event.rev,1);
  const {event} = atomic(db,()=>follows.prepareInbox(candidate,reminder,originalMailAt+minute));
  const cursor = () => db.prepare("SELECT cursor FROM event_sync WHERE id=1").get().cursor;
  await follows.poll(originalMailAt+2*minute,true);
  const checkpoint = cursor();
  assert.equal(checkpoint,unix(originalMailAt+2*minute));
  assert.deepEqual(follows.readyReminderEvents(),[event]);
  const reminders = () => db.prepare("SELECT id FROM outbox WHERE id GLOB ? ORDER BY rowid").all("event:"+event+":due:*").map(row=>row.id);
  const stored = () => JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=?").get(event).event);
  const grant = () => db.prepare("SELECT authorization FROM event_gmail_bindings WHERE event=?").get(event).authorization;
  const catchup = () => db.prepare("SELECT authorization,through,evidence FROM event_gmail_catchups WHERE event=?").get(event);
  const restart = () => {
    db.close();
    db=journal(path);
    follows=eventFollows(db,config,api);
  };
  connection = "disconnected";
  await follows.poll(revisionMailAt+day,true);
  assert.deepEqual(follows.readyReminderEvents(),[]);
  assert.deepEqual(reminders(),[]);
  assert.equal(cursor(),checkpoint);
  restart();
  return {get follows() { return follows; },event,checkpoint,attempts,providerReads,reminders,stored,grant,cursor,catchup,original,
    reconnect: value=>{connection=value;},restart,guardExactRead: value=>{beforeExactRead=value;}};
}

function assertCovered(state, last) {
  const reads = state.providerReads.filter(query=>query.connection==="same-account" && query.mode==="followed_invitation");
  assert.ok(reads.length>=3,"the saved gap exceeds two native eight-day windows");
  assert.ok(reads.some(query=>query.authorizationId===previousGrant && query.includeMessageIds?.includes(state.original.id)),
    "at least one attested query rereads the old exact invitation alongside the catch-up");
  let covered = state.checkpoint;
  for (const read of reads.toSorted((a,b)=>a.after-b.after)) {
    assert.ok(read.after<covered,"exclusive search boundaries must overlap the previous verified instant");
    covered=Math.max(covered,read.before);
  }
  assert.ok(covered>unix(last));
}

test("same-account Gmail reconnect catches a cancellation older than seven days before releasing a reminder",async t=>{
  const cancellation = invite("nebula-v2",2,revisionMailAt);
  const state = await interruptedFollow(t,cancellation);
  state.reconnect("same-account");
  await state.follows.poll(oldReminderAt,true);
  assert.deepEqual(state.reminders(),[],"the obsolete reminder must never be queued for the carrier");
  assert.equal(state.stored().cancelled,true);
  assert.equal(state.stored().rev,2);
  assert.equal(state.grant(),newGrant);
  assertCovered(state,oldReminderAt);
});

test("same-account Gmail reconnect finishes a move older than seven days and queues one revised reminder",async t=>{
  const revisedStart = eventStart+40*minute;
  const revisedReminderAt = revisedStart-minute;
  const moved = invite("nebula-v2",2,revisionMailAt,revisedStart);
  const state = await interruptedFollow(t,moved);
  state.reconnect("same-account");
  await state.follows.poll(oldReminderAt,true);
  assert.deepEqual(state.reminders(),[],"the obsolete time must stay silent");
  assert.equal(state.stored().startMs,revisedStart);
  assert.equal(state.grant(),newGrant);
  assertCovered(state,oldReminderAt);
  await state.follows.poll(revisedReminderAt,true);
  await state.follows.poll(revisedReminderAt+minute,true);
  assert.deepEqual(state.reminders(),["event:"+state.event+":due:"+revisedReminderAt]);
});

test("a different Gmail account cannot read the catch-up window or unlock the saved reminder",async t=>{
  const cancellation = invite("nebula-v2",2,revisionMailAt);
  const state = await interruptedFollow(t,cancellation);
  state.reconnect("other-account");
  await state.follows.poll(oldReminderAt,true);
  assert.ok(state.attempts.some(query=>query.connection==="other-account" && query.mode==="followed_invitation"));
  assert.equal(state.providerReads.filter(query=>query.connection==="other-account").length,0);
  assert.equal(state.grant(),previousGrant);
  assert.equal(state.stored().rev,1);
  assert.equal(state.cursor(),state.checkpoint);
  assert.deepEqual(state.follows.readyReminderEvents(),[]);
  assert.deepEqual(state.reminders(),[]);
});

async function persistPartialScan(state) {
  state.reconnect("same-account");
  let exactAttempts=0;
  state.guardExactRead(()=>{ if (++exactAttempts===3) throw failure(502); });
  await state.follows.poll(oldReminderAt,true);
  state.guardExactRead(undefined);
  assert.deepEqual(state.reminders(),[],"an interrupted catch-up cannot queue the obsolete reminder");
  assert.deepEqual(state.follows.readyReminderEvents(),[]);
  assert.equal(state.stored().rev,1);
  assert.equal(state.grant(),previousGrant);
  assert.equal(state.cursor(),state.checkpoint);
  const completed = state.providerReads.filter(read=>read.connection==="same-account" && read.mode==="followed_invitation");
  assert.equal(completed.length,2);
  assert.equal(exactAttempts,3);
  const partial = state.catchup();
  assert.equal(partial.authorization,newGrant);
  assert.equal(partial.through,completed.at(-1).before);
  assert.equal(JSON.parse(partial.evidence).hit.event.rev,2,"the newer organizer revision is in the durable evidence");
  state.restart();
  assert.deepEqual(state.catchup(),partial);
  return {partial,completed};
}

test("a restarted Gmail catch-up resumes completed windows without releasing an obsolete reminder",async t=>{
  const revisedStart = eventStart+40*minute;
  const state = await interruptedFollow(t,invite("nebula-v2",2,revisionMailAt,revisedStart));
  const {partial,completed} = await persistPartialScan(state);
  const before = state.providerReads.length;
  await state.follows.poll(oldReminderAt+minute/2,true);
  const resumed = state.providerReads.slice(before).filter(read=>read.mode==="followed_invitation");
  assert.ok(resumed.length>0);
  assert.ok(resumed[0].after<partial.through,"the resumed window overlaps the durable end boundary");
  assert.ok(resumed.every(read=>read.after>completed.at(-1).after),"the gateway does not send completed windows to Gmail again");
  assert.equal(state.catchup(),undefined);
  assert.equal(state.stored().startMs,revisedStart);
  assert.equal(state.grant(),newGrant);
  assert.deepEqual(state.reminders(),[]);
  await state.follows.poll(revisedStart-minute,true);
  assert.deepEqual(state.reminders(),["event:"+state.event+":due:"+(revisedStart-minute)]);
});

test("restarting under a different verified replacement discards partial Gmail evidence",async t=>{
  const state = await interruptedFollow(t,invite("nebula-v2",2,revisionMailAt));
  await persistPartialScan(state);
  state.reconnect("replacement");
  await state.follows.poll(oldReminderAt+minute/2,true);
  assert.equal(state.providerReads.filter(read=>read.connection==="replacement" && read.mode==="followed_invitation").length,1);
  assert.equal(state.catchup(),undefined,"completed windows from the other grant cannot be combined with the latest one");
  assert.equal(state.grant(),previousGrant);
  assert.equal(state.cursor(),state.checkpoint);
  assert.equal(state.stored().rev,1);
  assert.deepEqual(state.follows.readyReminderEvents(),[]);
  assert.deepEqual(state.reminders(),[]);

  const before = state.providerReads.length;
  await state.follows.poll(oldReminderAt+minute,true);
  const clean = state.providerReads.slice(before).filter(read=>read.mode==="followed_invitation");
  assert.ok(clean[0].after<state.checkpoint,"one replacement grant must be verified across the complete gap");
  assert.equal(state.stored().cancelled,true);
  assert.equal(state.stored().rev,2);
  assert.equal(state.grant(),replacementGrant);
  assert.deepEqual(state.reminders(),[]);
});

test("a legacy accepted Gmail preparation supplies coverage before the first successful poll",async t=>{
  const directory=mkdtempSync(join(tmpdir(),"gmail-legacy-before-first-poll-"));
  const path=join(directory,"gateway.sqlite");
  let db=journal(path);
  t.after(()=>{if(db.isOpen)db.close();rmSync(directory,{recursive:true,force:true});});
  const hosted={...config,ownerPhone:"+16045550121",hosted:{...config.hosted,
    token:"placeholder-isolated-gmail-fixture-token",instance:"http://127.0.0.1:9"}};
  const old=invite("legacy-nebula-v1",1,originalMailAt,eventStart);
  const cancellation=invite("legacy-nebula-v2",2,revisionMailAt);
  let connected=previousGrant;
  const reads=[];
  const api=async(route,query)=>{
    assert.equal(route,"/api/integrations/gmail/invitation-mail");
    const changed=query.authorizationId && query.authorizationId!==connected;
    if(changed && query.mode!=="followed_invitation")throw failure(409);
    if(query.mode==="followed_invitation") {
      assert.equal(query.uid,uid);
      assert.equal(query.sender,organizer);
      reads.push(query);
    }
    const available=connected===previousGrant ? [old] : [old,cancellation];
    const messages=available.filter(mail=>mail.received>query.after&&mail.received<query.before ||
      changed&&query.includeMessageIds?.includes(mail.id));
    return {authorizationId:connected,messages,...(changed&&{reboundFromAuthorizationId:previousGrant})};
  };
  const desk=hostedDesk(db,hosted,api);
  const initialCreated=originalMailAt+minute;
  let simulatedNow;
  const clock=t.mock.method(Date,"now",()=>simulatedNow);
  try {
    for(const [index,created] of [initialCreated,initialCreated+10*minute].entries()) {
      simulatedNow=created+minute;
      const id="accepted-legacy-preparation-"+index;
      await desk.inbox({id,sender:hosted.ownerPhone,text:reminder,files:[]});
      const request=requestId("linq:"+id);
      db.prepare("UPDATE tasks SET created=? WHERE request=?").run(created,request);
      const task=db.prepare("SELECT * FROM tasks WHERE request=?").get(request);
      assert.ok(task);
      assert.equal(await desk.prepareInboxAppointment(task),null);
      db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(task.id);
    }
  } finally { clock.mock.restore(); }
  const accepted=db.prepare(`SELECT p.event,p.invitation,m.messages,t.created FROM personal_event_preparations p
    JOIN personal_event_discovery d USING(request) JOIN personal_event_preparation_mail m USING(request)
    JOIN tasks t USING(request) ORDER BY t.created`).all();
  assert.equal(accepted.length,2);
  const event=accepted[0].event;
  assert.ok(accepted.every(row=>row.event===event && row.invitation.endsWith("/"+old.id) && JSON.parse(row.messages)[0]===old.id));
  assert.equal(accepted[0].created,initialCreated);
  assert.deepEqual({...db.prepare("SELECT cursor,scope FROM event_sync_scope WHERE id=1").get()},{cursor:0,scope:"[]"});
  assert.equal(db.prepare("SELECT cursor FROM event_sync WHERE id=1").get().cursor,0);
  if(db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='event_gmail_coverage'").get())
    db.prepare("DELETE FROM event_gmail_coverage WHERE event=?").run(event);
  db.close();
  db=journal(path);
  connected=newGrant;
  const follows=eventFollows(db,config,api);
  await follows.poll(oldReminderAt,true);
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id GLOB 'event:*:due:*'").get().n,0,
    "legacy coverage must reach before the original reminder can be trusted");
  const stored=JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=?").get(event).event);
  assert.equal(stored.cancelled,true);
  assert.equal(stored.rev,2);
  assert.equal(db.prepare("SELECT authorization FROM event_gmail_bindings WHERE event=?").get(event).authorization,newGrant);
  assertCovered({providerReads:reads.map(query=>({connection:"same-account",...query})),checkpoint:unix(initialCreated),original:old},oldReminderAt);
});

for (const rejection of ["replacement envelope","raw 409"]) test(`conflicting Gmail authorities with ${rejection} withhold all Gmail reminders until a stable poll`,async t=>{
  const db=journal(":memory:");
  t.after(()=>db.close());
  const first={sender:"alder@example.test",uid:"alder-appointment",title:"Alder appointment"};
  const next={sender:"zephyr@example.test",uid:"zephyr-appointment",title:"Zephyr appointment"};
  const start=oldReminderAt-15*minute;
  const original=invite("alder-v1",1,start-minute,eventStart,first);
  const later=invite("zephyr-v1",1,start-minute,eventStart+40*minute,next);
  const cancellation=invite("alder-v2",2,start+6*minute,null,first);
  let phase="original";
  const reads=[];
  const api=async(route,query)=>{
    assert.equal(route,"/api/integrations/gmail/invitation-mail");
    const authority=phase==="original" || phase==="mixed"&&query.sender===first.sender ? previousGrant : newGrant;
    const changed=query.authorizationId && query.authorizationId!==authority;
    const rejected=changed && (phase==="mixed" && rejection==="raw 409" ? 409 :
      query.mode!=="followed_invitation" ? (phase==="mixed" ? 403 : 409) : 0);
    reads.push({phase,authority,sender:query.sender,mode:query.mode,rebound:!!changed&&!rejected,rejected});
    if(rejected)throw failure(rejected);
    const messages=[original,later,...(phase==="stable"?[cancellation]:[])].filter(mail=>
      (!query.sender || mail.sender===query.sender) && (mail.received>query.after && mail.received<query.before ||
        changed&&query.includeMessageIds?.includes(mail.id)));
    return {authorizationId:authority,messages,...(changed&&{reboundFromAuthorizationId:previousGrant})};
  };
  const follows=eventFollows(db,config,api);
  const followed=[];
  for(const identity of [first,next]){
    const request="What should I bring to the "+identity.title+"? Remind me 1 minute before it starts.";
    const {candidates:[candidate]}=await follows.discoverPreparation({text:request,now:start});
    assert.equal(candidate.event.uid,identity.uid);
    followed.push(atomic(db,()=>follows.prepareInbox(candidate,request,start)).event);
  }
  await follows.poll(start+minute,true);
  assert.deepEqual(follows.readyReminderEvents().toSorted(),followed);
  const cursor=()=>db.prepare("SELECT cursor FROM event_sync WHERE id=1").get().cursor;
  const grant=()=>db.prepare("SELECT authorization FROM event_gmail_bindings ORDER BY event").all().map(row=>row.authorization);
  const due=()=>db.prepare("SELECT count(*) AS n FROM outbox WHERE id GLOB 'event:*:due:*'").get().n;
  const checkpoint=cursor();
  phase="mixed";
  await follows.poll(oldReminderAt,true);
  const mixed=reads.filter(read=>read.phase==="mixed");
  assert.ok(mixed.some(read=>read.authority===previousGrant && read.sender===first.sender && read.mode==="calendar_changes" && !read.rejected));
  if (rejection==="replacement envelope") {
    assert.ok(mixed.some(read=>read.authority===newGrant && read.sender===next.sender && read.mode==="followed_invitation" && read.rebound));
  } else {
    assert.ok(mixed.some(read=>read.sender===next.sender && read.mode==="calendar_changes" && read.rejected===409));
    assert.ok(mixed.every(read=>!read.rebound));
  }
  assert.equal(due(),0,"the successful first read cannot release a reminder after an authority conflict");
  assert.deepEqual(follows.readyReminderEvents(),[]);
  assert.deepEqual(grant(),[previousGrant,previousGrant]);
  assert.equal(cursor(),checkpoint);

  phase="stable";
  await follows.poll(oldReminderAt+minute/2,true);
  assert.equal(JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=?").get(followed[0]).event).cancelled,true);
  assert.deepEqual(grant(),[newGrant,newGrant]);
  assert.equal(due(),0);
});
