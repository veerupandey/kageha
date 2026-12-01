import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { bindVisualPlan, configureContinuity, linkTopicTurn, linkWork, recordFinal, revisionForSavedSlides, savedMotionImages, savedRevisionImages, videoContext, workRun } from "./continuity.mjs";
import { queueResults } from "./results.mjs";
import { bindTopicSession, topicReceiver } from "./topic-routing.mjs";
import { advance } from "./runtime.mjs";

const session = "fictional-motion-session";
const channel = "imessage";
const version = contents => createHash("sha256").update(contents).digest("hex");

function scenario(t) {
  const db=journal(":memory:");
  configureContinuity(db,channel);
  t.after(()=>db.close());
  const get=id=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const brief="Create three final slides called Cedar Market Carousel.";
  receive(db,{id:"linq:brief",channel,text:brief,topicChoice:{label:"Cedar Market Carousel",work:null,reason:"new"}});
  const work=get("brief").id;
  const add=(id,text,taskSession=session,fromWork=work)=>{
    const task=Number(db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
      .run(requestId("linq:"+id),text,channel,taskSession).lastInsertRowid);
    linkTopicTurn(db,task,fromWork,text);
    return get(id);
  };
  const complete=(task,outputs,reply)=>{
    const files=outputs.map(([name,content,mime="image/png"])=>({
      name,bytes:Buffer.from(content),hash:version(content),mime,ref:"artifacts/"+name,
    }));
    db.prepare("UPDATE tasks SET state='success',session=?,turn=?,progress=? WHERE id=?")
      .run(task.session || session,"fixture-turn-"+task.id,reply,task.id);
    recordFinal(db,task.id,{files,caption:null,evidence:[]},"verified");
    queueResults(db,task.id,channel,files,"file:"+task.id,{},notice);
    return files.map(file=>task.id+":"+file.ref);
  };
  const slides=complete(get("brief"),[["scene-c.png","first"],["scene-a.png","second"],["scene-b.png","third"]],"Here are the final slides.");
  const tinTask=add("tin","Get the official product packaging reference.");
  const [tin]=complete(tinTask,[["official-product-"+version("tin")+".jpg","tin","image/jpeg"]],"Here is the verified official image.");
  return {db,work,add,complete,slides,tin,tinTask};
}

test("motion treats the current carousel and the newer product image as different references",t=>{
  const {db,add,slides,tin,tinTask}=scenario(t);
  const planned=add("natural","Make a moving MP4 video from the saved slides.");
  assert.equal(savedRevisionImages(db,planned,session).images[0].sha256,version("tin"));
  assert.deepEqual(savedMotionImages(db,planned,session,planned.text).images.map(file=>file.id),slides);
  for (const [word,index] of [["first",0],["2nd",1],["third of our",2]]) {
    const request="Make a moving video from the "+word+" saved final slide.";
    assert.deepEqual(savedMotionImages(db,planned,session,request).images.map(file=>file.id),[slides[index]]);
  }
  const ambiguous=savedMotionImages(db,planned,session,"Make a moving video using the exact approved preview.");
  assert.deepEqual(ambiguous.images,[]);
  assert.match(ambiguous.problem,/reply to the scene image/i);
  assert.match(savedMotionImages(db,planned,session,"Make a moving video from the first or third saved final slide.").problem,/which saved scene/i);
  assert.deepEqual(savedMotionImages(db,planned,session,"Make a moving video from the first and third saved final slides.").images.map(file=>file.id),[slides[0],slides[2]]);

  db.prepare("INSERT INTO personal_revision_sources VALUES(?,?)").run(planned.id,tinTask.id);
  db.prepare("INSERT INTO personal_revision_images VALUES(?,?)").run(planned.id,tin);
  const quoted=savedMotionImages(db,planned,session,"Make a moving video from the third saved final slide.");
  assert.deepEqual(quoted.images.map(file=>file.id),[tin]);
  assert.equal(quoted.images[0].sourceTask,tinTask.id);
  assert.match(savedMotionImages(db,planned,"a-different-native-session",planned.text).problem,/couldn’t verify/i);
});

test("motion selects exact ordered positions beyond the third saved slide", t=>{
  const {db,add,complete}=scenario(t);
  const carousel=add("full-carousel","Revise the saved final slides into eight slides.");
  const photos=Array.from({length:8},(_,index)=>[`scene-${index+1}.png`,`scene ${index+1}`]);
  const packaging=["official-product-"+version("packaging")+".jpg","packaging","image/jpeg"];
  const note=["description.txt","export note","text/plain"];
  const manifest=complete(carousel,[...photos.slice(0,2),packaging,note,...photos.slice(2)],"Here are the eight final slides.");
  const slides=manifest.filter(id=>!id.endsWith(".txt") && !id.endsWith(".jpg"));
  const cases=[
    ["the fourth saved final slide",[4]], ["the fifth saved final slide",[5]],
    ["the sixth saved final slide",[6]], ["the seventh saved final slide",[7]], ["the eighth saved final slide",[8]],
    ["the 4th saved final slide",[4]], ["the last saved final slide",[8]], ["saved final slide 4",[4]],
    ["slide #4",[4]], ["slides 5 and 4",[5,4]], ["slide 5 and slide 4",[5,4]],
    ["slides 4, 6, and 8",[4,6,8]], ["slides 5 through 8",[5,6,7,8]], ["slides 6–4",[6,5,4]], ["slides 4-6",[4,5,6]],
    ["all eight saved final slides",[1,2,3,4,5,6,7,8]],
  ];
  for (const [source,positions] of cases) {
    const request="Make a moving video from "+source+".";
    const task=add(`motion-${source}`,request);
    const result=savedMotionImages(db,task,session,request);
    assert.equal(result.problem,undefined,source);
    assert.deepEqual(result.images.map(file=>file.id),positions.map(position=>slides[position-1]),source);
  }
  for (const source of ["slide 0","slide -1","slide 4.5","slides 2-4-6","slides 4 and 9","the ninth saved final slide","slides 4 or 6"]) {
    const request="Make a moving video from "+source+".";
    const result=savedMotionImages(db,add(`invalid-${source}`,request),session,request);
    assert.deepEqual(result.images,[],source);
    assert.match(result.problem,/saved scene/i,source);
  }
  const beforeSide="Make a moving video from slide 4. Keep the second saved final slide unchanged.";
  assert.deepEqual(savedMotionImages(db,add("incidental",beforeSide),session,beforeSide).images.map(file=>file.id),[slides[3]]);

  db.prepare("DELETE FROM result_files WHERE id=?").run(slides[1]);
  const missing="Make a moving video from slides 2 and 4.";
  assert.match(savedMotionImages(db,add("missing-slot",missing),session,missing).problem,/saved scene/i);
  const later="Make a moving video from slide 4.";
  assert.deepEqual(savedMotionImages(db,add("known-later-slot",later),session,later).images.map(file=>file.id),[slides[3]]);
});

test("a numbered motion follow-up admits only its selected prior scene files", async t=>{
  const {db,work,add,complete}=scenario(t);
  bindTopicSession(db,work,session);
  const carousel=add("numbered-carousel","Revise the saved final carousel into five slides.");
  complete(carousel,Array.from({length:5},(_,index)=>[`numbered-${index+1}.png`,`selected scene ${index+1}`]),"Here are the five final slides.");
  notice(db,"result:"+carousel.id,channel,"Here are the five final slides.");
  db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run("result:"+carousel.id);
  const inbound=topicReceiver(db,{personalContinuity:channel,personalTopicRouting:channel},()=>assert.fail("Named project should bypass classification"),receive);
  const instruction="Back to Cedar Market Carousel. Make a video from slides 5 and 4.";
  await inbound({id:"linq:numbered-request",channel,text:instruction});
  const task=db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:numbered-request"));
  assert.equal(task.session,session);
  assert.equal(workRun(db,task.id).id,work);
  const expected=["selected scene 5","selected scene 4"].map(text=>Buffer.from(text));
  const uploads=[];
  let admission;
  await advance(db,task,async (route,body)=>{
    if (route.includes("/requests/")) throw Object.assign(Error("No prior admission"),{status:404});
    if (route === "/api/permissions") return {};
    const upload = /^\/api\/sessions\/([^/]+)\/upload\?sha256=(.+)$/.exec(route);
    if (upload) {
      assert.equal(upload[1],session);
      const file = body.get("file");
      const bytes = Buffer.from(await file.arrayBuffer());
      assert.equal(upload[2],version(bytes));
      uploads.push(bytes);
      return {path:"inputs/"+file.name};
    }
    if (route === "/api/chat/stream") {
      admission=body;
      return {turn_id:"numbered-turn"};
    }
    if (route.includes("/events?")) return {events:[]};
    assert.fail("Unexpected motion request: "+route);
  },assert.fail);
  assert.deepEqual(uploads,expected);
  assert.deepEqual(admission.attachments,["inputs/numbered-5.png","inputs/numbered-4.png"]);
  assert.match(admission.message,/exact visual base for the video, in this order/);
  assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id GLOB 'decision:*'").get().n,0);
});

test("a result pin cannot substitute a newer carousel when its scene files are missing", t=>{
  const {db,work,add,complete,slides}=scenario(t);
  const later=add("newer-scenes","Revise the saved final slides with a new setup.");
  const newest=complete(later,[["newer-first.png","new first"],["newer-second.png","new second"]],"Here are the revised final slides.");
  const textOnly=add("commentary","Describe the setup in a sentence.");
  complete(textOnly,[],"The slides use a dark background.");
  const request="Make a video from the saved final slides.";
  const target=add("pin-frozen-source",request);
  const pin=db.prepare("INSERT INTO personal_revision_sources VALUES(?,?)");
  pin.run(target.id,work);
  const resolve=()=>savedMotionImages(db,target,session,request);
  assert.deepEqual(resolve().images.map(image=>image.id),slides);

  db.prepare("DELETE FROM result_bytes WHERE hash=?").run(version("first"));
  assert.match(resolve().problem,/saved scene/i);
  db.prepare("DELETE FROM result_files WHERE id=?").run(slides[0]);
  assert.match(resolve().problem,/saved scene/i);
  assert.deepEqual(resolve().images,[]);
  db.prepare("DELETE FROM result_files WHERE task=?").run(work);
  assert.match(resolve().problem,/saved scene/i);
  assert.deepEqual(resolve().images,[]);

  const unpinned=add("pin-text-anchor",request);
  pin.run(unpinned.id,textOnly.id);
  assert.deepEqual(savedMotionImages(db,unpinned,session,request).images.map(image=>image.id),newest);
});

test("motion skips photo-only plans and refuses an unavailable ordinal in the latest scene set",t=>{
  const {db,add,complete,slides}=scenario(t);
  const version2=add("later-scene","Revise the saved final slides.");
  const v2=complete(version2,[["official-product-"+"0".repeat(64)+".png","latest one"],["new-slide.png","latest two"]],"Here are the final slides.");
  const plan=add("product-plan","When I say Go, find the exact official \"Cedar Ceremonial\" tin photo from https://example.test. Send one unedited photo and the product-page link. For now, confirm the plan and wait.");
  const execution=add("go","Go");
  bindVisualPlan(db,execution.id,plan.id);
  complete(execution,[["plain-packshot.jpg","later tin","image/jpeg"]],"Here is the photo.");
  const intended=add("video","Make a moving video using the saved slides.");
  assert.deepEqual(savedMotionImages(db,intended,session,intended.text).images.map(file=>file.id),v2);
  const third=savedMotionImages(db,intended,session,"Create a moving video from the third saved final slide.");
  assert.deepEqual(third.images,[]);
  assert.match(third.problem,/couldn’t verify/i);
  assert.notEqual(slides[2],v2[1]);

  const preview=add("preview","Render the approved scene preview. Use the official Cedar Ceremonial tin photo from https://example.test for the packaging.");
  const currentPreview=complete(preview,[["scene-preview.png","approved scene"]],"Here is the approved scene preview.");
  const one=add("use-preview","Make a moving video using the approved preview.");
  assert.deepEqual(savedMotionImages(db,one,session,one.text).images.map(file=>file.id),currentPreview);
});

test("a standalone packaging update resumes the selected scene and keeps a quoted product separate", async t=>{
  const {db,work,add,complete,slides,tin,tinTask}=scenario(t);
  bindTopicSession(db,work,session);
  const motion = add("motion","Make a five-second moving MP4 from the second saved final slide. Use the official tin photo from tea.example.test.");
  complete(motion,[["video.mp4","rendered clip","video/mp4"]],"Here is the saved clip.");
  let classifications = 0;
  const inbound = topicReceiver(db,{personalContinuity:channel,personalTopicRouting:channel},async ()=>{
    classifications++;
    return null;
  },receive);
  const get = key=>db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+key));
  const send = (key,text,quotedReceipt)=>inbound({id:"linq:"+key,channel,text,quotedReceipt});
  const say = "Use the tin photo from tea.example.test.";
  await send("focused-packaging",say);
  const direct = get("focused-packaging");
  assert.equal(direct.session,session);
  assert.equal(workRun(db,direct.id).id,work);
  const request = videoContext(db,direct,workRun(db,direct.id).objective).request;
  assert.match(request,/second saved final slide/);
  assert.deepEqual(savedMotionImages(db,direct,session,request).images.map(file=>file.id),[slides[1]]);

  const delivered = (file, receipt)=>{
    const row = db.prepare("SELECT id FROM result_delivery WHERE file=?").get(file);
    assert(row);
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(receipt,row.id);
  };
  delivered(tin,"delivered-tin");
  await send("quoted-product","Use the tin photo you already have.","delivered-tin");
  const product = get("quoted-product");
  assert.equal(workRun(db,product.id).id,work);
  const productPin = db.prepare(`SELECT s.source,i.file FROM personal_revision_sources s JOIN personal_revision_images i
    USING(task) WHERE task=?`).get(product.id);
  assert.deepEqual({...productPin},{source:tinTask.id,file:tin});
  const inherited = videoContext(db,product,workRun(db,product.id).objective).request;
  assert.match(inherited,/second saved final slide/);
  assert.deepEqual(savedMotionImages(db,product,session,inherited,{ignorePinnedProduct:true}).images.map(file=>file.id),[slides[1]]);

  delivered(slides[2],"delivered-scene");
  await send("quoted-scene","Use the tin photo you already have.","delivered-scene");
  const scene = get("quoted-scene");
  const pinned = videoContext(db,scene,workRun(db,scene.id).objective).request;
  assert.match(pinned,/second saved final slide/);
  assert.deepEqual(savedMotionImages(db,scene,session,pinned,{ignorePinnedProduct:true}).images.map(file=>file.id),[slides[2]]);
  assert.equal(classifications,0);
});

test("packaging shorthand does not start an unrelated project’s video or revive one past a newer still",async t=>{
  const {db,work,add,complete}=scenario(t);
  bindTopicSession(db,work,session);
  const motion = add("motion","Make a five-second moving MP4 from the first saved final slide using the verified tin.");
  complete(motion,[["video.mp4","rendered clip","video/mp4"]],"Here is the saved clip.");
  const still = add("still","Change the composition.");
  complete(still,[["new-still.png","new composition"]],"Here is the new composition.");
  const phrase = "Use the tin photo you already have.";
  const correction = add("correction",phrase);
  assert.equal(videoContext(db,correction,workRun(db,correction.id).objective).request,"");

  let classifications=0;
  const inbound = topicReceiver(db,{personalContinuity:channel,personalTopicRouting:channel},async ()=>{
    classifications++;
    return null;
  },receive);
  await inbound({id:"linq:other",channel,text:"/new Sketch a floor plan for the lobby"});
  const other = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:other"));
  bindTopicSession(db,other.id,"different-native-session");
  await inbound({id:"linq:unrelated",channel,text:phrase});
  const unrelated = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:unrelated"));
  assert(unrelated);
  assert.notEqual(workRun(db,unrelated.id).id,other.id);
  assert.equal(videoContext(db,unrelated,workRun(db,unrelated.id).objective).request,"");
  assert.equal(classifications,1);
});

test("motion-only revisions keep the saved final slides available without bypassing slide replacements", async t=>{
  const animation = "Make a five-second moving MP4 video from the first saved final slide. Make one continuous, centered 4–5% camera push-in on the exact slide. Use the verified tin already saved. ";
  const retention = "Keep the same bowl, framing, and original slides unchanged.";
  const scenarios = [
    {name:"confirmed derivative with an older failed resend", instruction:animation + retention, olderResend:true, expected:1},
    {name:"packaging follow-up", instruction:animation + retention, packaging:true, expected:1},
    {name:"motion and an explicit slide edit", instruction:animation + retention + " Also replace the label on the second slide.", expected:2},
    {name:"a separate later edit in the same revision", instruction:animation + retention, later:true, expected:2},
    {name:"motion and fresh slides in one instruction", instruction:"Make a moving MP4 and three new slides from the first saved final slide. " + retention, expected:2},
    {name:"motion without preservation instructions", instruction:animation, expected:2},
    {name:"no verified same-session scene", instruction:animation + retention, otherSession:true, expected:2},
    {name:"no requested saved scene", instruction:"Make a moving MP4 of a new scene. " + retention, expected:2},
  ];
  for (const row of scenarios) await t.test(row.name,()=>{
    const {db,work,add,complete}=scenario(t);
    bindTopicSession(db,work,session);
    function revision(prior,text,nativeSession=session) {
      const id=Number(db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
        .run(requestId("linq:revision-"+prior.id),text,channel,nativeSession).lastInsertRowid);
      linkWork(db,id,text,prior,text);
      return db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
    }
    const original=db.prepare("SELECT * FROM tasks WHERE id=?").get(work);
    let current=revision(original,row.instruction,row.otherSession ? "another-native-session" : session);
    complete(current,[["clip.mp4","rendered clip","video/mp4"]],"Here is the completed video.");
    if (row.packaging) current=revision(current,"Use the tin photo you already have.");
    if (row.later) add("newer-slide-edit","Replace all three slides with the new layout.");
    if (row.olderResend) add("older-resend","Give me the final slides");
    assert.equal(workRun(db,current.id).revision,row.packaging ? 3 : 2);
    assert.equal(revisionForSavedSlides(db,workRun(db,current.id)),row.expected);
    if (row.expected===1 && !row.packaging) {
      notice(db,"result:"+original.id,channel,"Here are the final slides.");
      db.prepare("UPDATE outbox SET state='delivered',receipt='fixture-original-slides' WHERE id=?")
        .run("result:"+original.id);
      if (row.olderResend)
        db.prepare("UPDATE tasks SET state='unverified' WHERE request=?").run(requestId("linq:older-resend"));
      const id="linq:request-saved-originals";
      assert.match(receive(db,{id,channel,text:"Give me the final slides"}),/send the saved final slides/i);
      assert.equal(db.prepare("SELECT task FROM result_requests WHERE id=?").get(id)?.task,original.id);
      assert.equal(db.prepare("SELECT 1 FROM tasks WHERE request=?").get(requestId(id)),undefined);
    }
  });
});
