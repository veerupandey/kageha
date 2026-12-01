import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import sharp from "sharp";
import { initActions } from "./actions.mjs";
import { journal, requestId } from "./assistant.mjs";
import { savedCarouselCorrection } from "./carousel-correction.mjs";
import { incompleteCarouselFiles } from "./carousel-revision.mjs";
import { configureContinuity, linkTopicTurn, linkWork, recordFinal } from "./continuity.mjs";
import { advance, worker } from "./runtime.mjs";
import { recordTopic } from "./topic-routing.mjs";

const channel = "imessage";
const session = "verified-carousel-correction-session";
const objective = "Create a five-slide carousel for Bare & Fair.";
const feedback = "No, product images look so bad, looks like you have added them on top";
const cfg = { hosted: { origin: "https://desk.example.test", token: "fixture-only-token".repeat(3) } };
const hash = value => createHash("sha256").update(value).digest("hex");
const artifact = label => `artifacts/${hash(label).slice(0,32)}-image.png`;
const positions = [1, 2, 3, 4, 5];
const old = positions.map(slot => artifact(`prior-slide-${slot}`));
const alternate = positions.map(slot => artifact(`alternate-slide-${slot}`));
const changed = positions.map(slot => artifact(`corrected-slide-${slot}`));
const links = (refs, picked = positions) => picked.map(slot => `[Slide ${slot}](${refs[slot-1]})`).join("\n");
const native404 = () => Object.assign(Error("No native request exists"), {status:404});

async function fixture(t, options = {}) {
  const directory = mkdtempSync(join(tmpdir(), "kageha-carousel-correction-"));
  const path = join(directory, "journal.sqlite");
  let db;
  function open() {
    db = journal(path);
    initActions(db);
    configureContinuity(db, channel);
  }
  open();
  t.after(() => {
    db.close();
    rmSync(directory, { recursive: true, force: true });
  });
  const frames = new Map(await Promise.all([...old, ...alternate, ...changed].map(async (ref, index) => [ref,
    await sharp({ create: { width: 18, height: 22, channels: 3, background: { r: index * 15, g: 88, b: 44 } } }).png().toBuffer(),
  ])));
  function add(label, text, { state = "success", host = "personal" } = {}) {
    const request = requestId(`linq:${label}`);
    const turn = hash(`${session}:${request}`).slice(0,32);
    const id = Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state)
      VALUES(?,?,?,?,?,?)`).run(request,text,channel,state === "queued" ? null : session,
      state === "queued" ? null : turn,state).lastInsertRowid);
    db.prepare("INSERT INTO task_routes VALUES(?,?)").run(id,host);
    return {id,request,turn};
  }
  function freeze(task, refs, verification) {
    const saveBytes = db.prepare("INSERT OR IGNORE INTO result_bytes VALUES(?,?)");
    const saveFile = db.prepare("INSERT INTO result_files(id,task,name,mime,hash) VALUES(?,?,?,'image/png',?)");
    for (const ref of refs) {
      const bytes = frames.get(ref);
      saveBytes.run(hash(bytes),bytes);
      saveFile.run(`${task.id}:${ref}`,task.id,basename(ref),hash(bytes));
    }
    recordFinal(db,task.id,{files:refs.map(ref=>({ref})),caption:null,evidence:[]},verification);
  }
  const source = add("original",objective,{host:options.sourceHost});
  linkWork(db,source.id,objective);
  recordTopic(db,{id:"original",channel},source.id,source.id,{label:"Bare & Fair",reason:"named"},session);
  freeze(source,old,"verified");
  const successor = add("candidate","Try another layout for this carousel.");
  linkTopicTurn(db,successor.id,source.id,"Try another layout for this carousel.");
  freeze(successor,alternate,"unverified");
  const input = options.text ?? feedback;
  let current = add("correction",input,{state:"queued"});
  linkTopicTurn(db,current.id,source.id,input);
  if (options.quote) {
    db.prepare("INSERT INTO personal_revision_sources VALUES(?,?)").run(current.id,source.id);
    db.prepare("INSERT INTO personal_revision_images VALUES(?,?)").run(current.id,`${source.id}:${old[1]}`);
  }

  const admissions = [], uploads = [], archivedReads = [], fileReads = [];
  const task = () => db.prepare("SELECT * FROM tasks WHERE id=?").get(current.id);
  const pin = () => savedCarouselCorrection(db,current.id);
  const completed = new Map();
  let accepted = false;
  let loseReceipt = options.lost;
  let done;
  let cards = [];
  let resending = false;
  function envelope(task, payload, tools = []) {
    const next_after = payload ? 12 : tools.at(-1)?.sequence ?? 0;
    return {
      turn: {turn_id:task.turn,request_id:task.request,status:payload ? "success" : "working"},
      next_after,has_more:false,live:{},
      events: [
        ...tools,
        ...(payload ? [{sequence:next_after,kind:"done",turn_id:task.turn,payload:{status:"success",...payload}}] : []),
      ],
    };
  }
  const api = async (route, body) => {
    const url = new URL(route,"http://native.invalid");
    if (url.pathname === "/api/permissions") {
      assert.deepEqual(body,{session_id:session,profile:"ask"});
      return {};
    }
    if (url.pathname === `/api/sessions/${session}/requests/${current.request}`) {
      assert.equal(body,undefined);
      if (!accepted) throw native404();
      return {receipt:{turn_id:current.turn,state:"accepted"}};
    }
    if (url.pathname === `/api/sessions/${session}/upload`) {
      const file = body.get("file");
      const digest = hash(Buffer.from(await file.arrayBuffer()));
      assert.equal(url.searchParams.get("sha256"),digest);
      assert.equal(file.type,"image/png");
      uploads.push(digest);
      return {path:`inputs/${file.name}`};
    }
    if (url.pathname === "/api/chat/stream") {
      assert.ok(pin(),"The carousel must be pinned before admission");
      assert.equal(body.client_request_id,current.request);
      assert.equal(body.session_id,session);
      admissions.push(body);
      accepted = loseReceipt !== "before-acceptance";
      if (loseReceipt) {
        loseReceipt = null;
        throw Error("Lost native acceptance response");
      }
      return {turn_id:current.turn};
    }
    assert.equal(body,undefined);
    assert.equal(url.pathname,`/api/sessions/${session}/events`);
    const turn = url.searchParams.get("turn_id");
    let page;
    if (turn === current.turn) {
      if (url.searchParams.get("include_live") === "0") archivedReads.push(current.id);
      page = envelope(current,done,cards);
    } else {
      assert.equal(url.searchParams.get("include_live"),"0");
      const earlier = [source,successor,...completed.values()].find(item=>item.turn===turn);
      assert.ok(earlier,route);
      archivedReads.push(earlier.id);
      const refs = earlier.id === source.id ? old : alternate;
      const archived = options.mismatchedArchive && earlier.id === source.id ? Array.from(refs).reverse() : refs;
      page = earlier.page ?? envelope(earlier,{message:links(archived),turn_artifacts:refs});
    }
    const after = Number(url.searchParams.get("after_sequence"));
    return {...page,events:page.events.filter(event=>event.sequence>after)};
  };
  api.file = async route => {
    const prefix = `/api/sessions/${session}/files/`;
    assert.ok(route.startsWith(prefix),route);
    const ref = decodeURIComponent(route.slice(prefix.length));
    fileReads.push(ref);
    assert.ok(changed.includes(ref) || resending && old.includes(ref),
      `The saved original should come from frozen local bytes: ${ref}`);
    return frames.get(ref);
  };
  const delivered = (prefix = `file:${current.id}`) => db.prepare(`SELECT file.id,file.hash,bytes.bytes FROM outbox o
    JOIN result_delivery d ON d.id=o.id JOIN result_files file ON file.id=d.file
    JOIN result_bytes bytes ON bytes.hash=file.hash WHERE o.id GLOB ? ORDER BY o.rowid`).all(`${prefix}:*`);
  async function run() {
    await advance(db,task(),api,assert.fail,cfg);
  }
  const ownerPhotoPath = "inputs/owner-product.png";
  const officialPhoto = hash("original product photo");
  function recordProof({
    proof = [],invalidHash,foreignTurn,tool = "place_image",legacy = false,adjustCutout,
    assessment = "supported",adjustAssessment,foreignAssessment,laterAssessment,
  } = {}) {
    const turn = foreignTurn ? successor.turn : current.turn;
    cards = proof.map((ref,index)=>{
      const bytes = frames.get(ref);
      const output = {
        path:ref,sha256:invalidHash === ref ? hash("wrong bytes") : hash(bytes),content_type:"image/png",bytes:bytes.length,
      };
      if (pin()?.cutout && !legacy && tool === "place_image") {
        const area = [3,4,8,9];
        const clean = hash("the verified pre-placement clean base");
        const cutout = {
          version:1,base_sha256:pin().slides[changed.indexOf(ref)].sha256,photo_sha256:officialPhoto,
          mask_sha256:hash("matched product silhouette"),clean_sha256:clean,area,canvas:[18,22],outside_unchanged:true,
          source:{kind:"official_storefront",path:`workspace/outputs/official-product-${officialPhoto}.png`,
            sha256:officialPhoto,product_page:"https://store.example.test/products/exact"},
          previous_area:area,previous_photo_sha256:officialPhoto,previous_clean_sha256:clean,
        };
        output.cutout = {...cutout,...adjustCutout?.(cutout)};
      }
      const result = tool === "render_carousel"
        ? {slides:[{...output,photo:{source_sha256:officialPhoto,fit:"contain"}}]} : output;
      return {kind:"tool_card",turn_id:turn,sequence:index+1,tool_card:{
        name:tool,status:"done",turn_id:turn,result_preview:JSON.stringify(result),
      }};
    });
    if (pin()?.cutout_review !== 1 || assessment == null) return;
    for (const ref of proof) {
      const base = pin().slides[changed.indexOf(ref)].sha256;
      const result = {path:ref,sha256:hash(frames.get(ref)),base_sha256:base,verdict:assessment,
        verification:"native_product_cutout_assessment_v1"};
      const assessmentTurn = foreignAssessment ? successor.turn : turn;
      const reviewed = {...result,...adjustAssessment?.(result)};
      cards.push(reviewCard(reviewed,assessmentTurn,cards.length+1));
      if (laterAssessment) cards.push(reviewCard({...reviewed,verdict:laterAssessment},assessmentTurn,cards.length+1));
    }
  }
  function reviewCard(reviewed,turn,sequence) {
    return {kind:"tool_card",turn_id:turn,sequence,tool_card:{
      name:"assess_product_cutout",status:"done",turn_id:turn,result_preview:JSON.stringify(reviewed),
    }};
  }
  return {
    task, source, successor, admissions, uploads, pin, archivedReads, fileReads, run, delivered,
    get current() { return current; },
    digest:refs=>refs.map(ref=>hash(frames.get(ref))),
    stageProof(proof) {
      recordProof(proof);
      return run();
    },
    finish(payload,proof) {
      done = payload;
      if (proof) recordProof(proof);
      return run();
    },
    useLegacyPin({cutout = false} = {}) {
      const saved = pin();
      delete saved.cutout_review;
      if (!cutout) delete saved.cutout;
      db.prepare("UPDATE personal_carousel_corrections SET value=? WHERE task=?").run(JSON.stringify(saved),current.id);
    },
    ownerPhoto() {
      const bytes = frames.get(alternate[0]);
      db.prepare(`INSERT INTO incoming_files(id,name,mime,bytes,task,session,path) VALUES(?,?,'image/png',?,?,?,?)`)
        .run("owner-product","owner-product.png",bytes,current.id,session,ownerPhotoPath);
      return {kind:"registered_upload",path:ownerPhotoPath,sha256:hash(bytes)};
    },
    next(text) {
      completed.set(current.turn,{...current,page:envelope(current,done,cards)});
      current = add("next-correction",text,{state:"queued"});
      linkTopicTurn(db,current.id,source.id,text);
      accepted = false;
      done = null;
      cards = [];
    },
    promoteSuccessor() {
      db.prepare("UPDATE personal_final SET verification='verified' WHERE task=?").run(successor.id);
    },
    restart() { db.close(); open(); },
    final:()=>db.prepare("SELECT refs,caption,verification FROM personal_final WHERE task=?").get(current.id),
    async resend() {
      resending = true;
      const id = "linq:final-slides";
      db.prepare("INSERT INTO inbox VALUES(?,'imessage','Give me the final slides','')").run(id);
      db.prepare("INSERT INTO result_requests(id,task,channel) VALUES(?,?,'imessage')").run(id,current.id);
      db.prepare("INSERT INTO result_request_scopes VALUES(?,'final-slides',NULL)").run(id);
      const request = db.prepare("SELECT state FROM result_requests WHERE id=?");
      worker(db,api,assert.fail,cfg)();
      for (let i=0; i<100 && request.get(id).state!=="done"; i++) await delay(10);
      assert.equal(request.get(id).state,"done");
      return delivered(`resend:${id}`);
    },
  };
}

test("visual feedback pins all five original slides and admits a numbered native correction",async t=>{
  const f = await fixture(t);
  await f.run();
  assert.equal(f.task().state,"working");
  assert.equal(f.pin().source,f.source.id);
  assert.equal(f.pin().session,session);
  assert.equal(f.pin().positions,null);
  assert.equal(f.pin().cutout,true);
  assert.equal(f.pin().cutout_review,1);
  assert.deepEqual(f.pin().slides.map(slide=>slide.ref),old);
  assert.deepEqual(f.pin().slides.map(slide=>slide.sha256),f.digest(old));
  assert.deepEqual(f.archivedReads,[f.source.id]);
  assert.deepEqual(f.uploads,f.digest(old));
  const [run] = f.admissions;
  assert.deepEqual(run.attachments,old.map(ref=>`inputs/${basename(ref)}`));
  for (const [index,path] of old.entries()) {
    assert.ok(run.message.includes(`Slide ${index+1} — saved ${path}, editing input inputs/${basename(path)}`));
  }
  assert.match(run.message,/original order/i);
  assert.match(run.message,/numbered originals/i);
  assert.match(run.message,/inspect_product_placement[\s\S]+make_product_cutout_mask[\s\S]+place_image/i);
  assert.match(run.message,/original product label/i);
  assert.match(run.message,/assess_product_cutout[\s\S]+refine_product_cutout_mask/i);
  assert.match(run.message,/product_box[^.]+inside the saved edit area/i);
});

test("native admission replay keeps the original pin across a gateway restart",async t=>{
  for (const mode of ["before-acceptance","after-acceptance"]) await t.test(mode, async t=>{
    const f = await fixture(t,{lost:mode});
    await assert.rejects(f.run(),/Lost native acceptance response/);
    assert.equal(f.task().turn,null);
    const original = f.pin();
    f.promoteSuccessor();
    f.restart();
    await f.run();
    assert.deepEqual(f.pin(),original);
    assert.equal(f.task().turn,f.current.turn);
    assert.deepEqual(f.archivedReads,[f.source.id]);
    assert.equal(f.admissions.length,mode === "before-acceptance" ? 2 : 1);
    assert.deepEqual(f.uploads,mode === "before-acceptance" ? [...f.digest(old),...f.digest(old)] : f.digest(old));
    if (mode === "before-acceptance") assert.deepEqual(f.admissions[1],f.admissions[0]);
  });
});

test("a P91 pin gets visual review only if the native admission has not been accepted",async t=>{
  for (const mode of ["before-acceptance","after-acceptance"]) await t.test(mode,async t=>{
    const f = await fixture(t,{lost:mode});
    await assert.rejects(f.run(),/Lost native acceptance response/);
    assert.equal(f.task().turn,null);
    f.useLegacyPin({cutout:true});
    f.restart();
    await f.run();
    const fresh = mode === "before-acceptance";
    assert.equal(f.pin().cutout_review,fresh ? 1 : undefined);
    assert.equal(f.admissions.length,fresh ? 2 : 1);
    if (fresh) assert.match(f.admissions.at(-1).message,/assess_product_cutout/);
    await f.finish({message:links(changed,[2]),turn_artifacts:[changed[1]]},{proof:[changed[1]],assessment:null});
    assert.equal(f.task().state,fresh ? "unverified" : "success");
    assert.equal(f.delivered().length,fresh ? 0 : 5);
  });
});

test("partial numbered replacements return five ordered final slides and preserve exact untouched hashes",async t=>{
  const f = await fixture(t);
  await f.run();
  await f.stageProof({proof:[changed[1],changed[2],changed[3]]});
  assert.equal(f.task().cursor,6);
  f.restart();
  await f.finish({
    message: "I corrected the three product photos.\n\n" + links(changed,[4,2,3]),
    turn_artifacts: [changed[3],changed[1],changed[2],changed[0]],
  });
  const selected = [old[0],changed[1],changed[2],changed[3],old[4]];
  assert.equal(f.task().state,"success");
  assert.deepEqual({...f.final()},{refs:JSON.stringify(selected),caption:null,verification:"verified"});
  assert.deepEqual(f.delivered().map(file=>file.id),selected.map(ref=>`${f.current.id}:${ref}`));
  assert.deepEqual(f.delivered().map(file=>file.hash),f.digest(selected));
  assert.deepEqual(f.delivered().map(file=>hash(file.bytes)),f.digest(selected));
  assert.ok(f.fileReads.every(ref=>changed.includes(ref)));
  assert.ok(f.archivedReads.includes(f.current.id),"Completion must recover the composition evidence from before the saved cursor");
});

test("a second correction pins the complete previously assembled deck from its partial native archive",async t=>{
  const f = await fixture(t);
  await f.run();
  await f.finish({
    message:links(changed,[2,3,4]),turn_artifacts:changed.slice(1,4),
  },{proof:changed.slice(1,4)});
  assert.equal(f.task().state,"success");
  const first = f.current.id;
  const selected = [old[0],changed[1],changed[2],changed[3],old[4]];

  f.next("Fix slide five.");
  f.restart();
  await f.run();
  assert.equal(f.task().state,"working");
  assert.equal(f.pin().source,first);
  assert.deepEqual(f.pin().positions,[5]);
  assert.deepEqual(f.pin().slides.map(slide=>slide.ref),selected);
  assert.deepEqual(f.uploads.slice(-5),f.digest(selected));
  await f.finish({message:links(changed,[5]),turn_artifacts:[changed[4]]});
  assert.equal(f.task().state,"success");
  assert.deepEqual(f.delivered().map(file=>file.hash),f.digest([...selected.slice(0,4),changed[4]]));
});

test("explicit and quoted ordinals guard the pinned deck",async t=>{
  for (const [name,options] of [["explicit",{text:"Fix slide two."}],["quoted",{quote:true}]]) await t.test(name,async t=>{
    const f = await fixture(t,options);
    if (options.quote) f.promoteSuccessor();
    await f.run();
    assert.equal(f.pin().source,f.source.id);
    assert.deepEqual(f.pin().positions,[2]);
    assert.match(f.admissions[0].message,/Correct only slide 2\./i);
    await f.finish({message:links(changed,[2,3]),turn_artifacts:[changed[1],changed[2]]},{proof:[changed[1],changed[2]]});
    assert.equal(f.task().state,"unverified");
    assert.deepEqual(f.delivered(),[]);
  });

  for (const text of ["Fix slide six.","Fix slide two or three."]) await t.test(text,async t=>{
    const f = await fixture(t,{text});
    await f.run();
    assert.equal(f.pin(),null);
    assert.equal(f.admissions.length,0);
    assert.equal(f.uploads.length,0);
    assert.match(f.task().progress,/which slide numbers/i);
  });
});

test("a final-slides resend cannot revive a correction that exceeded the pinned edit positions",async t=>{
  const f = await fixture(t,{text:"Fix slide two."});
  await f.run();
  const outOfBounds = [old[0],changed[1],changed[2],old[3],old[4]];
  await f.finish({message:links(outOfBounds),turn_artifacts:[changed[1],changed[2]]});
  assert.equal(f.task().state,"unverified");
  assert.deepEqual(f.delivered(),[]);
  assert.deepEqual(await f.resend(),[]);
  assert.equal(f.task().state,"unverified");
});

test("unmapped previews and unregistered or unchanged replacements cannot be delivered as the final deck",async t=>{
  const rawPreviews = "These are visual previews, not final product artwork. The product labels were AI-recreated.\n\n" +
    [2,3,4].map(slot=>`[Preview: Product ${slot}](${changed[slot-1]})`).join("\n");
  for (const [name,payload,proof] of [
    ["preview outcome",{message:rawPreviews,turn_artifacts:changed},changed.slice(1,4)],
    ["numbered previews",{message:"These are previews, not final artwork.\n\n"+links(changed,[2]),turn_artifacts:[changed[1]]},[changed[1]]],
    ["unregistered link",{message:links(changed,[2]),turn_artifacts:[changed[2]]},[changed[1]]],
    ["no-op original",{message:links(old,[2]),turn_artifacts:[]},[]],
  ]) await t.test(name,async t=>{
    const f = await fixture(t);
    await f.run();
    await f.finish(payload,{proof});
    assert.equal(f.task().state,"unverified");
    assert.equal(f.task().progress,incompleteCarouselFiles);
    assert.deepEqual(f.delivered(),[]);
  });
});

test("numbered product replacements require same-turn tool evidence with the exact output digest",async t=>{
  for (const [label,proof] of [
    ["missing receipt",{}],
    ["different digest",{proof:[changed[1]],invalidHash:changed[1]}],
    ["different turn",{proof:[changed[1]],foreignTurn:true}],
  ]) await t.test(label,async t=>{
    const f = await fixture(t);
    await f.run();
    await f.finish({message:links(changed,[2]),turn_artifacts:[changed[1]]},proof);
    assert.equal(f.task().state,"unverified");
    assert.deepEqual(f.delivered(),[]);
  });
});

test("a product-integration correction needs a masked receipt for its exact saved slide and photo",async t=>{
  for (const [label,receipt] of [
    ["legacy unmasked placement",{legacy:true}],
    ["generated or different base",{adjustCutout:()=>({base_sha256:hash("rewritten scene")})}],
    ["area differs from previous placement",{adjustCutout:()=>({area:[2,4,8,9]})}],
    ["area exceeds canvas",{adjustCutout:()=>({area:[15,18,4,6],previous_area:null})}],
    ["whole slide was in the edit area",{adjustCutout:()=>({area:[0,0,18,22],previous_area:null})}],
    ["outside layout pixels changed",{adjustCutout:()=>({outside_unchanged:false})}],
    ["source does not match photo digest",{adjustCutout:cutout=>({source:{...cutout.source,sha256:hash("wrong photo")}})}],
    ["different storefront product",{adjustCutout:()=>({previous_photo_sha256:hash("verified original photo")})}],
    ["missing exact previous clean base",{adjustCutout:()=>({clean_sha256:null})}],
    ["replaced exact previous clean base",{adjustCutout:()=>({clean_sha256:hash("a newly rendered clean base")})}],
    ["unscoped upload",{adjustCutout:cutout=>({source:{kind:"registered_upload",path:"inputs/other.png",sha256:cutout.photo_sha256}})}],
  ]) await t.test(label,async t=>{
    const f = await fixture(t);
    await f.run();
    assert.equal(f.pin().cutout,true);
    await f.finish({message:links(changed,[2]),turn_artifacts:[changed[1]]},{proof:[changed[1]],...receipt});
    assert.equal(f.task().state,"unverified");
    assert.deepEqual(f.delivered(),[]);
  });
});

test("the exact owner attachment can replace a previous product photo in a masked edit",async t=>{
  const f = await fixture(t);
  const owner = f.ownerPhoto();
  await f.run();
  await f.finish({message:links(changed,[2]),turn_artifacts:[changed[1]]},{
    proof:[changed[1]],adjustCutout:()=>({photo_sha256:owner.sha256,source:owner}),
  });
  assert.equal(f.task().state,"success");
  assert.deepEqual(f.delivered().map(file=>file.hash),f.digest([old[0],changed[1],...old.slice(2)]));
});

test("a new masked correction requires a supported visual assessment of the exact edited slide",async t=>{
  for (const [label,review] of [
    ["no visual assessment",{assessment:null}],
    ["uncertain visual assessment",{assessment:"uncertain"}],
    ["attached prop detected",{assessment:"contradicted"}],
    ["assessment contradicts a previous pass",{laterAssessment:"contradicted"}],
    ["assessment for a different edit",{adjustAssessment:()=>({path:changed[2]})}],
    ["assessment for different output bytes",{adjustAssessment:()=>({sha256:hash("different composed bytes")})}],
    ["assessment for a different base",{adjustAssessment:()=>({base_sha256:hash("different source slide")})}],
    ["assessment from a different turn",{foreignAssessment:true}],
    ["assessment without a native verification marker",{adjustAssessment:()=>({verification:null})}],
    ["unrecognized native assessment version",{adjustAssessment:()=>({verification:"native_product_cutout_assessment_v2"})}],
  ]) await t.test(label,async t=>{
    const f = await fixture(t);
    await f.run();
    assert.equal(f.pin().cutout_review,1);
    await f.finish({message:links(changed,[2]),turn_artifacts:[changed[1]]},{proof:[changed[1]],...review});
    assert.equal(f.task().state,"unverified");
    assert.deepEqual(f.delivered(),[]);
    if (review.assessment === null) assert.deepEqual(await f.resend(),[]);
  });
});

test("an already-admitted masked pin from before visual review can finish with its original proof",async t=>{
  const f = await fixture(t);
  await f.run();
  f.useLegacyPin({cutout:true});
  f.restart();
  assert.equal(f.pin().cutout,true);
  assert.equal(f.pin().cutout_review,undefined);
  await f.finish({message:links(changed,[2]),turn_artifacts:[changed[1]]},{proof:[changed[1]],assessment:null});
  assert.equal(f.task().state,"success");
  assert.deepEqual(f.delivered().map(file=>file.hash),f.digest([old[0],changed[1],...old.slice(2)]));
});

test("a native render receipt can verify the exact output of a registered photo composition",async t=>{
  for (const [label,options] of [
    ["explicit redesign",{text:"Fix slide two. Redesign the layout to blend the product photo."}],
    ["already-admitted legacy pin",{}],
  ]) await t.test(label,async t=>{
    const f = await fixture(t,options);
    await f.run();
    if (!options.text) f.useLegacyPin();
    assert.equal(f.pin().cutout,undefined);
    await f.finish({message:links(changed,[2]),turn_artifacts:[changed[1]]},{proof:[changed[1]],tool:"render_carousel"});
    assert.equal(f.task().state,"success");
    assert.deepEqual(f.delivered().map(file=>file.hash),f.digest([old[0],changed[1],...old.slice(2)]));
  });
});

test("a native archive mismatch or different backend cannot authorize a carousel revision",async t=>{
  for (const [name,options] of [["mismatched order",{mismatchedArchive:true}],["different backend",{sourceHost:"workspace"}]]) {
    await t.test(name,async t=>{
      const f = await fixture(t,options);
      await f.run();
      assert.equal(f.pin(),null);
      assert.equal(f.admissions.length,0);
      assert.equal(f.uploads.length,0);
      assert.match(f.task().progress,/couldn’t verify the saved carousel/i);
    });
  }
});
