import {captionArtifactText} from "./carousel-caption.mjs";
import {carouselAnswerSlides, carouselCaptionReference, carouselSlideLinks} from "./continuity.mjs";
import {instagramCaptionEdit} from "./instagram-assets.mjs";
import {collectResults} from "./results.mjs";

export const incompleteCarouselFiles = "I couldn’t verify the complete set of final files for this request.";

const immutableImage = /^artifacts\/[a-f0-9]{32}-[^/]+\.(?:png|jpe?g|webp|gif|heic|heif)$/i;
const differentCaption = /\b(?:(?:new|different|replacement) caption|(?:without|omit|skip|remove|no) (?:(?:the|a) )?captions?)\b/i;
const changesCaption = text => typeof text === "string" && (instagramCaptionEdit(text) || differentCaption.test(text));

function previousCarouselRuns(db, task) {
  return db.prepare(`SELECT older.id,older.request,older.session,older.turn,older.cursor,older.state,older.text,older.progress,
        f.caption,f.refs,f.verification,history.revision=current.revision AS sameRevision
      FROM personal_work_runs current JOIN personal_work_runs history
        ON history.work=current.work AND history.task<current.task AND history.revision<=current.revision
      JOIN tasks older ON older.id=history.task AND older.channel=? AND older.session=?
      LEFT JOIN personal_final f ON f.task=older.id
      LEFT JOIN task_routes source ON source.task=older.id
      LEFT JOIN task_routes destination ON destination.task=current.task
      WHERE current.task=? AND older.turn IS NOT NULL
        AND coalesce(source.host,'personal')=coalesce(destination.host,'personal')
      ORDER BY older.id DESC`).all(task.channel,task.session,task.id);
}

function archiveHasOrderedSlides(message, refs) {
  const ordered = carouselSlideLinks(message).sort((a,b)=>a.position-b.position);
  return refs.every(ref=>immutableImage.test(ref)) && ordered.length === refs.length &&
    ordered.every((slide,index)=>slide.position === index+1 && slide.ref === refs[index]);
}

function capturedCaption(source, done, captionRef, refs, ownsCaption) {
  if (!source.caption) return null;
  const sameSlides = archiveHasOrderedSlides(done.message,refs);
  const verified = source.state === "success" && source.verification === "verified" && (sameSlides || ownsCaption);
  // A legacy run may have captured the caption before rejecting the slide set.
  // The archive must prove which exact ordered set and file it belonged to.
  const recovered = source.state === "unverified" && source.verification === "unverified" && source.refs === "[]" &&
    source.progress === incompleteCarouselFiles && source.sameRevision && sameSlides && ownsCaption;
  return verified || recovered ? savedCaption(captionRef,source.caption) : null;
}

function savedCaption(ref, caption) {
  if (typeof caption !== "string") return null;
  const file = {ref, mime:"text/markdown", bytes:Buffer.from(caption)};
  return captionArtifactText(file) ? file : null;
}

export function carouselRevisionPaths(task, message, request, {saved = false} = {}) {
  const refs = carouselAnswerSlides(message,request,task.text);
  if (saved && !refs.every(ref=>immutableImage.test(ref))) return [];
  return refs;
}

export function savedCarouselCaptionHistory(db, task) {
  if (changesCaption(task.text)) return [];
  const prior = previousCarouselRuns(db,task);
  return prior.some(source=>source.caption) ? prior : [];
}

export async function carouselRevisionFiles(db, api, task, {refs,message,files,previousCompletion,recordedCaption,prior}) {
  const byRef = new Map(files.map(file=>[file.ref,file]));
  const captionRef = carouselCaptionReference(message);
  let caption = captionRef && (byRef.get(captionRef) || savedCaption(captionRef,recordedCaption));
  let findCaption = captionRef && !caption && !changesCaption(task.text);
  const missing = new Set(refs.filter(ref=>!byRef.has(ref) && immutableImage.test(ref)));
  if (missing.size || findCaption) {
    for (const source of prior ?? previousCarouselRuns(db,task)) {
      if (!missing.size && !findCaption) break;
      const edit = findCaption && changesCaption(source.text);
      if (source.state !== "success" && source.state !== "unverified") {
        if (edit) findCaption = false;
        continue;
      }
      const done = await previousCompletion(source);
      if (findCaption && done) {
        const previousRef = carouselCaptionReference(done.message);
        const ownsCaption = previousRef && Array.isArray(done.turn_artifacts) && done.turn_artifacts.includes(previousRef);
        if (previousRef === captionRef) {
          caption = capturedCaption(source,done,captionRef,refs,ownsCaption);
          // A newly registered file can shadow an older workspace filename.
          if (caption || ownsCaption) findCaption = false;
        } else if (ownsCaption && archiveHasOrderedSlides(done.message,refs)) {
          findCaption = false;
        }
      }
      if (edit) findCaption = false;
      if (!done) continue;
      if (!missing.size || !Array.isArray(done.turn_artifacts)) continue;
      const linked = carouselSlideLinks(done.message).map(slide=>slide.ref);
      const refsToRead = linked.filter(ref=>missing.has(ref) && done.turn_artifacts.includes(ref));
      if (!refsToRead.length) continue;
      const inherited = await collectResults(api,task.session,{turn_artifacts:refsToRead});
      for (const file of inherited) {
        byRef.set(file.ref,file);
        missing.delete(file.ref);
      }
    }
  }
  const slides = refs.map(ref=>{
    const file = byRef.get(ref);
    if (file?.error || file?.mime?.startsWith("image/") && file.bytes?.length) return file;
    return {ref,error:"is no longer available"};
  });
  return [...slides,...(caption ? [caption] : [])];
}
