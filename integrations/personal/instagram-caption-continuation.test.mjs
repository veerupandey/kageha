import assert from "node:assert/strict";
import {test} from "node:test";
import {journal,notice,receive,requestId} from "./assistant.mjs";
import {configureContinuity,linkTopicTurn,linkWork} from "./continuity.mjs";
import {hostedDesk} from "./hosted.mjs";
import {recordTopic,topicReceiver} from "./topic-routing.mjs";

const origin = "https://pilot.example";
const ownerPhone = "+12025550125";
const caption = "Clumps trying to ruin the plot? Let's debug your matcha.";
const edit = "Please edit caption for the drafts and make sure it goes viral";
const deicticEdit = "Update the caption on that draft.";
const affirmation = "Yes I am talking about that slides you created";
const shortConfirmation = "Yes, that’s the draft";
const question = "Could you share the link to the Personal desk page showing that five-slide draft? The screenshot doesn’t include the full address, and I need the page to save the caption.";
const draft = {id:"11111111-1111-4111-8111-111111111111",state:"draft",stale:true,caption,
  review:origin + "/personal/#instagram=11111111-1111-4111-8111-111111111111",version:"older-draft-v1"};
const otherDraft = {id:"22222222-2222-4222-8222-222222222222",state:"draft",caption:"A different coffee carousel",
  review:origin + "/personal/#instagram=22222222-2222-4222-8222-222222222222",version:"other-draft-v1"};
const screenshot = {name:"owner-screenshot.jpg",mime:"image/jpeg",data:"/9j/2Q=="};

function fixture(t,{history=true,waiting=true}={}) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  configureContinuity(db,"imessage");
  const task = (key,text,session,state,decision=null) => Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,decision)
    VALUES(?,?,'imessage',?,?,?,?)`).run(requestId(key),text,session,`${key}-turn`,state,decision && JSON.stringify(decision)).lastInsertRowid);
  const initial = task("prior-caption",history ? `Let's post this one ${caption}` : "Save the earlier carousel for review.","matcha-session","success");
  linkWork(db,initial,"Matcha Debugger carousel");
  const pending = task("caption-request",edit,"matcha-session",waiting ? "waiting" : "success",
    waiting ? {action:"ask_human",approval_id:"caption-question",question} : null);
  linkTopicTurn(db,pending,initial,edit);
  const aside = task("aside","Find a different research source.","other-session","waiting",
    {action:"ask_human",approval_id:"other-question",question:"Which resource should I use?"});
  linkWork(db,aside,"Different research");
  function delivered(key,reference,text) {
    notice(db,key,"imessage",text);
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(reference,key);
  }
  if (waiting) delivered(`decision:${pending}:caption-question`,"caption-receipt",question);
  delivered(`decision:${aside}:other-question`,"other-receipt","Which resource should I use?");
  recordTopic(db,{id:"focused",channel:"imessage"},pending,initial,{label:"Matcha Debugger",reason:"named"},"matcha-session");
  let catalog = [otherDraft,draft];
  const lookup = ({id,query,work}={}) => {
    let drafts = catalog;
    if (id) drafts=drafts.filter(row=>id===row.id);
    if (query) drafts=drafts.filter(row=>row.caption.toLowerCase().includes(query.toLowerCase()));
    // A work-level match alone is intentionally insufficient to answer the parked question.
    if (work) drafts=[{...draft,stale:false}];
    return {drafts,total:drafts.length};
  };
  db.exec("CREATE TABLE instagram_caption_targets(task INTEGER PRIMARY KEY,id TEXT NOT NULL,version TEXT NOT NULL)");
  const pinAttempts = [];
  const pinFor = task => db.prepare("SELECT id,version FROM instagram_caption_targets WHERE task=?").get(task);
  function pinCaption(task, selectedDraft) {
    const queued = db.prepare("SELECT count(*) AS n FROM commands WHERE task=?").get(task.id).n;
    pinAttempts.push({task:task.id,id:selectedDraft.id,version:selectedDraft.version,queued});
    db.prepare("INSERT OR IGNORE INTO instagram_caption_targets VALUES(?,?,?)").run(task.id,selectedDraft.id,selectedDraft.version);
    const pinned = pinFor(task.id);
    return pinned.id === selectedDraft.id && pinned.version === selectedDraft.version ? selectedDraft : null;
  }
  const changeDraft = (id, changes) => {catalog = catalog.map(item => item.id === id ? {...item,...changes} : item);};
  const focusAside = () => recordTopic(db,{id:"focus-aside",channel:"imessage"},aside,aside,
    {label:"Different research",reason:"named"},"other-session");
  const cfg = {ownerPhone,personalContinuity:"imessage",personalTopicRouting:"imessage",
    hosted:{origin,instance:"http://127.0.0.1:9",token:"test-only-private-instagram-gateway-token"}};
  const classify = async()=>({work:initial});
  const route = topicReceiver(db,cfg,classify,receive);
  const desk = hostedDesk(db,cfg,classify,null,input=>route({...input,instagramEnabled:true,instagramLookup:lookup,
    instagramCaptionPin:pinCaption,connectionOrigin:origin}));
  const send = async (id,text,reply,files=[]) => (await desk.inbox({id,sender:ownerPhone,text,reply,files})).reply;
  const selected = () => db.prepare("SELECT * FROM commands WHERE task=? AND kind='answer' ORDER BY rowid").all(pending);
  const admitted = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId(`linq:${id}`));
  return {db,send,selected,pending,aside,admitted,delivered,focusAside,pinAttempts,pinFor,changeDraft};
}

test("an owner’s literal saved-carousel confirmation resumes the exact parked caption question once", async t=>{
  const {db,send,selected,pending,aside} = fixture(t);
  const answer = await send("confirmed",affirmation);
  assert.match(answer,/continue the caption/i);
  assert.equal(await send("confirmed",affirmation),answer);
  const [saved] = selected();
  assert.equal(selected().length,1);
  assert.equal(saved.task,pending);
  assert.equal(JSON.parse(saved.decision).approval_id,"caption-question");
  assert.match(saved.text,new RegExp(`^${affirmation}`));
  assert.ok(saved.text.includes(`Confirmed saved-draft reference: ${draft.review}`));
  assert.ok(!saved.text.includes(otherDraft.review));
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM commands WHERE task=?").get(aside).n,0);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM tasks").get().n,3);
});

test("a short confirmation keeps the original caption request when another topic has focus", async t=>{
  for (const quote of ["original-caption","caption-receipt"]) await t.test(quote,async t=>{
    const {db,send,selected,pending,aside,admitted,focusAside,pinFor} = fixture(t);
    const original = "linq:original-caption";
    const request = requestId(original);
    db.prepare("UPDATE tasks SET request=? WHERE id=?").run(request,pending);
    db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run("original-caption",request);
    db.prepare("INSERT INTO inbox VALUES(?,'imessage',?,'I’m on it.')").run(original,edit);
    focusAside();
    const reply = await send("short-caption",shortConfirmation,quote);
    assert.match(reply,/continue the caption/);
    assert.equal(await send("short-caption",shortConfirmation,quote),reply);
    assert.equal(admitted("short-caption"),undefined);
    const [saved] = selected();
    assert.equal(selected().length,1);
    assert.equal(JSON.parse(saved.decision).approval_id,"caption-question");
    assert.equal(saved.text,`${shortConfirmation}\n\nConfirmed saved-draft reference: ${draft.review}`);
    assert.deepEqual({...pinFor(pending)},{id:draft.id,version:draft.version});
    assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE task=?").get(aside).n,0);
  });
});

test("a short confirmation does not select a neighboring question or advance a previously pinned version", async t=>{
  const {db,send,selected,pending,aside,focusAside,pinFor,changeDraft} = fixture(t);
  focusAside();
  assert.match(await send("unquoted-short",shortConfirmation),/reply to the caption question or the carousel screenshot/i);
  assert.deepEqual(selected(),[]);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE task=?").get(aside).n,0);
  assert.equal(pinFor(pending),undefined);
  assert.match(await send("exact-short",shortConfirmation,"caption-receipt"),/continue the caption/);
  const [saved] = selected();
  changeDraft(draft.id,{version:"older-draft-v2"});
  assert.match(await send("advanced-version",shortConfirmation,"caption-receipt"),/saved draft changed/i);
  assert.deepEqual(selected(),[saved]);
  assert.deepEqual({...pinFor(pending)},{id:draft.id,version:draft.version});
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(pending).state,"waiting");
});

test("short confirmation does not adopt a conflicting or outdated screenshot", async t=>{
  const {db,send,selected,pending,delivered,focusAside,pinFor,changeDraft,admitted} = fixture(t);
  const sighting = db.prepare("INSERT INTO instagram_screenshot_sightings VALUES(?,'imessage',?,?)");
  sighting.run("linq:unrelated-capture",otherDraft.id,otherDraft.version);
  sighting.run("linq:earlier-capture",draft.id,draft.version);
  delivered("ack:linq:unrelated-capture","unrelated-screenshot","I found a saved draft from that screenshot.");
  delivered("ack:linq:earlier-capture","outdated-screenshot","I found a saved draft from that screenshot.");
  focusAside();
  changeDraft(draft.id,{version:"older-draft-v2"});
  assert.doesNotMatch(await send("different-short",shortConfirmation,"unrelated-screenshot"),/continue the caption/);
  assert.match(await send("outdated-short",shortConfirmation,"outdated-screenshot"),/saved draft has changed/);
  assert.deepEqual(selected(),[]);
  assert.equal(pinFor(pending),undefined);
  assert.equal(admitted("different-short"),undefined);
  assert.equal(admitted("outdated-short"),undefined);
});

test("a caption-specific screenshot can bind only to the exactly quoted delivered question", async t=>{
  const {db,send,selected,pending} = fixture(t);
  await send("unqualified","Here is another image.",undefined,[screenshot]);
  assert.equal(selected().length,0);
  await send("explicit-screenshot","Please edit the caption on this carousel.","caption-receipt",[screenshot]);
  const [saved] = selected();
  assert.equal(selected().length,1);
  assert.ok(saved.text.includes(draft.review));
  assert.match(saved.text,/Check that the attached screenshot agrees/);
  const file = db.prepare("SELECT task,command FROM incoming_files WHERE id='linq:explicit-screenshot'").get();
  assert.equal(file.task,pending);
  assert.equal(file.command,saved.id);
  assert.notEqual(db.prepare("SELECT task FROM incoming_files WHERE id='linq:unqualified'").get().task,pending);
});

test("an image-only reply to the delivered caption question keeps the screenshot on the existing draft", async t=>{
  const {db,send,selected,pending,aside} = fixture(t);
  await send("image-alone","",undefined,[screenshot]);
  await send("different-question","","other-receipt",[screenshot]);
  assert.equal(selected().length,0);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM commands WHERE task=?").get(aside).n,0);

  await send("caption-image","","caption-receipt",[screenshot]);
  const [saved] = selected();
  assert.equal(selected().length,1);
  assert.equal(JSON.parse(saved.decision).approval_id,"caption-question");
  assert.ok(saved.text.includes(draft.review));
  assert.match(saved.text,/Check that the attached screenshot agrees/);
  assert.deepEqual({...db.prepare("SELECT task,command FROM incoming_files WHERE id='linq:caption-image'").get()},
    {task:pending,command:saved.id});
});

test("a bare carousel confirmation without exact prior evidence keeps the caption question parked", async t=>{
  const {db,send,selected,pending} = fixture(t,{history:false});
  assert.match(await send("missing",affirmation),/Which saved draft/);
  assert.equal(selected().length,0);
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(pending).state,"waiting");
  await send("explicit-link",draft.review,"caption-receipt");
  assert.equal(selected().length,1);
  assert.ok(selected()[0].text.includes(draft.review));
});

test("a literal caption fragment quoted to the choice notice resolves the same parked question", async t=>{
  const {db,send,selected,pending} = fixture(t,{history:false});
  assert.match(await send("ambiguous",affirmation),/few words from its caption/);
  assert.equal(selected().length,0);
  assert.equal(db.prepare("UPDATE outbox SET state='delivered',receipt='caption-choice-receipt' WHERE id=?")
    .run(`instagram-caption-choice:${pending}:caption-question:linq:ambiguous`).changes,1);
  await send("literal-choice","trying to ruin the plot","caption-choice-receipt");
  assert.equal(selected().length,1);
  assert.equal(JSON.parse(selected()[0].decision).approval_id,"caption-question");
  assert.ok(selected()[0].text.includes(draft.review));
});

test("a new explicit caption edit keeps its canonical link as owner task text", async t=>{
  const {db,send} = fixture(t,{waiting:false});
  const request = `Please edit the caption on this Instagram draft. ${draft.review}`;
  await send("new-edit",request);
  const admitted = db.prepare("SELECT text FROM tasks WHERE request=?").get(requestId("linq:new-edit"));
  assert.equal(admitted?.text,request);
});

test("an ordinary caption edit uses exact evidence from the active work and resumes only once", async t=>{
  const {db,send,selected,pending,aside,admitted,pinAttempts,pinFor} = fixture(t);
  const reply = await send("ordinary-edit",deicticEdit);
  assert.match(reply,/continue the caption/i);
  assert.equal(await send("ordinary-edit",deicticEdit),reply);
  const [saved] = selected();
  assert.equal(selected().length,1);
  assert.equal(saved.task,pending);
  assert.equal(JSON.parse(saved.decision).approval_id,"caption-question");
  assert.equal(saved.text,`${deicticEdit}\n\nConfirmed saved-draft reference: ${draft.review}`);
  assert.deepEqual({...pinFor(pending)},{id:draft.id,version:draft.version});
  assert.deepEqual(pinAttempts,[{task:pending,id:draft.id,version:draft.version,queued:0}]);
  assert.equal(admitted("ordinary-edit"),undefined);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE task=?").get(aside).n,0);
});

test("a quote to the canonical saved review resumes its parked edit after a different project takes focus", async t=>{
  const {db,send,selected,pending,aside,delivered,focusAside,pinFor,admitted} = fixture(t);
  delivered("ack:linq:find-matcha","older-review-receipt",`Review this draft here. ${draft.review}`);
  focusAside();
  assert.equal(db.prepare("SELECT work FROM personal_topic_focus WHERE channel='imessage'").get().work,aside);
  const reply = await send("quote-canonical",deicticEdit,"older-review-receipt");
  assert.match(reply,/continue the caption/i);
  assert.equal(admitted("quote-canonical"),undefined);
  assert.equal(selected().length,1);
  assert.equal(JSON.parse(selected()[0].decision).approval_id,"caption-question");
  assert.ok(selected()[0].text.includes(draft.review));
  assert.deepEqual({...pinFor(pending)},{id:draft.id,version:draft.version});
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands WHERE task=?").get(aside).n,0);
});

test("a caption edit quoted to a different saved draft is separate from the parked edit", async t=>{
  const {db,send,selected,pending,delivered,admitted,pinFor} = fixture(t);
  const parked = db.prepare("SELECT state,session,turn,decision FROM tasks WHERE id=?");
  const before = parked.get(pending);
  delivered("ack:linq:find-coffee","other-review-receipt",`Review this draft here. ${otherDraft.review}`);
  const reply = await send("quote-different",deicticEdit,"other-review-receipt");
  assert.match(reply,/revise the caption on that saved draft/i);
  const fresh = admitted("quote-different");
  assert.equal(fresh?.state,"queued");
  assert.deepEqual({...pinFor(fresh.id)},{id:otherDraft.id,version:otherDraft.version});
  assert.equal(pinFor(pending),undefined);
  assert.deepEqual(parked.get(pending),before);
  assert.equal(selected().length,0);
});

test("quoting an obsolete caption decision leaves the current decision pending", async t=>{
  const {send,selected,pending,delivered,admitted,pinFor} = fixture(t);
  delivered(`decision:${pending}:obsolete-caption-question`,"old-caption-receipt",question);
  const reply = await send("quote-obsolete",deicticEdit,"old-caption-receipt");
  assert.match(reply,/earlier caption question has closed/i);
  assert.equal(selected().length,0);
  assert.equal(pinFor(pending),undefined);
  assert.equal(admitted("quote-obsolete"),undefined);
  assert.match(await send("quote-current",deicticEdit,"caption-receipt"),/continue the caption/i);
  assert.equal(selected().length,1);
  assert.equal(JSON.parse(selected()[0].decision).approval_id,"caption-question");
});

test("an ingress pin cannot silently advance its draft version", async t=>{
  const {send,selected,pending,pinAttempts,pinFor,changeDraft,admitted} = fixture(t);
  assert.match(await send("pin-first",deicticEdit),/continue the caption/i);
  assert.deepEqual(pinAttempts,[{task:pending,id:draft.id,version:draft.version,queued:0}]);
  const originalCommand = selected();
  changeDraft(draft.id,{version:"older-draft-v2"});
  const reply = await send("cannot-repin","Please update the caption on that draft to be shorter.");
  assert.match(reply,/saved draft changed/i);
  assert.deepEqual(selected(),originalCommand);
  assert.deepEqual({...pinFor(pending)},{id:draft.id,version:draft.version});
  assert.equal(admitted("cannot-repin"),undefined);
});
