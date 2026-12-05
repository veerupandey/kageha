import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, receive, requestId } from "./assistant.mjs";
import { configureContinuity, eventPreparation, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance } from "./runtime.mjs";
import { topicReceiver } from "./topic-routing.mjs";

const ownerPhone = "+12025550125";
const origin = "https://desk.example.test";
const organizer = "studio@example.test";
const uid = "cedar-studio-appointment@fixture.test";
const minute = 60_000;
const initialRequest = "What should I bring to my Cedar Studio appointment? Give me its start time and source, and remind me one minute before it starts.";
const unrelated = "Explain how to steep mint tea.";
const oldChecklist = "Bring the signed form and use the east entrance.";
const newChecklist = "Bring your photo ID and use the north entrance.";
const confirmation = "original-preparation-receipt";
const cfg = {ownerPhone,timezone:"UTC",personalContinuity:"imessage",personalTopicRouting:"imessage",
  hosted:{origin,instance:"http://127.0.0.1:9",token:"appointment-followup-fixture-private-token"}};

function invitation(revision,start,{topic="cedar",title="Cedar Studio appointment",eventUid=uid}={}) {
  const id = topic+"_invite_"+revision;
  const name = topic+"-preparation.pdf";
  const bytes = Buffer.from("%PDF fixture "+topic+" preparation revision "+revision);
  const hash = createHash("sha256").update(bytes).digest("hex");
  const ref = "workspace/outputs/gmail/"+hash+"/"+name;
  const date = new Date(start).toISOString().replace(/[-:]/g,"").replace(".000","");
  const calendar = Buffer.from([
    "BEGIN:VCALENDAR","VERSION:2.0","METHOD:REQUEST","BEGIN:VEVENT","UID:"+eventUid,
    "ORGANIZER:mailto:"+organizer,"SEQUENCE:"+revision,"SUMMARY:"+title,"DTSTART:"+date,
    "END:VEVENT","END:VCALENDAR",
  ].join("\r\n")).toString("base64");
  return {id,name,revision,bytes,hash,ref,start,message:{id,sender:organizer,calendar,preparationAttachment:true}};
}

function preparationPage(turn,version) {
  const tool = (name,input,result_preview)=>({kind:"tool_card",turn_id:turn,tool_card:{
    name,status:"done",gmail_preparation_input:input,result_preview,
  }});
  const message = (version.revision === 1 ? oldChecklist : newChecklist)+" Source: "+version.name;
  return {events:[
    tool("gmail_download_attachment",{message_id:version.id,part_id:"prep"},
      JSON.stringify({artifact_path:version.ref,sha256:version.hash,size:version.bytes.length})),
    tool("read_file",{artifact_path:version.ref},message),
    {kind:"done",payload:{status:"success",message,turn_artifacts:[version.ref]}},
  ],next_after:3};
}

async function scenario(t,{multiple=false,switchFocus=true,withholdRead=false}={}) {
  const folder = mkdtempSync(join(tmpdir(),"personal-appointment-followup-"));
  const file = join(folder,"gateway.sqlite");
  let db, phone, settings;
  t.after(()=>{db?.close();rmSync(folder,{recursive:true,force:true});});
  const starts = Math.floor(Date.now()/minute)*minute+45*minute;
  const [first,second] = [invitation(1,starts),invitation(2,starts+25*minute)];
  const other = invitation(1,starts+120*minute,{topic:"maple",title:"Maple Clinic appointment",eventUid:"maple-clinic@fixture.test"});
  let current = first, opened = 0, includeOther = false;
  const admissions = [], routing = [], mailReads = [];
  const api = async (route,body)=>{
    if (route==="/api/integrations/gmail/invitation-mail") {
      mailReads.push(body);
      const versions = current === first ? [first] : [second,first];
      return {authorizationId:"studio-fixture-grant",messages:[...versions,...(includeOther ? [other] : [])].map(version=>version.message)};
    }
    if (route==="/api/decide") {
      routing.push(body.input);
      const active = body.input.active;
      return {ok:true,value:active ? {route:"continue",work:active,label:"Active topic"} :
        {route:"new",work:null,label:"Cedar Studio appointment"}};
    }
    if (route==="/api/sessions") return {session_id:"appointment-native-session-"+(++opened)};
    if (route==="/api/permissions") return {};
    if (route.includes("/requests/")) throw Object.assign(Error("No fixture receipt"),{status:404});
    if (route==="/api/chat/stream") {
      const turn = "appointment-turn-"+(admissions.length+1);
      admissions.push({turn,body});
      return {turn_id:turn};
    }
    if (route.includes("/events?")) {
      const turn = new URL(route,cfg.hosted.instance).searchParams.get("turn_id");
      const body = admissions.find(row=>row.turn===turn)?.body;
      assert.ok(body);
      const pinned = [first,second,other].find(version=>body.message.includes("verified Gmail invitation message IDs (newest first): "+JSON.stringify([version.id])));
      if (pinned) {
        const page = preparationPage(turn,pinned);
        return pinned === second && withholdRead ? {events:[page.events[0],{kind:"done",payload:{status:"success",
          message:oldChecklist,turn_artifacts:[second.ref]}}],next_after:2} : page;
      }
      const message = body.message.startsWith(unrelated) ? "Steep mint leaves for five minutes." :
        body.message.startsWith("What time is it now?") ? "It is 12:15 p.m. UTC." :
          body.session_id === "appointment-native-session-1" ? oldChecklist : "Which appointment are you asking about?";
      return {events:[{kind:"done",payload:{status:"success",message}}],next_after:1};
    }
    assert.fail("Unexpected native operation "+route);
  };
  api.file = async route=>{
    const found = [first,second,other].find(version=>route.endsWith("/files/"+version.ref));
    assert.ok(found,route);
    return found.bytes;
  };
  function restart() {
    db?.close();
    db = journal(file);
    initActions(db);
    configureContinuity(db,"imessage");
    phone = hostedDesk(db,cfg,api,null,topicReceiver(db,cfg,api,receive));
    settings = {...cfg,hostedAppointmentPreparation:phone.prepareInboxAppointment,hostedRefreshAppointmentTime:phone.refreshAppointmentTime,
      hostedAppointmentPreparationSource:phone.appointmentPreparationSource};
  }
  const task = id=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const result = id=>db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+id)?.text;
  const send = (id,text,reply)=>phone.inbox({id,sender:ownerPhone,files:[],text,...(reply && {reply})});
  async function answer(id,text,reply) {
    await send(id,text,reply);
    let row = task(id);
    for (let n=0; n<4 && ["queued","working"].includes(row?.state); n++) {
      await advance(db,row,api,assert.fail,settings);
      row = task(id);
    }
    return row && {row,text:result(row.id),work:workRun(db,row.id)};
  }

  restart();
  const original = await answer("prepare-appointment",initialRequest);
  assert.equal(original?.row.state,"success");
  assert.ok(original.text.includes(oldChecklist));
  const {event} = eventPreparation(db,original.row);
  assert.ok(event);
  phone.messageReceipt({id:"result:"+original.row.id,receipt:confirmation,state:"sent"});
  phone.messageReceipt({receipt:confirmation,state:"delivered"});
  assert.equal(db.prepare("SELECT due FROM event_alerts WHERE event=?").get(event).due,first.start-minute);
  current = second;
  await phone.pollEvents(Date.now(),true);
  assert.deepEqual(phone.appointmentPreparationSource(event),{id:second.id,revision:2});
  assert.equal(db.prepare("SELECT due FROM event_alerts WHERE event=?").get(event).due,second.start-minute);

  if (multiple) {
    includeOther = true;
    const otherAppointment = await answer("other-appointment","/new "+initialRequest.replace("Cedar Studio","Maple Clinic"));
    assert.equal(otherAppointment?.row.state,"success");
    assert.notEqual(otherAppointment.work.id,original.work.id);
    assert.notEqual(eventPreparation(db,otherAppointment.row).event,event);
  }
  if (switchFocus) {
    const side = await answer("unrelated","/new "+unrelated);
    assert.equal(side?.row.state,"success");
    assert.notEqual(side.row.session,original.row.session);
    assert.notEqual(side.work.id,original.work.id);
    assert.equal(db.prepare("SELECT work FROM personal_topic_focus WHERE channel='imessage'").get().work,side.work.id);
  }
  restart();
  return {answer,send,task,restart,admissions,routing,mailReads,original,second,event,
    deliverAck(id,receipt) {
      phone.messageReceipt({id:"ack:linq:"+id,receipt,state:"sent"});
      phone.messageReceipt({receipt,state:"delivered"});
    },
    inboundReply:id=>db.prepare("SELECT reply FROM inbox WHERE id=?").get("linq:"+id)?.reply,
    acknowledgement:id=>db.prepare("SELECT text FROM outbox WHERE id=?").get("ack:linq:"+id)?.text,
    alerts:()=>db.prepare("SELECT event,due FROM event_alerts").all().map(row=>({...row})),
    files:id=>db.prepare("SELECT hash FROM result_files WHERE task=?").all(id).map(row=>row.hash)};
}

for (const [label,quote] of [["a bare question after a topic switch",undefined],["a quote of the prior checklist",confirmation]]) {
  test(label+" returns only the revised organizer checklist",async t=>{
    const f = await scenario(t);
    const result = await f.answer("bring-now","What should I bring now?",quote);
    assert.equal(result?.row.state,"success");
    assert.ok(result.text.includes(newChecklist),`Latest replacement PDF must drive this answer. Observed: ${result.text}`);
    assert.ok(!result.text.includes(oldChecklist));
    assert.match(result.text,/revision 2/i);
    assert.ok(result.text.includes("/mail/u/0/#all/"+f.second.id));
    assert.equal(result.row.session,f.original.row.session);
    assert.equal(result.work.id,f.original.work.id);
    assert.equal(result.work.run_revision,f.original.work.run_revision);
    assert.deepEqual(f.files(result.row.id),[f.second.hash]);
    assert.equal(f.admissions.length,3);
    assert.deepEqual(f.alerts(),[{event:f.event,due:f.second.start-minute}]);
  });
}

test("a quoted current-time follow-up returns the checked organizer revision without a new model turn",async t=>{
  const f = await scenario(t);
  const result = await f.answer("current-time","What time is it now?",confirmation);
  assert.equal(result?.row.state,"success");
  assert.equal(result.row.session,f.original.row.session);
  assert.equal(result.work.id,f.original.work.id);
  assert.equal(f.admissions.length,2);
  assert.match(result.text,/revision 2/i);
  assert.ok(result.text.includes("/mail/u/0/#all/"+f.second.id));
  assert.doesNotMatch(result.text,/signed form|east entrance/i);
  assert.deepEqual(f.alerts(),[{event:f.event,due:f.second.start-minute}]);
});

test("an unrelated clock question stays a clock question even while the appointment is in focus",async t=>{
  const f = await scenario(t,{switchFocus:false});
  const before = f.mailReads.length;
  const result = await f.answer("ordinary-clock","What time is it now?");
  assert.equal(result?.row.state,"success");
  assert.equal(result.text, "It is 12:15 p.m. UTC.\n\nOpen your private Kageha task:\n" +
    `${origin}/workspace/?session=${result.row.session}&turn=${result.row.turn}&workItem=${result.row.turn}&focus=result`);
  assert.equal(f.mailReads.length,before);
  assert.deepEqual(f.alerts(),[{event:f.event,due:f.second.start-minute}]);
});

test("downloading the replacement without reading it cannot publish old instructions or an unverified file",async t=>{
  const f = await scenario(t,{withholdRead:true});
  const result = await f.answer("bring-unverified","What should I bring now?",confirmation);
  assert.equal(result?.row.state,"unverified");
  assert.doesNotMatch(result.text,/signed form|east entrance|photo ID|north entrance/i);
  assert.match(result.text,/couldn’t read the organizer’s current preparation document/i);
  assert.match(result.text,/revision 2/i);
  assert.equal(result.work.id,f.original.work.id);
  assert.deepEqual(f.files(result.row.id),[]);
  assert.deepEqual(f.alerts(),[{event:f.event,due:f.second.start-minute}]);
});

test("two eligible appointments require a choice before reading private preparation",async t=>{
  const f = await scenario(t,{multiple:true});
  const before = f.admissions.length;
  const reply = await f.send("which-appointment","What should I bring now?");
  const prompt = f.acknowledgement("which-appointment") || f.inboundReply("which-appointment") || reply?.reply || "";
  assert.match(prompt,/which appointment/i);
  assert.match(prompt,/Cedar Studio/i);
  assert.match(prompt,/Maple Clinic/i);
  assert.equal(f.task("which-appointment"),undefined);
  assert.equal(f.admissions.length,before);
  assert.equal(f.alerts().length,2);
  f.deliverAck("which-appointment","fixture-appointment-choice");
  f.restart();
  const result = await f.answer("choose-appointment","Cedar Studio appointment","fixture-appointment-choice");
  assert.equal(result?.row.state,"success");
  assert.ok(result.text.includes(newChecklist));
  assert.equal(result.row.session,f.original.row.session);
  assert.equal(result.work.id,f.original.work.id);
  assert.deepEqual(f.files(result.row.id),[f.second.hash]);
  assert.equal(f.admissions.length,before+1);
  assert.equal(f.alerts().length,2);
});
