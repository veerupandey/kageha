import sharp from "sharp";
import { captionArtifactRef, frozenCaptionArtifactText } from "./carousel-caption.mjs";

export const instagramRequest = /^(?:(?:please|can you|could you)\s+)*(?:(?:post|publish|upload)(?:ing)?\b.+\b(?:to|on)\s+instagram|instagram draft)[.!?]*$/i;
export const instagramReplyPostRequest = /^(?:(?:let['’]s|please|go ahead and|can you|could you)\s+)?(?:post|publish)\s+(?:it|them|(?:this|that|the)\s+(?:carousel|post)|(?:these|those|the)\s+slides|this|that)(?:\s+(?:to|on)\s+instagram)?[.!?]*$/i;
const draftAction = /^(?:(?:please|can you|could you|would you)\s+)*(?:save|prepare|stage|make|create|turn)\s+(.+?)(?:,?\s+please)?[.!?]*$/i;
const draftForInstagram = /^(?:an? |the )?(?:private |unpublished )?(?:instagram draft|draft (?:on|for) instagram)(?:\s+and\s+(?:send|show|give)\s+me\s+(?:the\s+)?(?:private\s+)?review link)?$/i;
const draftSubject = /^(?:it|them|this|that|these|those|(?:(?:the|my|our|this|that|these|those) )?(?:(?:saved|final|finished|selected) )?(?:slides?|carousel|pictures?|images?|photos?|post))$/i;

export function instagramPrivateDraftRequest(text) {
  const content = draftAction.exec(text.trim())?.[1];
  if (!content) return false;
  if (draftForInstagram.test(content)) return true;
  const subject = /^(.+?)\s+(?:as|into)\s+(.+)$/i.exec(content);
  return !!subject && draftSubject.test(subject[1]) && draftForInstagram.test(subject[2]);
}
export const instagramDraftId = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i;

const lookUpDraft = /^(?:(?:can|could|would) you |please )*(?:where(?: is|['’]s)|show me|find|open|check|resend|pull up) (?:(?:the|my|our|this|that|your) )?(?:(?:saved|same|last|latest) )?(?:instagram (?:draft|post|carousel)|draft (?:for|on) instagram)(?: (?:you (?:just )?(?:created|made|prepared|saved|staged)|again))?(?:(?:\s*[:—]\s*| (?:with (?:the )?caption|called|titled) )(.+?))?[.!?]*$/i;
const internalLink = /\b(?:check|open|follow|look at|use) (?:your|the|this|that) (?:own )?(?:internal|private|review) link\b/i;
const editAndPostDraft = /^(?:ok(?:ay)?[, ]+)?(?:(?:let['’]s|please|(?:can|could) you) )?(?:edit|update) (?:the |this |that |my )?(?:saved |instagram )?draft and (?:post|publish)(?: it)?[.!?]*$/i;
const existingDraftCaption = /^(?:ok(?:ay)?[, ]+)?(?:(?:let['’]s|please|(?:can|could) you) )?(?:post|publish) (?:this|that) one[ ,:—]+((?!(?:to|on)\b).{4,2200})$/i;
export const quotedInstagramLookup = /^(?:(?:can|could|would) you |please )*(?:find|open|check|resend|show me|pull up) (?:it|this|that)(?: again)?[.!?]*$/i;
const captionChange = /^(?:(?:please|(?:can|could|would) you|let['’]s)\s+)*(?:edit|update|change|revise|rewrite|improve|tweak|replace|polish|shorten)\b[^.!?\n]{0,80}\bcaption(?:s)?\b/i;
const captionSubject = /\b(?:drafts?|instagram|carousels?|slides?|posts?)\b/i;
const captionText = value => value.normalize("NFC").replace(/[‘’]/g,"'").replace(/\s+/g," ").trim().toLowerCase();

const screenshotConfirmation = /^(?:yes|yeah|yep|correct|right|ok(?:ay)?)[, ]+\s*/i;
const screenshotReference = /^(?:(?:(?:i am|i['’]m) (?:talking about|referring to) )?(?:this|that|these|those|the) (?:same |exact |saved )?(?:one|slides?|carousel|draft|post|screenshot)(?: (?:you|we) (?:just )?(?:created|made|saved|prepared|staged))?|(?:this|that)(?: is|['’]s) (?:the one|it)|here it is|here(?: is|['’]s) the screenshot)(?=$|[.!?,;:—\s])/i;
const screenshotLookup = /^(?:(?:(?:did|can|could|would) you|were you able to) (?:find|open|check|pull up)|have you (?:found|opened|checked|pulled up)|(?:please )?(?:find|show me|open|check|pull up)) (?:it|(?:this|that)(?: (?:(?:saved|same|instagram) ){0,3}(?:one|draft|carousel|post|screenshot))?|(?:these|those) slides)(?: yet| already| again)?(?:,? please)?[.!?]*$/i;
const screenshotCaptionCommand = /^(?:(?:please|(?:can|could|would) you|let['’]s)\s+)*(?:edit|update|change|revise|rewrite|improve|tweak|replace|polish|shorten|make)\s+(?:(?:(?:the|this|that|its)\s+)?caption|(?:this|that|the attached)\s+(?:(?:same|saved|instagram)\s+){0,3}(?:draft|carousel|post|slide)['’]s\s+caption)\b/i;
const screenshotCaptionTarget = /^(?:for|of|on|in)\s+(?:this|that|the (?:attached|pictured|shown|same))\s+(?:(?:saved|same|instagram)\s+){0,3}(?:one|draft|carousel|post|screenshot|slides?)\b/i;
const screenshotCaptionTargets = /\b(?:for|of|on|in|from)\s+[^.!?,;:\n]{0,75}?\b(?:drafts?|carousels?|posts?|screenshots?|slides?)\b/gi;
const otherScreenshotTarget = /\b(?:another|different|other|latest|last|previous|new|first|second|third)\s+(?:(?:saved|instagram)\s+){0,2}(?:drafts?|carousels?|posts?|slides?|images?)\b/i;
const compoundScreenshotAction = /(?:[.!?,;:\n&]\s*|\b(?:and|or|then|also)\s+)(?:please\s+)?(?:post|publish|upload|schedule|archive|discard|delete|send|share|approve|regenerate|animate|redesign)\b/i;
const compoundVisualEdit = /(?:[.!?,;:\n&]\s*|\b(?:and|then|also)\s+)(?:please\s+)?(?:edit|update|change|replace|reorder|remove|add|create|make)\s+(?:(?:an?|the|this|that|its|our|your|new)\s+)*(?:slides?|images?|carousel|draft|preview|reel|video)\b/i;

export function instagramScreenshotIntent(text) {
  if (typeof text !== "string" || text.length > 2500 || /(?:https?:\/\/|\bwww\.|#instagram=)/i.test(text)) return null;
  const clean = text.trim();
  if (!clean) return "reference";
  const directive = clean.replace(screenshotConfirmation, "");
  const reference = screenshotReference.exec(directive);
  const instruction = reference ? directive.slice(reference[0].length).replace(/^[.!?,;:\n—\s]+/, "") : directive;
  if (reference && (!instruction || /^please[.!?]*$/i.test(instruction))) return "reference";
  if (screenshotLookup.test(instruction)) return "lookup";
  const edit = screenshotCaptionCommand.exec(instruction);
  if (!edit || otherScreenshotTarget.test(instruction) || compoundScreenshotAction.test(instruction) || compoundVisualEdit.test(instruction)) return null;
  const suffix = instruction.slice(edit[0].length).trim();
  if (/^(?:for|of|on|in)\b/i.test(suffix) && !screenshotCaptionTarget.test(suffix)) return null;
  for (const [target] of suffix.matchAll(screenshotCaptionTargets)) {
    if (!screenshotCaptionTarget.test(target)) return null;
  }
  return "edit";
}

export function isInstagramCaptionImage(files) {
  return files.length === 1 && /^image\/(?:jpeg|png|webp|heic|heif)$/i.test(files[0].mime) && !!files[0].bytes?.length;
}

const captionWords = value => value.normalize("NFKC").toLowerCase().replace(/['‘’]/g,"").match(/[\p{L}\p{N}]+/gu) || [];

// Require a distinctive literal caption fragment. Adjacent OCR lines may be one
// wrapped caption. The entire catalog must agree on one Instagram item.
export function screenshotCaptionMatch(drafts, lines) {
  if (!Array.isArray(lines) || !lines.length) return null;
  const words = captionWords(lines.slice(0,120).filter(line=>typeof line === "string").join(" ").slice(0,12000));
  const evidence = new Set();
  const length = 6;
  for (let index = 0; index + length <= words.length; index++) {
    const phrase = words.slice(index,index + length).join(" ");
    if (phrase.length >= 28) evidence.add(phrase);
  }
  let match = null;
  for (const draft of drafts) {
    const caption = captionWords((draft.caption || "").slice(0,2200));
    for (let index = 0; index + length <= caption.length; index++) {
      if (!evidence.has(caption.slice(index,index + length).join(" "))) continue;
      if (match && match.id !== draft.id) return null;
      match = draft;
      break;
    }
  }
  return match;
}

export function instagramCaptionEdit(text) {
  return typeof text === "string" && captionChange.test(text.trim()) && captionSubject.test(text);
}

export function instagramCaptionOnlyEdit(text) {
  return instagramCaptionEdit(text) && !compoundScreenshotAction.test(text) && !compoundVisualEdit.test(text);
}

// A caption task can inherit an exact selection from its conversation. The owner's
// caption text is evidence, even when topic routing put the conversation in the wrong work.
export function instagramCaptionTarget(db, lookup, task, origin, {quotedReceipt, text, requireExactEvidence = false} = {}) {
  if (!lookup || !instagramCaptionEdit(task?.text)) return null;
  const quote = quotedReceipt && db.prepare("SELECT text FROM outbox WHERE channel=? AND receipt=? AND state IN ('sent','delivered','read') ORDER BY rowid DESC LIMIT 1")
    .get(task.channel,quotedReceipt)?.text;
  const exact = new Set([task.text,text,quote].flatMap(value => value ? instagramReviewLinks(value,origin)?.ids ?? [] : []));
  if (exact.size) return exact.size === 1 ? lookup({id:[...exact][0]}).drafts[0] ?? null : null;
  const catalog = lookup().drafts;
  const evidence = [task.text,text,quote].filter(Boolean).map(captionText);
  const history = task.session && db.prepare(`SELECT text FROM tasks WHERE channel=? AND session=? AND id<?
    ORDER BY id DESC LIMIT 12`).all(task.channel,task.session,task.id).map(row=>captionText(row.text));
  function fromCaptions(excerpts) {
    const matches = new Map();
    for (const draft of catalog) {
      const opening = draft.caption.match(/^[^.!?\n]+/)?.[0].trim() || "";
      const anchor = captionText(opening);
      if (anchor.length < 22 || anchor.split(" ").length < 4 || !excerpts.some(value=>value.includes(anchor))) continue;
      const found = lookup({query:opening});
      if (found.total !== 1 || found.drafts[0].id !== draft.id) return {ambiguous:true};
      matches.set(draft.id,draft);
    }
    return {draft:matches.size === 1 ? [...matches.values()][0] : null,ambiguous:matches.size > 1};
  }
  const direct = fromCaptions(evidence);
  if (direct.draft || direct.ambiguous) return direct.draft ?? null;
  const recent = fromCaptions(history || []);
  if (recent.draft || recent.ambiguous) return recent.draft ?? null;
  if (requireExactEvidence) return null;
  const work = db.prepare("SELECT work FROM personal_work_runs WHERE task=?").get(task.id)?.work;
  if (Number.isSafeInteger(work)) {
    const found = lookup({work});
    if (found.total === 1 && !found.drafts[0].stale) return found.drafts[0];
  }
  return null;
}

export function instagramReviewLinks(text, origin) {
  const expected = URL.parse(origin || "");
  if (expected?.protocol !== "https:") return null;
  const ids = new Set();
  let settings = false;
  for (const raw of text.match(/https:\/\/[^\s<>"\x60’”\[\]()]+/gi) ?? []) {
    const url = URL.parse(raw.replace(/[.,!?;:]+$/,""));
    if (url?.origin !== expected.origin || url.username || url.password || url.search ||
        !["/personal","/personal/"].includes(url.pathname)) continue;
    const id = /^#instagram=(.+)$/i.exec(url.hash)?.[1];
    if (instagramDraftId.test(id ?? "")) ids.add(id.toLowerCase());
    if (url.hash === "#settings") settings = true;
  }
  return ids.size || settings ? {ids:[...ids],settings} : null;
}

export function instagramDraftLookupIntent(text, origin) {
  const links = instagramReviewLinks(text,origin);
  if (links) return links;
  const trimmed = text.trim();
  if (/^check (?:this|the) instagram post[.!?]*$/i.test(trimmed)) return null;
  const draft = lookUpDraft.exec(trimmed);
  const caption = existingDraftCaption.exec(trimmed)?.[1];
  if (!draft && !caption && !editAndPostDraft.test(trimmed) && !internalLink.test(text)) return null;
  const query = (draft?.[1] ?? caption)?.trim().replace(/^["'“‘]|["'”’]$/g,"");
  return {ids:[],...(query && {query})};
}

// A publish request is tied to saved results, including their order. No model
// response can substitute paths or assets from another work item.
export function instagramSource(db, channel, { target, work, verifiedOnly = false } = {}) {
  const scope = work ?? db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
  const scoped = scope != null;
  const rows = db.prepare(`
    SELECT t.id, t.text, coalesce(w.objective,t.text) AS label, f.refs, f.caption,
      r.work, r.revision
    FROM personal_final f JOIN tasks t ON t.id=f.task
      LEFT JOIN personal_work_runs r ON r.task=t.id LEFT JOIN personal_work w ON w.id=r.work
    WHERE t.state IN ('success','unverified') AND json_valid(f.refs) AND json_array_length(f.refs)>0
      AND (NOT ? OR t.state='success' AND f.verification='verified')
      AND (t.channel=? OR (? AND r.work=? AND t.channel IN ('imessage','whatsapp')))
      AND (CASE WHEN ? IS NOT NULL THEN t.id=? ELSE (NOT ? OR r.work=?) END)
      AND (r.work IS NULL OR r.revision=w.revision OR t.id=?)
    ORDER BY t.id DESC LIMIT 80`)
    .all(Number(verifiedOnly),channel,Number(!target && scoped && ["imessage","whatsapp"].includes(channel)),scope ?? null,
      target?.id ?? null,target?.id ?? null,Number(scoped),scope ?? null,target?.id ?? null);
  const choices = new Map();
  const file = db.prepare(`SELECT mime FROM result_files JOIN result_bytes USING(hash)
    WHERE id=? AND task=? AND length(bytes) BETWEEN 1 AND 16777216`);
  for (const row of rows) {
    const refs = instagramSlideRefs(row);
    if (!refs) continue;
    const images = refs.map(ref => file.get(row.id + ":" + ref,row.id));
    if (!images.every(isInstagramPhoto)) continue;
    if (!choices.has(row.work ?? row.id)) choices.set(row.work ?? row.id,row);
  }
  const options = [...choices.values()];
  return {source: options.length === 1 ? options[0] : null, choices: options.slice(0,2)};
}

// Apple may attach a reply to the owner's opening message instead of the
// carousel delivered below it. Only a single verified result in that scope fits.
export function instagramPostReplySource(db, channel, target, {ownerRoot, messageTime, namedDestination} = {}) {
  if (!target || target.quotedPdf || target.quotedVideo) return null;
  let source = instagramSource(db,channel,{target,verifiedOnly:true}).source;
  if (ownerRoot) {
    if (!Number.isFinite(messageTime) || !target.session ||
        !db.prepare("SELECT 1 FROM sqlite_schema WHERE name='hosted_inbound'").get() ||
        !db.prepare("SELECT 1 FROM hosted_inbound WHERE id=? AND request=?").get(ownerRoot,target.request)) return null;
    const candidates = db.prepare(`SELECT later.task AS id FROM personal_work_runs anchor
      JOIN personal_work_runs later ON later.work=anchor.work AND later.revision=anchor.revision AND later.task>=anchor.task
      JOIN tasks t ON t.id=later.task AND t.channel=? AND t.session=? AND t.state='success'
      JOIN personal_final f ON f.task=t.id AND f.verification='verified' AND json_array_length(f.refs)>0
      JOIN outbox o ON o.id='result:'||t.id AND o.channel=t.channel AND o.state IN ('delivered','read')
      JOIN hosted_receipts receipt ON receipt.receipt=o.receipt AND receipt.state='delivered'
      JOIN phone_delivery_times time ON time.id=o.id AND time.delivered<=? WHERE anchor.task=?`)
      .all(channel,target.session,messageTime,target.id)
      .map(candidate=>instagramSource(db,channel,{target:candidate,verifiedOnly:true}).source).filter(Boolean);
    if (candidates.length !== 1 || source && source.id !== candidates[0].id) return null;
    [source] = candidates;
  }
  if (!source || !instagramStagingLineage(db,source.id,true)) return null;
  if (namedDestination) return source;
  const history = source.work == null ? [source] : db.prepare(`SELECT t.text FROM personal_work_runs r
    JOIN tasks t ON t.id=r.task WHERE r.work=? AND r.revision<=? AND t.id<=? AND t.channel=? ORDER BY t.id DESC`)
    .all(source.work,source.revision,source.id,channel);
  const otherDestination = /\b(?:linkedin|tiktok|facebook|pinterest|youtube)\b|\b(?:for|on|to) threads\b/i;
  const instagram = /\b(?:instagram|insta)\b/i;
  const destination = history.find(({text})=>instagram.test(text) || otherDestination.test(text));
  return destination && instagram.test(destination.text) && !otherDestination.test(destination.text) ? source : null;
}

export function instagramStagingLineage(db, source, allowRecovery = false) {
  const saved = db.prepare(`SELECT r.work,r.revision,w.revision AS current,t.channel,t.session FROM personal_work_runs r
    JOIN personal_work w ON w.id=r.work JOIN tasks t ON t.id=r.task WHERE r.task=?`).get(source);
  if (!saved || saved.revision === saved.current) return {};
  if (!allowRecovery || saved.channel !== "imessage" || !saved.session || saved.current !== saved.revision+1 ||
      !db.prepare("SELECT 1 FROM sqlite_schema WHERE name='hosted_inbound'").get()) return null;
  const newer = db.prepare(`SELECT t.id,t.channel,t.session,t.text,t.state,r.correction,t.decision,
      (owner.id IS NOT NULL AND owner.text=t.text) AS authenticated,
      EXISTS(SELECT 1 FROM personal_final WHERE task=t.id) OR EXISTS(SELECT 1 FROM result_files WHERE task=t.id)
        OR EXISTS(SELECT 1 FROM incoming_files WHERE task=t.id) OR EXISTS(SELECT 1 FROM personal_revision_sources WHERE task=t.id) AS hasChanges
    FROM personal_work_runs r JOIN tasks t ON t.id=r.task
    LEFT JOIN hosted_inbound arrival ON arrival.request=t.request
    LEFT JOIN inbox owner ON owner.id='linq:'||arrival.id AND owner.channel=t.channel
    WHERE r.work=? AND r.revision>?`).all(saved.work,saved.revision);
  if (newer.length !== 1) return null;
  const [run] = newer;
  const step = run.decision && JSON.parse(run.decision);
  // An older gateway mistook this specific blocked staging action for a revision.
  if (run.authenticated && run.channel === saved.channel && run.session === saved.session && run.state === "waiting" &&
      run.text === run.correction && instagramReplyPostRequest.test(run.text) && !run.hasChanges &&
      step?.action === "ask_human" && /\bproject photos\b/i.test(step.question || "")) return {stagingRecovery:run.id};
  return null;
}

const isInstagramPhoto = file => ["image/png","image/jpeg","image/webp"].includes(file?.mime);
function instagramSlideRefs(row) {
  const captionRef = captionArtifactRef(row.caption);
  const saved = JSON.parse(row.refs);
  if (!Array.isArray(saved) || saved.some(ref=>typeof ref !== "string" || !ref)) return null;
  const refs = captionRef ? saved.filter(ref=>ref !== captionRef) : saved;
  return refs.length && refs.length <= 10 ? refs : null;
}

export function instagramFiles(db, source) {
  const row = db.prepare("SELECT refs,caption FROM personal_final WHERE task=?").get(source);
  if (!row) return null;
  const refs = instagramSlideRefs(row);
  if (!refs) return null;
  const file = db.prepare(`SELECT mime,hash,bytes FROM result_files JOIN result_bytes USING(hash)
    WHERE id=? AND task=? AND length(bytes) BETWEEN 1 AND 16777216`);
  const files = refs.map(ref=>file.get(source + ":" + ref, source));
  if (!files.every(isInstagramPhoto)) return null;
  const captionRef = captionArtifactRef(row.caption);
  if (!captionRef) return {files,caption:row.caption};
  const caption = frozenCaptionArtifactText(file.get(source + ":" + captionRef,source));
  return {files,caption,...(!caption && {captionMissing:true})};
}

export async function instagramJpegs(files) {
  const options = {limitInputPixels:24_000_000,failOn:"warning"};
  const first = await sharp(Buffer.from(files[0].bytes),options).metadata();
  const rotated = first.orientation >= 5 && first.orientation <= 8;
  const ratio = Math.min(1.91,Math.max(0.8,rotated ? first.height / first.width : first.width / first.height));
  const height = Math.round(1080 / ratio);
  const images = [];
  for (const file of files) {
    const bytes = await sharp(Buffer.from(file.bytes),options).rotate()
      .resize(1080,height,{fit:"contain",background:"#ffffff"})
      .flatten({background:"#ffffff"}).jpeg({quality:88}).toBuffer();
    images.push(bytes);
  }
  return images;
}
