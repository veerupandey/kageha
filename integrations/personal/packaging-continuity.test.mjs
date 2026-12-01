import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { journal, notice } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, linkWork, recordFinal } from "./continuity.mjs";
import { queueResults } from "./results.mjs";
import { advance } from "./runtime.mjs";

const objective = "Create three holiday matcha slides with the official Signature Ceremonial tin, the same modern bowl, and the saved preview.";
const question = {action:"ask_human",approval_id:"product-question",turn_id:"slides-turn",
  question:"Could you send the original Signature Ceremonial tin photo?"};
const page = "https://tea.example/products/signature-ceremonial";
const bytes = Buffer.from("snapshot of the verified tin image");
const sha256 = createHash("sha256").update(bytes).digest("hex");
const ref = `workspace/outputs/official-product-${sha256}.png`;

function setup({brief=objective, ownerUpdate="Go", proofHash=sha256} = {}) {
  const db = journal(":memory:");
  configureContinuity(db,"imessage");
  const insert = db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,cursor,state) VALUES(?,?,'imessage','matcha',?,?,?)`);
  const prior = Number(insert.run("verified-tin",brief,"verified-turn",1,"success").lastInsertRowid);
  linkWork(db,prior,brief);
  const file = {name:"signature-ceremonial.png",mime:"image/png",ref,hash:sha256,bytes};
  queueResults(db,prior,"imessage",[file],"files:"+prior,{},notice);
  recordFinal(db,prior,{files:[file],caption:"The official tin photo.",evidence:[]},"verified");
  const current = Number(insert.run("slides",ownerUpdate,"slides-turn",0,"working").lastInsertRowid);
  linkTopicTurn(db,current,prior,ownerUpdate);
  const updates = [];
  const api = async (route,payload) => {
    if (route.startsWith("/api/sessions/matcha/events?turn_id=verified-turn")) return {events:[{
      sequence:1,kind:"tool_card",turn_id:"verified-turn",tool_card:{name:"retrieve_storefront_image",status:"done",
        result_preview:JSON.stringify({artifact_path:ref,sha256:proofHash,provenance:{sha256:proofHash,product_name:"Signature Ceremonial",
          image_subject:"tin",product_page:page}})},
    }]};
    if (route === `/api/sessions/matcha/upload?sha256=${sha256}`) {
      updates.push({type:"photo",bytes:Buffer.from(await payload.get("file").arrayBuffer())});
      return {path:"inputs/verified-product.png"};
    }
    if (route === "/api/sessions/matcha/questions/product-question") {
      updates.push({type:"answer",answer:payload.answer});
      return {ok:true};
    }
    assert.match(route,/^\/api\/sessions\/matcha\/events\?turn_id=slides-turn/);
    return {events:[],live:updates.some(update=>update.type === "answer") ? {} : {pending_approval:question}};
  };
  return {db,api,updates,current,task:()=>db.prepare("SELECT * FROM tasks WHERE id=?").get(current),
    ownerQuestion:()=>db.prepare("SELECT text FROM outbox WHERE id=?").get(`decision:${current}:product-question`)?.text};
}

test("an exact verified tin in the active project answers the image question without asking again",async t=>{
  const {db,api,updates,task,ownerQuestion} = setup();
  t.after(()=>db.close());
  await advance(db,task(),api,undefined,{});
  assert.deepEqual(updates.map(update=>update.type),["photo","answer"]);
  assert.deepEqual(updates[0].bytes,bytes);
  assert.match(updates[1].answer,/preserve any saved scene and preview/);
  assert.ok(updates[1].answer.includes(page));
  assert.equal(ownerQuestion(),undefined);
  assert.equal(task().state,"working");
});

test("a changed product, owner-only image, or unverified file keeps one question parked",async t=>{
  const cases = [
    {ownerUpdate:"Use a different Signature Ceremonial tin photo."},
    {ownerUpdate:'Use the official "Signature Ceremonial" tin photo from other.example.'},
    {brief:objective+" Use only my uploaded photo."},
    {proofHash:"0".repeat(64)},
  ];
  for (const parameters of cases) {
    const {db,api,updates,task,ownerQuestion} = setup(parameters);
    try {
      for (let poll=0;poll<2;poll++) await advance(db,task(),api,undefined,{});
      assert.deepEqual(updates,[],JSON.stringify(parameters));
      assert.equal(ownerQuestion(),question.question);
      assert.equal(task().state,"waiting");
    } finally {db.close();}
  }
});
