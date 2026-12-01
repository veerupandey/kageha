import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { action, initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { configureContinuity, eventPreparation } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";

const ownerPhone = "+16045550100";
const cfg = {
  ownerPhone, timezone: "UTC",
  hosted: { instance: "http://127.0.0.1:1", origin: "https://desk.example.test", token: "fixture-only-token".repeat(3) },
};
const initial = Date.UTC(2030, 0, 8, 17, 5);
const revised = Date.UTC(2030, 0, 8, 17, 8);
const minute = 60000;
const digest = bytes => createHash("sha256").update(bytes).digest("hex");
const prepBytes = Buffer.from("%PDF-1.4 fixture. The native preparation replay verifies the actual PDF parser.");

function invitation(name, revision, start, uid = "studio-appointment", title = "Studio appointment") {
  return {
    name, mime:"text/calendar", data:Buffer.from([
      "BEGIN:VCALENDAR","VERSION:2.0","METHOD:REQUEST","BEGIN:VEVENT",
      "UID:"+uid,"ORGANIZER:mailto:desk@example.test",
      "SEQUENCE:"+revision,"SUMMARY:"+title,
      "DTSTART:"+new Date(start).toISOString().replace(/[-:]/g,"").replace(".000",""),
      "END:VEVENT","END:VCALENDAR",
    ].join("\r\n")).toString("base64"),
  };
}

test("one prepared appointment keeps a single reminder and cites its current time after an in-flight move", async () => {
  const db=journal(":memory:");
  try {
    configureContinuity(db,"imessage");
    initActions(db);
    const desk=hostedDesk(db,cfg,()=>assert.fail("The incoming invitation must need no provider call."));
    const original=invitation("appointment.ics",1,initial);
    const request={
      id:"prepare-and-remind",sender:ownerPhone,
      text:"What should I bring to this appointment? Give me the time with its source and remind me one minute before it starts.",
      files:[original,{name:"prep.pdf",mime:"application/pdf",data:prepBytes.toString("base64")}],
    };
    await desk.inbox(request);
    await desk.inbox(request);
    const getTask = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
    let task=getTask(request.id);
    assert(task);
    assert.equal(db.prepare("SELECT count(*) AS count FROM tasks").get().count,1);
    assert.deepEqual({...eventPreparation(db,task)},{event:1,invitation:"appointment.ics"});
    assert.equal(db.prepare("SELECT due FROM event_alerts").get().due,initial-minute);
    const expectedUploads=new Map([["appointment.ics",digest(Buffer.from(original.data,"base64"))],["prep.pdf",digest(prepBytes)]]);
    const uploaded=new Map();
    const session="appointment-session";
    const turn=digest(session+":"+task.request).slice(0,32);
    let complete=false;
    let admissions=0;
    const api=async (route,body)=>{
      if (route==="/api/sessions") return {session_id:session};
      if (route.includes("/requests/")) throw Object.assign(Error("Not found"),{status:404});
      if (route==="/api/permissions") return {};
      if (route.endsWith("/upload")) {
        const file=body.get("file");
        uploaded.set(file.name,digest(Buffer.from(await file.arrayBuffer())));
        return {path:"inputs/"+file.name};
      }
      if (route==="/api/chat/stream") {
        admissions++;
        assert.equal(body.session_id,session);
        assert.deepEqual(new Set(body.attachments),new Set(["inputs/appointment.ics","inputs/prep.pdf"]));
        assert.match(body.message,/Personal gateway owns the invitation’s current time and its reminder/);
        const payload={session,turn,id:"duplicate-reminder",action:"personal_follow_up",
          arguments:{due:new Date(initial-minute).toISOString(),instruction:"Remind the owner"}};
        assert.equal(action(db,cfg,payload).status,"managed");
        assert.equal(action(db,cfg,payload).status,"managed");
        assert.equal(action(db,cfg,{...payload,id:"unexpected-cancel",arguments:{cancel_id:"foreign"}}).status,"managed");
        assert.equal(db.prepare("SELECT count(*) AS count FROM watches").get().count,0);
        return {turn_id:turn};
      }
      if (route.includes("/events?")) return {events:complete ? [{kind:"done",payload:{
        status:"success",message:"Bring the signed form and use the east entrance. Source: prep.pdf.",
        turn_artifacts:[],
      }}] : []};
      assert.fail("Unexpected native route "+route);
    };
    await advance(db,task,api,assert.fail,cfg);
    assert.deepEqual(uploaded,expectedUploads);
    await desk.inbox({id:"moved-appointment",sender:ownerPhone,text:"Updated invitation",
      files:[invitation("revised.ics",2,revised)]});
    assert.equal(db.prepare("SELECT due FROM event_alerts").get().due,revised-minute);
    complete=true;
    task=getTask(request.id);
    await advance(db,task,api,assert.fail,cfg);
    const reply=db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text;
    assert.match(reply,/signed form.*east entrance/i);
    assert.match(reply,/prep\.pdf/i);
    assert.match(reply,/(?:5:08 p\.m\.|17:08).*UTC/i);
    assert.match(reply,/reminder is set for[^\n]+(?:5:07 p\.m\.|17:07).*UTC/i);
    assert.match(reply,/revised\.ics \(revision 2\)/);
    assert.doesNotMatch(reply,/5:05|17:05/);
    assert.equal(admissions,1);

    desk.messageReceipt({id:"ack:linq:moved-appointment",receipt:"fixture-moved-receipt",state:"sent"});
    desk.messageReceipt({receipt:"fixture-moved-receipt",state:"delivered"});
    await desk.inbox({id:"read-current-time",sender:ownerPhone,text:"When does it start now?",files:[],reply:"fixture-moved-receipt"});
    const followup=getTask("read-current-time");
    assert.equal(followup.session,session);
    await advance(db,followup,()=>assert.fail("A quoted time question should read the stored event."),assert.fail,cfg);
    const current=db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+followup.id).text;
    assert.match(current,/revised\.ics \(revision 2\)/);
    assert.equal(db.prepare("SELECT count(*) AS count FROM event_alerts").get().count,1);
  } finally { db.close(); }
});

const lookupRequest = "What should I bring to that appointment? Give me the time with its source and remind me one minute before it starts.";
const mail = (id,uid,title,start) => ({id,sender:"desk@example.test",calendar:invitation("invite.ics",1,start,uid,title).data});
const mailbox = messages => ({messages,authorizationId:"test-appointment-grant"});
const taskByCarrier = (db,id) => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
const carrier = (id,text) => ({id,sender:ownerPhone,text,files:[]});

test("a third organizer document synced during completion keeps stale text and files out of the outbox", async () => {
  const db=journal(":memory:");
  try {
    configureContinuity(db,"imessage");
    initActions(db);
    const start=Math.floor(Date.now()/minute)*minute+30*minute;
    const versions=[1,2,3].map(revision=>{
      const id="organizer-v"+revision;
      const bytes=Buffer.from("%PDF fixture revision "+revision);
      const hash=digest(bytes);
      const name="preparation-v"+revision+".pdf";
      const ref="workspace/outputs/gmail/"+hash+"/"+name;
      return {id,revision,bytes,hash,name,ref,turn:"preparation-turn-"+revision,
        message:{id,sender:"desk@example.test",preparationAttachment:true,
          calendar:invitation("invite.ics",revision,start+revision*minute).data}};
    });
    const [first,second,third]=versions;
    let newest=first;
    let firstDone=false;
    const admissions=[];
    const awaitingCommit=Promise.withResolvers();
    const releaseCommit=Promise.withResolvers();
    const session="same-appointment-session";
    const api=async (route,body)=>{
      if (route==="/api/integrations/gmail/invitation-mail")
        return mailbox(versions.filter(version=>version.revision<=newest.revision).toReversed().map(version=>version.message));
      if (route==="/api/sessions") return {session_id:session};
      if (route.includes("/requests/")) throw Object.assign(Error("Not found"),{status:404});
      if (route==="/api/permissions") return {};
      if (route==="/api/chat/stream") {
        const version=versions[admissions.length];
        assert.ok(body.message.includes("verified Gmail invitation message IDs (newest first): "+JSON.stringify([version.id])));
        admissions.push(body);
        return {turn_id:version.turn};
      }
      if (route.includes("/events?")) {
        const turn=new URL(route,cfg.hosted.instance).searchParams.get("turn_id");
        const version=versions.find(version=>version.turn===turn);
        assert(version);
        if (version===first && !firstDone) return {events:[],next_after:0};
        const tool=(name,input,result_preview)=>({kind:"tool_card",turn_id:turn,tool_card:{
          name,status:"done",gmail_preparation_input:input,result_preview,
        }});
        return {events:[
          tool("gmail_download_attachment",{message_id:version.id,part_id:"prep"},
            JSON.stringify({artifact_path:version.ref,sha256:version.hash,size:version.bytes.length})),
          tool("read_file",{artifact_path:version.ref},"Verified instructions from "+version.name),
          {kind:"done",payload:{status:"success",message:"Bring revision "+version.revision+" instructions. Source: "+version.name,
            turn_artifacts:[version.ref]}},
        ],next_after:3};
      }
      assert.fail("Unexpected native route "+route);
    };
    api.file=async route=>{
      const version=versions.find(version=>route==="/api/sessions/"+session+"/files/"+version.ref);
      assert(version);
      return version.bytes;
    };
    const desk=hostedDesk(db,cfg,api);
    const settings={...cfg,hostedAppointmentPreparation:desk.prepareInboxAppointment,
      hostedRefreshAppointmentTime:desk.refreshAppointmentTime,hostedAppointmentPreparationSource:desk.appointmentPreparationSource,
      hostedCompletion:async (_task,turn,text,files)=>{
        if (turn===second.turn) {
          assert.match(text,/revision 2 instructions/);
          assert.deepEqual(files.map(file=>file.ref),[second.ref]);
          awaitingCommit.resolve();
          await releaseCommit.promise;
        }
        return null;
      }};
    const request=carrier("preparation-source-race",lookupRequest);
    await desk.inbox(request);
    const current=()=>taskByCarrier(db,request.id);
    const run=()=>advance(db,current(),api,assert.fail,settings);
    await run();
    const {id,request:requestKey}=current();
    const {event}=eventPreparation(db,current());
    const readAttempt=()=>db.prepare("SELECT message,revision,admission FROM personal_event_preparation_attempts WHERE request=?").get(requestKey);
    const nativeId=version=>requestId(requestKey+":appointment-document:"+version.revision+":"+version.id);
    const queued=()=>db.prepare("SELECT id,text FROM outbox WHERE id=? OR id GLOB ?").all("result:"+id,"file:"+id+":*");
    newest=second;
    firstDone=true;
    await run();
    assert.equal(current().state,"queued");
    assert.deepEqual({...readAttempt()},{message:second.id,revision:2,admission:nativeId(second)});
    assert.deepEqual(queued(),[]);

    const secondCompletion=run();
    await Promise.race([awaitingCommit.promise,secondCompletion.then(()=>assert.fail("Second completion did not reach the delivery gate"))]);
    try {
      newest=third;
      await desk.pollEvents(Date.now(),true);
      assert.deepEqual(desk.appointmentPreparationSource(event),{id:third.id,revision:3});
    } finally {
      releaseCommit.resolve();
      await secondCompletion;
    }
    assert.deepEqual(queued(),[]);
    assert.equal(db.prepare("SELECT count(*) AS n FROM result_files WHERE task=?").get(id).n,0);
    assert.deepEqual({...readAttempt()},{message:third.id,revision:3,admission:nativeId(third)});
    assert.deepEqual([current().id,current().session,current().turn,current().state,current().cursor],[id,session,null,"queued",0]);

    await run();
    assert.equal(current().state,"success");
    assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,1);
    assert.deepEqual(admissions.map(body=>body.client_request_id),[requestKey,nativeId(second),nativeId(third)]);
    assert.deepEqual(admissions.map(body=>body.session_id),[session,session,session]);
    const delivered=queued();
    assert.deepEqual(delivered.map(row=>row.id).sort(),["file:"+id+":"+third.ref,"result:"+id]);
    assert.match(delivered.find(row=>row.id==="result:"+id).text,/revision 3 instructions.*preparation-v3\.pdf/i);
    assert.equal(db.prepare("SELECT hash FROM result_files WHERE task=?").get(id).hash,third.hash);
  } finally { db.close(); }
});

test("one appointment choice keeps the original task and rechecks the selected invitation before scheduling", async () => {
  const db=journal(":memory:");
  try {
    const start=Math.floor(Date.now()/minute)*minute+30*minute;
    const first=mail("first-v1","first","Studio appointment",start);
    const second=mail("second-v1","second","Camera appointment",start+minute);
    const checks=[];
    const api=async (route,query)=>{
      assert.equal(route,"/api/integrations/gmail/invitation-mail");
      checks.push(query.sender);
      // A later matching title from the same organizer must also be excluded.
      const decoy=mail("decoy-v1","decoy","Studio appointment",start+minute*2);
      return mailbox(query.sender ? [decoy,second,first] : [second,first]);
    };
    configureContinuity(db,"imessage");
    const desk=hostedDesk(db,cfg,api);
    const settings={...cfg,hostedAppointmentPreparation:desk.prepareInboxAppointment,hostedRefreshAppointmentTime:desk.refreshAppointmentTime};
    await desk.inbox(carrier("choose-from-mail",lookupRequest));
    const task=taskByCarrier(db,"choose-from-mail");
    const message=()=>db.prepare("SELECT text FROM outbox WHERE id=?").get("appointment-choice:"+task.id)?.text;
    await advance(db,task,assert.fail,assert.fail,settings);
    assert.match(message(),/Which appointment should I use\?/);
    assert.match(message(),new RegExp("Appointment #"+task.id+"-1 — Studio appointment"));
    assert.match(message(),new RegExp("Appointment #"+task.id+"-2 — Camera appointment"));
    assert.equal(db.prepare("SELECT count(*) AS count FROM event_alerts").get().count,0);
    desk.messageReceipt({id:"appointment-choice:"+task.id,receipt:"choice-sent",state:"sent"});
    desk.messageReceipt({receipt:"choice-sent",state:"delivered"});
    await desk.inbox(carrier("reply-choice","Appointment #"+task.id+"-1"));
    await desk.inbox(carrier("reply-choice","Appointment #"+task.id+"-1"));
    assert.equal(taskByCarrier(db,"choose-from-mail").state,"queued");
    const selected=await desk.prepareInboxAppointment(taskByCarrier(db,"choose-from-mail"));
    assert.equal(selected,null);
    assert.deepEqual(checks,["","desk@example.test"]);
    assert.equal(db.prepare("SELECT count(*) AS count FROM tasks").get().count,1);
    assert.equal(db.prepare("SELECT uid FROM followed_events").get().uid,"first");
    assert.equal(db.prepare("SELECT due FROM event_alerts").get().due,start-minute);
    assert.equal(db.prepare("SELECT messages FROM personal_event_preparation_mail").get().messages,'["first-v1"]');
    assert.equal(db.prepare("SELECT count(*) AS count FROM watches").get().count,0);
    assert.match(message(),/Studio appointment/);
  } finally { db.close(); }
});

test("a Gmail connection recovery resumes the original appointment question once",async()=>{
  const db=journal(":memory:");
  try {
    configureContinuity(db,"imessage");
    const latest=Math.floor(Date.now()/minute)*minute+30*minute;
    let connected=false;
    let admissions=0;
    const api=async (route,query)=>{
      if (route==="/api/integrations/gmail") return {connected};
      if (route==="/api/integrations/gmail/invitation-mail") {
        if (!connected) throw Object.assign(Error("Connect Gmail"),{status:403});
        return mailbox([mail("verified-v1","studio","Studio appointment",latest)]);
      }
      if (route==="/api/sessions") return {session_id:"gmail-appointment-session"};
      if (route.includes("/requests/")) throw Object.assign(Error("Not found"),{status:404});
      if (route==="/api/permissions") return {};
      if (route==="/api/chat/stream") {
        admissions++;
        assert.match(query.message,/^What should I bring to that appointment\?/);
        assert.match(query.message,/verified Gmail invitation message IDs \(newest first\): \["verified-v1"\]/);
        assert.match(query.message,/actually read the downloaded document with read_file/);
        assert.equal(query.attachments?.length || 0,0);
        return {turn_id:"native-appointment-turn"};
      }
      if (route.includes("/events?")) return {events:[{kind:"done",payload:{status:"success",message:"Bring the signed form. Source: prep.pdf."}}]};
      assert.fail("Unexpected native route "+route);
    };
    const desk=hostedDesk(db,cfg,api);
    const settings={...cfg,hostedAppointmentPreparation:desk.prepareInboxAppointment,hostedRefreshAppointmentTime:desk.refreshAppointmentTime};
    await desk.inbox(carrier("reconnect-appointment",lookupRequest));
    const task=taskByCarrier(db,"reconnect-appointment");
    await advance(db,task,api,assert.fail,settings);
    assert.equal(taskByCarrier(db,"reconnect-appointment").state,"unverified");
    const recovery=db.prepare("SELECT token FROM personal_connection_recovery WHERE task=? AND connector='gmail'").get(task.id);
    assert(recovery);
    assert.match(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text,new RegExp(recovery.token));
    assert.equal(db.prepare("SELECT count(*) AS count FROM event_alerts").get().count,0);
    connected=true;
    const resume={op:"resume_connection",connection:"gmail",recovery:recovery.token};
    await desk.owner(resume);
    await desk.owner(resume);
    const tick=worker(db,api,assert.fail,settings);
    const completed=db.prepare("SELECT t.* FROM personal_connection_recovery r JOIN tasks t ON t.id=r.continuation WHERE r.task=?");
    for(let attempt=0; attempt<60 && completed.get(task.id)?.state!=="success"; attempt++) {
      tick();
      await new Promise(resolve=>setTimeout(resolve,25));
    }
    assert.equal(completed.get(task.id)?.state,"success");
    assert.equal(admissions,1);
    assert.equal(db.prepare("SELECT count(*) AS count FROM event_alerts").get().count,1);
    const done=completed.get(task.id);
    const reply="result:"+done.id;
    assert.match(db.prepare("SELECT text FROM outbox WHERE id=?").get(reply).text,/signed form[\s\S]*Studio appointment starts[\s\S]*organizer’s email/);
    desk.messageReceipt({id:reply,receipt:"appointment-preparation-done",state:"sent"});
    desk.messageReceipt({receipt:"appointment-preparation-done",state:"delivered"});
    connected=false;
    await desk.inbox({...carrier("read-source-while-offline","When does it start now?"),reply:"appointment-preparation-done"});
    const question=taskByCarrier(db,"read-source-while-offline");
    await advance(db,question,assert.fail,assert.fail,settings);
    assert.equal(taskByCarrier(db,"read-source-while-offline").state,"unverified");
    const offline=db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+question.id).text;
    assert.match(offline,/The last verified time was.*couldn’t check for a newer organizer update/i);
    assert.doesNotMatch(offline,/reminder is set/i);
    assert.equal(admissions,1);
  } finally { db.close(); }
});

test("appointment recovery requires its verified Gmail grant before discovering messages",async t=>{
  const db=journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,"imessage");
  const state="gmail."+"a".repeat(32);
  const authorization="fixture-original-grant";
  const base="/api/integrations/gmail";
  let connected=false, discoveryCalls=0;
  const api=async (route,query)=>{
    if (route===base) return {connected};
    if (route===base+"/connect") return {authorization_url:"https://accounts.google.com/o/oauth2/v2/auth?state="+state};
    if (route.startsWith(base+"/callback?")) { connected=true; return {ok:true}; }
    if (route===base+"/callback-receipt") {
      assert.deepEqual(query,{state_hash:digest(state)});
      return {status:"committed",authorization_id:authorization,drive_content:false};
    }
    if (route===base+"/invitation-mail") {
      if (!connected) throw Object.assign(Error("Connect Gmail"),{status:403});
      discoveryCalls++;
      assert.equal(query.authorizationId,authorization);
      return {authorizationId:"fixture-replacement-grant",messages:[]};
    }
    assert.fail("Unexpected native route "+route);
  };
  const desk=hostedDesk(db,cfg,api);
  const settings={...cfg,hostedAppointmentPreparation:desk.prepareInboxAppointment};
  await desk.inbox(carrier("reconnect-pinned-appointment",lookupRequest));
  const original=taskByCarrier(db,"reconnect-pinned-appointment");
  await advance(db,original,api,assert.fail,settings);
  const recovery=db.prepare("SELECT token FROM personal_connection_recovery WHERE task=?").get(original.id);
  await desk.owner({op:"connect",connection:"gmail",recovery:recovery.token});
  assert.deepEqual(await desk.owner({op:"google_callback",connection:"gmail",state,code:"fixture"}),{connected:true,resume_requested:true});
  const tick=worker(db,api,assert.fail,settings);
  const child=db.prepare("SELECT t.id,t.state FROM personal_connection_attempts a JOIN tasks t ON t.id=a.task WHERE a.token=?");
  for(let attempt=0;attempt<40 && child.get(recovery.token)?.state!=="unverified";attempt++) {
    tick();
    await new Promise(resolve=>setTimeout(resolve,20));
  }
  assert.equal(child.get(recovery.token)?.state,"unverified");
  assert.equal(discoveryCalls,1);
  assert.equal(db.prepare("SELECT count(*) n FROM event_alerts").get().n,0);
  const reply=db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+child.get(recovery.token).id).text;
  assert.match(reply,/sign-in changed/);
  assert.ok(reply.includes("recovery="+recovery.token));
  assert.equal(db.prepare("SELECT continuation FROM personal_connection_recovery WHERE task=?").get(original.id).continuation,null);
});
