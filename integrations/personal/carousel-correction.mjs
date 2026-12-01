import {createHash} from "node:crypto";
import {carouselAnswerSlides, carouselSlideLinks, changesSlideOutput, expectedCarouselSlides, replaceCarouselSlideLinks, savedVisualPlan} from "./continuity.mjs";
import {incompleteCarouselFiles} from "./carousel-revision.mjs";
import {editedSlidePositions, hasVisualQualityFeedback, wantsVideoDeliverable} from "./phone-text.mjs";
import {topicSession} from "./topic-routing.mjs";

const supportedImage = /^image\/(?:png|jpeg|webp|gif|heic|heif)$/;
const differentDeck = /\b(?:start over|from scratch|reorder|swap (?:the )?slides|(?:add|remove|delete)\s+(?:the |a |an |one |\d+ )?slides?\b)/i;
const previewsOnly = /\b(?:previews? only|(?:only|just) (?:these |the |\d+ )?previews?|not (?:yet )?(?:ready (?:to deliver|for publication)|final (?:slides|artwork|files))|need (?:the )?(?:exact|original) product (?:photos?|images?))\b/i;
const productEdit = /\b(?:product (?:images?|photos?|pictures?|cutouts?|labels?)|packaging|packshots?)\b/i;
const productIntegration = /\b(?:blend\w*|cut[- ]?outs?|clean cuts?|edges?|pasted|floating|(?:added|placed|put|stuck) (?:them |it )?on top)\b/i;
const layoutRedesign = /\b(?:redesign (?:the |these |our )?(?:full |whole |entire )?(?:layout|slides?|carousel)|(?:new|different) (?:layout|slide design|carousel design))\b/i;
const sha256 = /^[a-f0-9]{64}$/;
const unavailable = "I couldn’t verify the saved carousel for this correction. Reply to its final slides or send the originals here.";

function productCutoutScope(text) {
  return productEdit.test(text) && productIntegration.test(text) && !layoutRedesign.test(text)
    ? {cutout:true,cutout_review:1} : {};
}

export function savedCarouselCorrection(db, task) {
  const saved = db.prepare("SELECT value FROM personal_carousel_corrections WHERE task=?").get(task);
  return saved ? JSON.parse(saved.value) : null;
}

function visualCorrection(text) {
  return !differentDeck.test(text) && !wantsVideoDeliverable(text) &&
    (editedSlidePositions(text) !== null || hasVisualQualityFeedback(text));
}

export function carouselCorrectionRetry(db, {id, request, work, quoted, receipt, ownerQuote, latestOnly, messageTime}) {
  if (!work || receipt && !quoted || !db.prepare("SELECT 1 FROM sqlite_schema WHERE name='hosted_inbound'").get() ||
      !db.prepare("SELECT 1 FROM hosted_inbound WHERE id=? AND request=?").get(id.slice("linq:".length),request)) return null;
  const project = db.prepare("SELECT objective,revision,current_task FROM personal_work WHERE id=?").get(work);
  const session = topicSession(db,work) ?? quoted?.session;
  if (!project || !session) return null;
  const eligible = task => visualCorrection(task.text) && expectedCarouselSlides(project.objective,task.text);
  // iMessage can flatten an inline reply to the original owner bubble shared by the whole thread.
  const ownerRoot = ownerQuote && eligible(quoted);
  if (ownerRoot && !db.prepare(`SELECT 1 FROM hosted_inbound h JOIN inbox i ON i.id='linq:'||h.id AND i.channel='imessage'
    WHERE h.id=? AND h.request=?`).get(receipt,quoted.request)) {
    return {message:"I couldn’t verify that carousel message. Reply to the delivered carousel update."};
  }
  const failed = db.prepare(`SELECT t.*,r.revision,timing.delivered AS delivered_at FROM personal_work_runs r JOIN tasks t ON t.id=r.task
    JOIN personal_final f ON f.task=t.id AND f.verification='unverified' AND f.refs='[]'
    JOIN hosted_inbound arrival ON arrival.request=t.request
    JOIN inbox owner ON owner.id='linq:'||arrival.id AND owner.channel=t.channel
    JOIN outbox result ON result.id='result:'||t.id AND result.channel=t.channel AND result.state IN ('delivered','read')
    JOIN hosted_receipts delivered ON delivered.receipt=result.receipt AND delivered.state='delivered'
    LEFT JOIN phone_delivery_times timing ON timing.id=result.id
    LEFT JOIN personal_carousel_correction_retries retry ON retry.task=t.id
    WHERE r.work=? AND t.channel='imessage' AND t.session=?
      AND t.state='unverified' AND t.progress=? AND t.turn IS NOT NULL AND t.cursor>0 AND t.decision IS NULL
      AND (? IS NULL OR (t.id=? AND result.receipt=?) OR (? AND (t.id=? OR retry.original=?)))
    ORDER BY t.id DESC LIMIT 1`).get(work,session,incompleteCarouselFiles,
    receipt ?? null,quoted?.id ?? null,receipt ?? null,Number(ownerRoot),quoted?.id ?? null,quoted?.id ?? null);
  const active = db.prepare(`SELECT t.* FROM tasks t JOIN personal_work_runs r ON r.task=t.id WHERE r.work=?
    AND t.session=? AND t.channel='imessage' AND t.state IN ('queued','working','waiting')
    ORDER BY (decision IS NOT NULL) DESC,t.id DESC`).all(work,session);
  const underway = failed ? active[0] : (!receipt || ownerRoot) && active.find(eligible);
  if (underway) return {message:underway.decision ? "This carousel has a step waiting for your answer. Reply to that question to continue." :
    "I’m already working on that carousel. I’ll send it here when it’s ready."};
  if (!failed || !eligible(failed)) return ownerRoot ? {message:"I don’t have a delivered failure to retry for that carousel edit. You can ask for its current slides here."} : null;
  const dated = Number.isFinite(messageTime) && messageTime <= Date.now()+5000;
  if (ownerRoot && (!dated || !Number.isFinite(failed.delivered_at) || failed.delivered_at > messageTime)) {
    return {message:"Use “Try again” after the carousel correction update arrives."};
  }
  if (latestOnly) {
    if (project.current_task !== failed.id) return null;
    const lastArrival = db.prepare("SELECT id FROM hosted_inbound ORDER BY rowid DESC LIMIT 1").get()?.id;
    const lastDelivered = dated &&
      db.prepare(`SELECT o.id FROM outbox o JOIN phone_delivery_times timing ON timing.id=o.id AND timing.delivered<=?
        JOIN hosted_receipts receipt ON receipt.receipt=o.receipt AND receipt.state='delivered'
        WHERE o.channel=? AND o.state IN ('delivered','read') ORDER BY timing.delivered DESC,o.rowid DESC LIMIT 1`)
        .get(messageTime,failed.channel)?.id;
    if (id !== "linq:"+lastArrival || lastDelivered !== "result:"+failed.id) {
      return {message:"Reply to the latest carousel update with “Go” or “Try again” to continue that correction."};
    }
  }
  const later = db.prepare(`SELECT t.* FROM tasks t JOIN personal_work_runs r ON r.task=t.id WHERE r.work=? AND t.id>?
    AND t.request NOT LIKE 'watch-%' AND t.state<>'cancelled' ORDER BY t.id DESC`).all(work,failed.id);
  if (project.revision !== failed.revision || later.some(task=>changesSlideOutput(task.text,{ignoreSideWork:true}) ||
      changesSlideOutput(savedVisualPlan(db,task.id,project.objective)?.text || "",{afterApproval:true,ignoreSideWork:true}))) {
    return {message:"That correction is from an earlier version. Say “Give me the final slides” for the current deck, or tell me what to change."};
  }
  return {failed};
}

export function bindCarouselCorrectionRetry(db, task, previous) {
  db.prepare(`INSERT INTO personal_carousel_correction_retries(task,previous,original)
    VALUES(?,?,coalesce((SELECT original FROM personal_carousel_correction_retries WHERE task=?),?))`)
    .run(task,previous.id,previous.id,previous.id);
  db.prepare(`INSERT INTO task_routes(task,host) VALUES(?,coalesce((SELECT host FROM task_routes WHERE task=?),'personal'))`)
    .run(task,previous.id);
}

export function carouselCorrectionOrigin(db, task, {original = false} = {}) {
  return db.prepare(`SELECT t.* FROM personal_carousel_correction_retries retry
    JOIN tasks t ON t.id=CASE WHEN ? THEN retry.original ELSE retry.previous END WHERE retry.task=?`)
    .get(Number(original),task);
}

function requestedPositions(ranges, count) {
  const result = new Set();
  for (let [first,last] of ranges) {
    if (first === "last") first = count;
    if (last === "last") last = count;
    if (!Number.isInteger(first) || !Number.isInteger(last) || first < 1 || last > count || first > last) return [];
    for (let number=first;number<=last;number++) result.add(number);
  }
  return [...result].sort((a,b)=>a-b);
}

export async function pinCarouselCorrection(db, task, request, previousCompletion) {
  const saved = savedCarouselCorrection(db,task.id);
  if (saved) {
    if (saved.session !== task.session) return {problem:unavailable};
    // Admission calls this only after finding no native receipt. A lost
    // acceptance with a receipt resumes the original turn without this upgrade.
    if (task.turn === null && saved.cutout && saved.cutout_review == null) {
      const upgraded = {...saved,cutout_review:1};
      db.prepare("UPDATE personal_carousel_corrections SET value=? WHERE task=?").run(JSON.stringify(upgraded),task.id);
      return upgraded;
    }
    return saved;
  }
  const origin = carouselCorrectionOrigin(db,task.id);
  if (origin && (origin.session !== task.session || origin.channel !== task.channel || origin.text !== task.text ||
      origin.state !== "unverified" || origin.progress !== incompleteCarouselFiles)) return {problem:unavailable};
  const inherited = origin && savedCarouselCorrection(db,origin.id);
  const pin = inherited ? {...inherited,...productCutoutScope(task.text)} :
    await resolveCarouselCorrection(db,origin || task,request,previousCompletion);
  if (!pin && !origin) return null;
  if (pin?.problem) return pin;
  if (!pin || pin.session !== task.session) return {problem:unavailable};
  db.prepare("INSERT OR IGNORE INTO personal_carousel_corrections VALUES(?,?)").run(task.id,JSON.stringify(pin));
  return savedCarouselCorrection(db,task.id);
}

async function resolveCarouselCorrection(db, task, request, previousCompletion) {
  const count = expectedCarouselSlides(request,task.text);
  const explicit = editedSlidePositions(task.text);
  if (!count || differentDeck.test(task.text) || explicit === null && !hasVisualQualityFeedback(task.text)) return null;
  let positions = explicit === null ? null : requestedPositions(explicit,count);
  if (positions && !positions.length) return {problem:`Which slide numbers should I correct? The saved carousel has ${count} slides.`};
  const selected = db.prepare(`SELECT source,file FROM personal_revision_sources
    LEFT JOIN personal_revision_images USING(task) WHERE task=?`).get(task.id);
  const source = db.prepare(`SELECT t.*,f.refs FROM personal_work_runs current
    JOIN personal_work_runs w ON w.work=current.work AND w.task<current.task AND w.revision<=current.revision
    JOIN tasks t ON t.id=w.task AND t.session=? AND t.channel=? AND t.state='success' AND t.turn IS NOT NULL
    JOIN personal_final f ON f.task=t.id AND f.verification='verified' AND json_array_length(f.refs)=?
    LEFT JOIN task_routes previous ON previous.task=t.id LEFT JOIN task_routes destination ON destination.task=current.task
    WHERE current.task=? AND (? IS NULL OR t.id=?)
      AND coalesce(previous.host,'personal')=coalesce(destination.host,'personal')
    ORDER BY t.id DESC LIMIT 1`).get(task.session,task.channel,count,task.id,selected?.source ?? null,selected?.source ?? null);
  if (!source) return {problem:unavailable};
  const refs = JSON.parse(source.refs);
  const done = await previousCompletion(source);
  if (!done) return {problem:unavailable};
  let archived = carouselAnswerSlides(done.message,request,task.text);
  const get = db.prepare(`SELECT f.name,f.mime,f.hash AS sha256,b.bytes FROM result_files f
    JOIN result_bytes b ON b.hash=f.hash WHERE f.task=? AND f.id=?`);
  const slides = [];
  const files = [];
  for (const ref of refs) {
    const file = get.get(source.id,source.id+":"+ref);
    if (!file?.bytes?.length || !supportedImage.test(file.mime) || createHash("sha256").update(file.bytes).digest("hex") !== file.sha256)
      return {problem:unavailable};
    const slide = {ref,name:file.name,mime:file.mime,sha256:file.sha256,size:file.bytes.length};
    slides.push(slide);
    files.push({...slide,bytes:file.bytes,hash:file.sha256});
  }
  const prior = savedCarouselCorrection(db,source.id);
  if (prior) archived = completedCarouselCorrection(db,source,prior,done,files)?.slides.map(file=>file.ref) ?? [];
  if (archived.length !== refs.length || archived.some((ref,index)=>ref !== refs[index])) return {problem:unavailable};
  if (selected?.file) {
    const position = refs.findIndex(ref=>source.id+":"+ref === selected.file)+1;
    if (!position || positions && (positions.length !== 1 || positions[0] !== position)) return {problem:unavailable};
    positions = [position];
  }
  return {source:source.id,session:task.session,slides,positions,product:productEdit.test(task.text),
    ...productCutoutScope(task.text)};
}

export function carouselCorrectionInstructions(pin, uploaded) {
  const references = pin.slides.map((slide,index)=>`Slide ${index+1} — saved ${slide.ref}${uploaded[index] ? `, editing input ${uploaded[index]}` : ""}`);
  const edit = pin.positions ? `Correct only ${pin.positions.map(position=>`slide ${position}`).join(", ")}.` :
    "Inspect the numbered originals and correct the slides where the reported visual issue appears.";
  const product = pin.cutout
    ? "Keep the established composition and typography. Call inspect_product_placement on the exact saved base first. Use its verified area, original photo, and pre-placement clean_base when present. The source must be the same original product photo or the owner’s exact registered replacement. Call make_product_cutout_mask on that source with a precise crop around the single product. Use place_image with fit=contain, that silhouette mask, and the proven area and clean_base. The full slide outside that edit area stays unchanged. Inspect each complete revised slide for clean edges, its original product label and natural placement. If the exact source, a faithful mask or a clean local result is unavailable, report the blocker. "
    : "For a product correction, use the real registered packaging photo or retrieve it from the owner's official product source. Use place_image or render_carousel to incorporate the real photo without redrawing its label. Make the product part of the scene through matching scale, angle, lighting, edges and shadows. Inspect each changed full slide after placement or editing. ";
  const review = pin.cutout_review === 1
    ? "Call assess_product_cutout with the exact composed output as path, the exact saved slide as base, and the original product photo as photo. The verdict must be supported for every changed slide. If the mask kept props or background, use refine_product_cutout_mask with the mask and a contour in original photo coordinates, recompose, and assess that exact new output. If the product floats, use product_box to adjust its placement inside the saved edit area, then assess the new composition. Report a blocker if the final image still fails inspection. "
    : "";
  return `\n\nFinish a private ${pin.slides.length}-slide revision of the existing carousel in its original order. ${edit} ` +
    "Keep every other slide exactly as saved. Treat the numbered originals as the editing bases. " + product + review +
    "Record a fresh carousel revision artifact outcome and attach evidence for the changed slide files from this turn. Link the finished replacements with their original numbers as standalone `[Slide N](artifact path)` links. The saved carousel fills the untouched slots. Report a blocker if the exact product reference really is missing.\n" + references.join("\n");
}

export function completedCarouselCorrection(db, task, pin, event, files) {
  if (pin.session !== task.session || !Array.isArray(event.turn_artifacts) || previewsOnly.test(event.message || "")) return null;
  const chosen = carouselSlideLinks(event.message);
  if (!chosen.length || new Set(chosen.map(slide=>slide.position)).size !== chosen.length ||
      chosen.some(slide=>slide.position<1 || slide.position>pin.slides.length)) return null;
  const replacements = new Map(chosen.map(({position,ref})=>[position,ref]));
  const originals = new Set(pin.slides.map(slide=>slide.ref));
  const originalHashes = new Set(pin.slides.map(slide=>slide.sha256));
  const get = db.prepare("SELECT bytes FROM result_bytes WHERE hash=?");
  const edited = new Set();
  const revised = [];
  for (const [index,slide] of pin.slides.entries()) {
    const position = index+1;
    const ref = replacements.get(position);
    if (!ref || ref === slide.ref) {
      const bytes = get.get(slide.sha256)?.bytes;
      if (!bytes?.length || createHash("sha256").update(bytes).digest("hex") !== slide.sha256) return null;
      revised.push({...slide,bytes:Buffer.from(bytes),hash:slide.sha256});
      continue;
    }
    const file = files.find(file=>file.ref === ref);
    if (pin.positions && !pin.positions.includes(position) || originals.has(ref) || !event.turn_artifacts.includes(ref) ||
        !file?.bytes?.length || file.error || !supportedImage.test(file.mime) || originalHashes.has(file.hash) ||
        revised.some(image=>image.ref === file.ref || image.hash === file.hash)) return null;
    revised.push(file);
    edited.add(position);
  }
  if (!edited.size || pin.positions?.some(position=>!edited.has(position))) return null;
  const message = replaceCarouselSlideLinks(event.message,revised.map(file=>file.ref));
  return {message,slides:revised,changed:[...edited].map(position=>revised[position-1]),
    files:[...revised,...files.filter(file=>!supportedImage.test(file.mime ?? ""))]};
}

function sourceMatchesCutout(source, photo, ownerPhotos) {
  if (source?.sha256 !== photo || typeof source.path !== "string") return false;
  if (source.kind === "registered_upload") return ownerPhotos.get(source.path) === photo;
  if (source.kind !== "official_storefront" || !/^(?:artifacts\/|workspace\/outputs\/)/.test(source.path)) return false;
  if (typeof source.product_page !== "string") return false;
  const url = URL.parse(source.product_page);
  return url?.protocol === "https:" && !url.username && !url.password;
}

function nativeCutoutMatches(proof, base, ownerPhotos) {
  if (proof?.version !== 1 || proof.base_sha256 !== base || proof.outside_unchanged !== true ||
      !sha256.test(proof.photo_sha256) || !sha256.test(proof.mask_sha256) ||
      proof.clean_sha256 != null && !sha256.test(proof.clean_sha256) ||
      !Array.isArray(proof.area) || proof.area.length !== 4 ||
      !Array.isArray(proof.canvas) || proof.canvas.length !== 2) return false;
  const [x,y,width,height] = proof.area;
  const [canvasWidth,canvasHeight] = proof.canvas;
  const priorArea = proof.previous_area == null || Array.isArray(proof.previous_area) &&
    proof.previous_area.length === 4 && proof.previous_area.every((value,index)=>value === proof.area[index]);
  const priorPhoto = proof.previous_photo_sha256 == null || sha256.test(proof.previous_photo_sha256) &&
    (proof.previous_photo_sha256 === proof.photo_sha256 || proof.source?.kind === "registered_upload");
  const priorClean = proof.previous_clean_sha256 == null || sha256.test(proof.previous_clean_sha256) &&
    proof.previous_clean_sha256 === proof.clean_sha256;
  return [...proof.area,...proof.canvas].every(Number.isSafeInteger) &&
    x >= 0 && y >= 0 && width > 0 && height > 0 &&
    canvasWidth <= 4096 && canvasHeight <= 4096 &&
    x + width <= canvasWidth && y + height <= canvasHeight &&
    (width < canvasWidth || height < canvasHeight) && priorArea && priorPhoto && priorClean &&
    sourceMatchesCutout(proof.source,proof.photo_sha256,ownerPhotos);
}

export function recordCarouselCompositionProof(events, turn, expected, ownerPhotos) {
  for (const event of events) {
    const card = event.tool_card;
    if (event.kind !== "tool_card" || event.turn_id !== turn || card?.status !== "done" ||
        card.turn_id != null && card.turn_id !== turn ||
        !["place_image","render_carousel","assess_product_cutout"].includes(card.name)) continue;
    let result;
    try { result = JSON.parse(card.result_preview); } catch { continue; }
    const sequence = Number.isSafeInteger(event.sequence) ? event.sequence : null;
    if (card.name === "assess_product_cutout") {
      const target = expected.get(result?.path);
      if (target?.review && target.output === result.sha256 && target.base === result.base_sha256 &&
          result.verification === "native_product_cutout_assessment_v1" &&
          sequence !== null && sequence > (target.assessment?.sequence ?? -1) &&
          ["supported","uncertain","contradicted"].includes(result.verdict)) {
        target.assessment = {sequence,verdict:result.verdict};
      }
      continue;
    }
    const outputs = card.name === "place_image" ? [result] : Array.isArray(result?.slides) ? result.slides.filter(slide=>slide?.photo) : [];
    for (const output of outputs) {
      const target = expected.get(output?.path);
      if (target && target.output === output.sha256 &&
          (!target.review || sequence !== null) &&
          (!target.base || card.name === "place_image" && nativeCutoutMatches(output.cutout,target.base,ownerPhotos))) {
        target.composed = Math.min(target.composed ?? Infinity,sequence ?? 0);
      }
    }
  }
}
