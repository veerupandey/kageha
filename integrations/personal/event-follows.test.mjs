import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {journal,atomic,requestId} from "./assistant.mjs";
import {configureContinuity} from "./continuity.mjs";
import {appointmentPreparationIntent,eventFollows} from "./event-follows.mjs";
import {hostedDesk} from "./hosted.mjs";
const now=Date.UTC(2027,0,7,8), minute=60000;
const cfg={timezone:"America/Vancouver",hosted:{origin:"https://example.test"}};
function invite(seq, at, {cancel=false,uid="case-17",sender="desk@example.test",title="Studio appointment",extra=""}={}) {
  const lines=["BEGIN:VCALENDAR","VERSION:2.0","METHOD:"+(cancel?"CANCEL":"REQUEST"),"BEGIN:VEVENT","UID:"+uid,"SEQUENCE:"+seq,
    "ORGANIZER:mailto:"+sender,"SUMMARY:"+title,extra,at && "DTSTART:"+new Date(at).toISOString().replace(/[-:]/g,"").replace(".000",""),
    "END:VEVENT","END:VCALENDAR"].filter(Boolean);
  return {sender,id:"mail"+seq,subject:seq===1?"First":"Different subject",calendar:Buffer.from(lines.join("\r\n")).toString("base64url")};
}
const files=m=>[{name:"invite.ics",mime:"text/calendar",bytes:Buffer.from(m.calendar,"base64url")}];
test("owner follows once, a changed subject moves one reminder and an old cancellation cannot undo a newer revision",async()=>{
 const dir=fs.mkdtempSync(path.join(os.tmpdir(),"kageha-events-")),file=path.join(dir,"owner.sqlite");
 let db=journal(file),mail=[],fail=false;
 const api=async(_route,query)=>{if(fail)throw Object.assign(Error("reconnect"),{status:403});assert.equal(query.mode,"calendar_changes");return {messages:mail}};
 let svc=eventFollows(db,cfg,api);
 const texts=()=>db.prepare("SELECT text FROM outbox ORDER BY rowid").all().map(x=>x.text);
 try{
 db.prepare("INSERT INTO watches VALUES('owner:calendar-inbox','monitor',?,60000,'imessage')").run(now+minute);
 const first=invite(1,now+10*minute),revised=invite(2,now+20*minute);
 mail=[first];await svc.poll(now);
 assert.equal(texts().length,1);
 assert.match(svc.control("Follow #1",[],null,now),/Following/);
 mail=[revised,first,revised]; await svc.poll(now+minute);
 assert.equal(texts().filter(t=>t.includes("Moved from")).length,1);
 db.close();db=journal(file);svc=eventFollows(db,cfg,api);
 fail=true;await svc.poll(now+10*minute);
 assert.equal(svc.canDeliverReminders(),false);
 assert.equal(svc.health(),1);
 assert.equal(texts().filter(t=>t.includes("#settings")).length,0);
 svc=eventFollows(db,cfg,api);await svc.poll(now+11*minute);
 assert.equal(svc.health(),1);
 assert.equal(texts().filter(t=>t.includes("#settings")).length,0);
 fail=false;svc=eventFollows(db,cfg,api);mail=[first,revised];await svc.poll(now+20*minute);
 await svc.poll(now+21*minute);
 assert.equal(svc.health(),0);
 assert.equal(texts().filter(t=>t.endsWith("starts now.")).length,1);
 mail=[invite(4,now+40*minute),invite(3,null,{cancel:true})];await svc.poll(now+22*minute);
 mail=[invite(5,null,{cancel:true})];await svc.poll(now+23*minute);
 mail=[invite(4,now+40*minute)];await svc.poll(now+40*minute);
 assert.equal(db.prepare("select count(*) n from event_alerts").get().n,0);
 assert.equal(texts().filter(t=>t.includes("organizer cancelled")).length,1);
 }finally{db.close();fs.rmSync(dir,{recursive:true,force:true})}
});
test("forwarded offset, snooping sender, per-owner isolation, ambiguous times and explicit stop",async()=>{
 const a=journal(":memory:"),b=journal(":memory:");
 try {
 const first=invite(1,now+60*minute),moved=invite(2,now+90*minute);
 const api=async()=>({messages:[{...moved,sender:"other@example.test"}]});
 const x=eventFollows(a,cfg,api),y=eventFollows(b,cfg,api);
 assert.match(atomic(a,()=>x.control("Remind me 30 minutes before",files(first),null,now)),/Following/);
 await x.poll(now+minute);await y.poll(now+minute);
 assert.equal(a.prepare("select due from event_alerts").get().due,now+30*minute);
 assert.equal(b.prepare("select count(*) n from followed_events").get().n,0);
 const repeat=invite(2,now+80*minute,{extra:"RRULE:FREQ=WEEKLY"});
 const revision=files(repeat);
 revision[0].name="revised\ninvite.ics";
 assert.match(x.control("Revised invite",revision,null,now),/occurrence/);
 assert.equal(JSON.parse(a.prepare("SELECT event FROM followed_events").get().event).invitation,"revised invite.ics");
 assert.equal(a.prepare("select count(*) n from event_alerts").get().n,0);
 assert.match(x.control("Stop following this",[],null,now),/stop following/);
 await x.poll(now+81*minute);
 assert.equal(a.prepare("select state from followed_events").get().state,"muted");
 }finally{a.close();b.close()}
});
test("a forwarded reminder works offline and quoted controls can only affect their event",async()=>{
 const db=journal(":memory:");
 try {
  const svc=eventFollows(db,cfg,async()=>{throw Object.assign(Error("offline"),{status:403});});
  for(const [i,uid] of ["first","second"].entries()){
    const ack="ack:"+i;
    const reply=svc.control("Remind me 10 minutes and 1 hour before",files(invite(1,now+61*minute,{uid})),null,now,ack);
    db.prepare("INSERT INTO outbox(id,channel,text,state,retry,receipt) VALUES(?,'imessage',?,'sent',0,?)").run(ack,reply,"carrier-"+i);
  }
  assert.equal(db.prepare("SELECT count(*) n FROM event_alerts").get().n,4);
  assert.match(svc.control("Stop following this",[],"unrecognized",now),/include its event number/);
  assert.match(svc.control("Stop following this",[],"carrier-1",now),/stop following/);
  await svc.poll(now+minute);
  assert.deepEqual(db.prepare("SELECT id FROM outbox WHERE id LIKE 'event:%:due:%'").all().map(r=>r.id),["event:1:due:"+(now+minute)]);
 } finally{db.close();}
});
test("ten matched invitation cases preserve phone notification counts through restarts",async()=>{
 for(let i=0;i<10;i++){
  const db=journal(":memory:");
  try{
   let mail=[];
   const api=async()=>({messages:mail});
   let svc=eventFollows(db,cfg,api);
   const id={uid:"revision-"+i,sender:"desk"+i+"@example.test"};
   const first=invite(1,now+5*minute,id),next=invite(2,now+8*minute,id);
   db.prepare("INSERT INTO watches VALUES('owner:calendar-inbox','monitor',?,60000,'imessage')").run(now+minute);
   mail=[first];await svc.poll(now);
   svc.control("Follow #1",[],null,now);
   mail=[next,next,first];await svc.poll(now+minute);
   svc=eventFollows(db,cfg,api);
   const cancelled=Boolean(i%2);
   if(cancelled){mail=[invite(3,null,{...id,cancel:true})];await svc.poll(now+2*minute);mail=[next];}
   await svc.poll(now+5*minute);
   const count=(suffix)=>db.prepare("SELECT count(*) n FROM outbox WHERE id LIKE ?").get("event:1:"+suffix).n;
   assert.equal(count("due:%"),0);
   await svc.poll(now+8*minute);svc=eventFollows(db,cfg,api);await svc.poll(now+9*minute);
   assert.equal(count("due:%"),cancelled?0:1);
   assert.equal(count("offer"),1);assert.equal(count("change:%"),cancelled?2:1);
  }finally{db.close();}
 }
});
test("a just-overdue revision discovered during recovery replaces the stale alert",async()=>{
 const db=journal(":memory:");
 try{
   let mail=[invite(1,now+5*minute)];
   const api=async()=>({messages:mail});
   let svc=eventFollows(db,cfg,api);
   db.prepare("INSERT INTO watches VALUES('owner:calendar-inbox','monitor',?,60000,'imessage')").run(now+minute);
   await svc.poll(now);svc.control("follow #1",[],null,now);
   svc=eventFollows(db,cfg,api);
   mail=[invite(2,now+8*minute)];
   await svc.poll(now+8*minute+15000);await svc.poll(now+9*minute);
   const messages=db.prepare("SELECT id FROM outbox WHERE id LIKE 'event:%:due:%'").all();
   assert.deepEqual(messages.map(x=>x.id),["event:1:due:"+(now+8*minute)]);
 }finally{db.close();}
});

test("following another invitation from the same organizer catches up before its old start", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(),"kageha-event-catchup-"));
  const file = path.join(dir,"owner.sqlite");
  const old = invite(1,now+4*minute,{uid:"new-event"});
  const revised = invite(2,now+8*minute,{uid:"new-event"});
  const received = Math.floor(now/1000)-3600;
  const queries = [];
  const api = async (route,query) => {
    if (route.endsWith("/followed-event")) return {status:"absent"};
    queries.push(query);
    return {messages:query.sender===revised.sender && query.after<received ? [revised] : []};
  };
  let db = journal(file);
  try {
    db.exec(`CREATE TABLE event_sync(id INTEGER PRIMARY KEY CHECK(id=1),cursor INTEGER NOT NULL,outage INTEGER NOT NULL DEFAULT 0);
      INSERT INTO event_sync VALUES(1,0,0)`);
    let svc = eventFollows(db,cfg,api);
    svc.control("Remind me at the start",files(invite(1,now+30*minute,{uid:"ongoing"})),null,now);
    await svc.poll(now);
    db.close();
    db = journal(file);
    svc = eventFollows(db,cfg,api);
    svc.control("Remind me at the start",files(old),null,now+3*minute);
    await svc.poll(now+4*minute);
    assert.equal(queries.length,2);
    assert.ok(queries[1].after<received,"The newly followed event needs the recent history for its organizer");
    assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id LIKE 'event:%:due:%'").get().n,0);
    await svc.poll(now+8*minute);
    assert.deepEqual(db.prepare("SELECT id FROM outbox WHERE id LIKE 'event:%:due:%'").all().map(row=>row.id),
      ["event:2:due:"+(now+8*minute)]);
    db.exec("INSERT OR IGNORE INTO event_sync VALUES(1,0,0)");
  } finally {
    db.close();
    fs.rmSync(dir,{recursive:true,force:true});
  }
});

test("an in-flight Gmail poll cannot release an alert for a newly followed organizer", async () => {
  const db = journal(":memory:");
  const old = invite(1,now+5*minute,{uid:"new-event",sender:"new@example.test"});
  const revised = invite(2,now+9*minute,{uid:"new-event",sender:"new@example.test"});
  let first = true;
  const entered = Promise.withResolvers();
  const waiting = Promise.withResolvers();
  const api = async (route,query) => {
    if (route.endsWith("/followed-event")) return {status:"absent"};
    if (first) {
      first = false;
      entered.resolve();
      return waiting.promise;
    }
    return {messages:query.sender===revised.sender ? [revised] : []};
  };
  try {
    const svc = eventFollows(db,cfg,api);
    svc.control("Remind me at the start",files(invite(1,now+30*minute)),null,now);
    const atStart = svc.poll(now+5*minute);
    await entered.promise;
    svc.control("Remind me at the start",files(old),null,now+4*minute);
    waiting.resolve({messages:[]});
    await atStart;
    assert.equal(svc.canDeliverReminders(),false);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id LIKE 'event:%:due:%'").get().n,0);
    await svc.poll(now+5*minute);
    assert.equal(JSON.parse(db.prepare("SELECT event FROM followed_events WHERE uid='new-event'").get().event).rev,2);
    await svc.poll(now+9*minute);
    assert.deepEqual(db.prepare("SELECT id FROM outbox WHERE id LIKE 'event:%:due:%'").all().map(row=>row.id),
      ["event:2:due:"+(now+9*minute)]);
  } finally {
    db.close();
  }
});

function exactCalendar(query, start, {sequence=1,updated=now,id=query.uid,cancelled=false,authorizationId="calendar-consent",
  reboundFromAuthorizationId}={}) {
  return {
    status:"matched",binding:{authorizationId,id},...(reboundFromAuthorizationId && {reboundFromAuthorizationId}),
    event:{uid:query.uid,organizer:query.organizer,sequence,cancelled,
      title:"Studio appointment",timeZone:"America/Vancouver",start:start===null?null:new Date(start).toISOString(),
      updated:updated===null?null:new Date(updated).toISOString()},
  };
}

const dueReminders = db => db.prepare("SELECT id FROM outbox WHERE id LIKE 'event:%:due:%' ORDER BY rowid").all().map(row=>row.id);

test("Calendar rebind adopts only an attested exact newer event and queues one reminder", async () => {
  const db=journal(":memory:");
  const oldStart=now+3*minute, newStart=now+20*minute;
  const oldBinding={authorizationId:"calendar-consent",id:"old-provider-id"};
  const newBinding={authorizationId:"calendar-next-consent",id:"new-provider-id"};
  const identity={uid:"case-17",organizer:"desk@example.test"};
  const rebind=exactCalendar(identity,newStart,{...newBinding,sequence:2,updated:now+minute,
    reboundFromAuthorizationId:oldBinding.authorizationId});
  let response=exactCalendar(identity,oldStart,oldBinding);
  let queried;
  const api=async (route,query)=>{
    if (route.endsWith("/invitation-mail")) throw Object.assign(Error("Gmail disconnected"),{status:403});
    assert.equal(route,"/api/integrations/google-calendar/followed-event");
    queried=query;
    return response;
  };
  try {
    const follows=eventFollows(db,cfg,api);
    follows.control("Remind me at the start",files(invite(1,oldStart)),null,now);
    const record=()=>JSON.parse(db.prepare("SELECT record FROM event_calendar_bindings WHERE event=1").get().record);
    const event=()=>JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=1").get().event);
    const scheduled=()=>db.prepare("SELECT due FROM event_alerts WHERE event=1").all().map(row=>row.due);
    await follows.poll(now);
    assert.deepEqual(record().binding,oldBinding);
    for (const candidate of [
      {...rebind,reboundFromAuthorizationId:undefined},
      {...rebind,reboundFromAuthorizationId:"different-previous-consent"},
      {...rebind,binding:{...newBinding,authorizationId:oldBinding.authorizationId}},
      {...rebind,binding:{...newBinding,id:"not/a/provider-id"}},
      {...rebind,event:{...rebind.event,uid:"other-appointment"}},
      {...rebind,event:{...rebind.event,organizer:"other@example.test"}},
      {...rebind,event:{...rebind.event,ambiguity:"Two events"}},
      {...rebind,event:{...rebind.event,sequence:0}},
      {...rebind,event:{...rebind.event,updated:new Date(now-minute).toISOString()}},
      {...rebind,event:{...rebind.event,cancelled:true,sequence:null,start:null}},
      {...rebind,status:"ambiguous"},
    ]) {
      response=candidate;
      await follows.poll(oldStart,true);
      assert.deepEqual(queried,{...identity,binding:oldBinding});
      assert.deepEqual(record().binding,oldBinding);
      assert.equal(event().startMs,oldStart);
      assert.equal(event().cancelled,false);
      assert.deepEqual(scheduled(),[oldStart]);
      assert.deepEqual(follows.readyReminderEvents(),[]);
      assert.deepEqual(dueReminders(db),[]);
    }
    response=rebind;
    await follows.poll(oldStart,true);
    assert.deepEqual(record().binding,newBinding);
    assert.equal(event().startMs,newStart);
    assert.deepEqual(scheduled(),[newStart]);
    response=exactCalendar(identity,null,{...newBinding,sequence:1,updated:now+2*minute,cancelled:true});
    await follows.poll(oldStart+minute,true);
    assert.deepEqual(queried,{...identity,binding:newBinding});
    assert.equal(event().cancelled,false);
    response=exactCalendar(identity,newStart,{...newBinding,sequence:2,updated:now+minute});
    await follows.poll(newStart,true);
    await follows.poll(newStart+minute,true);
    assert.deepEqual(dueReminders(db),["event:1:due:"+newStart]);
  } finally { db.close(); }
});

test("a Calendar-bound time refresh reads again after an earlier poll and reports an unavailable source", async () => {
  const db=journal(":memory:");
  const base=Math.ceil(Date.now()/1000)*1000, oldStart=base+10*minute, newStart=base+20*minute;
  let remoteStart=oldStart, calendarChecks=0, unavailable=false, holdMail, observedCalendar;
  const api=async (route,query)=>{
    if (route.endsWith("/invitation-mail")) {
      const held=holdMail;
      holdMail=null;
      return held ? held.promise : {messages:[]};
    }
    assert.equal(route,"/api/integrations/google-calendar/followed-event");
    calendarChecks++;
    const current=remoteStart;
    observedCalendar?.resolve();
    if (unavailable) throw Object.assign(Error("Calendar unavailable"),{status:502});
    return exactCalendar(query,current,{sequence:current===oldStart?1:2,updated:base});
  };
  try {
    const follows=eventFollows(db,cfg,api);
    follows.control("Remind me at the start",files(invite(1,oldStart)),null,base);
    await follows.poll(base);
    const pending=holdMail=Promise.withResolvers();
    observedCalendar=Promise.withResolvers();
    const earlier=follows.poll(base,true);
    await observedCalendar.promise;
    remoteStart=newStart;
    const refreshed=follows.refreshPreparationTime(1);
    pending.resolve({messages:[]});
    await earlier;
    assert.equal(await refreshed,true);
    assert.equal(calendarChecks,3);
    assert.equal(JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=1").get().event).startMs,newStart);
    unavailable=true;
    assert.equal(await follows.refreshPreparationTime(1),false);
    assert.equal(calendarChecks,4);
  } finally { db.close(); }
});

test("a bound Calendar event moves beyond the old window during a Gmail outage and reminds once after restart", async () => {
  const dir=fs.mkdtempSync(path.join(os.tmpdir(),"kageha-calendar-follow-"));
  const filename=path.join(dir,"owner.sqlite");
  let db=journal(filename), mail=[invite(1,now+3*minute)], start=now+3*minute, updated=now;
  const api=async (route,query)=>{
    if (route.endsWith("/invitation-mail")) {
      if (!mail) throw Object.assign(Error("Gmail disconnected"),{status:403});
      return {messages:mail};
    }
    assert.equal(query.uid,"case-17");
    assert.equal(query.organizer,"desk@example.test");
    if (updated!==now) assert.deepEqual(query.binding,{authorizationId:"calendar-consent",id:"case-17"});
    return exactCalendar(query,start,{updated});
  };
  try {
    db.prepare("INSERT INTO watches VALUES('owner:calendar-inbox','monitor',?,60000,'imessage')").run(now+minute);
    let follows=eventFollows(db,cfg,api);
    await follows.poll(now);
    assert.match(follows.control("Follow #1",[],null,now),/Following/);
    await follows.poll(now+minute);
    assert.deepEqual(follows.readyReminderEvents(),[1]);
    mail=null;
    start=now+20*24*60*minute;
    updated=now+2*minute;
    await follows.poll(now+3*minute);
    assert.equal(follows.health(),1);
    assert.deepEqual(dueReminders(db),[]);
    assert.equal(db.prepare("SELECT due FROM event_alerts WHERE event=1").get().due,start);
    assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE text LIKE '%Moved from%'").get().n,1);
    mail=[invite(1,now+3*minute)];
    await follows.poll(now+4*minute);
    assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE text LIKE '%Which time%'").get().n,0);
    mail=null;
    db.close();db=journal(filename);follows=eventFollows(db,cfg,api);
    assert.deepEqual(follows.readyReminderEvents(),[]);
    await follows.poll(start);await follows.poll(start+minute);
    assert.deepEqual(dueReminders(db),["event:1:due:"+start]);
  } finally {
    db.close();
    fs.rmSync(dir,{recursive:true,force:true});
  }
});

test("a sparse bound cancellation retires a queued alert and an absent event cannot unlock another reminder", async () => {
  const db=journal(":memory:");
  const start=now+3*minute;
  let calendar="active";
  const api=async (route,query)=>{
    if (route.endsWith("/invitation-mail")) throw Object.assign(Error("Gmail disconnected"),{status:403});
    if (query.uid==="unmatched") return {status:"absent"};
    if (calendar==="absent") return {status:"absent"};
    if (calendar==="cancel") {
      assert.deepEqual(query.binding,{authorizationId:"calendar-consent",id:"case-17"});
      return exactCalendar(query,null,{sequence:null,updated:null,cancelled:true});
    }
    return exactCalendar(query,start);
  };
  try {
    const follows=eventFollows(db,cfg,api);
    follows.control("Remind me at the start",files(invite(1,start)),null,now);
    follows.control("Remind me at the start",files(invite(1,start,{uid:"unmatched"})),null,now);
    db.prepare("UPDATE followed_events SET source='prior Gmail evidence' WHERE id=2").run();
    await follows.poll(now);
    await follows.poll(start);
    assert.deepEqual(dueReminders(db),["event:1:due:"+start]);
    assert.deepEqual(follows.readyReminderEvents(),[1]);
    calendar="absent";
    await follows.poll(start+minute);
    assert.deepEqual(follows.readyReminderEvents(),[]);
    assert.equal(JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=1").get().event).cancelled,false);
    calendar="cancel";
    await follows.poll(start+2*minute);
    assert.deepEqual(dueReminders(db),[]);
    assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE text LIKE '%Google Calendar shows it was cancelled%'").get().n,1);
    assert.equal(db.prepare("SELECT count(*) AS n FROM event_alerts WHERE event=1").get().n,0);
    assert.equal(db.prepare("SELECT count(*) AS n FROM event_alerts WHERE event=2").get().n,1);
  } finally { db.close(); }
});

test("the hosted iMessage delivery checks Calendar freshness again after an alert is offered", async () => {
  const db=journal(":memory:");
  const base=Math.ceil(Date.now()/1000)*1000, start=base+minute;
  const ownerPhone="+16045550100";
  let remote="active";
  const api=async (route,query)=>{
    if (route.endsWith("/invitation-mail")) throw Object.assign(Error("Gmail disconnected"),{status:403});
    if (remote==="unavailable") throw Object.assign(Error("Calendar unavailable"),{status:502});
    if (remote==="cancel") return exactCalendar(query,null,{sequence:null,updated:null,cancelled:true});
    return exactCalendar(query,start,{updated:base});
  };
  try {
    const hosted=hostedDesk(db,{...cfg,ownerPhone,hosted:{...cfg.hosted,
      instance:"http://127.0.0.1:1",token:"fixture-only-token-not-shared".repeat(2)}},api);
    const message=invite(1,start);
    await hosted.inbox({id:"calendar-fixture",sender:ownerPhone,text:"Remind me at the start",
      files:[{name:"event.ics",mime:"text/calendar",data:message.calendar}]});
    await hosted.pollEvents(base);
    assert.equal(JSON.parse(db.prepare("SELECT event FROM followed_events").get().event).invitation,"event.ics");
    await hosted.pollEvents(start+1000);
    const id="event:1:due:"+start;
    const fetched=hosted.outbox().messages.find(row=>row.id===id);
    assert.equal(fetched?.monitored,1);
    assert.deepEqual(hosted.allowDelivery(id),{allowed:true});
    remote="unavailable";
    await hosted.pollEvents(start+minute);
    assert.equal(hosted.outbox().messages.some(row=>row.id===id),false);
    assert.deepEqual(hosted.allowDelivery(id),{allowed:false});
    remote="cancel";
    await hosted.pollEvents(start+2*minute);
    const current=db.prepare("SELECT source,event FROM followed_events").get();
    assert.equal(current.source,"google-calendar");
    assert.equal(JSON.parse(current.event).invitation,undefined);
    assert.equal(hosted.outbox().messages.filter(row=>row.text.includes("I removed its pending reminders")).length,1);
    assert.equal(db.prepare("SELECT 1 FROM outbox WHERE id=?").get(id),undefined);
  } finally { db.close(); }
});

const preparationText = "What should I bring to that appointment? Give me the time with its source and remind me one minute before it starts.";

test("an appointment preparation request searches a bounded inbox and keeps only exact organizer reference IDs", async t => {
  assert.equal(appointmentPreparationIntent(preparationText),true);
  for (const input of ["What should I bring? Remind me one minute before it starts.","What should I bring to that appointment?",
    "Remind me one minute before the appointment starts.","What should I bring to the appointment? Remind me early.",
    "What should I bring to the appointment? Remind me -5 minutes before.",
    "What should I bring to the appointment? Remind me 2.5 hours before."])
    assert.equal(appointmentPreparationIntent(input),false,input);
  const db=journal(":memory:");
  t.after(()=>db.close());
  const expired={...invite(4,now-minute,{uid:"decoy",title:"Studio appointment orientation"}),id:"past"};
  const first=invite(1,now+5*minute), moved=invite(2,now+8*minute);
  const forged={...invite(11,now+20*minute),id:"forged",sender:"impostor@example.test"};
  const svc=eventFollows(db,cfg,async (route,query)=>{
    assert.equal(route,"/api/integrations/gmail/invitation-mail");
    assert.deepEqual([query.mode,query.sender,query.discovery,query.after,query.before],
      ["calendar_changes","",true,now/1000-7*86400,now/1000+1]);
    if (query.page) {
      assert.equal(query.authorizationId,"gmail-owner");
      return {authorizationId:"gmail-owner",messages:[moved,first]};
    }
    assert.equal(query.authorizationId,undefined);
    return {authorizationId:"gmail-owner",messages:[expired,first,forged],nextPage:"second"};
  });
  const {candidates}=await svc.discoverPreparation({text:preparationText,now});
  assert.equal(candidates.length,1);
  assert.equal(candidates[0].event.startMs,now+8*minute);
  assert.equal(candidates[0].event.rev,2);
  assert.equal(candidates[0].authorizationId,"gmail-owner");
  assert.deepEqual(candidates[0].messageIds,["mail2","mail1"]);
  assert.equal(db.prepare("SELECT count(*) n FROM followed_events").get().n,0);
  assert.equal(db.prepare("SELECT count(*) n FROM watches").get().n,0);
  assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n,0);
  const prepared=atomic(db,()=>svc.prepareInbox(candidates[0],preparationText,now,"ack:request"));
  assert.deepEqual(prepared,{event:1,invitation:"https://mail.google.com/mail/u/0/#all/mail2",gmailMessages:["mail2","mail1"],preparationSource:null});
  assert.equal(db.prepare("SELECT due FROM event_alerts WHERE event=1").get().due,now+7*minute);
  assert.equal(db.prepare("SELECT event FROM event_notices WHERE outbox='ack:request'").get().event,1);
});

test("ambiguous appointments require exact selection and unsafe organizer revisions cannot set an alert", async t => {
  const db=journal(":memory:");
  t.after(()=>db.close());
  const original=invite(1,now+5*minute);
  const other={...invite(1,now+8*minute,{uid:"another",title:"Studio appointment",sender:"other@example.test"}),id:"other"};
  const cancelled={...invite(2,null,{uid:"cancelled",title:"Dental appointment",cancel:true}),id:"cancelled"};
  const conflict={...invite(1,now+6*minute),id:"conflict"};
  let messages=[original,other,cancelled];
  const svc=eventFollows(db,cfg,async (_route,query)=>({authorizationId:"gmail-owner",
    messages:query.sender ? messages.filter(m=>m.sender===query.sender) : messages}));
  const {candidates}=await svc.discoverPreparation({text:preparationText,now});
  assert.deepEqual(candidates.map(x=>x.event.uid),["case-17","another"]);
  assert.equal(db.prepare("SELECT count(*) n FROM event_alerts").get().n,0);
  const selection=await svc.discoverPreparation({text:preparationText,identity:{organizer:other.sender,uid:"another"},now});
  assert.deepEqual(selection.candidates.map(x=>x.event.uid),["another"]);
  assert.deepEqual((await svc.discoverPreparation({text:preparationText,identity:{organizer:other.sender,uid:"missing"},now})).candidates,[]);
  const cancelledText=preparationText.replace("that appointment","my Dental appointment");
  const closed=(await svc.discoverPreparation({text:cancelledText,now})).candidates;
  assert.equal(closed.length,1);
  assert.equal(closed[0].event.cancelled,true);
  assert.equal(atomic(db,()=>svc.prepareInbox(closed[0],cancelledText,now)),null);
  messages=[original,conflict];
  const disagreement=(await svc.discoverPreparation({text:preparationText,now})).candidates;
  assert.match(disagreement[0].event.ambiguity,/different times/);
  assert.equal(atomic(db,()=>svc.prepareInbox(disagreement[0],preparationText,now)),null);
  assert.equal(db.prepare("SELECT count(*) n FROM event_alerts").get().n,0);
});

test("an explicit appointment descriptor cannot fall through to an unrelated event", async t => {
  const db=journal(":memory:");
  t.after(()=>db.close());
  const original=invite(1,now+5*minute);
  const title="Dentist appointment";
  const current={...invite(1,now+7*minute,{uid:"dentist-current",title}),id:"dentist-current"};
  const cancelled={...invite(2,null,{uid:"dentist-cancelled",title,cancel:true}),id:"dentist-cancelled"};
  let messages=[original];
  const svc=eventFollows(db,cfg,async ()=>({authorizationId:"gmail-owner",messages}));
  const named=preparationText.replace("that appointment","my dentist appointment");
  assert.deepEqual((await svc.discoverPreparation({text:named,now})).candidates,[]);
  const subordinate=preparationText.replace("that appointment","the appointment with my dentist");
  assert.deepEqual((await svc.discoverPreparation({text:subordinate,now})).candidates,[]);
  assert.deepEqual((await svc.discoverPreparation({text:preparationText,now})).candidates.map(x=>x.event.uid),["case-17"]);
  messages=[cancelled,original,current];
  assert.deepEqual((await svc.discoverPreparation({text:named,now})).candidates.map(x=>x.event.uid),["dentist-current"]);
  assert.deepEqual((await svc.discoverPreparation({text:subordinate,now})).candidates.map(x=>x.event.uid),["dentist-current"]);
  const second={...invite(1,now+8*minute,{uid:"dentist-second",title}),id:"dentist-second"};
  messages.push(second);
  assert.deepEqual((await svc.discoverPreparation({text:named,now})).candidates.map(x=>x.event.uid),["dentist-current","dentist-second"]);
  messages=[cancelled,original];
  assert.deepEqual((await svc.discoverPreparation({text:named,now})).candidates.map(x=>x.event.uid),["dentist-cancelled"]);
  assert.equal(db.prepare("SELECT count(*) n FROM event_alerts").get().n,0);
});

test("Gmail appointment alerts fail closed after missing or switched sign-in and catch up when the original grant returns", async t => {
  const db=journal(":memory:");
  t.after(()=>db.close());
  let authority="gmail-owner", messages=[invite(1,now+5*minute)], trials=[];
  const svc=eventFollows(db,cfg,async (route,query)=>{
    assert.equal(route,"/api/integrations/gmail/invitation-mail","a different Calendar grant cannot confirm this Gmail binding");
    trials.push({after:query.after,authority});
    return {...(authority && {authorizationId:authority}),messages};
  });
  const {candidates:[candidate]}=await svc.discoverPreparation({text:preparationText,now});
  const prepared=atomic(db,()=>svc.prepareInbox(candidate,preparationText,now,"ack:request"));
  await svc.poll(now+minute);
  assert.deepEqual(svc.readyReminderEvents(),[prepared.event]);
  authority=null;
  assert.equal((await svc.discoverPreparation({text:preparationText,now:now+minute}).catch(error=>error)).status,502);
  await svc.poll(now+4*minute);
  assert.deepEqual(svc.readyReminderEvents(),[]);
  assert.deepEqual(dueReminders(db),[]);
  authority="different-gmail-owner";
  messages=[invite(3,now+12*minute)];
  await svc.poll(now+4.5*minute);
  assert.deepEqual(svc.readyReminderEvents(),[]);
  assert.equal(JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=?").get(prepared.event).event).rev,1);
  const {candidates:[alien]}=await svc.discoverPreparation({text:preparationText,now:now+4.5*minute});
  assert.equal(atomic(db,()=>svc.prepareInbox(alien,preparationText,now+4.5*minute)),null);
  authority="gmail-owner";
  messages=[invite(2,now+8*minute)];
  trials=[];
  await svc.poll(now+5*minute);
  assert.equal(trials.length,1);
  assert.equal(trials[0].after,Math.floor((now+minute)/1000)-120,"resume from the last verified mailbox cursor");
  assert.equal(JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=?").get(prepared.event).event).rev,2);
  await svc.poll(now+7*minute);
  assert.equal(dueReminders(db).length,1);
  assert.match(dueReminders(db)[0],new RegExp(`:${now+7*minute}$`));
});

test("the verified preparation document follows its own organizer revision across schedule moves and restart", async () => {
  const dir=fs.mkdtempSync(path.join(os.tmpdir(),"kageha-preparation-source-"));
  const file=path.join(dir,"owner.sqlite");
  let db=journal(file), authorizationId="gmail-owner";
  const original={...invite(1,now+60*minute),preparationAttachment:true};
  const firstMove={...invite(2,now+90*minute),preparationAttachment:false};
  let messages=[firstMove,original,original];
  const api=async () => ({authorizationId,messages});
  try {
    let follows=eventFollows(db,cfg,api);
    const {candidates:[candidate]}=await follows.discoverPreparation({text:preparationText,now});
    const prepared=atomic(db,()=>follows.prepareInbox(candidate,preparationText,now));
    assert.deepEqual(prepared,{event:1,invitation:"https://mail.google.com/mail/u/0/#all/mail2",
      gmailMessages:["mail1"],preparationSource:{id:"mail1",revision:1}});
    assert.equal(db.prepare("SELECT due FROM event_alerts WHERE event=?").get(prepared.event).due,now+89*minute);

    authorizationId="different-gmail-owner";
    messages=[{...invite(9,now+99*minute),preparationAttachment:true}];
    await follows.poll(now+minute);
    assert.deepEqual(follows.preparationSource(prepared.event),{id:"mail1",revision:1});

    authorizationId="gmail-owner";
    const revised={...invite(3,now+100*minute),preparationAttachment:true};
    const decoy={...invite(10,now+101*minute,{uid:"unrelated"}),preparationAttachment:true};
    messages=[decoy,revised,firstMove,original];
    await follows.poll(now+2*minute);
    assert.deepEqual(follows.preparationSource(prepared.event),{id:"mail3",revision:3});
    const unmarkedMove=invite(4,now+120*minute);
    messages=[unmarkedMove,firstMove,original];
    await follows.poll(now+3*minute);
    db.close();db=journal(file);follows=eventFollows(db,cfg,api);
    assert.deepEqual(follows.preparationSource(prepared.event),{id:"mail3",revision:3});
    assert.equal(db.prepare("SELECT due FROM event_alerts WHERE event=?").get(prepared.event).due,now+119*minute);

    messages=[{...invite(5,null,{cancel:true}),preparationAttachment:true}];
    await follows.poll(now+4*minute);
    assert.deepEqual(follows.preparationSource(prepared.event),{id:"mail3",revision:3});
    assert.equal(db.prepare("SELECT count(*) AS n FROM event_alerts WHERE event=?").get(prepared.event).n,0);
  } finally {
    db.close();
    fs.rmSync(dir,{recursive:true,force:true});
  }
});

test("competing preparation messages hold the source until a higher organizer document revision is verified", async t => {
  const db=journal(":memory:");
  t.after(()=>db.close());
  const first={...invite(1,now+60*minute),preparationAttachment:true};
  const competing={...first,id:"other-pdf-message"};
  let messages=[competing,first,competing];
  const follows=eventFollows(db,cfg,async()=>({authorizationId:"gmail-owner",messages}));
  const {candidates:[candidate]}=await follows.discoverPreparation({text:preparationText,now});
  const work=atomic(db,()=>follows.prepareInbox(candidate,preparationText,now));
  assert.deepEqual(work.gmailMessages,[]);
  assert.deepEqual(work.preparationSource,{ambiguous:true,revision:1});

  messages=[first,{...invite(2,now+90*minute),preparationAttachment:false}];
  await follows.poll(now+minute);
  assert.deepEqual(follows.preparationSource(work.event),{ambiguous:true,revision:1});
  const revised={...invite(3,now+90*minute),preparationAttachment:true};
  messages=[revised];
  await follows.poll(now+2*minute);
  assert.deepEqual(follows.preparationSource(work.event),{id:"mail3",revision:3});

  messages=[{...revised,id:"revised-competing"}];
  await follows.poll(now+3*minute);
  assert.deepEqual(follows.preparationSource(work.event),{ambiguous:true,revision:3});
  messages=[revised,first];
  await follows.poll(now+4*minute);
  assert.deepEqual(follows.preparationSource(work.event),{ambiguous:true,revision:3});
});

test("a Gmail reminder offered to the carrier is withheld after provider failure and retired on cancellation", async t => {
  const db=journal(":memory:");
  t.after(()=>db.close());
  const base=Math.ceil(Date.now()/1000)*1000;
  const start=base+3*minute, due=start-minute;
  let messages=[invite(1,start)], unavailable=false;
  const api=async () => {
    if (unavailable) throw Object.assign(Error("Gmail unavailable"),{status:403});
    return {authorizationId:"gmail-owner",messages};
  };
  const svc=eventFollows(db,cfg,api);
  const {candidates:[candidate]}=await svc.discoverPreparation({text:preparationText,now:base});
  const prepared=atomic(db,()=>svc.prepareInbox(candidate,preparationText,base));
  const hosted=hostedDesk(db,hostedConfig,api);
  await hosted.pollEvents(due);
  const id=`event:${prepared.event}:due:${due}`;
  assert.equal(hosted.outbox().messages.some(row=>row.id===id),true);
  assert.deepEqual(hosted.allowDelivery(id),{allowed:true});
  unavailable=true;
  await hosted.pollEvents(due+minute);
  assert.equal(hosted.outbox().messages.some(row=>row.id===id),false);
  assert.deepEqual(hosted.allowDelivery(id),{allowed:false});
  unavailable=false;
  messages=[invite(2,null,{cancel:true})];
  await hosted.pollEvents(due+2*minute);
  assert.deepEqual(dueReminders(db),[]);
  assert.deepEqual(hosted.allowDelivery(id),{allowed:false});
});

const ownerPhone="+16045550100";
const hostedConfig={...cfg,ownerPhone,hosted:{...cfg.hosted,
  instance:"http://127.0.0.1:1",token:"fixture-only-token-not-shared".repeat(2)}};
const asCarrierFile = (name,mime,data) => ({name,mime,data});

test("a mixed iMessage invitation admits one preparation task and preserves the organizer-bound reminder", async () => {
  for (const withPrepDocument of [false,true]) {
    const db=journal(":memory:");
    configureContinuity(db,"imessage");
    const initial=invite(1,now+5*minute), moved=invite(2,now+8*minute);
    const fixture=async (route,query)=>{
      if(route.endsWith("/followed-event")) return {status:"absent"};
      assert.equal(query.sender,initial.sender);
      return {messages:[moved,moved,initial]};
    };
    try {
      const hosted=hostedDesk(db,hostedConfig,fixture);
      const names=["appointment.ics",...(withPrepDocument ? ["prep.pdf"] : [])];
      const request={id:"prepare-appointment",sender:ownerPhone,
        text:withPrepDocument ? preparationText.replace("should I bring","do I need to bring") : preparationText,
        files:[asCarrierFile(names[0],"text/calendar",initial.calendar),
          ...(withPrepDocument ? [asCarrierFile(names[1],"application/pdf",Buffer.from("%PDF-1.4 fixture").toString("base64"))] : [])]};
      const first=await hosted.inbox(request);
      assert.deepEqual(await hosted.inbox(request),first);
      const key=requestId("linq:"+request.id);
      const task=db.prepare("SELECT id,text,request FROM tasks").all();
      assert.equal(task.length,1);
      assert.equal(task[0].request,key);
      assert.equal(task[0].text,request.text);
      assert.deepEqual(db.prepare("SELECT name FROM incoming_files WHERE task=? ORDER BY id").all(task[0].id).map(row=>row.name),names);
      const binding=db.prepare("SELECT * FROM personal_event_preparations").get();
      assert.equal(binding.request,key);
      assert.equal(binding.invitation,names[0]);
      assert.equal(db.prepare("SELECT due FROM event_alerts WHERE event=?").get(binding.event).due,now+4*minute);
      assert.equal(JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=?").get(binding.event).event).invitation,names[0]);
      await hosted.pollEvents(now+minute);
      const revised=db.prepare("SELECT event,source FROM followed_events WHERE id=?").get(binding.event);
      assert.equal(JSON.parse(revised.event).invitation,undefined);
      assert.equal(JSON.parse(revised.event).rev,2);
      assert.match(revised.source,/mail2$/);
      await hosted.pollEvents(now+4*minute);
      assert.deepEqual(dueReminders(db),[]);
      await hosted.pollEvents(now+7*minute);
      assert.deepEqual(dueReminders(db),[`event:${binding.event}:due:${now+7*minute}`]);
      assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,1);
    } finally { db.close(); }
  }
});

test("preparation admission retries after reopening without replaying a saved reminder", async () => {
  const dir=fs.mkdtempSync(path.join(os.tmpdir(),"kageha-event-preparation-"));
  const filename=path.join(dir,"journal.sqlite");
  let db=journal(filename);
  const initial=invite(1,now+5*minute);
  const update=invite(2,now+8*minute);
  const api=async route=>route.endsWith("/followed-event") ? {status:"absent"} : {messages:[update,initial]};
  try {
    configureContinuity(db,"imessage");
    const offline=hostedDesk(db,hostedConfig,api,null,async()=>{throw Error("Admission interrupted")});
    const request={id:"prepare-retry",sender:ownerPhone,text:preparationText,
      files:[asCarrierFile("original.ics","text/calendar",initial.calendar)]};
    await assert.rejects(offline.inbox(request),/Admission interrupted/);
    assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,0);
    const staged=db.prepare("SELECT * FROM personal_event_preparations").get();
    assert.equal(staged.request,requestId("linq:"+request.id));
    assert.equal(staged.invitation,"original.ics");
    db.close();
    db=journal(filename);
    configureContinuity(db,"imessage");
    const hosted=hostedDesk(db,hostedConfig,api);
    await hosted.pollEvents(now+minute);
    assert.deepEqual(await hosted.inbox(request),await hosted.inbox(request));
    const current=db.prepare("SELECT event,source FROM followed_events WHERE id=?").get(staged.event);
    assert.equal(JSON.parse(current.event).rev,2);
    assert.match(current.source,/mail2$/);
    assert.equal(db.prepare("SELECT due FROM event_alerts WHERE event=?").get(staged.event).due,now+7*minute);
    assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,1);
    assert.equal(db.prepare("SELECT count(*) AS n FROM incoming_files WHERE task IS NOT NULL").get().n,1);
    assert.equal(db.prepare("SELECT count(*) AS n FROM personal_event_preparations").get().n,1);
  } finally { db.close(); fs.rmSync(dir,{recursive:true,force:true}); }
});
