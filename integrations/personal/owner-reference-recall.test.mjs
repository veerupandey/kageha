import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { journal, requestId } from "./assistant.mjs";
import { attachRequestedOwnerFile } from "./incoming-files.mjs";

const saved = Buffer.from("%PDF-1.5\nSaved résumé fixture\n%%EOF");
const savedPath = "inputs/personal_resume.pdf";
const request = "Please work on my résumé I shared earlier and tailor it to agent roles.";

function fixture(t) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  db.exec("CREATE TABLE hosted_inbound(id TEXT PRIMARY KEY,request TEXT NOT NULL)");
  function add(id,text,session,{channel="imessage",signed=true,host="personal"}={}) {
    const message = `linq:${id}`;
    const request = requestId(message);
    const task = Number(db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
      .run(request,text,channel,session).lastInsertRowid);
    db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(message,channel,text,"");
    if (signed) db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run(id,request);
    db.prepare("INSERT INTO task_routes VALUES(?,?)").run(task,host);
    return {id:task,request,text,session,channel};
  }
  function upload(id, bytes=saved, options={}) {
    const task = add(id,"Here is my résumé.",`source-${id}`,options);
    db.prepare(`INSERT INTO incoming_files(id,name,mime,bytes,task,session,path)
      VALUES(?,'personal_resume.pdf','application/pdf',?,?,?,?)`).run(`linq:${id}`,bytes,task.id,task.session,savedPath);
    return task;
  }
  return {db,add,upload};
}

test("an explicit private résumé request carries forward the exact signed upload", async t=>{
  const {db,add,upload} = fixture(t);
  upload("first");
  const source = upload("duplicate-same-bytes");
  const task = add("current",request,"destination");
  upload("arrived-after-the-request",Buffer.from("a later different version"));
  const calls = [];
  const api = async (route,form)=>{
    calls.push("upload");
    const hash = createHash("sha256").update(saved).digest("hex");
    assert.equal(route,`/api/sessions/destination/upload?sha256=${hash}`);
    assert.equal(form.get("file").name,"personal_resume.pdf");
    assert.deepEqual(Buffer.from(await form.get("file").arrayBuffer()),saved);
    return {path:"inputs/recalled.pdf"};
  };
  api.file = async route=>{
    calls.push("read");
    assert.equal(route,`/api/sessions/${source.session}/files/${encodeURIComponent(savedPath)}`);
    return saved;
  };
  assert.equal(await attachRequestedOwnerFile(db,api,task,task.session,()=>true),"inputs/recalled.pdf");
  assert.deepEqual(calls,["read","upload"]);
});

test("owner recall leaves ambiguous, unsigned, remote, and ask-first requests on the normal path", async t=>{
  const {db,add,upload} = fixture(t);
  upload("original");
  const api = () => assert.fail("A held recall cannot upload");
  api.file = () => assert.fail("A held recall cannot read the file");
  for (const [id,text,options] of [
    ["unsigned",request,{signed:false}],
    ["remote",request,{host:"shared"}],
    ["other-channel",request,{channel:"whatsapp"}],
    ["ask-first",request+" Please ask first."],
    ["quoted","> Use my résumé I shared earlier."],
    ["vague","You already have it."],
    ["batch","Use my resume and cover letter I shared earlier."],
  ]) {
    const task = add(id,text,`destination-${id}`,options);
    assert.equal(await attachRequestedOwnerFile(db,api,task,task.session,()=>true),null,id);
  }
  upload("different",Buffer.from("different résumé"));
  const ambiguous = add("ambiguous",request,"ambiguous");
  assert.equal(await attachRequestedOwnerFile(db,api,ambiguous,ambiguous.session,()=>true),null);
});

test("a missing source, changed bytes, or a superseded task cannot copy a prior file", async t=>{
  const {db,add,upload} = fixture(t);
  upload("original");
  const task = add("explicit","Use personal_resume.pdf I uploaded before.","destination");
  const api = () => assert.fail("A stale recall cannot upload");
  api.file = async()=>{throw Object.assign(Error("missing"),{status:404});};
  assert.equal(await attachRequestedOwnerFile(db,api,task,task.session,()=>true),null);
  api.file = async()=>Buffer.from("changed version");
  assert.equal(await attachRequestedOwnerFile(db,api,task,task.session,()=>true),null);
  api.file = async()=>saved;
  assert.equal(await attachRequestedOwnerFile(db,api,task,task.session,()=>false),null);
});
