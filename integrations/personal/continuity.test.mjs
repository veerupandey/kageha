import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { approvalQuestion, journal, notice, receive, requestId, runDue, watch } from "./assistant.mjs";
import { configureContinuity, learnPreference, linkScheduledWork, linkTopicTurn, officialPhotoLookup, readPreferences, removePreference, savedRevisionImages, selectFinal, setPreference, videoRequest, workContext } from "./continuity.mjs";
import { attachSavedImages } from "./incoming-files.mjs";
import { hostedDesk } from "./hosted.mjs";
import { mediaLimit } from "./message-media.mjs";
import { phoneCompletion, requiresSceneMotion, wantsPicture } from "./phone-text.mjs";
import { advance, worker } from "./runtime.mjs";

function fixture(t, name = ":memory:", mode = "imessage") {
  const db = journal(name);
  initActions(db);
  configureContinuity(db,mode);
  t.after(() => { if (db.isOpen) db.close(); });
  return db;
}
const inbound = (db, n, text, extra = {}) => receive(db,{id:"linq:"+n,channel:"imessage",text,...extra});
const lookup = (db,n) => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+n));
test("explicit subject motion survives a video revision and is distinct from a camera-only request", () => {
  const camera = "Animate the first saved final slide into a four-second moving video. Keep the woman, bowl, and whisk. Use only a 5% camera push-in.";
  const action = "Make a four-second MP4 showing actual visible whisking inside the bowl, with a gentle camera push.";
  assert.equal(requiresSceneMotion(camera),false);
  assert.equal(requiresSceneMotion(action),true);
  assert.equal(requiresSceneMotion("Make a four-second video showing her hand rotate in circles around the bowl."),true);
  assert.equal(requiresSceneMotion("Make one four-second MP4 of the cat wagging its tail."),true);
  assert.equal(requiresSceneMotion("I want to see her whisk the matcha, not just zoom."),true);
  assert.equal(requiresSceneMotion(action+"\nActually use a camera-only zoom."),false);
  assert.equal(requiresSceneMotion("> "+action+"\nOnly a slow zoom."),false);
  assert.equal(requiresSceneMotion("Which way does the whisk move in the clip?"),false);
  assert.equal(requiresSceneMotion(videoRequest("Make her actually whisk.",camera)),true);
  assert.equal(requiresSceneMotion(videoRequest("Don’t send any images to Google.",action)),true);
});
const markRunning = (db, task) => {
  db.prepare("UPDATE tasks SET session=?,turn=?,state='working' WHERE id=?").run("sample","turn-"+task.id,task.id);
  return db.prepare("SELECT * FROM tasks WHERE id=?").get(task.id);
};
const finish = (message, refs, status = "success") => ({
  events:[{kind:"done",payload:{message,status,turn_artifacts:refs}}], next_after:12,
});
async function waitFor(check) {
  for (let attempt=0;attempt<100;attempt++) {
    if (check()) return;
    await sleep(10);
  }
  assert.fail("Disposable gateway never reached the expected state");
}

test("the iMessage carousel sends and resends five ordered final files with frozen bytes across restart", async t => {
  const dir = mkdtempSync(path.join(tmpdir(),"kageha-continuity-"));
  t.after(() => rmSync(dir,{recursive:true,force:true}));
  const file = path.join(dir,"delivery.sqlite");
  const db = fixture(t,file);
  inbound(db,1,"Create five slides for the holiday carousel");
  const task = markRunning(db,lookup(db,1));
  const refs = [5,1,4,2,3].map(n => "artifacts/slide-" + n + ".png");
  const message = refs.map((ref,i) => (i+1) + ". [Slide](" + ref + ")").join("\n") + "\n**Caption:** A cozy matcha evening.";
  const api = async route => {
    assert.match(route,/\/events\?/);
    return finish(message,["artifacts/draft.png",...refs.toSorted()]);
  };
  api.file = async route => Buffer.from(route.split("/").at(-1));
  await advance(db,task,api,assert.fail);
  const saved = db.prepare("SELECT * FROM personal_final WHERE task=?").get(task.id);
  assert.deepEqual(JSON.parse(saved.refs),refs);
  assert.equal(saved.caption,"A cozy matcha evening.");
  assert.equal(saved.verification,"verified");
  const outbox = db.prepare("SELECT id FROM outbox WHERE id GLOB ? ORDER BY rowid").all("file:"+task.id+":*");
  assert.deepEqual(outbox.map(row => row.id),refs.map(ref => "file:"+task.id+":"+ref));
  for (const row of outbox)
    db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run(row.id);
  assert.match(inbound(db,9,"Status"),/5 of 5 files confirmed delivered/);
  assert.match(inbound(db,2,"Give me the final slides"),/saved final slides/);
  db.close();

  const reopened = fixture(t,file);
  inbound(reopened,2,"Give me the final slides");
  const tick = worker(reopened,() => assert.fail("Resend must use frozen bytes"),assert.fail,{});
  tick();
  await waitFor(() => reopened.prepare("SELECT state FROM result_requests WHERE id='linq:2'").get()?.state === "done");
  const replay = reopened.prepare(`SELECT f.id,f.hash FROM outbox o JOIN result_delivery d ON d.id=o.id
    JOIN result_files f ON f.id=d.file WHERE o.id GLOB 'resend:linq:2:*' ORDER BY o.rowid`).all();
  assert.deepEqual(replay.map(row => row.id),refs.map(ref => task.id+":"+ref));
  assert.deepEqual(replay.map(row => row.hash),refs.map(ref => createHash("sha256").update(path.basename(ref)).digest("hex")));
  assert.equal(reopened.prepare("SELECT text FROM outbox WHERE id='caption:linq:2'").get().text,saved.caption);
  assert.equal(reopened.prepare("SELECT count(*) AS n FROM tasks").get().n,1);
});

test("same-topic answers and research leave the final slides available until a new visual revision", async t => {
  const db = fixture(t);
  const label = "Holiday matcha";
  const deliver = async (message, answer, refs = []) => {
    const task = markRunning(db,lookup(db,message));
    const api = async () => finish(answer,refs);
    api.file = async route => Buffer.from(route);
    await advance(db,task,api,assert.fail);
    db.prepare("UPDATE outbox SET state='delivered' WHERE id=? OR id GLOB ?")
      .run("result:" + task.id,"file:" + task.id + ":*");
    return lookup(db,message);
  };
  inbound(db,"brief","Plan the holiday matcha slides.",{
    topicChoice:{work:null,label,reason:"new"},
  });
  const brief = await deliver("brief","The plan is ready to create the matcha slides with a cream bowl.");
  const sameTopic = {topicChoice:{work:brief.id,label,reason:"classified"}};
  inbound(db,"slides","Agree",sameTopic);
  const refs = [1,2,3].map(n => "artifacts/slide-" + n + "-composed-image.png");
  const slides = await deliver("slides","Here are the three slides. They use the same image to keep the setup consistent.",refs);
  inbound(db,"question","Why did you choose the cream bowl?",sameTopic);
  const answer = await deliver("question","The cream bowl works with the lighting.");
  assert.equal(workContext(db,answer.id).revision,1);

  const requestSlides = async (message, expected = slides, expectedRefs = refs) => {
    assert.match(inbound(db,message,"Give me the final slides"),/send the saved final slides/);
    assert.equal(lookup(db,message),undefined);
    const request = "linq:" + message;
    const entry = () => db.prepare("SELECT task,state FROM result_requests WHERE id=?").get(request);
    assert.equal(entry().task,expected.id);
    worker(db,() => assert.fail("Resend must use frozen files"),assert.fail,{})();
    await waitFor(() => entry()?.state === "done");
    const sent = db.prepare("SELECT file FROM result_delivery WHERE id GLOB ? ORDER BY rowid")
      .all("resend:" + request + ":*");
    assert.deepEqual(sent.map(row => row.file),expectedRefs.map(ref => expected.id + ":" + ref));
  };
  await requestSlides("after-answer");

  inbound(db,"research","Use subagents to research");
  const research = await deliver("research","The official storefront has a photo of the Signature Ceremonial tin.");
  assert.equal(workContext(db,research.id).revision,1);
  await requestSlides("after-research");

  // Older releases advanced the revision for this read-only continuation.
  db.prepare("UPDATE personal_work_runs SET revision=2,correction=? WHERE task=?").run(research.text,research.id);
  db.prepare("UPDATE personal_work SET revision=2 WHERE id=?").run(brief.id);
  await requestSlides("after-legacy-research");
  inbound(db,"post","Let’s create the post.",sameTopic);
  const postRefs = refs.map(ref => ref.replace("slide-","post-slide-"));
  const post = await deliver("post","Here’s the three-slide post.\n" +
    postRefs.map((ref,index) => "[Slide " + (index+1) + " — New story](" + ref + ")").join("\n"),postRefs);
  await requestSlides("after-newest-post",post,postRefs);
  db.prepare("UPDATE personal_work_runs SET revision=1,correction=NULL WHERE task=?").run(research.id);
  db.prepare("UPDATE personal_work_runs SET revision=1 WHERE task=?").run(post.id);
  db.prepare("UPDATE personal_work SET revision=1 WHERE id=?").run(brief.id);

  inbound(db,"source","Find the official product photo.",sameTopic);
  const source = await deliver("source","Here is the official product photo for the slides.",["artifacts/official-tin.png"]);
  assert.equal(workContext(db,source.id).revision,1);
  assert.equal(db.prepare("SELECT verification FROM personal_final WHERE task=?").get(source.id).verification,"verified");
  await requestSlides("after-source",post,postRefs);

  inbound(db,"revision","Actually, remake the slides and keep the same bowl.");
  const revision = lookup(db,"revision");
  assert.equal(workContext(db,revision.id).revision,2);
  assert.match(inbound(db,"while-working","Give me the final slides"),/already working/);
  const question = {action:"ask_human",approval_id:"new-reference",question:"Could you send the revised photograph?"};
  db.prepare("UPDATE tasks SET state='waiting',decision=? WHERE id=?").run(JSON.stringify(question),revision.id);
  notice(db,"decision:" + revision.id + ":new-reference","imessage",question.question);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("decision:" + revision.id + ":new-reference");
  assert.match(inbound(db,"after-question","Give me the final slides"),/once the reference requested above arrives/);
  inbound(db,"other-answer","Why did you keep the old bowl?",sameTopic);
  const sideAnswer = await deliver("other-answer","The same bowl keeps the composition consistent.");
  assert.equal(workContext(db,sideAnswer.id).revision,2);
  assert.match(inbound(db,"while-waiting","Give me the final slides"),/once the reference requested above arrives/);
  assert.equal(db.prepare("SELECT count(*) AS total FROM result_requests").get().total,5);
  assert.equal(lookup(db,"revision").decision,JSON.stringify(question));
});

test("revising a carousel after a same-topic answer stops its unsent older files at the carrier handoff", async t => {
  const db = fixture(t);
  const cfg = {hosted:{instance:"http://127.0.0.1:9",origin:"https://desk.example.test",
    token:"local-fixture-token-only-never-used"}};
  const hosted = hostedDesk(db,cfg,assert.fail);
  const label = "Holiday carousel";
  const refs = Array.from({length:5},(_,i) => "artifacts/slide-" + (i+1) + ".png");
  const deliver = async (message, answer, files = []) => {
    const task = markRunning(db,lookup(db,message));
    const api = async () => finish(answer,files);
    api.file = async route => Buffer.from(route.split("/").at(-1));
    await advance(db,task,api,assert.fail,cfg);
    return lookup(db,message);
  };
  inbound(db,"slides","Create five slides for the holiday carousel.",{topicChoice:{work:null,label,reason:"new"}});
  const slides = await deliver("slides","Here are the five slides.",refs);
  const ids = refs.map(ref => "file:" + slides.id + ":" + ref);
  const update = db.prepare("UPDATE outbox SET state=?,receipt=? WHERE id=?");
  update.run("scheduled",null,ids[1]);
  update.run("sending",null,ids[2]);
  update.run("uncertain",null,ids[3]);
  update.run("delivered","original-carrier-receipt",ids[4]);
  inbound(db,"side","Why did you choose a cream bowl?",{topicChoice:{work:slides.id,label,reason:"classified"}});
  const side = await deliver("side","The cream bowl softens the contrast.");
  update.run("delivered","side-carrier-receipt","result:" + side.id);
  assert.equal(workContext(db,side.id).revision,1);
  notice(db,"unrelated-result","imessage","An independent delivery");
  const offered = hosted.outbox().messages.find(row => row.id === ids[0]);
  assert.ok(offered && hosted.allowDelivery(offered.id).allowed);

  inbound(db,"revision","Actually, remake the slides with a deep blue bowl.");
  assert.equal(workContext(db,lookup(db,"revision").id).revision,2);
  assert.equal(hosted.allowDelivery(offered.id).allowed,false);
  const pending = hosted.outbox().messages.map(row=>row.id);
  assert.equal(pending.includes(ids[0]),false);
  assert.equal(pending.includes("result:" + slides.id),false);
  assert.equal(pending.includes("unrelated-result"),true);
  const read = db.prepare("SELECT state,receipt FROM outbox WHERE id=?");
  assert.deepEqual(ids.map(id=>read.get(id).state),["cancelled","cancelled","sending","uncertain","delivered"]);
  assert.equal(read.get(ids[4]).receipt,"original-carrier-receipt");
  assert.deepEqual(refs.map(ref=>db.prepare("SELECT hash FROM result_files WHERE id=?").get(slides.id+":"+ref).hash),
    refs.map(ref=>createHash("sha256").update(path.basename(ref)).digest("hex")));
});

test("legacy same-job delegated research retains the brief and the requested read-only worker count", async t => {
  const db = fixture(t);
  const objective = "Create a slide for the holiday matcha carousel.";
  const ref = "artifacts/preview.png";
  inbound(db,"slides",objective);
  const slides = markRunning(db,lookup(db,"slides"));
  const completed = async () => finish("The cream bowl and original preview are ready.\n[Slide](" + ref + ")",[ref]);
  completed.file = async () => Buffer.from("saved preview");
  await advance(db,slides,completed,assert.fail);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:" + slides.id);

  inbound(db,"research","Please ask three real subagents to look into this.");
  const research = lookup(db,"research");
  let admission;
  await advance(db,research,async (route,body) => {
    if (route.includes("/requests/")) throw Object.assign(Error("Not found"),{status:404});
    if (route === "/api/permissions") return {};
    if (route === "/api/chat/stream") {
      admission = body;
      return {turn_id:"legacy-research"};
    }
    if (route.includes("/events?")) return {events:[]};
    assert.fail("Unexpected research request: " + route);
  },assert.fail);
  assert.equal(admission?.session_id,slides.session);
  assert.equal(admission.personal_context.objective,objective);
  assert.match(admission.personal_context.next_step,/cream bowl/);
  assert.deepEqual(admission.personal_context.files,[ref]);
  assert.equal(admission.personal_context.revision,1);
  assert.equal(admission.personal_context.read_only_research,true);
  assert.equal(admission.personal_context.research_worker_limit,3);
});

test("a motion reply uses the quoted image version and requires all requested clips", async t => {
  const db = fixture(t);
  async function saveImage(request, ref, receipt) {
    const task = markRunning(db,lookup(db,request));
    const api = async () => finish("[Slide](" + ref + ")",[ref]);
    api.file = async () => Buffer.from(ref);
    await advance(db,task,api,assert.fail);
    db.prepare("UPDATE outbox SET state='sent',receipt=? WHERE id=?").run(receipt,"result:" + task.id);
  }
  inbound(db,1,"Create a slide for the First Pilot carousel");
  const original = "artifacts/original.png";
  await saveImage(1,original,"original-carousel");
  inbound(db,2,"Actually, make a new image and keep the same setup.",{quotedReceipt:"original-carousel"});
  await saveImage(2,"artifacts/replacement.png","replacement-slide");
  const text = "Turn the saved slides into three short motion clips.";
  inbound(db,3,text,{quotedReceipt:"original-carousel"});
  const revision = lookup(db,3);
  assert.deepEqual(savedRevisionImages(db,revision,revision.session).images,[
    {name:"original.png",mime:"image/png",size:original.length,sha256:createHash("sha256").update(original).digest("hex")},
  ]);
  const other = savedRevisionImages(db,revision,"other-session");
  assert.deepEqual(other.images,[]);
  assert.match(other.problem,/result you selected/);

  const preview = {ref:"artifacts/preview.png",mime:"image/png"};
  const clips = [1,2,3].map(n => ({ref:"artifacts/clip-" + n + ".mp4",mime:"video/mp4",videoVerified:true}));
  assert.equal(selectFinal([preview,...clips.slice(0,2)],"",text).complete,false);
  assert.equal(selectFinal(clips,"",text).complete,true);
  for (const prompt of ["Animate the slides into three 5-second clips.", "Animate the slides into three 5 second clips."]) {
    assert.equal(selectFinal(clips.slice(0,1),"",prompt).complete,false);
    assert.equal(selectFinal(clips,"",prompt).complete,true);
  }
  assert.equal(selectFinal([preview],"","Animate these.").complete,false);
  assert.equal(selectFinal([preview],"","Can you show me how to animate the saved slides?").complete,true);
  assert.equal(selectFinal([{ref:"artifacts/clip.gif",mime:"image/gif"}],"","Export the saved slides as one MP4.").complete,false);

  inbound(db,4,"Actually, make a new image and keep the same setup.",{quotedReceipt:"replacement-slide"});
  await saveImage(4,"artifacts/updated.svg","svg-version");
  inbound(db,5,"Animate the slides.",{quotedReceipt:"svg-version"});
  const svgRevision = lookup(db,5);
  const unavailable = savedRevisionImages(db,svgRevision,svgRevision.session);
  assert.deepEqual(unavailable.images,[]);
  assert.match(unavailable.problem,/format this editor cannot use/);
});

test("editing a quoted slide uses only that file and preserves explicit whole-set requests", async t => {
  const db = fixture(t);
  inbound(db,"initial","Make a holiday campaign.");
  const original = markRunning(db,lookup(db,"initial"));
  const refs = Array.from({length:3},(_,index) => "artifacts/slide-" + (index+1) + ".png");
  const completed = async () => finish("Here are the three slides.",refs);
  completed.file = async route => Buffer.from(route);
  await advance(db,original,completed,assert.fail);
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?")
    .run("second-slide","file:" + original.id + ":" + refs[1]);

  const uploads = [];
  let admission;
  const mock = async (route,body) => {
    if (route.includes("/requests/")) throw Object.assign(Error("Not found"),{status:404});
    if (route === "/api/permissions") return {};
    if (route.startsWith("/api/sessions/sample/upload?sha256=")) {
      uploads.push(body.get("file").name);
      return {path:"inputs/slide-2.png"};
    }
    if (route === "/api/chat/stream") {
      admission = body;
      return {turn_id:"gateway-fixture"};
    }
    if (route.includes("/events?")) return finish("The requested update is available.",[]);
    assert.fail("Unexpected asset request: " + route);
  };

  inbound(db,"edit","Make it warmer.",{quotedReceipt:"second-slide"});
  const edit = lookup(db,"edit");
  assert.equal(edit.session,original.session);
  assert.deepEqual(savedRevisionImages(db,edit,edit.session).images.map(image => image.name),["slide-2.png"]);
  assert.equal(workContext(db,edit.id).revision,2);
  await advance(db,edit,mock,assert.fail);
  assert.deepEqual(uploads,["slide-2.png"]);
  assert.deepEqual(admission.attachments,["inputs/slide-2.png"]);

  inbound(db,"whole","Turn the saved slides into one video.",{quotedReceipt:"second-slide"});
  const whole = lookup(db,"whole");
  assert.equal(whole.session,original.session);
  assert.deepEqual(savedRevisionImages(db,whole,whole.session).images.map(image => image.name),
    ["slide-1.png","slide-2.png","slide-3.png"]);
  assert.equal(workContext(db,whole.id).revision,3);

  for (const [key,text] of [["copy","Make it warmer in plain text."],["research","Use subagents to research this."]]) {
    inbound(db,key,text,{quotedReceipt:"second-slide"});
    await advance(db,lookup(db,key),mock,assert.fail);
    assert.equal(admission.attachments,undefined);
  }
  assert.deepEqual(uploads,["slide-2.png"]);
});

test("replying to a resent slide after restart pins only its original saved bytes", async t => {
  const dir = mkdtempSync(path.join(tmpdir(),"kageha-quoted-resend-"));
  t.after(() => rmSync(dir,{recursive:true,force:true}));
  const file = path.join(dir,"delivery.sqlite");
  const db = fixture(t,file);
  const ref = "artifacts/slide.png";
  const sibling = "artifacts/companion.png";
  const originalBytes = Buffer.from("first holiday matcha preview");
  const replacementBytes = Buffer.from("revised holiday matcha preview");
  const save = async (message, bytes, refs) => {
    const task = markRunning(db,lookup(db,message));
    const api = async () => finish("Here are the finished slides.",refs);
    api.file = async route => route.endsWith("/slide.png") ? bytes : Buffer.from("other slide");
    await advance(db,task,api,assert.fail);
    return task;
  };

  inbound(db,"initial","Create a slide for the holiday matcha carousel");
  const original = await save("initial",originalBytes,[ref,sibling]);
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?")
    .run("original-file","file:" + original.id + ":" + ref);
  assert.match(inbound(db,"request","Give me the final slides"),/saved final slides/);
  const tick = worker(db,() => assert.fail("Resend must use frozen bytes"),assert.fail,{});
  tick();
  await waitFor(() => db.prepare("SELECT state FROM result_requests WHERE id='linq:request'").get()?.state === "done");
  assert.equal(db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?")
    .run("resent-file","resend:linq:request:" + ref).changes,1);

  inbound(db,"replace","Actually, make a new image and keep the same setup.",{quotedReceipt:"original-file"});
  const replacement = await save("replace",replacementBytes,[ref]);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:" + replacement.id);
  db.close();

  const reopened = fixture(t,file);
  const instruction = "Animate this as one video.";
  assert.equal(videoRequest(instruction),instruction);
  inbound(reopened,"motion",instruction,{quotedReceipt:"resent-file"});
  const motion = lookup(reopened,"motion");
  assert.equal(motion.session,original.session);
  assert.equal(workContext(reopened,motion.id).revision,3);
  const sha256 = createHash("sha256").update(originalBytes).digest("hex");
  let admission;
  await advance(reopened,motion,async (route,body) => {
    if (route.includes("/requests/")) throw Object.assign(Error("Not found"),{status:404});
    if (route === "/api/permissions") return {};
    if (route === "/api/sessions/sample/upload?sha256=" + sha256) {
      const image = body.get("file");
      assert.equal(image.name,"slide.png");
      assert.deepEqual(Buffer.from(await image.arrayBuffer()),originalBytes);
      return {path:"inputs/quoted-slide.png"};
    }
    if (route === "/api/chat/stream") {
      admission = body;
      return {turn_id:"motion-turn"};
    }
    if (route.includes("/events?")) return {events:[]};
    assert.fail("Unexpected motion request: " + route);
  },assert.fail);
  assert.deepEqual(admission?.attachments,["inputs/quoted-slide.png"]);
  assert.equal(lookup(reopened,"motion").turn,"motion-turn");
});

test("a file refusal stays intact while positive attachment claims still require delivery evidence", async t => {
  const db=fixture(t);
  for (const [index,message,verified] of [
    [1,"No files were attached. The overhead reference stayed in the earlier chat.",true],
    [2,"I haven’t attached any files because you declined the request.",true],
    [3,"I attached no files.",true],
    [4,"Attached are the reference files.",false],
    [5,"I’ve attached the reference file.",false],
    [6,"Attached files: reference.mov",false],
    [7,"Attached files: none",true],
    [8,"No files were attached earlier. Here are the reference files.",false],
  ]) {
    inbound(db,index,"Check my earlier package.");
    const task=markRunning(db,lookup(db,index));
    await advance(db,task,async()=>finish(message,[]),assert.fail);
    const result=lookup(db,index);
    assert.equal(result.state,verified ? "success" : "unverified",message);
    assert.equal(result.progress,verified ? message : "I don’t have confirmed files to attach to this reply.");
  }
});

test("an iMessage video only completes with playable files matching the request", async t => {
  const prompt = "Make a moving 1-second MP4 video with the same modern bowl and tin.";
  const ref = "artifacts/matcha.mp4";
  const db = fixture(t);
  async function finishVideo(index, bytes) {
    inbound(db,index,prompt);
    const task = markRunning(db,lookup(db,index));
    const api = async () => finish("[Video](" + ref + ")", bytes ? [ref] : []);
    api.file = async () => bytes;
    await advance(db,task,api,assert.fail);
    const result = db.prepare("SELECT state,progress FROM tasks WHERE id=?").get(task.id);
    const uploads = db.prepare("SELECT COUNT(*) n FROM result_files WHERE task=?").get(task.id).n;
    return { ...result, uploads };
  }
  assert.equal((await finishVideo(1)).state,"unverified");
  const malformed = await finishVideo(2,Buffer.from("plain text with an mp4 name"));
  assert.equal(malformed.state,"unverified");
  assert.equal(malformed.uploads,0);
  assert.equal(selectFinal([{ref,mime:"video/mp4"}],"[Video](" + ref + ")",prompt).complete,false);
  for (const instruction of [
    "Give me a storyboard for a moving MP4 video.",
    "Please research how to animate the same slides into an MP4.",
    "Send me the final slides from the video.",
    "Create a video thumbnail.",
  ]) assert.equal(selectFinal([],"Tips",instruction).complete,true,instruction);
  assert.equal(selectFinal([],"Done","Turn the slides into a video.").complete,false);
  assert.equal(selectFinal([],"Done",prompt,[],"Go").complete,false);

  await t.test("video contains motion and matches requested duration", async t => {
    if (spawnSync("ffmpeg", ["-version"]).error?.code === "ENOENT") return t.skip("FFmpeg is unavailable");
    const render = (source, seconds) => execFileSync("ffmpeg", [
      "-nostdin", "-v", "error", "-f", "lavfi", "-i", source, "-t", seconds,
      "-c:v", "mpeg4", "-threads", "1", "-movflags", "frag_keyframe+empty_moov",
      "-f", "mp4", "pipe:1",
    ]);
    const still = await finishVideo(3,render("color=red:size=64x64:rate=12", "1"));
    assert.equal(still.state,"unverified");
    assert.match(still.progress,/no visible frame changes/);
    assert.equal(still.uploads,0);
    const short = await finishVideo(4,render("testsrc2=size=64x64:rate=12", "0.5"));
    assert.equal(short.state,"unverified");
    assert.match(short.progress,/0\.5 seconds instead of 1/);
    assert.equal(short.uploads,0);
    const valid = await finishVideo(5,render("testsrc2=size=64x64:rate=12", "1"));
    assert.equal(valid.state,"success");
    assert.equal(valid.uploads,1);
  });
});

test("scene video requires the newest exact motion assessment across native event pages", async t => {
  if (spawnSync("ffmpeg",["-version"]).error?.code === "ENOENT") return t.skip("FFmpeg is unavailable");
  const prompt = "Make one 4-second moving MP4. Show the woman actually whisking in a continuous circle.";
  const ref = "workspace/outputs/whisking.mp4";
  const circle = "testsrc2=s=320x480:r=12:d=4,trim=end_frame=1,loop=loop=47:size=1:start=0,setpts=N/(12*TB)[plate];" +
    "color=c=white:s=48x62:r=12:d=4,drawbox=x=4:y=3:w=32:h=26:c=black:t=fill[marker];[plate][marker]" +
    "overlay=x='138+52*cos(2*PI*t)':y='218+49*sin(2*PI*t)':shortest=1";
  const bytes = execFileSync("ffmpeg",["-nostdin","-v","error","-f","lavfi","-i",circle,"-an","-c:v","mpeg4",
    "-q:v","1","-threads","1","-movflags","frag_keyframe+empty_moov","-f","mp4","pipe:1"],{maxBuffer:8*1024*1024});
  const hash = value => createHash("sha256").update(value).digest("hex");
  const actionHash = hash(prompt);
  const outputHash = hash(bytes);
  const scenarios = [
    {name:"later contradiction revokes support", reviews:["supported","contradicted"], state:"unverified", scans:[0,1]},
    {name:"later exact support supersedes contradiction", reviews:["contradicted","supported"], state:"success", scans:[0,1]},
    {name:"older support is withheld when the scan cannot reach the completion page", capped:true,
      reviews:["supported"], state:"unverified", scans:[0,1,2,3,4,5,6,7]},
    {name:"completion page support needs no older history", finalReview:"supported", state:"success", scans:[]},
  ];
  for (const {name,reviews = [],capped,finalReview,state,scans} of scenarios) await t.test(name,async t => {
    const db = fixture(t);
    inbound(db,"motion-review",prompt);
    const task = markRunning(db,lookup(db,"motion-review"));
    db.prepare("UPDATE tasks SET cursor=100 WHERE id=?").run(task.id);
    const check = (sequence,verdict) => ({sequence,kind:"tool_card",turn_id:task.turn,tool_card:{
      name:"assess_video_motion",status:"done",result_preview:JSON.stringify({verification:"native_video_motion_assessment_v1",
        path:ref,sha256:outputHash,action_sha256:actionHash,sample_times:["0.3s","1s","2s"],verdict}),
    }});
    const history = [];
    const api = async route => {
      const query = new URL(route,"http://native.test").searchParams;
      const after = Number(query.get("after_sequence"));
      assert.equal(query.get("turn_id"),task.turn);
      if (query.has("include_live")) {
        assert.equal(after,100);
        const done = {...finish("[Video](" + ref + ")",[ref]).events[0],sequence:finalReview ? 102 : 101};
        return {events:[...(finalReview ? [check(101,finalReview)] : []),done],next_after:done.sequence,has_more:false};
      }
      history.push(after);
      const events = reviews[after] ? [check(after+1,reviews[after])] : [{kind:"tool_card",sequence:after+1}];
      return {events,next_after:capped || after === 0 ? after+1 : 100,has_more:true};
    };
    api.file = async () => bytes;
    await advance(db,{...task,cursor:100},api,assert.fail);
    assert.equal(lookup(db,"motion-review").state,state);
    assert.deepEqual(history,scans);
    const proof = db.prepare("SELECT output_hash,action_hash,reviewed_hash FROM result_scene_motion WHERE task=?").get(task.id);
    assert.deepEqual(proof && {...proof},state === "success" ?
      {output_hash:outputHash,action_hash:actionHash,reviewed_hash:outputHash} : undefined);
    const queued = db.prepare("SELECT count(*) AS n FROM result_delivery d JOIN result_files f ON f.id=d.file WHERE f.task=?").get(task.id).n;
    assert.equal(queued,Number(state === "success"));
  });
});

test("motion uses the requested saved slide and attaches only receipted official packaging", async t => {
  const db = fixture(t);
  const scenes = ["artifacts/matcha-slide-1.png","artifacts/matcha-slide-2.png","artifacts/matcha-slide-3.png"];
  inbound(db,"scene-move","Make three slides for the holiday matcha carousel");
  const scene = markRunning(db,lookup(db,"scene-move"));
  const finishScene = async () => finish("Here are the three slides.",scenes);
  finishScene.file = async route => Buffer.from(path.basename(route));
  await advance(db,scene,finishScene,assert.fail);
  const topicChoice = {work:scene.id,label:"Holiday matcha",reason:"named"};
  const bytes = Buffer.from("frozen official packshot fixture");
  const hash = createHash("sha256").update(bytes).digest("hex");
  const packshot = "workspace/outputs/official-product-" + hash + ".jpg";
  const page = "https://tea.example.test/products/ceremonial";
  inbound(db,"scene-packshot","Find the official Ceremonial tin photo.",{topicChoice});
  const photo = markRunning(db,lookup(db,"scene-packshot"));
  assert.equal(db.prepare("SELECT work FROM personal_work_runs WHERE task=?").get(photo.id)?.work,scene.id);
  db.prepare("UPDATE tasks SET state='success',cursor=12 WHERE id=?").run(photo.id);
  db.prepare("INSERT INTO result_bytes VALUES(?,?)").run(hash,bytes);
  db.prepare("INSERT INTO result_files VALUES(?,?,?,?,?,NULL)").run(photo.id+":"+packshot,photo.id,path.basename(packshot),"image/jpeg",hash);
  db.prepare("INSERT INTO personal_final VALUES(?,?,NULL,'verified','[]')").run(photo.id,JSON.stringify([packshot]));
  const receipt = {sequence:1,turn_id:photo.turn,kind:"tool_card",tool_card:{name:"retrieve_storefront_image",
    status:"done",result_preview:JSON.stringify({artifact_path:packshot,sha256:hash,provenance:{
      image_subject:"tin",product_name:"Ceremonial",product_page:page,sha256:hash,
    }})}};

  for (const [key,verified] of [["exact",true],["no-receipt",false]]) {
    const request = "Animate the second saved final slide into one 4-second moving MP4. " +
      "Use the saved official “Ceremonial” tin photo from " + page + " as a packaging reference only.";
    inbound(db,key,request,{topicChoice});
    const task = lookup(db,key);
    const uploads = [];
    let admitted, historyChecked = false;
    await advance(db,task,async (route,body) => {
      if (route.includes("/requests/") || route === "/api/permissions") return {};
      if (route.includes("/upload?sha256=")) {
        const file = body.get("file");
        const content = Buffer.from(await file.arrayBuffer());
        assert.ok(route.endsWith(createHash("sha256").update(content).digest("hex")));
        uploads.push(content);
        return {path:"inputs/" + file.name};
      }
      if (route === "/api/chat/stream") {
        admitted = body;
        return {turn_id:"video-" + key};
      }
      if (route.includes("/events?")) {
        const historical = route.includes("turn_id=" + photo.turn + "&");
        historyChecked ||= historical;
        return {events:verified && historical ? [receipt] : [],next_after:1};
      }
      assert.fail("Unexpected route " + route);
    },assert.fail);
    assert.ok(historyChecked);
    assert.deepEqual(uploads,[Buffer.from("matcha-slide-2.png"),...(verified ? [bytes] : [])]);
    assert.equal(admitted.session_id,scene.session);
    assert.match(admitted.message,/saved scene references as the exact visual base/);
    assert.equal(admitted.message.includes("already verified and attached as a separate packaging reference"),verified);
  }
});

test("a quoted video edit keeps the exact delivered clip and latest duration across follow-ups", async t => {
  if (spawnSync("ffmpeg", ["-version"]).error?.code === "ENOENT") return t.skip("FFmpeg is unavailable");
  const db=fixture(t);
  const render=(source,seconds)=>execFileSync("ffmpeg", [
    "-nostdin","-v","error","-f","lavfi","-i",source,"-t",seconds,"-c:v","mpeg4","-threads","1",
    "-movflags","frag_keyframe+empty_moov","-f","mp4","pipe:1",
  ]);
  const first=render("testsrc2=size=64x64:rate=12","2");
  const second=render("testsrc=size=64x64:rate=12","2");
  const trimmed=render("testsrc2=size=64x64:rate=12","1");
  const original="Make two 2-second MP4 clips with movement and the same bowl.";
  inbound(db,"clips",original);
  const source=markRunning(db,lookup(db,"clips"));
  const refs=["artifacts/first.mp4","artifacts/second.mp4"];
  const initial=async()=>finish("Clips",refs);
  initial.file=async route=>route.endsWith("first.mp4") ? first : second;
  await advance(db,source,initial,assert.fail);
  for (const [i,ref] of refs.entries())
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run("clip-"+i,"file:"+source.id+":"+ref);

  async function revise(id,text,receipt,expectedInput,name,outputRef,output) {
    inbound(db,id,text,{quotedReceipt:receipt});
    const task=lookup(db,id);
    assert.equal(task.session,source.session);
    const checksum=createHash("sha256").update(expectedInput).digest("hex");
    let admitted;
    const api=async (route,body)=>{
      if (route.includes("/requests/")) return {};
      if (route==="/api/permissions") return {};
      if (route.endsWith("/upload?sha256="+checksum)) {
        const file=body.get("file");
        assert.equal(file.name,name);
        assert.equal(file.type,"video/mp4");
        assert.deepEqual(Buffer.from(await file.arrayBuffer()),expectedInput);
        return {path:"inputs/"+name};
      }
      if (route==="/api/chat/stream") {
        admitted=body;
        return {turn_id:"render-"+id};
      }
      if (route.includes("/events?")) return finish("Finished",[outputRef]);
      assert.fail("Unexpected route "+route);
    };
    api.file=async()=>output;
    await advance(db,task,api,assert.fail);
    assert.deepEqual(admitted?.attachments,["inputs/"+name]);
    return lookup(db,id);
  }
  const firstEdit=await revise("shorten","Make it one second.","clip-1",second,"second.mp4","artifacts/shorter.mp4",trimmed);
  assert.equal(firstEdit.state,"success");

  const outdated=await revise("reframe","Keep the same modern bowl.","clip-0",first,"first.mp4","artifacts/outdated.mp4",first);
  assert.equal(outdated.state,"unverified");
  assert.match(outdated.progress,/2 seconds instead of 1/);
  assert.equal(db.prepare("SELECT count(*) n FROM result_files WHERE task=?").get(outdated.id).n,0);

  const still=await revise("try-again","Make it one second.","clip-0",first,"first.mp4","artifacts/preview.png",Buffer.from("placeholder image"));
  assert.equal(still.state,"unverified");
  assert.equal(db.prepare("SELECT count(*) n FROM result_files WHERE task=?").get(still.id).n,0);
  for (const text of ["What direction does it move?","Change the caption.","Actually, make a new slide."])
    assert.equal(videoRequest(text,original),"",text);
});

test("saved image uploads preserve order and accept an older host with the same multipart route", async t => {
  const db = fixture(t);
  const store = db.prepare("INSERT INTO result_bytes VALUES(?,?)");
  const images = ["résumé.png","same-content.png"].map(name => {
    const bytes = Buffer.from("archive " + name);
    const sha256 = createHash("sha256").update(bytes).digest("hex");
    store.run(sha256,bytes);
    return {name,mime:"image/png",size:bytes.length,sha256};
  });
  const received = [];
  const olderHost = async (route,form) => {
    assert.equal(route.split("?")[0],"/api/sessions/sample/upload");
    const file = form.get("file");
    assert.equal(file.type,"image/png");
    assert.equal(Buffer.from(await file.arrayBuffer()).toString(),"archive " + file.name);
    received.push(file.name);
    return {path:"inputs/" + received.length};
  };
  assert.deepEqual(await attachSavedImages(db,olderHost,"sample",images),{paths:["inputs/1","inputs/2"]});
  assert.deepEqual(received,images.map(image => image.name));
  assert.match((await attachSavedImages(db,assert.fail,"sample",[{...images[0],size:mediaLimit+1}])).problem,/16 MiB/);
  db.prepare("UPDATE result_bytes SET bytes=? WHERE hash=?").run(Buffer.from("bad"),images[0].sha256);
  assert.match((await attachSavedImages(db,assert.fail,"sample",images)).problem,/verify/);
});

test("an over-capacity carousel fails before rendering instead of editing a truncated set", async t => {
  const db = fixture(t);
  inbound(db,1,"Create nine slides for the First Pilot carousel");
  const original = markRunning(db,lookup(db,1));
  const slides = Array.from({length:9},(_,i) => "artifacts/" + i + ".png");
  const completed = async () => finish("The nine slides are ready.",slides);
  completed.file = async route => Buffer.from(route);
  await advance(db,original,completed,assert.fail);
  db.prepare("UPDATE outbox SET state='sent',receipt='full-carousel' WHERE id=?").run("result:" + original.id);

  inbound(db,2,"Animate these saved slides as one video.",{quotedReceipt:"full-carousel"});
  const revision = lookup(db,2);
  const api = async route => {
    if (route === "/api/permissions") return {};
    if (route.includes("/requests/")) throw Object.assign(Error("Not found"),{status:404});
    assert.fail("The editor should not start or receive a partial set: " + route);
  };
  await advance(db,revision,api,assert.fail);
  assert.equal(lookup(db,2).state,"failed");
  assert.match(lookup(db,2).progress,/eight images/);
});

test("a time correction keeps the appointment budget and party size and discards late results",async t => {
  const db=fixture(t);
  inbound(db,1,"Find an appointment for four under CAD 80, at 4:00");
  const old = markRunning(db,lookup(db,1));
  notice(db,"decision:"+old.id+":old","imessage","Old approval");
  db.prepare("UPDATE tasks SET decision=? WHERE id=?").run(JSON.stringify({action:"browser_click",approval_id:"old"}),old.id);
  db.prepare("INSERT INTO commands(id,task,kind,text) VALUES('queued-old-approval',?,'approval','approve')").run(old.id);
  let finishOld;
  const api = async () => await new Promise(resolve => { finishOld = resolve; });
  const interrupted = advance(db,old,api,assert.fail);
  inbound(db,2,"Actually, after 4:30");
  const next = lookup(db,2);
  assert.ok(next);
  assert.equal(next.session,old.session);
  assert.deepEqual(workContext(db,next.id).hard_constraints,{budget:"under CAD 80",party_size:"four",time:"after 4:30"});
  inbound(db,5,"Find an appointment for 4 guests under CAD 72");
  assert.equal(workContext(db,lookup(db,5).id).hard_constraints.party_size,"4");
  finishOld(finish("The old appointment is ready.",[]));
  await interrupted;
  assert.equal(lookup(db,1).state,"cancelled");
  assert.equal(db.prepare("SELECT state FROM commands WHERE id='queued-old-approval'").get().state,"failed");
  assert.equal(db.prepare("SELECT state FROM outbox WHERE id=?").get("decision:"+old.id+":old").state,"cancelled");
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id=?").get("result:"+old.id).n,0);
});

test("owner constraints apply once across same-topic updates, quoted revisions, and a restart", t => {
  const dir = mkdtempSync(path.join(tmpdir(),"kageha-constraint-history-"));
  t.after(() => rmSync(dir,{recursive:true,force:true}));
  const file = path.join(dir,"delivery.sqlite");
  const db = fixture(t,file);
  const deliver = (key,session,result) => {
    const {id} = lookup(db,key);
    db.prepare("UPDATE tasks SET state='success',session=?,turn=?,progress=? WHERE id=?")
      .run(session,key+"-turn",result,id);
    notice(db,"result:"+id,"imessage",result);
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(key+"-receipt","result:"+id);
    return lookup(db,key);
  };
  inbound(db,"east","/new Plan an East picnic for five people under CAD 120 at 3 pm");
  const east = deliver("east","east-session","Here’s the East picnic plan.");
  inbound(db,"west","/new Plan a West picnic for four people under CAD 80 at 4 pm");
  const west = deliver("west","west-session","Here’s the West picnic plan.");
  const eastTopic = {topicChoice:{work:east.id,label:"East picnic",reason:"named"}};
  inbound(db,"earlier","Two more guests joined. Increase the budget to CAD 130.",eastTopic);
  deliver("earlier","east-session","I updated the East plan.");

  inbound(db,"superseded","Make it a picnic for twenty people with a budget of CAD 900.",eastTopic);
  const retime = {quotedReceipt:"earlier-receipt"};
  inbound(db,"time","Actually, after 5 pm, keep everything else.",retime);
  const time = deliver("time","east-session","I updated the time.");
  const constraints = (db, key) => workContext(db,lookup(db,key).id).hard_constraints;
  assert.equal(lookup(db,"superseded").state,"cancelled");
  assert.deepEqual(constraints(db,"time"),{budget:"budget to CAD 130",party_size:"7",time:"after 5 pm"});

  const add = "Actually, two more guests joined. Keep everything else.";
  const quote = {quotedReceipt:"time-receipt"};
  const reply = inbound(db,"add",add,quote);
  const amended = deliver("add","east-session","I updated the party size.");
  assert.equal(amended.session,time.session);
  const expected = {budget:"budget to CAD 130",party_size:"9",time:"after 5 pm"};
  assert.deepEqual(constraints(db,"add"),expected);
  inbound(db,"read","What are the updated picnic constraints?",eastTopic);
  assert.deepEqual(constraints(db,"read"),expected);
  db.close();

  const reopened = fixture(t,file);
  assert.equal(inbound(reopened,"add",add,quote),reply);
  assert.equal(lookup(reopened,"add").id,amended.id);
  inbound(reopened,"read-reopened","What are the updated picnic constraints?",eastTopic);
  assert.equal(lookup(reopened,"read-reopened").session,east.session);
  assert.deepEqual(constraints(reopened,"read-reopened"),expected);
  assert.deepEqual(workContext(reopened,west.id).hard_constraints,
    {budget:"under CAD 80",party_size:"four",time:"at 4 pm"});
});

test("scheduled work, continuation copies, and quoted or generated replies do not change owner constraints", t => {
  const db = fixture(t);
  inbound(db,"root","Plan a picnic for five people under CAD 120 at 3 pm");
  const root = lookup(db,"root");
  const queue = (request,text,progress="") => Number(db.prepare(`INSERT INTO tasks(request,text,channel,state,progress)
    VALUES(?,?,'imessage','success',?)`).run(request,text,progress).lastInsertRowid);
  const update = "Two more guests joined.";
  linkTopicTurn(db,queue("original-owner-update",update),root.id,update);
  const scheduled = queue("watch-deferred","Move the picnic to after 9 pm with a budget of CAD 700.");
  linkScheduledWork(db,scheduled,root.id);
  const media = queue("media-continuation",update);
  linkTopicTurn(db,media,root.id,update);
  db.prepare("INSERT INTO personal_media_recovery(task,token,continuation) VALUES(?,?,?)").run(root.id,"fixture-media-token",media);
  const connector = queue("connector-continuation",update);
  linkTopicTurn(db,connector,root.id,update);
  db.prepare("INSERT INTO personal_connection_attempts(token,attempt,task) VALUES(?,1,?)").run("fixture-connector-token",connector);
  const quoted = "Could you remind me of the plan?\n> Picnic for ten people under CAD 800 at 8 pm.";
  const earlierReply = queue("owner-reads-plan",quoted,"Picnic for eleven people under CAD 900 at 9 pm.");
  linkTopicTurn(db,earlierReply,root.id,quoted);
  const followup = "What is our current picnic plan?";
  const read = queue("owner-reads-after-recovery",followup);
  linkTopicTurn(db,read,root.id,followup);
  assert.deepEqual(workContext(db,read).hard_constraints,{budget:"under CAD 120",party_size:"7",time:"at 3 pm"});
});

test("two background turns leave space for a status check and an ordinary question", async t => {
  const db = fixture(t);
  inbound(db,1,"Research restaurants for next month");
  inbound(db,2,"Create a holiday mood board");
  inbound(db,3,"Write a long report about matcha");
  inbound(db,4,"What is the capital of France?");
  assert.match(inbound(db,5,"Any news?"),/queued/i);
  const accepted = [];
  let sessions = 0;
  const api = async (route, request) => {
    if (route === "/api/sessions") return {session_id:"session-"+(++sessions)};
    if (route === "/api/permissions") return {};
    if (route.includes("/requests/")) throw Object.assign(Error("Not found"),{status:404});
    if (route === "/api/chat/stream") {
      accepted.push(request);
      return {turn_id:"turn-"+accepted.length};
    }
    if (route.includes("/events?")) return {events:[]};
    assert.fail(route);
  };
  const tick = worker(db,api,assert.fail,{});
  tick();
  await waitFor(() => accepted.length===3);
  assert.deepEqual(accepted.map(value => value.message).sort(),[
    "Create a holiday mood board","Research restaurants for next month","What is the capital of France?",
  ]);
  assert.equal(new Set(accepted.map(value=>value.session_id)).size,3);
  assert.equal(lookup(db,3).state,"queued");
  assert.ok(accepted.every(value => value.personal_context.revision===1));
});

test("known iMessage model and publication lookups never ask the language model to guess",async t => {
  const db=fixture(t);
  inbound(db,1,"What model are you using?");
  const catalog = async route => {
    assert.equal(route,"/api/models");
    return {default_model:"ready-model",all:[{id:"ready-model",ready:true}]};
  };
  await advance(db,lookup(db,1),catalog,assert.fail);
  assert.match(lookup(db,1).progress,/ready-model/);
  inbound(db,2,"I published it check");
  await advance(db,lookup(db,2),assert.fail,assert.fail);
  assert.equal(lookup(db,2).state,"unverified");
  inbound(db,3,"https://www.instagram.com/p/synthetic/");
  await advance(db,lookup(db,3),assert.fail,assert.fail,{
    verifyInstagram:async ({link}) => ({permalink:link}),
  });
  assert.equal(lookup(db,3).state,"success");
  assert.match(lookup(db,3).progress,/verified/);
});

test("the configured iMessage fallback is admitted if the primary is unavailable",async t => {
  const db=fixture(t);
  inbound(db,1,"Create a sample flier");
  let admitted;
  const api = async (route,payload) => {
    if(route==="/api/sessions") return {session_id:"sample"};
    if(route==="/api/permissions") return {};
    if(route==="/api/models") return {all:[{id:"primary",ready:false},{id:"fallback",ready:true}]};
    if(route.includes("/requests/")) throw Object.assign(Error("Missing"),{status:404});
    if(route==="/api/chat/stream") { admitted=payload; return {turn_id:"fallback-turn"}; }
    if(route.includes("/events?")) return finish("Sample flier is ready to review.",[]);
    assert.fail(route);
  };
  await advance(db,lookup(db,1),api,assert.fail,{channelModels:["primary","fallback"]});
  assert.equal(admitted.model,"fallback");
  assert.equal(admitted.personal_context.objective,"Create a sample flier");
  assert.equal(lookup(db,1).state,"success");
});

test("communication defaults require three tasks, respect explicit overrides and can be removed",t => {
  const db=fixture(t);
  learnPreference(db,1,"Use bullet points");
  learnPreference(db,1,"Use bullet points");
  learnPreference(db,2,"Use bullet points");
  assert.deepEqual(readPreferences(db),[]);
  learnPreference(db,3,"Use bullet points");
  assert.deepEqual(readPreferences(db),[{key:"format",value:"bullets",origin:"learned",source:{kind:"tasks",ids:[3,2,1]}}]);
  inbound(db,1,"From now on, keep your reply short");
  for(let n=4;n<7;n++) learnPreference(db,n,"Use bullet points");
  assert.equal(readPreferences(db)[0].value,"brief");
  setPreference(db,"format","detailed");
  assert.equal(readPreferences(db)[0].source.kind,"desk");
  assert.throws(() => setPreference(db,"budget","100"),/supported/);
  removePreference(db,"format");
  for(let n=7;n<10;n++) learnPreference(db,n,"Use bullet points");
  assert.deepEqual(readPreferences(db),[]);
});

test("a neighboring channel and an old proposal receive no authority from an ordinary reply",t => {
  const db=fixture(t,":memory:",true);
  inbound(db,1,"Create the newsletter images");
  const task=markRunning(db,lookup(db,1));
  assert.match(receive(db,{id:"wa-self:1",channel:"whatsapp",text:"/files #"+task.id}),/don’t have/);
  db.prepare("UPDATE tasks SET state='waiting',decision=? WHERE id=?").run(JSON.stringify({action:"browser_click",approval_id:"confirm"}),task.id);
  inbound(db,2,"Go ahead");
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
});

test("ordinary follow-ups reuse the delivered answer, even after the conversation changes topics", t => {
  const db = fixture(t);
  const complete = (n, request, session, answer) => {
    inbound(db,n,request);
    const { id } = lookup(db,n);
    db.prepare("UPDATE tasks SET session=?,state='success',progress=? WHERE id=?").run(session,answer,id);
    notice(db,"result:"+id,"imessage",answer);
    db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+id);
  };
  complete(1,"Give me the Ramayana story for Karthik","ramayana","Here is the story of the Ramayana.");
  complete(2,"Create a storybook about why Rama went to the forest","storybook","Here is the animated storybook.");
  inbound(db,3,"How can we make it more interactive");
  assert.equal(lookup(db,3).session,"storybook");
  assert.equal(workContext(db,lookup(db,3).id).objective,"Create a storybook about why Rama went to the forest");

  complete(4,"Ramayana story that you sent","ramayana","Would you like me to tell it again? I can retell it. 📖");
  assert.equal(workContext(db,lookup(db,4).id).objective,"Give me the Ramayana story for Karthik");
  inbound(db,5,"Yes, please");
  assert.equal(lookup(db,5).session,"ramayana");
  assert.match(workContext(db,lookup(db,5).id).next_step,/tell it again/);

  complete(6,"Do facial analysis","photo","Here is what I can see in your photo.");
  inbound(db,7,"Match it with bareandfair.ca products");
  assert.equal(lookup(db,7).session,"photo");
  inbound(db,8,"What is the capital of France?");
  assert.equal(lookup(db,8).session,null);
});

test("unquoted storybook additions recover the original file through detached replies and failed revisions", t => {
  const db = fixture(t);
  const complete = (n, text, session, answer, state="success") => {
    inbound(db,n,text);
    const { id } = lookup(db,n);
    db.prepare("UPDATE tasks SET session=?,state=?,progress=? WHERE id=?").run(session,state,answer,id);
    notice(db,"result:"+id,"imessage",answer);
    db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+id);
    return id;
  };
  complete("earlier","Tell me a short bedtime story","retelling","Here is the story.");
  const objective = "Create an animated Ramayana book about why Rama went to the forest for an eight-year-old";
  const firstBook = complete("first-book",objective,"first-book","Here is the first animated storybook.");
  db.prepare("INSERT INTO personal_final(task,refs,verification) VALUES(?,?,'verified')")
    .run(firstBook,JSON.stringify(["workspace/outputs/older-rama.html"]));
  const book = complete(1,objective,"storybook","Here is the animated storybook.");
  db.prepare("INSERT INTO personal_final(task,refs,verification) VALUES(?,?,'verified')")
    .run(book,JSON.stringify(["workspace/outputs/rama.html"]));
  // Reproduce a historical gateway that ran these in detached sessions.
  configureContinuity(db,false);
  complete(2,"How can we make it more interactive","detached","What would you like to make more interactive?");
  complete(3,"Ramayana story that you sent","other","Would you like the story again?");
  configureContinuity(db,"imessage");
  inbound(db,4,"Ramayana story that you sent");
  assert.equal(lookup(db,4).session,"storybook");
  complete(5,"Please finish it directly in this workspace. Keep the controls usable without JavaScript.",
    "storybook","An action has an unconfirmed outcome.","error");
  inbound(db,6,"Can we add more stories");
  const next = lookup(db,6);
  assert.equal(next.session,"storybook");
  const context = workContext(db,next.id);
  assert.match(context.objective,/Rama went to the forest for an eight-year-old/);
  assert.deepEqual(context.files,["workspace/outputs/rama.html"]);
  assert.ok(context.corrections.some(correction => correction.includes("without JavaScript")));
  assert.doesNotMatch(context.next_step || "",/unconfirmed outcome/);
  complete(7,"Draft Instagram Stories about a sale","instagram","Here are the Instagram Stories.");
  const reply = inbound(db,8,"Can we add more stories");
  assert.match(reply,/Which one should I update/);
  assert.equal(lookup(db,8),undefined);
});

test("a Linq inline reply can point to the owner's original request instead of a result receipt", t => {
  const db = fixture(t);
  inbound(db,1,"Create an animated Rama storybook");
  const original = markRunning(db,lookup(db,1));
  db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(original.id);
  inbound(db,2,"Tell me a matcha recipe");
  inbound(db,3,"Can you make it more interactive? Please send me the updated version.",{quotedReceipt:"1"});
  const revision = lookup(db,3);
  assert.equal(revision.session,original.session);
  assert.equal(workContext(db,revision.id).objective,"Create an animated Rama storybook");
});

test("the same conversation keeps five ordered files on a journal from before rollout", async t => {
  const db=fixture(t,":memory:",false);
  inbound(db,1,"Create five slides for the holiday carousel");
  const task=markRunning(db,lookup(db,1));
  const refs=[3,4,5,2,1].map(n=>"artifacts/slide-"+n+".png");
  const response=finish(refs.map(ref=>"[Slide]("+ref+")").join("\n")+"\nCaption: The matcha date",
    ["artifacts/draft.png",...refs.toSorted()]);
  const api=async()=>response;
  api.file=async route=>Buffer.from(route);
  await advance(db,task,api,assert.fail);
  const initial=db.prepare("SELECT count(*) AS n FROM result_files WHERE task=?").get(task.id).n;
  assert.equal(initial,6);
  inbound(db,2,"Give me in chat");
  assert.ok(lookup(db,2));
  assert.equal(db.prepare("SELECT count(*) AS n FROM result_requests").get().n,0);
  db.prepare("UPDATE tasks SET state='cancelled' WHERE id=?").run(lookup(db,2).id);
  configureContinuity(db,"imessage");
  inbound(db,3,"Give me in chat");
  assert.equal(lookup(db,3),undefined);
  const readOnly=async route=>{
    assert.match(route,/\/events\?/);
    return response;
  };
  const tick=worker(db,readOnly,assert.fail,{});
  tick();
  await waitFor(()=>db.prepare("SELECT state FROM result_requests WHERE id='linq:3'").get()?.state==="done");
  const attachments=db.prepare("SELECT file FROM result_delivery WHERE id GLOB 'resend:linq:3:*' ORDER BY rowid").all();
  assert.deepEqual(attachments.map(row=>row.file),refs.map(ref=>task.id+":"+ref));
  assert.equal(db.prepare("SELECT text FROM outbox WHERE id='caption:linq:3'").get().text,"The matcha date");
  t.diagnostic("Legacy route created one new model turn request and no resend. Candidate recovered five files with zero model calls.");
});

test("the completion journal never claims a five-slide result when the fifth file is missing",async t=>{
  const db=fixture(t);
  inbound(db,1,"Create five slides for the holiday carousel");
  const task=markRunning(db,lookup(db,1));
  const refs=[1,2,3,4,5].map(n=>"artifacts/slide-"+n+".png");
  const api=async()=>finish("Here are all five slides.\n"+refs.map(ref=>"[Slide]("+ref+")").join("\n"),refs);
  api.file=async route=>{
    if(route.endsWith("slide-5.png")) throw Object.assign(Error("Missing"),{status:404});
    return Buffer.from(route);
  };
  await advance(db,task,api,assert.fail);
  assert.equal(lookup(db,1).state,"unverified");
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id GLOB ?").get("file:"+task.id+":*").n,0);
  assert.match(lookup(db,1).progress,/couldn’t verify/);
});

test("a scheduled check attaches to its task revision and retires when that revision changes", t => {
  const db=fixture(t);
  inbound(db,1,"Find an appointment for four under CAD 80, at 4:00");
  const task=lookup(db,1);
  db.prepare("UPDATE tasks SET state='success',session='appointment',turn='original' WHERE id=?").run(task.id);
  watch(db,"task:"+task.id+":follow","Check whether availability changed",100,0,"imessage");
  runDue(db,100);
  runDue(db,100);
  const scheduled=db.prepare("SELECT * FROM tasks WHERE request LIKE 'watch-%'").all();
  assert.equal(scheduled.length,1);
  assert.equal(workContext(db,scheduled[0].id).objective,task.text);
  inbound(db,2,"Actually, after 4:30");
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(scheduled[0].id).state,"cancelled");
});

test("a scheduled storefront check does not send owner photo constraints", async t => {
  const db = fixture(t);
  inbound(db,"owner-storefront","Find the official tin photo for SKU BLUE-42.");
  const owner = lookup(db,"owner-storefront");
  db.prepare("UPDATE tasks SET state='success',session='storefront',turn='original' WHERE id=?").run(owner.id);
  watch(db,"task:" + owner.id + ":follow","Find the official tin photo for SKU BLUE-42 and check whether it changed.",100,0,"imessage");
  runDue(db,100);
  const scheduled = db.prepare("SELECT * FROM tasks WHERE request LIKE 'watch-%'").get();
  assert.equal(workContext(db,scheduled.id).objective,owner.text);

  let admission;
  const api = async (route, data) => {
    if (route === "/api/sessions") return {session_id:"scheduled-storefront"};
    if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
    if (route === "/api/permissions") return {};
    if (route === "/api/chat/stream") {
      admission = data;
      return {turn_id:"scheduled"};
    }
    assert.match(route,/\/events\?turn_id=scheduled/);
    return finish("The image is unchanged.",[]);
  };
  await advance(db,scheduled,api);
  assert.equal(admission.client_request_id,scheduled.request);
  assert.equal(admission.personal_context.objective,owner.text);
  assert.equal(Object.hasOwn(admission.personal_context,"storefront_sku"),false);
  assert.equal(Object.hasOwn(admission.personal_context,"storefront_subject"),false);
  assert.equal(Object.hasOwn(admission.personal_context,"storefront_lookup"),false);
});

test("iMessage repair feedback follows the delivered storybook and keeps its file context", t => {
  const db = fixture(t);
  inbound(db, "book", "Create an animated storybook explaining why Rama goes to the forest.");
  const original = markRunning(db,lookup(db,"book"));
  db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(original.id);
  db.prepare("INSERT INTO result_files VALUES(?,?,?,?,?,NULL)")
    .run("book",original.id,"rama.html","text/html","book-hash");
  db.prepare("INSERT INTO personal_final(task,refs,caption,verification) VALUES(?,?,?,?)")
    .run(original.id,JSON.stringify(["workspace/outputs/rama.html"]),"Animated storybook","verified");
  notice(db,"result:"+original.id,"imessage","Read the storybook and tap Next.");
  db.prepare("UPDATE outbox SET state='delivered',receipt='delivered-story' WHERE id=?").run("result:"+original.id);
  const screenshot = {id:"screen",name:"screenshot.png",mime:"image/png",bytes:Buffer.from("fixture screenshot")};
  inbound(db, "broken", "Not able to click on next", {document:screenshot});
  const repair = lookup(db,"broken");
  assert.equal(repair.session,original.session);
  assert.equal(workContext(db,repair.id).revision,2);
  assert.deepEqual(workContext(db,repair.id).files,["workspace/outputs/rama.html"]);
  inbound(db,"new-link","Can you fix that and send me new link");
  const followup = lookup(db,"new-link");
  assert.equal(followup.session,original.session);
  assert.equal(lookup(db,"broken").state,"cancelled");
  assert.equal(workContext(db,followup.id).revision,3);
  assert.deepEqual(workContext(db,followup.id).corrections,["Not able to click on next"]);
  assert.deepEqual(workContext(db,followup.id).files,["workspace/outputs/rama.html"]);
});

test("clarification refers to the latest delivered explanation and a quote takes precedence", t => {
  const db=fixture(t);
  const sendResult = (key,text) => {
    inbound(db,key,text);
    const task=markRunning(db,lookup(db,key));
    db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(task.id);
    notice(db,"result:"+task.id,"imessage","A completed explanation.");
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(key,"result:"+task.id);
    return task;
  };
  const earlier=sendResult("cells","Explain stained cells.");
  const later=sendResult("stars","Explain visible stars.");
  inbound(db,"visual","I don't follow. Show me with one simple picture.");
  assert.equal(lookup(db,"visual").session,later.session);
  inbound(db,"quoted","Can you fix that and send me new link",{quotedReceipt:"cells"});
  assert.equal(lookup(db,"quoted").session,earlier.session);
  const future=inbound(db,"unknown","Not able to click on next");
  assert.match(future,/Which file or page/);
  assert.equal(lookup(db,"unknown"),undefined);
});

test("an iMessage picture follow-up reuses the explanation and freezes unboxed drawings as native images", async t => {
  const db = fixture(t);
  inbound(db,"sample","Explain the 12 leaves I checked, four of which had spots.");
  const previous = markRunning(db,lookup(db,"sample"));
  db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(previous.id);
  notice(db,"result:"+previous.id,"imessage","Four of the 12 leaves had spots.");
  // A follow-up can arrive before the carrier receipt has cleared the queue.
  inbound(db,"picture","Now show me that as one simple picture.");
  const task = markRunning(db,lookup(db,"picture"));
  assert.equal(task.session,previous.session);
  const reply = [
    "Leaves checked (12)",
    "● ● ● ●  ○ ○ ○ ○",
    "○ ○ ○ ○",
    "",
    "● = spotted, ○ = clear",
    "",
    "Caption: Four of the 12 leaves checked had spots.",
  ].join("\n");
  const api = async () => finish(reply,[]);
  for (let attempt=0;attempt<2;attempt++) {
    await advance(db,task,api,null,{hosted:{origin:"https://example.test",token:"fixture"}});
  }
  const files = db.prepare(`SELECT f.mime,f.hash,b.bytes FROM result_delivery d JOIN result_files f ON f.id=d.file
    JOIN result_bytes b USING(hash) WHERE f.task=?`).all(task.id);
  assert.equal(files.length,1);
  assert.equal(files[0].mime,"image/png");
  assert.equal(Buffer.from(files[0].bytes).subarray(0,8).toString("hex"),"89504e470d0a1a0a");
  assert.equal(files[0].hash,createHash("sha256").update(files[0].bytes).digest("hex"));
  assert.deepEqual(JSON.parse(db.prepare("SELECT refs FROM personal_final WHERE task=?").get(task.id).refs),["diagrams/picture.png"]);
  assert.equal(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text,
    "Four of the 12 leaves checked had spots.\n\nOpen your private Kageha task:\n" +
      "https://example.test/workspace/?session=sample&turn=turn-2&workItem=turn-2&focus=result");

  inbound(db,"new-picture","Draw a picture of a lighthouse.");
  assert.equal(lookup(db,"new-picture").session,null);
  const missing = markRunning(db,lookup(db,"new-picture"));
  await advance(db,missing,async () => finish("Here’s the lighthouse picture.",[]),null);
  assert.equal(lookup(db,"new-picture").state,"unverified");
  assert.equal(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+missing.id).text,
    "I couldn’t make an image to attach in iMessage.");
});

test("image intent requires an attachment only when the planned action is due", () => {
  for (const request of [
    "When I say “Go”, attach the original product image.",
    "Attach the original product image after I approve the plan.",
    "Attach the original product image. For now, confirm the plan and wait.",
  ]) {
    assert.equal(wantsPicture(request),false,request);
    assert.equal(wantsPicture(request,{afterApproval:true}),true,request);
  }
  assert.equal(wantsPicture("Please show me a picture now."),true);
  assert.equal(wantsPicture("Attach an image now, and wait for my approval before posting it publicly."),true);
  const splitRequest = "Attach the silver photo now. When I say Go, attach the black photo.";
  assert.equal(wantsPicture(splitRequest),true);
  assert.equal(wantsPicture(splitRequest,{afterApproval:true}),true);
  assert.equal(wantsPicture("When I say Go, send a text-only summary.",{afterApproval:true}),false);
});

test("iMessage confirms a future image request and requires a file after Go", async t => {
  const source = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAACXBIWXMAAAPoAAAD6AG1e1JrAAAAEUlEQVQImWMwj041j05lgFAAGloD3Z/oc7EAAAAASUVORK5CYII=", "base64");
  const product = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAACXBIWXMAAAPoAAAD6AG1e1JrAAAAEUlEQVQImWMQ9rES9rFigFAAEC4CZV9hFyMAAAAASUVORK5CYII=", "base64");
  const instruction = "When I say Go, find the official listing for SKU BLUE-42 using the attached product photo. Attach just that original product image. For now, confirm the plan and wait.";
  const confirmation = "When you say Go, I’ll find the matching listing and send its original product image.";
  const imagePath = "artifacts/official-product.png";
  const wantsAttachmentInPrompt = /Deliver an image attachment in iMessage/;

  for (const resultType of ["verified image delivered", "missing image stays unverified", "rate limit keeps the useful partial answer"]) {
    await t.test(resultType, async t => {
      const withOutput = resultType === "verified image delivered";
      const limited = resultType === "rate limit keeps the useful partial answer";
      const db = fixture(t);
      const requests = [];
      const plan = () => lookup(db,"image-plan");
      const execute = () => lookup(db,"image-go");
      const work = task => db.prepare("SELECT work FROM personal_work_runs WHERE task=?").get(task.id)?.work;
      const result = task => db.prepare("SELECT text FROM outbox WHERE id=?").get("result:" + task.id)?.text;
      const outputs = task => db.prepare(`SELECT f.mime,b.bytes FROM result_delivery d JOIN result_files f ON f.id=d.file
        JOIN result_bytes b USING(hash) WHERE f.task=?`).all(task.id);
      const api = async (route,data) => {
        if (route === "/api/sessions") return {session_id:"storefront"};
        if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
        if (route === "/api/permissions") return {};
        if (route === "/api/sessions/storefront/upload") {
          const file = data.get("file");
          assert.equal(file.name,"supplied-product.png");
          assert.equal(file.type,"image/png");
          assert.deepEqual(Buffer.from(await file.arrayBuffer()),source);
          return {path:"inputs/supplied-product.png"};
        }
        if (route === "/api/chat/stream") {
          requests.push(data);
          return {turn_id:requests.length === 1 ? "planning" : "execution"};
        }
        if (route.includes("/events?turn_id=planning")) return finish(confirmation,[]);
        assert.match(route,/\/events\?turn_id=execution/);
        if (limited) {
          const page = finish("I found the exact product page and kept the preview.",[]);
          page.events[0].payload.storefront_limit = {host:"shop.example",resource:"page",retry_after_seconds:90};
          return page;
        }
        return withOutput ? finish("Here’s the original product image.\n\nVerified deliverables\n\n- `artifacts/obsolete-product.png`\n- `" + imagePath + "`",[imagePath])
          : finish("I found the product listing.",[]);
      };
      api.file = async route => {
        assert.equal(route,"/api/sessions/storefront/files/" + imagePath);
        return product;
      };

      inbound(db,"image-plan",instruction,{document:{name:"supplied-product.png",mime:"image/png",bytes:source}});
      await advance(db,plan(),api);
      assert.equal(plan().state,"success");
      assert.deepEqual(requests[0].attachments,["inputs/supplied-product.png"]);
      assert.equal(requests[0].personal_context.storefront_sku,"BLUE-42");
      assert.doesNotMatch(requests[0].message,wantsAttachmentInPrompt);
      assert.equal(result(plan()),confirmation);
      assert.deepEqual(outputs(plan()),[]);
      db.prepare("UPDATE outbox SET state='delivered',receipt='plan-receipt' WHERE id=?").run("result:" + plan().id);

      inbound(db,"image-go","Go",{quotedReceipt:"plan-receipt"});
      assert.equal(execute().session,plan().session);
      assert.ok(work(plan()));
      assert.equal(work(execute()),work(plan()));
      await advance(db,execute(),api);
      assert.equal(requests.length,2);
      assert.equal(requests[1].session_id,requests[0].session_id);
      assert.equal(requests[1].personal_context.storefront_sku,"BLUE-42");
      assert.match(requests[1].message,wantsAttachmentInPrompt);
      assert.equal(execute().state,withOutput ? "success" : "unverified");
      assert.deepEqual(outputs(execute()).map(({mime,bytes})=>[mime,Buffer.from(bytes)]),withOutput ? [["image/png",product]] : []);
      if (withOutput) {
        assert.match(result(execute()),/artifacts\/official-product\.png/);
        assert.doesNotMatch(result(execute()),/obsolete-product/);
      }
      if (limited) {
        assert.match(result(execute()),/found the exact product page and kept the preview/);
        assert.match(result(execute()),/official storefront is limiting requests/);
        assert.doesNotMatch(result(execute()),/couldn’t make an image/);
      }
    });
  }
});

test("Go binds only the explicit SKU and subject from the latest storefront image plan", async t => {
  const original = "When I say Go, find the official Kageha Signature Ceremonial tin photo for SKU BLUE-42. For now, confirm the plan and wait.";
  const cases = [
    ["a revised SKU replaces the original", "Actually, use SKU BLACK-73 for the official product photo. Wait for my go-ahead.", "BLACK-73"],
    ["a revision without a SKU clears the original", "Actually, use the charcoal variant for the official product photo. Wait for my go-ahead."],
    ["distinct SKU mentions are ambiguous", "Actually, compare SKU BLACK-73 and SKU GRAY-60 for the official product photo. Wait for my go-ahead."],
    ["a SKU and subject mentioned only in a quote are ignored", "Actually, use the charcoal variant for the official product photo. Wait for my go-ahead.\n  > Find the official tin photo for SKU GREEN-11."],
    ["the latest explicit subject replaces the original", "Actually, find the official photo of the bamboo whisk. Wait for my go-ahead.", undefined, "whisk"],
  ];
  for (const [name, correction, expectedSku, expectedSubject] of cases) {
    await t.test(name, async t => {
      const db = fixture(t);
      const admissions = [];
      const api = async (route,data) => {
        if (route === "/api/sessions") return {session_id:"storefront"};
        if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
        if (route === "/api/permissions") return {};
        if (route === "/api/chat/stream") {
          admissions.push(data);
          return {turn_id:"storefront-" + admissions.length};
        }
        assert.match(route,/\/events\?turn_id=storefront-[123]/);
        return admissions.length < 3 ? finish("I’ll use this plan when you say Go.",[]) : {events:[]};
      };

      for (const [id,text] of [["opening-plan",original],["corrected-plan",correction]]) {
        inbound(db,id,text);
        const admitted = lookup(db,id);
        assert.ok(admitted);
        await advance(db,admitted,api);
        assert.equal(lookup(db,id).state,"success");
        db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:" + admitted.id);
      }
      inbound(db,"sku-go","Go");
      const execution = lookup(db,"sku-go");
      assert.ok(execution);
      await advance(db,execution,api);
      assert.equal(admissions.length,3);
      assert.deepEqual(admissions.map(({session_id})=>session_id),["storefront","storefront","storefront"]);
      const runs = db.prepare("SELECT work,revision FROM personal_work_runs ORDER BY task").all();
      assert.deepEqual(runs.map(row=>row.work),Array(3).fill(lookup(db,"opening-plan").id));
      assert.deepEqual(runs.map(row=>row.revision),[1,2,3]);
      assert.equal(admissions[0].personal_context.storefront_sku,"BLUE-42");
      assert.equal(admissions[0].personal_context.storefront_subject,"tin");
      for (const {personal_context: context} of admissions.slice(1)) {
        assert.equal(context.objective,original);
        assert.equal(Object.hasOwn(context,"storefront_sku"),expectedSku !== undefined);
        assert.equal(context.storefront_sku,expectedSku);
        assert.equal(Object.hasOwn(context,"storefront_subject"),expectedSubject !== undefined);
        assert.equal(context.storefront_subject,expectedSubject);
      }
    });
  }
});

test("Personal only pins an explicit single subject for an official photo request", async t => {
  const cases = [
    ["official whisk image", "Find the official Kageha bamboo whisk photo from https://kageha.ca/.", "whisk"],
    ["photo of a named tin", "Attach the official photo of the Kageha Signature Ceremonial tin.", "tin"],
    ["an explicit box subject", "Please find the official image showing the box.", "box"],
    ["an official generic image with an unrelated tin reference", "Find the official Kageha Signature Ceremonial product photo. Keep the tin beside the bowl.", undefined],
    ["a choice before the image noun", "Find the official tin or bamboo whisk photo.", undefined],
    ["a combined subject after the image noun", "Find the official photo of the tin and the whisk.", undefined],
    ["a comma-separated list", "Find the official photo of the tin, bamboo whisk, and box.", undefined],
    ["two named photo actions", "Find the official tin photo from Kageha and attach the whisk photo.", undefined],
    ["separate subject requests", "Find the official tin photo. Attach the whisk photo, too.", undefined],
    ["a negated subject", "Find the official product photo, not the tin photo.", undefined],
    ["a superseded request in the text", "Earlier I asked you to find the official tin photo. Now find the official product photo.", undefined],
    ["a request quoted from another conversation", "Find the official product photo.\n> Earlier plan. Find the official tin photo.", undefined],
    ["an official mention outside the photo clause", "Check the official catalog details. Attach the tin photo for a personal collage.", undefined],
    ["text-only research", "Research where to find the official tin photo.", undefined],
    ["the photo describes a requested web page", "Find the official product page that includes the photo of the tin.", undefined],
    ["a deferred question about finding a photo", "When I say Go, find where to view the official Kageha Signature Ceremonial tin photo. For now, confirm the plan and wait.", undefined,true],
    ["a filename", "Find the official image of tin.jpg.", undefined],
    ["a non-storefront photo", "Attach the tin photo for the holiday carousel.", undefined],
  ];
  for (const [name,text,expected,deferredTextLookup] of cases) {
    await t.test(name, async t => {
      const db = fixture(t);
      inbound(db,"photo",text);
      let admission;
      const api = async (route,data) => {
        if (route === "/api/sessions") return {session_id:"storefront"};
        if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
        if (route === "/api/permissions") return {};
        if (route === "/api/chat/stream") {
          admission = data;
          return {turn_id:"storefront"};
        }
        assert.match(route,/\/events\?turn_id=storefront/);
        return deferredTextLookup ? finish("I’ll wait for you to say Go.",[]) : {events:[]};
      };
      const task = lookup(db,"photo");
      await advance(db,task,api,assert.fail);
      assert.equal(Object.hasOwn(admission.personal_context,"storefront_subject"),expected !== undefined);
      assert.equal(admission.personal_context.storefront_subject,expected);
      if (deferredTextLookup) {
        db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:" + task.id);
        assert.match(inbound(db,"go","Go"),/Which plan should I continue/);
        assert.equal(lookup(db,"go"),undefined);
      }
    });
  }
});

test("iMessage attaches the verified native product page to the exact delivered photo", async t => {
  const source = "https://kageha.ca/products/signature-ceremonial-matcha";
  const product = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAACXBIWXMAAAPoAAAD6AG1e1JrAAAAEUlEQVQImWMQ9rES9rFigFAAEC4CZV9hFyMAAAAASUVORK5CYII=", "base64");
  const hash = createHash("sha256").update(product).digest("hex");
  const otherHash = "a".repeat(64);
  const pathFor = digest => "workspace/outputs/official-product-" + digest + ".png";
  const ref = pathFor(hash);
  const cases = [
    ["source omitted", {}, true],
    ["same clickable source already present", {answer:"[Official matcha listing](" + source + ")"}, true],
    ["different query does not replace the exact product page", {answer:"See " + source + "?variant=old."}, true],
    ["file contents do not match the receipt", {bytes:Buffer.from("changed image bytes")}, false],
    ["receipt points at a different artifact", {receipt:{artifact_path:pathFor(otherHash)}}, false],
    ["receipt digest does not match the file", {receipt:{sha256:otherHash}}, false],
    ["provenance digest does not match the file", {provenance:{sha256:otherHash}}, false],
    ["receipt belongs to a different turn", {turn:"unrelated-turn"}, false],
    ["receipt came from a different tool", {card:{name:"web_fetch"}}, false],
    ["receipt records a failed tool action", {card:{status:"failed"}}, false],
    ["receipts with credentials cannot add a source", {provenance:{product_page:"https://user@kageha.ca/products/signature-ceremonial-matcha"}}, false],
    ["receipts with an insecure page cannot add a source", {provenance:{product_page:source.replace("https:","http:")}}, false],
    ["same-turn receipt on an earlier page survives restart", {earlier:true}, true],
  ];
  for (const [name,options,sourceExpected] of cases) {
    await t.test(name, async t => {
      let db;
      let journalPath;
      if (options.earlier) {
        const dir = mkdtempSync(path.join(tmpdir(),"kageha-photo-"));
        t.after(() => rmSync(dir,{recursive:true,force:true}));
        journalPath = path.join(dir,"delivery.sqlite");
        db = fixture(t,journalPath);
      } else db = fixture(t);
      inbound(db,"photo","Attach the official matcha product photo and link to its listing.");
      const task = markRunning(db,lookup(db,"photo"));
      const receipt = {
        artifact_path:ref,sha256:hash,...options.receipt,
        provenance:{sha256:hash,product_page:source,...options.provenance},
      };
      const card = {kind:"tool_card",sequence:7,turn_id:options.turn || task.turn,tool_card:{
        name:"retrieve_storefront_image",status:"done",result_preview:JSON.stringify(receipt),...options.card}};
      const calls = [];
      let restarted = false;
      const api = async route => {
        const query = new URL(route,"http://native.example").searchParams;
        assert.equal(query.get("turn_id"),task.turn);
        const cursor = Number(query.get("after_sequence"));
        calls.push(cursor);
        const completion = finish(options.answer || "Here’s the official matcha photo.",[ref]);
        if (!options.earlier) return {...completion,events:[card,...completion.events]};
        if (!restarted) return {events:[card],next_after:7};
        if (cursor === 7) return completion;
        if (cursor === 0) return {events:[],next_after:3,has_more:true};
        assert.equal(cursor,3);
        return {events:[card],next_after:7,has_more:true};
      };
      api.file = async route => {
        assert.equal(route,"/api/sessions/" + task.session + "/files/" + ref);
        return options.bytes || product;
      };
      await advance(db,task,api,assert.fail);
      if (options.earlier) {
        assert.equal(lookup(db,"photo").cursor,7);
        db.close();
        db = fixture(t,journalPath);
        restarted = true;
        await advance(db,lookup(db,"photo"),api,assert.fail);
      }
      assert.equal(lookup(db,"photo").state,"success");
      const text = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:" + task.id).text;
      const urls = (text.match(/https?:\/\/[^\s]+/g) || []).map(url=>url.replace(/[.,]$/,""));
      assert.equal(urls.filter(url=>url === source).length,Number(sourceExpected));
      const addedSource = sourceExpected && !options.answer?.includes("(" + source + ")");
      assert.equal(text.includes("Official product page\n" + source),addedSource);
      assert.deepEqual(calls,options.earlier ? [0,7,0,3] : [0]);
      const delivered = db.prepare("SELECT hash FROM result_files WHERE id=?").get(task.id + ":" + ref);
      assert.equal(delivered.hash,createHash("sha256").update(options.bytes || product).digest("hex"));
    });
  }
});

const exactLookupPlan = "For the holiday matcha carousel, when I say Go, find the official photo of the “Signature Ceremonial” matcha tin on https://kageha.ca/. " +
  "Attach one unedited photo and give me the exact link where it’s published. " +
  "Keep the approved preview and the saved final slides unchanged. For now, confirm the plan and wait.";
const exactLookup = {product_url:"https://kageha.ca/",expected_product:"Signature Ceremonial",expected_image_subject:"tin"};

test("native official-photo lookup only accepts the complete single-photo owner contract", async t => {
  assert.deepEqual(officialPhotoLookup(exactLookupPlan),exactLookup);
  const skuPlan = exactLookupPlan.replace("tin on","tin (SKU BLACK-73) on")
    .replace("one unedited photo and give me the exact link where it’s published","one original photo. Include the exact product-page link");
  assert.deepEqual(officialPhotoLookup(skuPlan),{...exactLookup,expected_sku:"BLACK-73"});
  for (const [reason,text] of [
    ["no deferred approval",exactLookupPlan.replace("when I say Go, ","")],
    ["approximate title",exactLookupPlan.replace("“Signature Ceremonial”","Signature Ceremonial")],
    ["generic product photo",exactLookupPlan.replace(" matcha tin","")],
    ["multiple subjects",exactLookupPlan.replace("matcha tin","matcha tin and whisk")],
    ["negative subject",exactLookupPlan.replace("matcha tin","not the matcha tin")],
    ["extra product constraint",exactLookupPlan.replace("matcha tin","red matcha tin")],
    ["mixed task",exactLookupPlan + " Also tell me which bowl suits the preview."],
    ["extra approval",exactLookupPlan + " Ask first if you find a photo."],
    ["visual edit",exactLookupPlan.replace("Keep the approved preview and the saved final slides unchanged.","Edit the approved preview to add the tin.")],
    ["image label condition",exactLookupPlan + " Look for a photo labeled “Back of the tin.”"],
    ["multiple photos",exactLookupPlan.replace("one unedited photo","two unedited photos")],
    ["no source delivery",exactLookupPlan.replace(" and give me the exact link where it’s published","")],
    ["unknown source",exactLookupPlan.replace("https://kageha.ca/","the storefront we discussed")],
    ["second source",exactLookupPlan.replace("https://kageha.ca/","https://kageha.ca/ or https://matcha.example/")],
    ["HTTP",exactLookupPlan.replace("https://kageha.ca/","http://kageha.ca/")],
    ["credentials",exactLookupPlan.replace("https://kageha.ca/","https://user@kageha.ca/")],
    ["local name",exactLookupPlan.replace("https://kageha.ca/","https://kageha.internal/")],
    ["raw IP",exactLookupPlan.replace("https://kageha.ca/","https://127.0.0.1/")],
    ["unusual port",exactLookupPlan.replace("https://kageha.ca/","https://kageha.ca:8443/")],
    ["fragment",exactLookupPlan.replace("https://kageha.ca/","https://kageha.ca/#hero")],
    ["quoted instructions",exactLookupPlan + "\n> Edit the preview after you finish."],
  ]) {
    await t.test(reason,()=>assert.equal(officialPhotoLookup(text),null));
  }
});

test("Go executes a later one-photo plan and leaves the exact final slides available", async t => {
  const original = "Create three slides for the holiday matcha carousel.";
  const slideRefs = [1,2,3].map(n => "artifacts/final-slide-" + n + ".png");
  const productRef = "artifacts/signature-ceremonial.png";
  const product = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAACXBIWXMAAAPoAAAD6AG1e1JrAAAAEUlEQVQImWMQ9rES9rFigFAAEC4CZV9hFyMAAAAASUVORK5CYII=", "base64");
  const plan = "For the holiday matcha carousel, when I say Go, find the official Kageha Signature Ceremonial Matcha tin photo from https://kageha.ca/ for SKU BLACK-73. " +
    "Look for the image labeled “Kageha Signature Ceremonial Matcha”. Attach one unedited photo and give me the exact link where it’s published. " +
    "Keep the approved preview and the saved final slides unchanged. For now, confirm the plan and wait.";
  for (const [name,refs,quoted,ownerPlan = plan,expectedLookup,planAttachment] of [
    ["bare Go sends one photo after a same-topic answer", [productRef], false],
    ["quoting the active plan still requires its image", [], true],
    ["bare Go rejects multiple photos when the owner asked for one", [productRef,"artifacts/extra.png"], false],
    ["pure deferred find of the official tin photo still runs and preserves prior slides", [productRef], false,
      plan.replace("Attach one unedited photo and give me", "Give me")],
    ["exact later plan enters native official-photo lookup only on Go", [productRef], false,exactLookupPlan,exactLookup],
    ["a mixed plan stays on ordinary native conversation", [productRef], false,
      exactLookupPlan + " Also tell me which bowl suits the preview."],
    ["a plan with a new attachment stays on ordinary native conversation", [productRef], false,
      exactLookupPlan,undefined,{name:"another-reference.png",mime:"image/png",bytes:product}],
  ]) {
    await t.test(name, async t => {
      const db = fixture(t);
      const ownerPhone = "+16045550109";
      const cfg = {ownerPhone,hosted:{instance:"http://127.0.0.1:9",origin:"https://desk.example.test",
        token:"local-fixture-token-only-never-used"}};
      const hosted = hostedDesk(db,cfg,assert.fail);
      const admissions = [];
      let completion;
      let sessions = 0;
      const api = async (route,data) => {
        if (route === "/api/sessions") return {session_id:"storefront-" + ++sessions};
        if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
        if (route === "/api/permissions") return {};
        if (route.includes("/upload")) return {path:"inputs/" + data.get("file").name};
        if (route === "/api/chat/stream") {
          admissions.push(data);
          return {turn_id:"turn-" + admissions.length};
        }
        assert.match(route,/\/events\?turn_id=turn-/);
        return completion;
      };
      api.file = async route => route.includes("/final-slide-") ? Buffer.from(path.basename(route)) : product;
      const confirm = (id,receipt) => {
        assert.ok(hosted.outbox().messages.some(message => message.id === id));
        assert.equal(hosted.allowDelivery(id).allowed,true);
        hosted.messageReceipt({id,receipt,state:"sent"});
        hosted.messageReceipt({id,receipt,state:"delivered"});
        assert.equal(db.prepare("SELECT state FROM outbox WHERE id=?").get(id)?.state,"delivered");
      };
      const deliver = async (id,message,files = [],offered = true) => {
        completion = finish(message,files);
        await advance(db,lookup(db,id),api,assert.fail);
        const task = lookup(db,id);
        if (offered) {
          confirm("result:" + task.id,id + "-receipt");
          for (const {id} of db.prepare("SELECT id FROM outbox WHERE id GLOB ?").all("file:" + task.id + ":*"))
            confirm(id,id + "-receipt");
        }
        return task;
      };
      const label = "Holiday matcha";
      inbound(db,"slides",original,{topicChoice:{work:null,label,reason:"new"}});
      const slides = await deliver("slides","Here are the final slides.",slideRefs);
      const sameTopic = {topicChoice:{work:slides.id,label,reason:"classified"}};
      assert.match(inbound(db,"completed-slides-go","Go"),/Which plan/);
      assert.equal(lookup(db,"completed-slides-go"),undefined);

      inbound(db,"old-plan",plan.replace("BLACK-73","BLUE-42"),sameTopic);
      const olderPlan = await deliver("old-plan","Plan: I’ll send the photo for BLUE-42 after you say Go.");
      assert.equal(workContext(db,olderPlan.id).revision,1);
      assert.equal(admissions.at(-1).attachments,undefined);
      assert.equal(Object.hasOwn(admissions.at(-1).personal_context,"storefront_lookup"),false);
      inbound(db,"photo-plan",ownerPlan,{...sameTopic,document:planAttachment});
      const currentPlan = await deliver("photo-plan","Plan: I’ll send the photo for BLACK-73 after you say Go.",[],false);
      assert.equal(workContext(db,currentPlan.id).revision,1);
      assert.deepEqual(admissions.at(-1).attachments,planAttachment ? ["inputs/" + planAttachment.name] : undefined);
      assert.equal(Object.hasOwn(admissions.at(-1).personal_context,"storefront_lookup"),false);
      assert.match(inbound(db,"stale-quote","Go",{quotedReceipt:"old-plan-receipt"}),/Which plan/);
      assert.equal(lookup(db,"stale-quote"),undefined);
      assert.match(inbound(db,"early-go","Go"),/latest plan confirmation/);
      assert.equal(lookup(db,"early-go"),undefined);
      confirm("result:" + currentPlan.id,"photo-plan-receipt");
      inbound(db,"side-answer","Why did the official photo for SKU OTHER-60 show a whisk in the old palette?",sameTopic);
      await deliver("side-answer","The old palette matched the lighting.");
      assert.equal(Object.hasOwn(admissions.at(-1).personal_context,"storefront_subject"),false);
      assert.equal(Object.hasOwn(admissions.at(-1).personal_context,"storefront_lookup"),false);
      if (expectedLookup) {
        inbound(db,"research","Use subagents to research");
        await deliver("research","The existing preview uses a light bowl.");
        assert.equal(admissions.at(-1).personal_context.read_only_research,true);
        assert.equal(Object.hasOwn(admissions.at(-1).personal_context,"storefront_lookup"),false);
      }

      inbound(db,"go","Go",quoted ? {quotedReceipt:"photo-plan-receipt"} : {});
      assert.ok(lookup(db,"go"));
      const execution = await deliver("go","I found the official product listing.",refs);
      const admission = admissions.at(-1);
      assert.equal(admission.session_id,slides.session);
      assert.equal(workContext(db,execution.id).revision,1);
      assert.equal(admission.personal_context.objective,original);
      assert.equal(admission.personal_context.storefront_sku,ownerPlan.includes("BLACK-73") ? "BLACK-73" : undefined);
      assert.equal(admission.personal_context.storefront_subject,"tin");
      assert.deepEqual(admission.personal_context.storefront_lookup,expectedLookup);
      assert.ok(admission.message.includes(ownerPlan));
      assert.match(admission.message,/Deliver an image attachment in iMessage/);
      assert.equal(admission.attachments,undefined);
      const verified = refs.length === 1;
      assert.equal(execution.state,verified ? "success" : "unverified");
      const outputs = db.prepare(`SELECT f.id,b.bytes FROM result_delivery d JOIN result_files f ON f.id=d.file
        JOIN result_bytes b USING(hash) WHERE f.task=?`).all(execution.id);
      assert.deepEqual(outputs.map(({id,bytes})=>[id,Buffer.from(bytes)]),verified ? [[execution.id + ":" + productRef,product]] : []);

      inbound(db,"duplicate-go","Go");
      assert.equal(lookup(db,"duplicate-go"),undefined);
      const resend = await hosted.inbox({id:"resend",sender:ownerPhone,text:"Give me the final slides",sentAt:new Date().toISOString()});
      assert.match(resend.reply,/send the saved final slides/);
      assert.equal(lookup(db,"resend"),undefined);
      const request = db.prepare("SELECT task,state FROM result_requests WHERE id='linq:resend'");
      assert.equal(request.get().task,slides.id);
      worker(db,() => assert.fail("Resend must use frozen files"),assert.fail,{})();
      await waitFor(() => request.get()?.state === "done");
      const replay = db.prepare(`SELECT f.id,b.bytes FROM result_delivery d JOIN result_files f ON f.id=d.file
        JOIN result_bytes b USING(hash) WHERE d.id GLOB 'resend:linq:resend:*' ORDER BY d.rowid`).all();
      assert.deepEqual(replay.map(({id,bytes})=>[id,Buffer.from(bytes)]),
        slideRefs.map(ref=>[slides.id + ":" + ref,Buffer.from(path.basename(ref))]));

      inbound(db,"other","Research the mileage policy.",{topicChoice:{work:null,label:"Travel policy",reason:"new"}});
      await deliver("other","Here is the company’s mileage policy.");
      assert.match(inbound(db,"unrelated-go","Go"),/Which plan/);
      assert.equal(lookup(db,"unrelated-go"),undefined);

      if (verified) {
        inbound(db,"actual-slide-revision","When I say Go, remake the final slides with a blue bowl. Keep the approved preview unchanged. " +
          "For now, confirm the plan and wait.",{quotedReceipt:"slides-receipt"});
        assert.equal(workContext(db,lookup(db,"actual-slide-revision").id).revision,2);
      }
    });
  }
});

test("a named storybook and a booking both continue across the owner's paired channels", t => {
  const db = fixture(t,":memory:",true);
  const sendResult = (key, text, file) => {
    inbound(db,key,text);
    const task=lookup(db,key);
    db.prepare("UPDATE tasks SET session=?,state='success' WHERE id=?").run(key,task.id);
    if (file) db.prepare("INSERT INTO personal_final(task,refs,verification) VALUES(?,?,'verified')").run(task.id,JSON.stringify([file]));
    notice(db,"result:"+task.id,"imessage",text);
    db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+task.id);
    return task;
  };
  sendResult("story","Tell me a story about Rama");
  sendResult("book","Create a Rama storybook explaining the forest journey","rama.html");
  sendResult("leaf","Explain the new tea leaves");
  receive(db,{id:"wa-self:extend",channel:"whatsapp",text:"Can you make the Rama storybook more interactive?"});
  const revision=db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("wa-self:extend"));
  assert.equal(revision.channel,"whatsapp");
  assert.equal(revision.session,"book");
  assert.equal(workContext(db,revision.id).objective,"Create a Rama storybook explaining the forest journey");
  assert.deepEqual(workContext(db,revision.id).files,["rama.html"]);
  inbound(db,"more","Can we add more stories?");
  assert.equal(lookup(db,"more").session,"book");

  inbound(db,"orto","Book a table for four at Orto");
  const booking=markRunning(db,lookup(db,"orto"));
  receive(db,{id:"wa-self:time",channel:"whatsapp",text:"7:30 please"});
  const command=db.prepare("SELECT task,kind,text FROM commands WHERE id=?").get("wa-self:time");
  assert.deepEqual({...command},{task:booking.id,kind:"booking_time",text:"Preferred time: 7:30 please"});
  assert.equal(db.prepare("SELECT 1 FROM tasks WHERE request=?").get(requestId("wa-self:time")),undefined);
});

test("carousel text outlines, text follow-ups, failed turns and relative topic constraints behave cleanly", async t => {
  const db = fixture(t);
  inbound(db, "outline", "Make a 5 slide Instagram carousel text outline for Leaf & Ember. No image generation.");
  const outline = markRunning(db, lookup(db, "outline"));
  await advance(db, outline, async () => finish("1. Steep slow.\n2. Sip warm.", []), assert.fail);
  assert.equal(lookup(db, "outline").state, "success");
  assert.match(lookup(db, "outline").progress, /Steep slow/);

  inbound(db, "slides", "Create 5 slides for the matcha carousel");
  const root = markRunning(db, lookup(db, "slides"));
  const refs = [1, 2, 3, 4, 5].map(n => "artifacts/slide-" + n + ".png");
  const okApi = async () => finish(refs.map(r => "[Slide](" + r + ")").join("\n"), refs);
  okApi.file = async r => Buffer.from(r);
  await advance(db, root, okApi, assert.fail);
  assert.equal(lookup(db, "slides").state, "success");

  // Follow-up text question in the same topic must not be overwritten by 5-slide file verification.
  const qRow = db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
    .run(requestId("linq:q"), "Why did you pick that headline for slide 2?", "imessage", root.session);
  const qId = Number(qRow.lastInsertRowid);
  linkTopicTurn(db, qId, root.id, "Why did you pick that headline for slide 2?");
  const qTask = markRunning(db, db.prepare("SELECT * FROM tasks WHERE id=?").get(qId));
  await advance(db, qTask, async () => finish("Because it highlights the ceremonial harvest.", []), assert.fail);
  assert.equal(db.prepare("SELECT state,progress FROM tasks WHERE id=?").get(qId).state, "success");
  assert.match(db.prepare("SELECT progress FROM tasks WHERE id=?").get(qId).progress, /ceremonial harvest/);

  // A failed turn in a 5-slide topic keeps the failure message rather than claiming missing files.
  const fRow = db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
    .run(requestId("linq:f"), "Try again", "imessage", root.session);
  const fId = Number(fRow.lastInsertRowid);
  linkTopicTurn(db, fId, root.id, "Try again");
  const fTask = markRunning(db, db.prepare("SELECT * FROM tasks WHERE id=?").get(fId));
  await advance(db, fTask, async () => ({
    events: [{ kind: "done", payload: { status: "failed", failure_code: "provider_throttled", message: "" } }],
    next_after: 5,
  }), assert.fail);
  assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(fId).state, "failed");
  assert.match(db.prepare("SELECT progress FROM tasks WHERE id=?").get(fId).progress, /temporary limit/);

  // Relative party-size updates inside a topic update hard_constraints; narrative "stops at 4:15" does not.
  inbound(db, "hike1", "I’m planning a Cascade Hike trip for 5 people, leaving at 7 AM, budget $75.");
  const hike1 = lookup(db, "hike1");
  const hike2Row = db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
    .run(requestId("linq:hike2"), "Two more friends joined. Same budget.", "imessage", "hike-sess");
  const hike2Id = Number(hike2Row.lastInsertRowid);
  linkTopicTurn(db, hike2Id, hike1.id, "Two more friends joined. Same budget.");
  const hike3Row = db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
    .run(requestId("linq:hike3"), "What is the snack budget per person?", "imessage", "hike-sess");
  const hike3Id = Number(hike3Row.lastInsertRowid);
  linkTopicTurn(db, hike3Id, hike1.id, "What is the snack budget per person?");
  assert.deepEqual(workContext(db, hike3Id).hard_constraints, { budget: "budget $75", party_size: "7", time: "at 7 AM" });

  inbound(db, "story", "A pocket watch stops at 4:15 in Harbor Clock.");
  assert.equal(workContext(db, lookup(db, "story").id).hard_constraints.time, undefined);

  // "Remember that I prefer bullet points" and "increase the budget to $180" work natively.
  assert.equal(inbound(db, "pref", "Remember that I prefer bullet points"), "Got it. I’ll use that as your default.");
  assert.deepEqual(readPreferences(db).map(p => [p.key, p.value]), [["format", "bullets"]]);
  const hike4Row = db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
    .run(requestId("linq:hike4"), "Increase the budget to $180.", "imessage", "hike-sess");
  const hike4Id = Number(hike4Row.lastInsertRowid);
  linkTopicTurn(db, hike4Id, hike1.id, "Increase the budget to $180.");
  const hike5Row = db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
    .run(requestId("linq:hike5"), "How much per person?", "imessage", "hike-sess");
  const hike5Id = Number(hike5Row.lastInsertRowid);
  linkTopicTurn(db, hike5Id, hike1.id, "How much per person?");
  assert.equal(workContext(db, hike5Id).hard_constraints.budget, "budget to $180");

  // Clean phone formatting: no internal MCP/blocked boilerplate and no duplicate task-ack + result bubble.
  assert.equal(approvalQuestion("mcp_123", "Use MCP tool zoho_status on server zoho-mail"), "May I run “zoho status” in Zoho Mail?");
  assert.equal(
    phoneCompletion("Gmail isn’t connected.\n\nBlocked: A required prerequisite needs your input. Review the blocked tool and resolve its access or control request.", "unverified"),
    "Gmail isn’t connected.",
  );
  inbound(db, "dup", "Quick follow-up");
  const dup = markRunning(db, lookup(db, "dup"));
  await advance(db, dup, async () => ({ events: [{ kind: "assistant_narrative", payload: { text: "Total is 121.75." } }] }), assert.fail);
  db.prepare("UPDATE outbox SET state='sent' WHERE id=?").run("task-ack:" + dup.id);
  await advance(db, dup, async () => finish("Total is 121.75.", []), assert.fail);
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id=?").get("result:" + dup.id).n, 0);
});

test("plugin_install approvals are concise on the phone and one-shot reminders deliver directly via runDue", t => {
  const db = fixture(t);
  const pkg = JSON.stringify({
    name: "google-drive",
    skills: [{ id: "s1" }, { id: "s2" }],
    apps: [],
    mcpServers: [{ id: "drive" }],
  });
  assert.equal(
    approvalQuestion("plugin_install", "Install the inspected plugin package and supported components: " + pkg),
    "May I install the “google-drive” plugin (2 skills, 1 MCP server)? Open your desk for full details.",
  );
  const skillPkg = JSON.stringify({
    name: "pdf-helper",
    source: "https://github.com/openai/skills/tree/main/skills/.curated/pdf-helper",
    files: [{ path: "SKILL.md", bytes: 400 }, { path: "scripts/run.py", bytes: 120 }],
    required_runtimes: ["python"],
  });
  assert.equal(
    approvalQuestion("skill_install", "Install the inspected skill package: " + skillPkg),
    "May I install the “pdf-helper” skill from github.com (2 files, uses python)?",
  );

  watch(db, "rem:1", "Please remind me to stretch and drink water", 100, 0, "imessage");
  watch(db, "chk:1", "Check whether availability changed", 100, 0, "imessage");
  runDue(db, 100);
  assert.equal(
    db.prepare("SELECT text FROM outbox WHERE id=?").get("watch:rem:1:100")?.text,
    "Reminder to stretch and drink water",
  );
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks WHERE request LIKE 'watch-%'").get().n, 1);
  assert.equal(
    db.prepare("SELECT text FROM tasks WHERE request LIKE 'watch-%'").get()?.text,
    "Check whether availability changed",
  );
});
