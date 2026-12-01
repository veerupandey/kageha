import assert from "node:assert/strict";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, linkWork } from "./continuity.mjs";
import { bindIncomingFiles, uploadIncomingFiles } from "./incoming-files.mjs";
import { recordTopic } from "./topic-routing.mjs";

const channel = "imessage";
const input = (id,text,more={}) => ({id:"linq:"+id,channel,text,...more});
function fixture(t) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,true);
  return db;
}

function question(db, name, {work, visible=true, prompt="Could you send the original Signature Ceremonial tin photo?"}={}) {
  const session = work?.session ?? `session-${name}`;
  const approval = `approval-${name}`;
  const decision = JSON.stringify({action:"ask_human",approval_id:approval,question:prompt});
  const task = Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,decision)
    VALUES(?,?,?,?,?,'waiting',?)`).run("fixture-question:"+name,name,channel,session,"turn-"+name,decision).lastInsertRowid);
  if (work) linkTopicTurn(db,task,work.id,name);
  else linkWork(db,task,name);
  recordTopic(db,input("topic-"+name,name),task,work?.id ?? task,{label:name,reason:"new"},session);
  const id = "decision:"+task+":"+approval;
  const receipt = "receipt-"+name;
  notice(db,id,channel,prompt);
  if (visible) db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(receipt,id);
  return {id:task,decision,receipt,session};
}

function choice(db, task) {
  const id = "packaging-choice:"+task.id+":"+JSON.parse(task.decision).approval_id;
  const receipt = "choice:"+task.receipt;
  notice(db,id,channel,"Which product photo should I use?");
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(receipt,id);
  return receipt;
}

const command = (db,id) => db.prepare("SELECT task,kind,text,decision FROM commands WHERE id=?").get("linq:"+id);
const saved = (db,id) => db.prepare("SELECT id FROM tasks WHERE request=?").get(requestId("linq:"+id));

test("a bare domain answers the exact focused packaging question despite an unrelated topic suggestion",t=>{
  const db=fixture(t);
  const other=question(db,"Coffee carousel");
  const matcha=question(db,"Holiday matcha");
  assert.match(receive(db,input("source","Kageha.ca",{topicChoice:{work:other.id,label:"Coffee carousel",reason:"named"}})),/use that and continue/);
  assert.deepEqual({...command(db,"source")},{task:matcha.id,kind:"answer",text:"Kageha.ca",decision:matcha.decision});
  assert.equal(saved(db,"source"),undefined);
  assert.match(receive(db,input("repeated","Use the tin photo you already have")),/got your answer/);
  assert.equal(command(db,"repeated"),undefined);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,1);
});

test("a delivered question quote binds its task after another topic becomes focused",t=>{
  const db=fixture(t);
  const original=question(db,"Holiday matcha");
  question(db,"Coffee carousel");
  const reply="Use the tin photo you already have";
  assert.match(receive(db,input("quoted",reply,{quotedReceipt:original.receipt})),/use that and continue/);
  assert.deepEqual({...command(db,"quoted")},{task:original.id,kind:"answer",text:reply,decision:original.decision});
  assert.equal(saved(db,"quoted"),undefined);
});

test("a reply to the exact saved-product clarification answers the current question",t=>{
  const db=fixture(t);
  const original=question(db,"Holiday matcha");
  const receipt=choice(db,original);
  question(db,"Coffee carousel");
  assert.match(receive(db,input("choice","Kageha.ca",{quotedReceipt:receipt})),/use that and continue/);
  assert.deepEqual({...command(db,"choice")},{task:original.id,kind:"answer",text:"Kageha.ca",decision:original.decision});
  assert.equal(saved(db,"choice"),undefined);
});

test("an old separate topic and an undelivered question cannot acquire a bare source reply",t=>{
  const db=fixture(t);
  const old=question(db,"Old matcha plan");
  const current=question(db,"Waiting on mail",{prompt:"Which days should the summary cover?"});
  assert.match(receive(db,input("unrelated","Kageha.ca",{topicChoice:{work:old.id,label:"Old matcha plan",reason:"named"}})),/reply to the product photo question/i);
  assert.equal(command(db,"unrelated"),undefined);
  assert.equal(saved(db,"unrelated"),undefined);
  const undelivered=question(db,"Undelivered product plan",{visible:false});
  assert.match(receive(db,input("too-soon","Kageha.ca")),/reply to the product photo question/i);
  assert.equal(command(db,"too-soon"),undefined);
  assert.notEqual(current.id,undelivered.id);
});

test("two current packaging questions require an exact quote",t=>{
  const db=fixture(t);
  const first=question(db,"Holiday matcha");
  const second=question(db,"Holiday matcha variant",{work:first});
  assert.match(receive(db,input("ambiguous","Kageha.ca")),/reply to the product photo question/i);
  assert.equal(command(db,"ambiguous"),undefined);
  assert.match(receive(db,input("chosen","Kageha.ca",{quotedReceipt:first.receipt})),/use that and continue/);
  assert.equal(command(db,"chosen")?.task,first.id);
  assert.notEqual(command(db,"chosen")?.task,second.id);
});

test("a JPEG quoted to the active choice uploads only the new file for the original answer command",async t=>{
  const db=fixture(t);
  const original=question(db,"Holiday matcha");
  const receipt=choice(db,original);
  question(db,"Coffee carousel");
  const document={name:"tin.jpg",mime:"image/jpeg",bytes:Buffer.from("exact fixture JPEG bytes")};
  db.prepare("INSERT INTO incoming_files(id,name,mime,bytes) VALUES(?,?,?,?)")
    .run("older-unbound","other.jpg","image/jpeg",Buffer.from("different task asset"));
  const text="Here is the exact product tin photo.";
  assert.match(receive(db,input("photo",text,{quotedReceipt:receipt,document,documents:[document]})),/use that and continue/);
  assert.deepEqual({...command(db,"photo")},{task:original.id,kind:"answer",text,decision:original.decision});
  assert.equal(saved(db,"photo"),undefined);
  const bindings=db.prepare("SELECT id,task,command FROM incoming_files ORDER BY rowid").all().map(row=>({...row}));
  assert.deepEqual(bindings,[{id:"older-unbound",task:null,command:null},{id:"linq:photo",task:original.id,command:"linq:photo"}]);
  let uploaded=0;
  const files=await uploadIncomingFiles(db,original.id,original.session,async(route,body)=>{
    uploaded++;
    assert.equal(route,"/api/sessions/"+encodeURIComponent(original.session)+"/upload");
    assert.equal(body.get("file").name,document.name);
    assert.deepEqual(Buffer.from(await body.get("file").arrayBuffer()),document.bytes);
    return {path:"inputs/tin.jpg"};
  },"linq:photo");
  assert.equal(uploaded,1);
  assert.deepEqual(files,["inputs/tin.jpg"]);
});

test("a bare image, unrelated quote, or multiple attachments never answer a packaging question",t=>{
  const db=fixture(t);
  const original=question(db,"Holiday matcha");
  const image={name:"tin.jpg",mime:"image/jpeg",bytes:Buffer.from("fixture bytes")};
  for (const [id,quotedReceipt,documents] of [["bare-file",undefined,[image]],["wrong-quote","unknown-receipt",[image]],
    ["too-many",original.receipt,[image,{...image,name:"other.jpg"}]]]) {
    assert.match(receive(db,input(id,"Here is the photo",{quotedReceipt,document:image,documents})),/reply directly.*one image/i);
    assert.equal(command(db,id),undefined);
    assert.equal(saved(db,id),undefined);
  }
  const next=Number(db.prepare("INSERT INTO tasks(request,text,channel) VALUES(?,?,?)")
    .run("ordinary-task","Another task",channel).lastInsertRowid);
  db.prepare("INSERT INTO incoming_files(id,name,mime,bytes) VALUES(?,?,?,?)")
    .run("ordinary-file","ordinary.jpg","image/jpeg",image.bytes);
  bindIncomingFiles(db,next);
  const held=db.prepare("SELECT id,command,bytes FROM incoming_files WHERE task IS NULL ORDER BY rowid").all();
  assert.deepEqual(held.map(row=>[row.id,row.command]),[["linq:bare-file","linq:bare-file"],
    ["linq:wrong-quote","linq:wrong-quote"],["linq:too-many","linq:too-many"],["linq:too-many:1","linq:too-many"]]);
  assert.ok(held.every(row=>Buffer.from(row.bytes).equals(image.bytes)));
  assert.equal(db.prepare("SELECT task FROM incoming_files WHERE id='ordinary-file'").get().task,next);
});
