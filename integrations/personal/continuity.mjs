import { isIP } from "node:net";
import { captionArtifactRef, captionArtifactText } from "./carousel-caption.mjs";
import { awaitsVisualApproval, hasVisualQualityFeedback, localVideoRenderingOnly, pictureFollowup, requiresSceneMotion, revisesVisual, savedSlidePositions, wantsPicture, wantsSavedMotion, wantsVideoDeliverable } from "./phone-text.mjs";
import { conversationFollowupIntent, executionFollowupKind, isDelegatedResearchFollowup, isLightConversation, namedFollowupWork, projectFocus, topicOptions, topicSession, topicTranscript } from "./topic-routing.mjs";
import { savedProductReference } from "./storefront-reference.mjs";
// Each authenticated Personal gateway owns one journal. Rust continues to own
// run checkpoints and approval receipts. Task revisions link those two stores.
const enabled = new WeakMap();
const preferenceValues = {
  tone: ["warm", "direct"],
  format: ["brief", "detailed", "bullets"],
  updates: ["milestones", "final only"],
};

export function initContinuity(db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS personal_work(id INTEGER PRIMARY KEY, objective TEXT NOT NULL,
      revision INTEGER NOT NULL DEFAULT 1, current_task INTEGER NOT NULL, updated INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_work_runs(task INTEGER PRIMARY KEY, work INTEGER NOT NULL,
      revision INTEGER NOT NULL, correction TEXT, lane TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS personal_work_revision ON personal_work_runs(work,revision);
    CREATE TABLE IF NOT EXISTS personal_revision_sources(task INTEGER PRIMARY KEY, source INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_carousel_corrections(task INTEGER PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_carousel_correction_retries(task INTEGER PRIMARY KEY, previous INTEGER NOT NULL, original INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_revision_images(task INTEGER PRIMARY KEY, file TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_draft_motion(task INTEGER PRIMARY KEY, draft TEXT NOT NULL, version TEXT NOT NULL,
      source INTEGER NOT NULL, frames TEXT NOT NULL, brief TEXT NOT NULL, isolated INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_visual_plan_runs(task INTEGER PRIMARY KEY, plan INTEGER NOT NULL UNIQUE);
    CREATE TABLE IF NOT EXISTS personal_event_preparations(request TEXT PRIMARY KEY,event INTEGER NOT NULL,invitation TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS personal_event_preparations_event ON personal_event_preparations(event);
    CREATE TABLE IF NOT EXISTS personal_event_discovery(request TEXT PRIMARY KEY,quoted_event INTEGER,selection TEXT,choices TEXT);
    CREATE TABLE IF NOT EXISTS personal_event_preparation_mail(request TEXT PRIMARY KEY,messages TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_event_preparation_attempts(request TEXT PRIMARY KEY,
      message TEXT NOT NULL, revision INTEGER NOT NULL, admission TEXT);
    CREATE TABLE IF NOT EXISTS personal_event_preparation_authorizations(request TEXT PRIMARY KEY, authorization TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_reference_approval_status(outbox TEXT PRIMARY KEY,task INTEGER NOT NULL,approval TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_media_recovery(task INTEGER PRIMARY KEY,token TEXT NOT NULL UNIQUE,
      approval TEXT,digest TEXT,continuation INTEGER UNIQUE);
    CREATE TABLE IF NOT EXISTS personal_video_generation_limits(task INTEGER PRIMARY KEY,turn TEXT NOT NULL,status INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_final(task INTEGER PRIMARY KEY, refs TEXT NOT NULL,
      caption TEXT, verification TEXT NOT NULL, evidence TEXT NOT NULL DEFAULT '[]');
    CREATE TABLE IF NOT EXISTS personal_routed_model(task INTEGER PRIMARY KEY, model TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_contact_decisions(task INTEGER PRIMARY KEY,
      proposal TEXT NOT NULL, state TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_preferences(key TEXT PRIMARY KEY, value TEXT NOT NULL,
      origin TEXT NOT NULL, source TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_preference_signals(work INTEGER NOT NULL,key TEXT NOT NULL,
      value TEXT NOT NULL, PRIMARY KEY(work,key));
  `);
}

export function configureContinuity(db, value) {
  if (value === true || value === "imessage") enabled.set(db, value);
  else enabled.delete(db);
}

export function continuityEnabled(db, channel) {
  const value = enabled.get(db);
  return value === true
    ? !channel || channel === "imessage" || channel === "whatsapp"
    : value === "imessage" && (!channel || channel === "imessage");
}

export const resendRequest = /^(?:\/?files|resend files|give me (?:it )?in (?:this )?chat|(?:send|give|put|attach) (?:it|them|that|(?:me )?(?:all (?:five |5 )?)?(?:the )?(?:slides|files|images))(?: (?:here|(?:to me )?in (?:this )?chat|with (?:the )?captions?))*|send (?:it|them) in this thread)[.!?]*$/i;
export const modelQuestion = /^(?:what|which) model (?:are you using|is this|are you|(?:did you|do you) use)[.!?]*$/i;
export const instagramLink = /https:\/\/(?:www\.)?instagram\.com\/(?:p|reel)\/[\w-]+\/?(?:\?[^\s]+)?/i;
export const publishCheck = /^(?:i (?:just )?(?:published|posted) (?:it|the (?:post|carousel))[,. ]+(?:please )?(?:verify|check)(?: it)?|(?:verify|check) (?:if|whether) (?:it|the (?:post|carousel)) (?:is|went) live|check (?:this|the) (?:instagram )?post)[.!?]*(?:\s+https:\/\/(?:www\.)?instagram\.com\/(?:p|reel)\/[\w-]+\/?(?:\?[^\s]+)?)?$/i;
export const followsWork = /^(?:(?:sounds good[, ]+|okay[, ]+)?(?:go ahead|proceed)|carry on|continue|try again|retry|pick up where we left off|(?:please |(?:can|could) you )?(?:update|revise|finish|finali[sz]e) (?:it|them|that|the (?:slides|carousel|draft|plan)))[.!?]*$/i;
export const correctsWork = /^(?:(?:sorry[,. ]+)?(?:actually|instead|only|change|make (?:it|that)|i can only|after \d|before \d)\b|(?:update|revise) (?:it|that)\b)/i;
export const artifactCorrection = /^(?:(?:please |(?:can|could|would) you )?(?:fix|repair|debug) (?:it|that|this|the (?:link|file|page|button|download))\b|(?:(?:i(?:’m|'m| am)? )?(?:can(?:not|’t|'t)|could(?:n’t|n't| not)|not able to)|(?:the )?(?:next|back|link|file|page|download|button) (?:doesn’t|doesn't|won’t|won't|does not|will not)) (?:click|tap|go|open|load|download|advance|work)\b|(?:it|that|this) (?:isn’t|isn't|is not|doesn’t|doesn't|does not) working\b)/i;
const requestsElaboration = /^(?:(?:i (?:don’t|don't|do not) (?:follow|understand|get it)(?:[.!?, ]|$))|(?:what do you mean|(?:can you )?explain (?:that|it) (?:again|more|with|in)|tell me more about (?:that|it))\b)/i;

export const quickQuestion = /^(?:what|which|who|when|why|how many|how much|is|are|can|could|do|does|give me one)\b.{0,160}[?]$/i;
const substantive = /\b(?:research|compare|create|make|find|prepare|plan|book|schedule|slides|carousel|design|write|check (?:the|my))\b/i;
const attachmentSubject = /\b(?:slides?|carousel|images?|files?|draft|caption|video|attachment|diagram)\b/i;
const errand = /\b(?:reservation|restaurant|appointment|book|checkout|purchase|buy|publish|send (?:an? )?(?:text|e-?mail)|contact)\b/i;

export function workRun(db, task) {
  return db.prepare(`SELECT w.*, r.revision AS run_revision,r.lane FROM personal_work_runs r
    JOIN personal_work w ON w.id=r.work WHERE r.task=?`).get(task);
}

export function managedTaskStatus(db, task) {
  const final = db.prepare("SELECT refs,verification FROM personal_final WHERE task=?").get(task.id);
  if (!final) return null;
  const refs = JSON.parse(final.refs);
  if (!refs.length) return null;
  const receipt = db.prepare("SELECT state FROM outbox WHERE id=? OR id=?");
  const status = refs.map(ref => {
    const key = "file:" + task.id + ":" + ref;
    return receipt.get(key,key+":link")?.state;
  });
  const delivered = status.filter(state => state === "delivered" || state === "read").length;
  const queued = status.filter(state => state === "pending" || state === "scheduled").length;
  return (final.verification === "verified" ? "The result is verified." : "The result is unverified.")
    + " " + delivered + " of " + refs.length + (refs.length === 1 ? " file" : " files") + " confirmed delivered." + (queued ? " " + queued + " queued." : "");
}

export function quotedTask(db, channel, receipt, originalRequest) {
  if (!receipt) return null;
  const row = db.prepare(`SELECT o.id, f.task AS file_task, f.id AS file, f.mime FROM outbox o
    LEFT JOIN result_delivery d ON d.id=o.id LEFT JOIN result_files f ON f.id=d.file
    WHERE o.channel=? AND o.receipt=? AND o.state IN ('sent','delivered','read')
    ORDER BY o.rowid DESC LIMIT 1`).get(channel, receipt);
  // Resends have their own message IDs but still point to the frozen original file.
  if (row?.file_task != null) {
    const task = db.prepare("SELECT * FROM tasks WHERE id=? AND channel=?").get(row.file_task,channel);
    if (task && row.mime?.startsWith("video/")) return {...task,quotedVideo:row.file};
    if (task && row.mime?.startsWith("image/")) return {...task,quotedImage:row.file};
    return task && row.mime === "application/pdf" ? {...task,quotedPdf:row.file} : task;
  }
  // Hosted PDFs travel as private links and have no native media delivery row.
  const pdf = row?.id.startsWith("file:") ? db.prepare("SELECT id,task FROM result_files WHERE id=? AND mime='application/pdf'").get(row.id.slice(5))
    : row?.id.startsWith("resend:") ? db.prepare(`SELECT f.id,f.task FROM result_request_scopes s JOIN result_files f ON f.id=s.file
      WHERE s.kind='quoted-pdf' AND f.mime='application/pdf' AND ?='resend:'||s.request||':'||substr(f.id,instr(f.id,':')+1)`).get(row.id) : null;
  if (pdf) {
    const task = db.prepare("SELECT * FROM tasks WHERE id=? AND channel=?").get(pdf.task,channel);
    if (task) return {...task,quotedPdf:pdf.id};
  }
  const id = /^(?:result|milestone|file|decision|task-ack):(\d+)/.exec(row?.id || "")?.[1];
  if (id) return db.prepare("SELECT * FROM tasks WHERE id=? AND channel=?").get(Number(id), channel);
  if (/^(?:event:\d+:|ack:linq:)/.test(row?.id || "") &&
      db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='event_notices'").get()) {
    const preparation = db.prepare(`SELECT t.* FROM event_notices n
      JOIN personal_event_preparations p ON p.event=n.event
      JOIN tasks t ON t.request=p.request
      WHERE n.outbox=? AND t.channel=? AND t.session IS NOT NULL AND t.state<>'cancelled'
      ORDER BY t.id DESC LIMIT 1`).get(row.id,channel);
    if (preparation) return preparation;
  }
  // A carrier can return the owner's opening message as the thread root.
  return originalRequest
    ? db.prepare("SELECT * FROM tasks WHERE request=? AND channel=?").get(originalRequest, channel)
    : null;
}

export function eventPreparation(db, task, includeRelated = false) {
  const original = db.prepare("SELECT event,invitation FROM personal_event_preparations WHERE request=?").get(task.request);
  if (original || !includeRelated) return original;
  return db.prepare(`SELECT p.event,p.invitation FROM personal_work_runs current
    JOIN personal_work_runs prior ON prior.work=current.work
    JOIN tasks t ON t.id=prior.task AND t.channel=?
    JOIN personal_event_preparations p ON p.request=t.request
    WHERE current.task=? AND t.state<>'cancelled' ORDER BY t.id DESC LIMIT 1`).get(task.channel,task.id);
}

// Resolve feedback from recent delivered results in the owner's conversation.
export function deliveredFollowup(db, channel, text) {
  const repair = artifactCorrection.test(text);
  const visual = revisesVisual(text);
  if (!repair && !visual && !requestsElaboration.test(text) && !pictureFollowup(text)) return null;
  const results = db.prepare(`SELECT t.*, EXISTS(SELECT 1 FROM result_files f WHERE f.task=t.id) AS has_file,
    EXISTS(SELECT 1 FROM result_files f WHERE f.task=t.id AND
      (f.mime LIKE 'image/%' OR f.mime LIKE 'video/%')) AS has_visual
    FROM outbox o JOIN tasks t ON o.id='result:'||t.id
    WHERE o.channel=? AND t.channel=o.channel
      AND (o.state IN ('sent','delivered','read') OR (? AND o.state='pending'))
      AND t.request NOT LIKE 'watch-%' AND t.session IS NOT NULL
    ORDER BY o.rowid DESC LIMIT 12`).all(channel,Number(!repair && !visual));
  if (visual) return results[0]?.has_visual ? results[0] : null;
  if (!repair) return results[0] || null;
  for (const previous of results) {
    if (previous.has_file) return previous;
    if (!artifactCorrection.test(previous.text)) break;
  }
  return null;
}

export const revisesAnswer = /^(?:(?:how )?(?:can|could|do|should|would) (?:we|i|you) |please )?(?:make|improve|change|update|revise|finish|extend|expand) (?:it|this|that|them)\b/i;
const expandsAnswer = /^(?:(?:how )?(?:can|could|should|would) (?:we|i|you) |please )?add (?:a few more|some more|more|another|one more|an additional) ([^.!?\n]+)/i;
const revisesNamedAnswer = /^(?:(?:can|could|would) (?:you|we) |please )?(?:make|update|revise|expand|improve) (?:the |my )?(.{3,120}?) (?:more |less |interactive\b|again\b)/i;
const refersToAnswer = /^(?:how (?:can|could|do|should|would) (?:we|i|you) use (?:it|this|that|them)\b|(?:please )?(?:match|compare|combine|pair|adapt|use) (?:it|this|that|them) (?:with|to|for|in|as|against)\b)/i;
const acceptsOffer = /^(?:yes(?:[ ,]+please)?|sure(?:[ ,]+please)?|go ahead|please do)[.!]*$/i;
const namesEarlierAnswer = /^(.{3,130}?)\s+(?:(?:that|which) )?you (?:sent|shared|made|wrote|showed|told(?: me)?)(?: (?:earlier|before|yesterday))?[.!?]*$/i;
const endsInQuestion = /\?[\s\p{Extended_Pictographic}\uFE0F]*$/u;
const offersToContinue = /(?:^|[.!?]\s+)(?:would you like me to|do you want me to|want me to|shall i|should i)\b[^?\n]{0,240}\?/i;
const slideWork = /\b(?:slides?|carousel)\b/i;
const executionPlan = /\b(?:implementation plan|next steps?|ready to (?:make|create|build|start|generate))\b|(?:^|\n)\s*plan:/i;
const savedVisual = "(?:(?:the|my|our) )?(?:(?:current|existing|saved|approved|final|same|original) ){0,4}(?:previews?|slides?|carousels?)";
const keepSavedVisuals = new RegExp(`\\b(?:keep|leave|retain|preserve) ${savedVisual}(?: and ${savedVisual})* (?:exactly )?(?:unchanged|intact|as is|as they are)\\b`,"gi");
const changesSavedVisual = /\b(?:edit|revise|redo|remake|redesign|rework|regenerate|rerender|change|update|replace|create|make|finish|animate)\b[^.!?\n]{0,100}\b(?:previews?|slides?|carousel)\b/i;
const productSubject = "(?:tin|whisk|box|bag|pouch|bottle|label|packaging|bowl)";
const photoNoun = "(?:photos?|images?|pictures?)";
const subjectBeforePhoto = new RegExp(`^(.{0,160}\\b${productSubject}) ${photoNoun}\\b`,"i");
const subjectAfterPhoto = new RegExp(`\\b${photoNoun} (?:of|showing|featuring) (.{1,160})`,"i");
const exactProductSubject = new RegExp(`(?<![\\w./-])${productSubject}(?![\\w/-]|\\.[a-z0-9])`,"gi");
const photoCommands = "find|locate|retrieve|get|fetch|attach|send|show|give|deliver|return|use";
const photoAction = new RegExp(`^(?:for [^,]{1,120},\\s*)?(?:(?:when|once|after) (?:i|we) (?:say|give|approve) [^,:—]{1,80}[,:—]\\s*)?(?:(?:please|now|actually|then|also|first)[, ]+|(?:can|could|would) you +)*(?:(?:${photoCommands}) +|(?:i|we) (?:need|want|would like) +)`,"i");
const nextPhotoAction = new RegExp(`(?<=[.!?])\\s+|;|\\s+(?:and|or|then)\\s+(?=(?:${photoCommands}) )`,"i");
const asksAboutPhoto = /^(?:where|whether|how|why|when)\b|^(?:(?:the|an?|exact|official|product) )*(?:article|page|link|listing|source|details?|instructions?) (?:of|for|that|with|which|about|showing|containing|including)\b/i;

export function storefrontPhotoSubject(ownerText) {
  const subjects = new Set();
  const official = new Set();
  const lines = ownerText.split("\n").filter(line=>!/^[ \t]*>/.test(line));
  for (const sentence of lines.flatMap(line=>line.split(nextPhotoAction))) {
    const action = sentence.trim();
    const lead = photoAction.exec(action);
    if (!lead) continue;
    const body = action.slice(lead[0].length).split(/,\s*(?:keep|keeping|leave|preserve)\b/i,1)[0];
    if (asksAboutPhoto.test(body)) continue;
    const description = body.split(/\b(?:(?:from|via)\b|https?:\/\/)/i,1)[0];
    const sourced = /\b(?:official|storefront|manufacturer)\b/i.test(body.replace(/https?:\/\/\S+/gi,""));
    for (const phrase of [subjectBeforePhoto.exec(description)?.[1],subjectAfterPhoto.exec(description)?.[1]]) {
      if (phrase && !/\b(?:no|not|except|without|instead of)\b/i.test(phrase)) {
        for (const match of phrase.match(exactProductSubject) || []) {
          const subject = match.toLowerCase();
          subjects.add(subject);
          if (sourced) official.add(subject);
        }
      }
    }
  }
  return subjects.size === 1 && official.size === 1 ? official.values().next().value : undefined;
}

const exactStorefrontPlan = new RegExp(
  `^(?:for the (?:[\\p{L}\\p{N}-]+ ){0,8}(?:carousel|slides), )?when I say Go, (?:please )?(?:find|locate|retrieve|get|fetch) ` +
  `the (?:exact )?official (?:(?<photoFirst>photo|image|picture) of (?:the )?)?` +
  `(?:"(?<straight>[^"]{1,200})"|“(?<curly>[^”]{1,200})”) (?:matcha )?(?<subject>${productSubject})` +
  `(?: (?<photoLast>photo|image|picture))?(?: \\(SKU[:#]? (?<sku>[A-Za-z0-9][A-Za-z0-9._/-]{0,79})\\))? ` +
  `(?:from|on) (?<source>https://\\S{1,4088})$`,"iu");
const exactPhotoDelivery = /^(?:attach|send)(?: me)? (?:one|exactly one|just that|only that) (?:unedited|original|unedited original|original unedited) (?:photo|image|picture)(?<link> and .+)?$/i;
const exactSourceLink = /^(?:give me|include|send me) the (?:exact |official )?(?:link where it[’']s published|product[- ]page link|link to the official product page|source URL|source link)$/i;
const waitForGo = /^(?:for now, )?confirm the plan and wait(?: for (?:my|our) go[- ]ahead)?$/i;

export function officialPhotoLookup(text) {
  const clauses = text.trim().split(/\r?\n|(?<=\.)\s+/).map(clause=>clause.trim().replace(/\.$/,"")).filter(Boolean);
  const [request, deliver, ...rest] = clauses;
  const exact = exactStorefrontPlan.exec(request || "")?.groups;
  const delivery = exactPhotoDelivery.exec(deliver || "")?.groups;
  if (!exact || !delivery || !!exact.photoFirst === !!exact.photoLast) return null;
  const link = delivery.link ? delivery.link.slice(" and ".length) : rest.shift();
  if (!exactSourceLink.test(link || "") ||
      rest.some(clause=>!waitForGo.test(clause) && clause.replace(keepSavedVisuals,"") !== "")) return null;
  const title = exact.straight ?? exact.curly;
  const subject = exact.subject.toLowerCase();
  if (subject !== storefrontPhotoSubject(request) ||
      !/^[\p{L}\p{N}][\p{L}\p{M}\p{N} &'’.,+()/_®™-]*$/u.test(title) || title.trim() !== title) return null;
  const source = exact.source;
  if (/[\\\x00-\x20<>"'`#]/.test(source) || source.slice(8).split(/[/?]/,1)[0].includes("@")) return null;
  try {
    const url = new URL(source);
    if (url.protocol !== "https:" || url.username || url.password || url.port || isIP(url.hostname) ||
        !url.hostname.includes(".") || url.hostname.endsWith(".") || /\.(?:localhost|local|internal)$/.test(url.hostname)) return null;
  } catch { return null; }
  return {product_url:source,expected_product:title,expected_image_subject:subject,
    ...(exact.sku && {expected_sku:exact.sku})};
}

export function deferredVisualPlan(request, objective = "") {
  const text = request.split("\n").filter(line => !/^[ \t]*>/.test(line)).join("\n");
  if (!awaitsVisualApproval(text)) return null;
  const video = wantsVideoDeliverable(text,{afterApproval:true});
  const subject = storefrontPhotoSubject(text);
  const findPhoto = /\b(?:find|locate|retrieve|get) (?:(?:me|an?|the|original|exact|official|product|reference|source|matching|correct|actual) ){0,6}(?:photos?|images?|pictures?)\b/i;
  const excludesPhoto = /\b(?:no|without|instead of) (?:any |the )?(?:photos?|images?|pictures?)\b|\btext[- ]only\b/i;
  // A correction can change the variant without repeating the older plan's
  // attachment verb. Only inherit from an explicit deferred picture request.
  const picture = !excludesPhoto.test(text) && (!!subject || wantsPicture(text,{afterApproval:true}) || findPhoto.test(text) ||
    awaitsVisualApproval(objective) && (wantsPicture(objective,{afterApproval:true}) || findPhoto.test(objective) || storefrontPhotoSubject(objective)) &&
      /\b(?:photos?|images?|pictures?)\b/i.test(text));
  if (!picture && !video && !slideWork.test(text)) return null;
  const singlePicture = picture && /\b(?:attach|send|show|give|deliver) (?:me )?(?:(?:exactly |just |only )?one |(?:just|only) (?:that|the|this) )(?:[\w-]+ ){0,5}(?:photo|image|picture)\b/i.test(text);
  const remaining = (singlePicture || subject) && !video ? text.replace(keepSavedVisuals,"") : text;
  const preservesSavedVisuals = remaining !== text &&
    !changesSavedVisual.test(remaining) && !revisesVisual(remaining,objective);
  return {text,picture,video,singlePicture,preservesSavedVisuals};
}

function visualPlanForGo(db, anchor, channel, quoted) {
  const work = workRun(db,anchor.id);
  if (!work) return null;
  const candidates = db.prepare(`SELECT t.*, p.task AS execution,
    (t.state IN ('success','unverified') AND (o.state IN ('sent','delivered','read') OR
      (o.state='pending' AND EXISTS(SELECT 1 FROM phone_delivery_times d WHERE d.id=o.id AND d.offered IS NOT NULL)))) AS confirmed
    FROM tasks t
    JOIN personal_work_runs r ON r.task=t.id
    LEFT JOIN outbox o ON o.id='result:'||t.id AND o.channel=t.channel
    LEFT JOIN personal_visual_plan_runs p ON p.plan=t.id
    LEFT JOIN personal_work_runs execution ON execution.task=p.task
    WHERE r.work=? AND t.channel=? AND t.session=? AND t.request NOT LIKE 'watch-%'
      AND (r.revision=? OR execution.revision=?)
    ORDER BY t.id DESC`).all(work.id,channel,anchor.session,work.revision,work.revision);
  for (const plan of candidates) {
    if (!deferredVisualPlan(plan.text,work.objective)) continue;
    if (quoted && quoted.id !== plan.id && quoted.id !== plan.execution) return null;
    return plan;
  }
  return null;
}

export function bindVisualPlan(db, task, plan) {
  db.prepare("INSERT INTO personal_visual_plan_runs VALUES(?,?)").run(task,plan);
  const work = workRun(db,task);
  if (work && savedVisualPlan(db,task,work.objective)?.video) cancelOlderFinalVideoResends(db,work.id,task);
}

export function savedVisualPlan(db, task, objective) {
  const plan = db.prepare(`SELECT t.text, t.id<>r.work AS later,
    EXISTS(SELECT 1 FROM incoming_files f WHERE f.task=t.id) AS attachments
    FROM personal_visual_plan_runs p JOIN personal_work_runs r ON r.task=p.task
    JOIN tasks t ON t.id=p.plan WHERE p.task=coalesce(
      (SELECT task FROM personal_media_recovery WHERE continuation=?),?)`).get(task,task);
  const visual = plan && deferredVisualPlan(plan.text,objective);
  if (!visual) return null;
  if (plan.later && !plan.attachments && visual.singlePicture && !visual.video)
    visual.storefrontLookup = officialPhotoLookup(plan.text);
  return visual;
}

function invitesReply(text) {
  return endsInQuestion.test(text) || offersToContinue.test(text);
}

function topicWords(text) {
  return (text.toLowerCase().match(/[\p{L}\p{N}]{3,}/gu) || []).map(word =>
    word === "storybook" || word === "storybooks" ? "story" :
    word.replace(/ies$/, "y").replace(/([^su])s$/, "$1"));
}

function detachedReply(row) {
  return !row.has_file && row.original === row.id &&
    (namesEarlierAnswer.test(row.text) || acceptsOffer.test(row.text) || isDelegatedResearchFollowup(row.text) ||
     executionFollowupKind(row.text) ||
     revisesAnswer.test(row.text) || expandsAnswer.test(row.text) || refersToAnswer.test(row.text));
}

function researchRecap(db, channel, work, focus) {
  const tasks = db.prepare(`SELECT t.*,r.work FROM tasks t JOIN personal_work_runs r ON r.task=t.id
    WHERE t.channel=? AND (? IS NULL OR r.work=?) AND t.request NOT LIKE 'watch-%'
      AND t.state NOT IN ('cancelled','failed') ORDER BY t.id DESC`).all(channel,work,work);
  const byWork = new Map();
  for (const task of tasks) {
    if (!byWork.has(task.work) && isDelegatedResearchFollowup(task.text)) byWork.set(task.work,task);
  }
  const task = byWork.get(work ?? focus) ?? (work === null && byWork.size === 1 ? byWork.values().next().value : null);
  if (!task) return work === null && byWork.size > 1 ? {topicChoices:topicOptions(db,byWork.keys())} : null;
  const reply = task.state === "success" && db.prepare(`SELECT text FROM outbox WHERE channel=?
    AND (id=? OR id GLOB ?) AND state IN ('sent','delivered','read') ORDER BY rowid`).all(channel,"result:"+task.id,"result:"+task.id+":*")
    .map(row=>row.text).join("\n");
  return {task,researchRecap:true,text:reply || null};
}

function finalVideoRuns(db, channel, work = null, standalone = null) {
  const latest = new Map();
  const rows = db.prepare(`SELECT t.*,r.work AS video_work,w.objective AS video_objective,
      f.verification='verified' AND json_valid(f.refs) AS verified_manifest
    FROM tasks t LEFT JOIN personal_work_runs r ON r.task=t.id LEFT JOIN personal_work w ON w.id=r.work
    LEFT JOIN personal_final f ON f.task=t.id
    WHERE t.channel=? AND t.request NOT LIKE 'watch-%'
      AND ((r.revision=w.revision AND (? IS NULL OR r.work=?)) OR (r.work IS NULL AND t.id=?))
    ORDER BY t.id DESC`).all(channel,work,work,standalone);
  const frozen = db.prepare(`SELECT file.id FROM personal_final final JOIN json_each(final.refs) ref
    JOIN result_files file ON file.id=final.task||':'||ref.value AND file.task=final.task
    JOIN result_bytes bytes ON bytes.hash=file.hash
    WHERE final.task=? AND file.mime LIKE 'video/%' AND length(bytes.bytes)>0 ORDER BY CAST(ref.key AS INTEGER)`);
  for (const task of rows) {
    const key = task.video_work ?? task.id;
    if (latest.has(key) || !videoContext(db,task,task.video_objective || "").request) continue;
    const files = task.state === "success" && task.session && task.turn && task.verified_manifest
      ? frozen.all(task.id).map(file=>file.id) : [];
    latest.set(key,{task,files});
  }
  return latest;
}

export function savedFinalVideo(db, channel, anchor) {
  const work = workRun(db,anchor.id);
  return finalVideoRuns(db,channel,work?.id,work ? null : anchor.id).get(work?.id ?? anchor.id);
}

function limitedVideoFollowup(db,channel,work,quoted) {
  if (!work && !quoted) return null;
  const latest = (quoted ? savedFinalVideo(db,channel,quoted) : finalVideoRuns(db,channel,work).get(work))?.task;
  if (!latest) return null;
  const hold = db.prepare(`SELECT original.id AS task,hold.digest,hold.continuation
    FROM personal_media_recovery hold JOIN tasks original ON original.id=hold.task
    JOIN personal_video_generation_limits limited ON limited.task=original.id AND limited.turn=original.turn
    JOIN outbox notice ON notice.id=CASE WHEN hold.approval IS NULL THEN 'result:'||original.id
      ELSE 'decision:'||original.id||':'||hold.approval END AND notice.channel=original.channel
    WHERE original.channel=? AND (original.id=? OR hold.continuation=?)
      AND notice.state IN ('sent','delivered','read')`).get(channel,latest.id,latest.id);
  if (!hold || quoted && quoted.id !== hold.task && quoted.id !== hold.continuation) return null;
  if (!quoted && (motionWasSuperseded(db,work,channel,latest.id) || newerStillPlan(db,latest,channel))) return null;
  if (!hold.digest && ["unverified","waiting"].includes(latest.state)) return {task:latest,received:false};
  if (hold.digest && ["queued","working","waiting"].includes(latest.state)) return {task:latest,received:true};
  return null;
}

export function finalVideoFollowup(db, channel, {topic, chosenWork, quoted} = {}) {
  const named = topic ? namedFollowupWork(db,channel,topic) : {};
  if (topic && !named.work && !named.choices?.length) return {};
  if (quoted) {
    const work = workRun(db,quoted.id)?.id;
    if (topic && work !== named.work && !named.choices?.some(choice=>choice.work===work)) return {};
    if (topic && !work) return {};
    return savedFinalVideo(db,channel,quoted) || {};
  }
  const explicit = chosenWork ?? named.work;
  const candidates = finalVideoRuns(db,channel,explicit);
  if (explicit != null) return candidates.get(explicit) || {};
  const focus = !topic && db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
  if (candidates.has(focus)) return candidates.get(focus);
  const namedWorks = named.choices?.map(choice=>choice.work);
  const available = [...candidates].filter(([work])=>!namedWorks || namedWorks.includes(work));
  const ready = available.filter(([,candidate])=>candidate.files.length);
  const underway = available.filter(([,candidate])=>["queued","working","waiting"].includes(candidate.task.state));
  const matching = ready.length ? ready : underway;
  if (matching.length === 1) return matching[0][1];
  return matching.length > 1 ? {choices:topicOptions(db,matching.map(([work])=>work))} : {};
}

export function conversationFollowup(db, channel, text, quoted, intent = conversationFollowupIntent(text), chosenWork = null) {
  const assent = acceptsOffer.test(text) || intent?.canAcceptOffer;
  const {delegatedResearch,execution,topic,implicitSlides} = intent || {};
  const scope = chosenWork ? {work:chosenWork} : topic ? namedFollowupWork(db,channel,topic,{includeQueued:!!delegatedResearch}) : {};
  if (scope.choices) return {topicChoices:scope.choices};
  if (topic && (!scope.work || quoted && workRun(db,quoted.id)?.id !== scope.work)) return null;
  const focus = execution || delegatedResearch || intent?.researchRecap ? projectFocus(db,channel) : null;
  if (execution === "go") {
    const videoHold = limitedVideoFollowup(db,channel,scope.work ?? focus,quoted);
    if (videoHold) return {task:videoHold.task,execution,videoHold};
  }
  if (intent?.researchRecap) {
    const researchWork = scope.work ?? (quoted ? workRun(db,quoted.id)?.id : null);
    return quoted && !researchWork ? null : researchRecap(db,channel,researchWork,focus);
  }
  if (quoted && delegatedResearch) return quoted.session ? {task:quoted, delegatedResearch:true} : null;
  if (quoted && execution === "final-slides") return quoted.session ? {task:quoted, execution} : null;
  if (quoted && execution === "go") {
    if (!quoted.session) return null;
    const plan = visualPlanForGo(db,quoted,channel,quoted);
    if (plan) return {task:plan, execution, plan};
    if (awaitsVisualApproval(quoted.text)) return null;
    const work = workRun(db,quoted.id);
    if (pendingReferenceSet(quoted) || executionPlan.test(quoted.progress) && (!work || work.revision === work.run_revision))
      return {task:quoted,execution};
    return assent && !quoted.decision && invitesReply(quoted.progress) ? {task:quoted,assent:true} : null;
  }
  if (quoted) return assent && !quoted.decision && invitesReply(quoted.progress) ? {task:quoted} : null;
  const expansion = expandsAnswer.exec(text);
  const namedRevision = !revisesAnswer.test(text) && revisesNamedAnswer.exec(text);
  const subject = namesEarlierAnswer.exec(text)?.[1] || expansion?.[1] || namedRevision?.[1];
  if (!assent && !delegatedResearch && !execution && !subject && !revisesAnswer.test(text) && !refersToAnswer.test(text)) return null;

  const visible = db.prepare(`SELECT t.*, o.id AS message_id, o.text AS sent_text,
    coalesce(w.id,t.id) AS original, coalesce(w.objective,t.text) AS objective,r.lane AS work_lane,
    EXISTS(SELECT 1 FROM personal_topic_routes route WHERE route.work=w.id AND route.reason='side-conversation') AS side_conversation,
    (EXISTS(SELECT 1 FROM result_files f WHERE f.task=t.id) OR
     EXISTS(SELECT 1 FROM personal_final f WHERE f.task=t.id AND json_array_length(f.refs)>0)) AS has_file
    FROM tasks t JOIN outbox o ON o.channel=t.channel
      AND (o.id='result:'||t.id OR o.id GLOB 'decision:'||t.id||':*' OR (? AND o.id=(
        SELECT d.id FROM outbox d JOIN result_delivery rd ON rd.id=d.id
        WHERE d.channel=t.channel AND d.id GLOB 'file:'||t.id||':*' AND d.state IN ('sent','delivered','read')
        ORDER BY d.rowid DESC LIMIT 1)))
    LEFT JOIN personal_work_runs r ON r.task=t.id LEFT JOIN personal_work w ON w.id=r.work
    WHERE (t.channel=? OR (? AND t.channel IN ('imessage','whatsapp')))
      AND (? IS NULL OR coalesce(w.id,t.id)=?)
      AND t.session IS NOT NULL AND t.request NOT LIKE 'watch-%'
      AND (o.state IN ('sent','delivered','read') OR (? AND o.id='result:'||t.id AND o.state='pending'
        AND EXISTS(SELECT 1 FROM phone_delivery_times d WHERE d.id=o.id AND d.offered IS NOT NULL)))
    ORDER BY o.rowid DESC LIMIT 32`).all(Number(execution === "final-slides"),channel,
      Number(!!subject && enabled.get(db) === true),scope.work ?? null,scope.work ?? null,Number(!!delegatedResearch || !!execution));
  const isSide = row => row.side_conversation || isLightConversation(row.objective);
  if (assent && !scope.work) {
    const last = visible[0];
    // Approval and information prompts keep their existing exact binding.
    if (last && last.message_id === "result:" + last.id && invitesReply(last.progress || last.sent_text) &&
        (!execution || (!focus || last.original === focus && !isSide(last)) && !visualPlanForGo(db,last,channel,null))) return {task:last,assent:true};
    if (!execution) return null;
  }
  const answers = visible.filter(row => row.message_id === "result:" + row.id &&
    ["success","unverified"].includes(row.state) && !detachedReply(row));
  if (execution) {
    const grounded = visible.filter(row => (scope.work || !isSide(row)) && !detachedReply(row) &&
      (row.state === "waiting" || (["success","unverified"].includes(row.state) &&
        (row.message_id === "result:" + row.id || row.message_id.startsWith("file:")))));
    const hasSlides = row => slideWork.test(row.objective + " " + row.text + " " + row.sent_text);
    const preferred = scope.work ?? focus;
    if (execution === "final-slides") {
      const preferredSlides = grounded.find(row=>row.original === preferred && hasSlides(row));
      if (preferredSlides) return {task:preferredSlides,execution};
      const slides = grounded.filter(hasSlides);
      if (implicitSlides && !scope.work && grounded.some(row=>row.has_file && !hasSlides(row))) return null;
      const works = [...new Set(slides.map(row=>row.original))];
      if (works.length > 1) return {topicChoices:topicOptions(db,works)};
      return slides[0] ? {task:slides[0],execution} : null;
    }
    const forWork = target => {
      if (!target) return null;
      const plan = visualPlanForGo(db,target,channel,null);
      if (plan) return {task:plan,execution,plan};
      if (pendingReferenceSet(target) || target.state === "waiting" && hasSlides(target)) return {task:target,execution};
      return !target.has_file && executionPlan.test(target.sent_text) ? {task:target,execution,inferredPlan:true} : null;
    };
    const direct = forWork(preferred == null ? grounded[0] : grounded.find(row=>row.original === preferred));
    if (scope.work || direct && !direct.inferredPlan) return direct;
    const seen = new Set();
    const pending = [];
    for (const target of grounded) {
      if (seen.has(target.original)) continue;
      seen.add(target.original);
      const match = forWork(target);
      if (match && (match.plan ? match.plan.confirmed && !match.plan.execution : target.state === "waiting")) pending.push(match);
    }
    if (pending.length > 1) return {topicChoices:topicOptions(db,pending.map(match=>workRun(db,match.task.id)?.id ?? match.task.id))};
    return pending[0] || direct;
  }
  if (delegatedResearch) {
    const preferred = scope.work ?? focus;
    // The owner has already supplied the brief, even when its first answer has
    // not arrived. Keep selection on the same revision until that turn finishes.
    const active = db.prepare(`SELECT t.*,w.id AS original,w.objective,r.lane AS work_lane,
      EXISTS(SELECT 1 FROM personal_topic_routes route WHERE route.work=w.id AND route.reason='side-conversation') AS side_conversation
      FROM personal_work w JOIN personal_work_runs r ON r.work=w.id AND r.revision=w.revision
      JOIN tasks t ON t.id=r.task LEFT JOIN personal_topics p ON p.work=w.id
      WHERE t.channel=? AND (t.state='queued' OR t.state IN ('working','waiting') AND t.session IS NOT NULL)
        AND t.request NOT LIKE 'watch-%' AND (w.id=? OR (? IS NULL AND p.work IS NOT NULL))
      ORDER BY t.id DESC LIMIT 32`).all(channel,preferred ?? null,preferred ?? null);
    const pool = [...active,...answers].filter(row=>scope.work || !isSide(row) &&
      (preferred != null || row.work_lane !== "foreground" || row.original !== row.id));
    if (preferred != null) {
      const current = pool.find(row=>row.original === preferred);
      return current ? {task:current,delegatedResearch:true} : null;
    }
    const works = [...new Set(pool.map(row=>row.original))];
    if (works.length > 1) return {topicChoices:topicOptions(db,works)};
    return pool[0] ? {task:pool[0],delegatedResearch:true} : null;
  }
  if (!subject) return answers.length ? {task:answers[0]} : null;

  const words = [...new Set(topicWords(subject))].filter(word => !["the","that","this","your","into","please","and","for","with"].includes(word));
  const bestByWork = new Map();
  for (const row of answers) {
    const topic = new Set(topicWords(row.objective + " " + row.sent_text));
    const matches = words.filter(word => topic.has(word)).length;
    if (matches && (!bestByWork.has(row.original) || matches > bestByWork.get(row.original).matches))
      bestByWork.set(row.original,{row,matches});
  }
  const ranked = [...bestByWork.values()].sort((a,b) => b.matches - a.matches);
  // Repeated copies of the same request are one conversational target. The
  // sorted results put the most recently delivered copy first on equal scores.
  const seen = new Set();
  const best = ranked.filter(({row,matches}) => {
    const objective = row.objective.trim().toLowerCase().replace(/\s+/g," ");
    if (matches !== ranked[0]?.matches || seen.has(objective)) return false;
    seen.add(objective);
    return true;
  });
  // Adding to the latest saved deliverable is a better fit than an older
  // chat-only explanation of the same topic. Keep ties between deliverables.
  const files = best.filter(({row}) => row.has_file);
  if (namedRevision && files.length === 1) return {task:files[0].row};
  if (expansion && best[0]?.row.has_file && files.length === 1) return {task:best[0].row};
  if (best.length > 1) return {choices:best.slice(0,3).map(item => item.row)};
  return best.length ? {task:best[0].row} : null;
}

export function pendingReferenceSet(task) {
  return task?.state === "waiting" && JSON.parse(task.decision || "null")?.action === "attach_past_files";
}

const referenceVerb = "(?:bring(?: in)?|copy|attach|import|use|keep)";
const referenceChangeLead = "^(?:(?:actually|instead|please|now)[, ]+|no, *)*";
const narrowerReferences = new RegExp(referenceChangeLead + "(?:" +
  referenceVerb + " (?:only|just) |(?:only|just) (?:" + referenceVerb + " )?)(.+)$", "i");
const omittedReferences = new RegExp(referenceChangeLead + "(?:(?:do not|don['’]t) " + referenceVerb +
  " |(?:skip|omit|exclude|leave out) )(.+)$", "i");
const offeredReferenceFiles = /^Copy these files from earlier chats into this chat\n- (.+(?:\n- .+)*)$/;
const referenceMedia = {
  photo: "image", photograph: "image", image: "image", picture: "image", packshot: "image",
  video: "video", clip: "video", movie: "video",
};
const referenceFormat = {
  jpg: "image", jpeg: "image", png: "image", webp: "image", gif: "image", heic: "image", heif: "image", avif: "image",
  mov: "video", mp4: "video", m4v: "video", webm: "video",
};
const referenceWords = value => value.normalize("NFKC").toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? [];

function matchingReferenceFiles(files, selector, brief) {
  const words = referenceWords(selector.replace(/^(?:(?:the|my|our|saved|original|exact) )+/i,""));
  if (!words.length) return [];
  const exact = files.filter(file=>referenceWords(file).join(" ") === words.join(" "));
  if (exact.length) return exact;
  if (words.at(-1) === "reference") words.pop();
  const kind = Object.hasOwn(referenceMedia,words.at(-1)) && referenceMedia[words.pop()];
  const compatible = files.flatMap(file=>{
    const filename = file.replace(/ \(version [a-f0-9]{12}\)$/, "");
    const parts = /^(.*)\.([a-z0-9]{1,10})$/i.exec(filename);
    return !kind || referenceFormat[parts?.[2].toLowerCase()] === kind
      ? [{file,names:referenceWords(parts?.[1] ?? filename)}] : [];
  });
  if (!kind && !words.length) return [];
  const named = compatible.filter(({names})=>words.every(word=>names.includes(word))).map(({file})=>file);
  if (named.length || !kind || compatible.length !== 1) return named;
  const phrase = " " + words.join(" ") + " ";
  const owner = " " + referenceWords(brief).join(" ") + " ";
  return Object.entries(referenceMedia).some(([name,type])=>type===kind && owner.includes(phrase+name+" "))
    ? [compatible[0].file] : [];
}

function visibleFocusedApproval(db, channel, action) {
  return db.prepare(`SELECT t.* FROM personal_topic_focus focus JOIN personal_work w ON w.id=focus.work
    JOIN tasks t ON t.id=w.current_task AND t.channel=focus.channel
    JOIN personal_work_runs run ON run.task=t.id AND run.work=w.id AND run.revision=w.revision
    JOIN outbox prompt ON prompt.id='decision:'||t.id||':'||json_extract(t.decision,'$.approval_id') AND prompt.channel=t.channel
    WHERE focus.channel=? AND t.state='waiting' AND t.session IS NOT NULL AND t.turn IS NOT NULL
      AND json_extract(t.decision,'$.action')=? AND prompt.state IN ('sent','delivered','read')`).get(channel,action);
}

// Resolve explicit changes before asynchronous topic classification so a later
// reply cannot approve an obsolete action.
export function pendingReferenceNarrowing(db, channel, text) {
  const clause = text.trim().split(/\r?\n|(?<=[.!?])\s+/,1)[0].replace(/[.!?]+$/, "");
  const omission = omittedReferences.exec(clause);
  const selector = (omission ?? narrowerReferences.exec(clause))?.[1].replace(/\s+please$/i, "");
  if (!selector || selector.length > 250) return null;
  const task = visibleFocusedApproval(db,channel,"attach_past_files");
  if (!task) return null;
  const files = offeredReferenceFiles.exec(JSON.parse(task.decision).detail ?? "")?.[1].split("\n- ");
  if (!files || files.length < 2) return null;
  const full = matchingReferenceFiles(files,selector,task.text);
  if (full.length === 1) return task;
  if (full.length > 1) return null;
  const selected = new Set();
  for (const name of selector.split(/\s*,\s*|\s+and\s+/i)) {
    const matches = matchingReferenceFiles(files,name,task.text);
    if (matches.length !== 1) return null;
    selected.add(matches[0]);
  }
  return selected.size < files.length ? task : null;
}

export function pendingVideoGenerationChange(db, channel, text) {
  const correction = /^(?:please )?(?:(?:actually|instead|no)[, ]+|(?:change (?:the |its )?(?:duration|format|framing)|(?:make|render|keep) (?:it|that|this|the same)\b))/i;
  const cancelUpload = /^(?:(?:actually|please|no)[, ]+)*(?:(?:do not|don['’]t|never) (?:send|upload|call|use)\b|(?:use|render) only\b|(?:keep|leave)\b|(?:no|without) (?:uploads?|cloud|network|external service)|(?:offline|local)[ -]only\b)/i;
  if (!(cancelUpload.test(text) && localVideoRenderingOnly.test(text) ||
      correction.test(text) && /\b(?:video|clip|shot|scene|whisk|stir|camera|pan|zoom|motion|duration|seconds?|portrait|landscape|reference images?)\b/i.test(text))) return null;
  return visibleFocusedApproval(db,channel,"generate_video") ?? null;
}

export function latestDeliverables(db, channel, target) {
  if (target) {
    if (target.channel !== channel) return null;
    const work = workRun(db, target.id);
    if (work && db.prepare("SELECT 1 FROM personal_topics WHERE work=?").get(work.id)) {
      return db.prepare("SELECT t.* FROM personal_work_runs r JOIN tasks t ON t.id=r.task LEFT JOIN personal_final f ON f.task=t.id " +
        "WHERE r.work=? AND r.revision=? AND t.channel=? AND t.turn IS NOT NULL AND t.state IN ('success','unverified') " +
        "AND (json_array_length(f.refs)>0 OR (f.task IS NULL AND EXISTS(SELECT 1 FROM result_files WHERE task=t.id))) ORDER BY t.id DESC LIMIT 1")
        .get(work.id,work.revision,channel) || target;
    }
    return work && work.current_task !== target.id
      ? db.prepare("SELECT * FROM tasks WHERE id=? AND channel=?").get(work.current_task, channel)
      : target;
  }
  return db.prepare(`SELECT t.* FROM tasks t LEFT JOIN personal_final f ON f.task=t.id
    WHERE t.channel=? AND t.request NOT LIKE 'watch-%' AND t.state IN ('success','unverified') AND t.turn IS NOT NULL
    AND NOT EXISTS (SELECT 1 FROM personal_work_runs r JOIN personal_work w ON w.id=r.work
      WHERE r.task=t.id AND w.revision<>r.revision)
    AND (json_array_length(f.refs)>0 OR (f.task IS NULL AND EXISTS(SELECT 1 FROM result_files WHERE task=t.id)))
    ORDER BY t.id DESC LIMIT 1`).get(channel);
}

export function linkWork(db, task, objective, prior, change, source) {
  const old = prior && workRun(db, prior.id);
  const isRevision = !!prior;
  const work = old?.id ?? prior?.id ?? task;
  const revision = (old?.revision ?? (prior ? 1 : 0)) + 1;
  const label = old?.objective ?? prior?.text ?? objective;
  db.prepare(`INSERT INTO personal_work VALUES(?,?,?,?,?)
    ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,current_task=excluded.current_task,updated=excluded.updated`)
    .run(work, label, revision, task, Date.now());
  if (prior && !old) {
    db.prepare("INSERT OR IGNORE INTO personal_work_runs VALUES(?,?,1,NULL,'background')").run(prior.id, work);
  }
  const lane = !isRevision && (modelQuestion.test(objective) || publishCheck.test(objective) || (quickQuestion.test(objective) && !substantive.test(objective)))
    ? "foreground" : "background";
  db.prepare("INSERT INTO personal_work_runs VALUES(?,?,?,?,?)").run(task, work, revision, change || null, lane);
  if (source) {
    db.prepare("INSERT INTO personal_revision_sources VALUES(?,?)").run(task,source.id);
    if (source.file) db.prepare("INSERT INTO personal_revision_images VALUES(?,?)").run(task,source.file);
  }
  if (prior) {
    const olderRuns = db.prepare("SELECT t.* FROM tasks t JOIN personal_work_runs r ON r.task=t.id " +
      "WHERE r.work=? AND r.revision<? AND (t.id=? OR t.state IN ('queued','working','waiting'))")
      .all(work,revision,prior.id);
    for (const older of olderRuns) retireRun(db, older);
    // A same-topic answer can be the current task while a completed visual
    // turn still has files waiting for the carrier. Retire unsolicited output
    // across the earlier revisions and retain its saved files and receipts.
    db.prepare(`UPDATE outbox AS o SET state='cancelled' WHERE o.state IN ('pending','scheduled') AND EXISTS (
      SELECT 1 FROM personal_work_runs r JOIN tasks t ON t.id=r.task
      WHERE r.work=? AND r.revision<? AND t.channel=o.channel
        AND (o.id='result:'||t.id OR o.id GLOB 'result:'||t.id||':*' OR o.id GLOB 'file:'||t.id||':*'
          OR o.id GLOB 'download:file:'||t.id||':*')
    )`).run(work,revision);
    cancelOlderFinalVideoResends(db,work,task);
    cancelSupersededSlideResends(db,workRun(db,task));
  }
  return work;
}

export function linkTopicTurn(db, task, work, text) {
  const {revision,objective} = db.prepare("SELECT revision,objective FROM personal_work WHERE id=?").get(work);
  const lane = quickQuestion.test(text) ? "foreground" : "background";
  db.prepare("INSERT INTO personal_work_runs VALUES(?,?,?,NULL,?)").run(task,work,revision,lane);
  db.prepare("UPDATE personal_work SET current_task=?,updated=? WHERE id=?").run(task,Date.now(),work);
  if (wantsVideoDeliverable(text) || revisesVideo(text) || draftMotionPin(db,task)) {
    const run = db.prepare("SELECT * FROM tasks WHERE id=?").get(task);
    if (videoContext(db,run,objective).request) cancelOlderFinalVideoResends(db,work,task);
  }
  if (changesSlideOutput(text)) cancelSupersededSlideResends(db,workRun(db,task));
  return work;
}

function cancelOlderFinalVideoResends(db, work, task) {
  db.prepare(`UPDATE outbox AS o SET state='cancelled' WHERE o.state IN ('pending','scheduled') AND EXISTS (
    SELECT 1 FROM result_requests request JOIN result_request_scopes scope ON scope.request=request.id
    JOIN personal_work_runs r ON r.task=request.task
    WHERE r.work=? AND r.task<? AND scope.kind='final-video' AND o.channel=request.channel AND (
      o.id='resend:'||request.id||':'||substr(scope.file,instr(scope.file,':')+1) OR
      o.id='download:resend:'||request.id||':'||substr(scope.file,instr(scope.file,':')+1)))`).run(work,task);
}

function matchesSlideResend(id, request) {
  const caption = `'caption:'||${request}`;
  return `(${id}=${caption} OR
    (instr(${id},${caption}||':')=1 AND substr(${id},length(${caption})+2) GLOB '[0-9]*'
      AND substr(${id},length(${caption})+2) NOT GLOB '*[^0-9]*') OR
    instr(${id},'resend:'||${request}||':artifacts/')=1 OR
    instr(${id},'resend:'||${request}||':workspace/outputs/')=1)`;
}

function cancelSupersededSlideResends(db, work) {
  if (!work) return;
  const delivery = "CASE WHEN o.id GLOB 'download:resend:*' THEN substr(o.id,10) ELSE o.id END";
  db.prepare(`UPDATE outbox AS o SET state='cancelled' WHERE o.state IN ('pending','scheduled') AND EXISTS (
    SELECT 1 FROM result_requests request JOIN result_request_scopes scope ON scope.request=request.id
    JOIN personal_work_runs run ON run.task=request.task
    WHERE run.work=? AND run.revision<? AND request.channel=o.channel AND scope.kind='final-slides'
      AND ${matchesSlideResend(delivery,"request.id")})`).run(work.id,revisionForSavedSlides(db,work));
}

export function finalSlideResendAllowed(db, channel, delivery) {
  const id = delivery.startsWith("download:resend:") ? delivery.slice("download:".length) : delivery;
  if (!id.startsWith("resend:") && !id.startsWith("caption:")) return true;
  const request = db.prepare(`SELECT r.id,r.task FROM result_request_scopes s JOIN result_requests r ON r.id=s.request
    WHERE s.kind='final-slides' AND r.channel=$channel AND ${matchesSlideResend("$id","r.id")}
    ORDER BY length(r.id) DESC LIMIT 1`).get({channel,id});
  if (!request) return true;
  const work = workRun(db,request.task);
  if (work && work.run_revision < revisionForSavedSlides(db,work)) return false;
  const final = db.prepare(`SELECT f.refs,f.caption FROM personal_final f JOIN tasks t ON t.id=f.task
    WHERE f.task=? AND t.channel=? AND t.state='success' AND t.session IS NOT NULL AND t.turn IS NOT NULL
      AND f.verification='verified' AND json_array_length(f.refs)>0
      AND NOT EXISTS(SELECT 1 FROM json_each(f.refs) ref
        LEFT JOIN result_files file ON file.task=t.id AND file.id=t.id||':'||ref.value
        LEFT JOIN result_bytes bytes ON bytes.hash=file.hash
        WHERE coalesce(length(bytes.bytes),0)=0)`).get(request.task,channel);
  return !!final && (id.startsWith("caption:") ? !!final.caption :
    JSON.parse(final.refs).includes(id.slice(("resend:" + request.id + ":").length)));
}

export function revisionForSavedSlides(db, work) {
  if (!work) return null;
  // A research or motion side task can advance the work revision without
  // replacing the carousel. Keep the most recent revision that owns its slides.
  const origins = db.prepare(`SELECT t.*,origin.revision,r.correction FROM (
    SELECT revision,min(task) AS task FROM personal_work_runs
      WHERE work=? AND revision<=? GROUP BY revision
    ) origin JOIN tasks t ON t.id=origin.task JOIN personal_work_runs r ON r.task=t.id
    ORDER BY origin.revision DESC`).all(work.id,work.revision);
  const related = db.prepare(`SELECT t.text FROM personal_work_runs r JOIN tasks t ON t.id=r.task
    WHERE r.work=? AND r.revision=? AND t.id>? AND t.request NOT LIKE 'watch-%'`);
  for (const origin of origins) {
    if (origin.correction === origin.text && isDelegatedResearchFollowup(origin.text)) continue;
    if (preservesSlidesInMotion(db,origin,work.objective) &&
        !related.all(work.id,origin.revision,origin.id).some(({text})=>changesSlideOutput(text))) continue;
    return origin.revision;
  }
  return work.revision;
}

const slideChangeVerb = "edit|revise|redo|remake|redesign|rework|regenerate|rerender|change|update|replace|overwrite|rebuild|reorder|crop|rewrite|refresh|correct|fix|swap|remove|add|move";
const slideClauseBoundary = new RegExp(`\\r?\\n|;|(?<=[.!?])\\s+|\\s*,?\\s+(?:and |then )(?=(?:also |please )*(?:${slideChangeVerb}|create|make|render|generate|finish|keep|leave|retain|preserve)\\b)`,"i");
const editsSlide = new RegExp(`^(?:${slideChangeVerb})\\b[^.!?\\n]{0,140}\\b(?:slides?|carousels?)\\b`,"i");
const slideSideEdit = new RegExp(`^(?:${slideChangeVerb})\\s+(?:(?:the|a|an|our|my|your|instagram|posting|publishing|scheduled|publication)\\s+)*(?:captions?|comments?|appointments?|research|date|time|schedule)\\b`,"i");
const retainsSlides = /^(?:keep|leave|retain|preserve)\b[^.!?\n]{0,160}\b(?:slides?|carousels?)\s+(?:exactly )?(?:unchanged|intact|as is|as they are)\b/i;
const cameraMoveOnSlide = /^(?:make|add|use)\b[^.!?\n]{0,90}\bcamera\s+(?:push[- ]in|pull[- ]out|pan|tilt|zoom(?:[- ]in|[- ]out)?)\s+(?:on|from|using)\s+the\s+(?:(?:exact|saved|first|second|third|original|approved|existing|final)\s+){1,4}slides?[.!?]*$/i;

function slideClauses(text) {
  return text.split("\n").filter(line=>!/^\s*>/.test(line)).join("\n").split(slideClauseBoundary)
    .map(clause=>clause.trim().replace(/^(?:(?:please|also|then|now|actually)[, ]+|(?:can|could|would) you +)*/i,""));
}

export function changesSlideOutput(text, {afterApproval = false, ignoreSideWork = false} = {}) {
  if (executionFollowupKind(text.trim()) === "final-slides") return false;
  return slideClauses(text).some(clause=>{
    if (afterApproval) clause = clause.replace(/^(?:when|once|if|after) (?:i|you) (?:say|approve|confirm)\b[^,:\n]{0,60}[,:]\s*/i,"");
    if (ignoreSideWork && slideSideEdit.test(clause)) return false;
    if (cameraMoveOnSlide.test(clause)) return false;
    if (editsSlide.test(clause) || hasVisualQualityFeedback(clause)) return true;
    const output = wantsVideoDeliverable(clause) ? clause.split(/\s+(?:from|using|based on|starting with)\s+/i,1)[0] : clause;
    return slideWork.test(output) && makesStillDeliverable(output);
  });
}

function preservesSlidesInMotion(db, task, objective) {
  if (!task.session) return false;
  const {request} = videoContext(db,task,objective);
  const clauses = slideClauses(request);
  if (!request || !clauses.some(clause=>retainsSlides.test(clause)) ||
      changesSlideOutput(request) || changesSlideOutput(task.text)) return false;
  if (!clauses.some(wantsSavedMotion) && !hasPinnedRevisionImage(db,task,task.session)) return false;
  return !!savedMotionImages(db,task,task.session,request,{ignorePinnedProduct:true}).images.length;
}

function retireRun(db, older) {
  if (["queued","working","waiting"].includes(older.state)) {
    db.prepare("UPDATE tasks SET state='cancelled',decision=NULL,progress='Replaced by a newer request' WHERE id=?").run(older.id);
    db.prepare("UPDATE commands SET state='failed' WHERE task=? AND state='pending'").run(older.id);
    if (older.session && older.turn) {
      db.prepare("INSERT OR IGNORE INTO monitor_cancellations(task) VALUES(?)").run(older.id);
    }
  }
  db.prepare(`UPDATE outbox SET state='cancelled' WHERE channel=? AND state IN ('pending','scheduled')
    AND (id=? OR id GLOB ? OR id GLOB ?
      OR EXISTS (SELECT 1 FROM result_requests r WHERE r.task=?
        AND NOT EXISTS (SELECT 1 FROM result_request_scopes s WHERE s.request=r.id AND s.kind IN ('final-slides','saved-draft-slides'))
        AND (instr(outbox.id,'resend:' || r.id || ':')=1 OR outbox.id='caption:' || r.id)))`)
    .run(older.channel, "task-ack:" + older.id, "decision:" + older.id + ":*",
      "milestone:" + older.id + ":*", older.id);
}

const NUMBER_WORDS = {one:1,two:2,three:3,four:4,five:5,six:6,seven:7,eight:8,nine:9,ten:10};
const parsePartyCount = raw => {
  if (!raw) return null;
  const key = String(raw).trim().toLowerCase();
  return NUMBER_WORDS[key] ?? (/^\d+$/.test(key) ? Number(key) : null);
};

const timedWorkTypes = {
  appointment: /\b(?:appointment|consultation|meeting|interview|reminder|checkup)\b/i,
  reservation: /\b(?:table|reservation|restaurant|dinner|lunch|brunch)\b/i,
  outing: /\b(?:trip|hike|picnic|flight|train|departure|excursion)\b/i,
  event: /\b(?:event|conference|webinar|demonstration|demo|showtime)\b/i,
};
const postingTime = /\b(?:publish|publishing|post(?:ing)?(?: it| now| (?:this|the|our|my) (?:post|draft|reel|carousel))?|(?:schedule|queue)\b[^.!?;\n]{0,80}\b(?:post|draft|reel|carousel))\b/i;
const clockTime = /\b((?:after|before) \d{1,2}(?::[0-5]\d)?(?:\s*[ap]\.?m\.?)?|(?<!stops |stopped |ended |began |started )at \d{1,2}(?::[0-5]\d)?(?:\s*[ap]\.?m\.?)?)(?=$|[^\d])/i;
const timingClauseBoundary = /[;\n]|(?<=[.!?])\s+|[, ]\s*(?:and|then)\s+(?=(?:please\s+)?(?:book|reserve|post|publish|schedule|move)\b)/i;

function timedWorkType(text) {
  if (postingTime.test(text)) return "publication";
  return Object.keys(timedWorkTypes).find(kind=>timedWorkTypes[kind].test(text));
}

function taskConstraints(texts) {
  const constraints = {};
  const ownerTexts = texts.map(text=>text.replace(/^[ \t]*>.*$/gm,""));
  const timeScope = ownerTexts[0].split(timingClauseBoundary).map(timedWorkType).find(scope=>scope && scope !== "publication");
  for (const text of ownerTexts) {
    const budget = /\b((?:under|at most|up to|no more than)\s+(?:CAD\s*)?\$?\s*\d+(?:\.\d{2})?(?:\s*CAD)?|budget(?:\s+(?:of|is|to|at))?\s+(?:CAD\s*)?\$?\s*\d+(?:\.\d{2})?(?:\s*CAD)?)/i.exec(text);
    const party = /\b(?:table|reservation|appointment|book(?:ing)?|trip|hike|picnic|dinner|lunch|party) for (\d+|two|three|four|five|six|seven|eight|nine|ten)\b|\b(\d+|two|three|four|five|six|seven|eight|nine|ten) (?:guests|people)\b/i.exec(text);
    const moreParty = /\b(\d+|one|two|three|four|five|six|seven|eight|nine|ten)\s+more\s+(?:people|guests|friends|persons)\b/i.exec(text);
    const times = timeScope ? text
      .split(timingClauseBoundary)
      .flatMap(clause=>{
        const scope = timedWorkType(clause);
        if (scope && scope !== timeScope) return [];
        const match = clockTime.exec(clause);
        return match ? [match[1]] : [];
      }) : [];
    if (budget) constraints.budget = budget[1];
    if (party) constraints.party_size = party[1] || party[2];
    else if (moreParty && constraints.party_size) {
      const base = parsePartyCount(constraints.party_size);
      const delta = parsePartyCount(moreParty[1]);
      if (base && delta) constraints.party_size = String(base + delta);
    }
    if (times.length) constraints.time = times.at(-1);
  }
  return constraints;
}

export function linkScheduledWork(db, task, origin) {
  const work = workRun(db,origin);
  if (!work || work.revision !== work.run_revision) return;
  db.prepare("INSERT OR IGNORE INTO personal_work_runs VALUES(?,?,?,NULL,'background')")
    .run(task,work.id,work.revision);
}

export function hasPinnedRevisionImage(db, task, session) {
  return !!db.prepare(`SELECT 1 FROM personal_revision_images i
    JOIN personal_revision_sources s USING(task) JOIN tasks original ON original.id=s.source
    JOIN result_files f ON f.id=i.file AND f.task=original.id
    WHERE i.task=? AND original.session=? AND original.channel=? AND f.mime LIKE 'image/%'`).get(task.id,session,task.channel);
}

export function pinnedRevisionMedia(db, task) {
  return db.prepare(`SELECT f.id,f.name,f.mime,f.hash AS sha256,length(b.bytes) AS size FROM personal_revision_images i
    JOIN personal_revision_sources s USING(task) JOIN tasks original ON original.id=s.source
    JOIN result_files f ON f.id=i.file AND f.task=original.id LEFT JOIN result_bytes b ON b.hash=f.hash
    WHERE i.task=? AND original.session=? AND original.channel=?`).get(task.id,task.session,task.channel);
}

const editableImage = /^image\/(png|jpeg|webp|gif|heic|heif)$/;
const motionSaved = "(?:(?:saved|final|current|latest|existing|original|approved|same|exact) )";
const singleMotionScene = new RegExp(`\\b(?:animate|using|use|from|based on|start with) (?:the |our |my |this |that )?${motionSaved}{0,4}(?:scene )?(?:preview|slide|frame|still|image)\\b`,"i");
const chooseMotionScene = "Which saved scene should I use for the video? Reply to the scene image or name its saved final slide number.";
const isOfficialProductFile = image => /(?:^|\/)official-product-([0-9a-f]{64})\.[a-z0-9]+$/i.exec(image.id)?.[1]?.toLowerCase() === image.sha256;

function photoOnlyMotionReference(db, candidate) {
  const plan = savedVisualPlan(db,candidate.id,candidate.objective);
  const text = plan?.text ?? candidate.text;
  const active = text.replace(keepSavedVisuals,"");
  if (plan?.video || changesSavedVisual.test(active) || wantsVideoDeliverable(text) ||
      /\b(?:render|design|generate)\b[^.!?\n]{0,100}\b(?:previews?|scenes?|slides?|carousel)\b/i.test(active)) return false;
  return !!storefrontPhotoSubject(text) || !!plan?.singlePicture && /\b(?:official|product|packshot|manufacturer)\b/i.test(text);
}

const stopsMotion = /\b(?:no|without|instead of) (?:any |an? |the )?(?:videos?|mp4s?|animations?|clips?|gifs?)\b(?!\s+(?:generation|providers?|tools?|uploads?)\b)/i;

function motionWasSuperseded(db, work, channel, after, before = null) {
  const following = db.prepare(`SELECT t.id,t.text,t.state,w.objective,f.refs FROM tasks t
    JOIN personal_work_runs r ON r.task=t.id JOIN personal_work w ON w.id=r.work
    LEFT JOIN personal_final f ON f.task=t.id AND f.verification='verified' AND json_valid(f.refs)
    WHERE r.work=? AND t.channel=? AND t.id>? AND (? IS NULL OR t.id<?)
      AND t.request NOT LIKE 'watch-%' AND t.state<>'cancelled' ORDER BY t.id DESC`).all(work,channel,after,before,before);
  const files = db.prepare(`SELECT file.id,file.mime,file.hash AS sha256 FROM json_each(?) ref
    LEFT JOIN result_files file ON file.task=? AND file.id=file.task||':'||ref.value`);
  for (const task of following) {
    if (task.text.split("\n").some(line=>!/^\s*>/.test(line) && stopsMotion.test(line))) return true;
    if (task.state !== "success" || !task.refs || photoOnlyMotionReference(db,task)) continue;
    const images = files.all(task.refs,task.id);
    if (images.every(image=>editableImage.test(image.mime)) && images.some(image=>!isOfficialProductFile(image))) return true;
  }
  return false;
}

function newerStillPlan(db, task, channel) {
  const plan = visualPlanForGo(db,task,channel,null);
  return plan?.confirmed && plan.id > task.id && !deferredVisualPlan(plan.text)?.video;
}

function selectedSlideImages(scenes, positions) {
  const indexes = new Set();
  for (const range of positions) {
    const [start,end] = range.map(value=>value === "last" ? scenes.length : value);
    if (![start,end].every(value=>Number.isSafeInteger(value) && value>0 && value<=scenes.length)) return [];
    const step = start <= end ? 1 : -1;
    for (let index=start; index!==end+step; index+=step) indexes.add(index-1);
  }
  return [...indexes].map(index=>scenes[index]);
}

export function bindDraftMotion(db, task, draft, brief, isolated) {
  const save = db.prepare("INSERT OR IGNORE INTO result_bytes(hash,bytes) VALUES(?,?)");
  const frames = draft.frames.map(frame=>{
    if (!frame) return null;
    const {name,mime,sha256,bytes} = frame;
    save.run(sha256,bytes);
    return {name,mime,sha256,size:bytes.length};
  });
  db.prepare("INSERT INTO personal_draft_motion(task,draft,version,source,frames,brief,isolated) VALUES(?,?,?,?,?,?,?)")
    .run(task,draft.draftId,draft.version,draft.sourceTask,JSON.stringify(frames),brief,Number(isolated));
}

export function draftMotionPin(db, task) {
  return db.prepare("SELECT draft,version,source,frames,brief,isolated FROM personal_draft_motion WHERE task=?").get(task);
}

const draftMotionEdit = /^(?:(?:actually|instead|now|please)[, ]+)*(?:(?:make|trim|extend|cut|shorten) (?:it|that|this|the (?:video|clip)) (?:to )?(?:just |exactly )?(?:(?:\d+(?:\.\d+)?|one|two|three|four|five|six|seven|eight|nine|ten)[ -]*(?:s|secs?|seconds?)|longer|shorter)\b|(?:use|switch to) (?:the )?(?:slides? [#\d]|(?:first|second|third|fourth|fifth|sixth|seventh|eighth|ninth|tenth|last) (?:saved |final )*slides?))/i;
const draftMotionCameraEdit = /^(?:(?:actually|instead|now|please)[, ]+)*(?:(?:use|try|switch to) (?:a |the )?(?:wider|tighter|closer|slower|faster|gentler|smoother) (?:crop|framing|(?:camera )?(?:pan|push[ -]in|pull[ -]out|zoom))|make (?:the )?(?:camera |crop |framing )(?:pan |push[ -]in |zoom )?(?:wider|tighter|closer|slower|faster|gentler|smoother))\b/i;

export function draftMotionFollowup(db, channel, text, quoted) {
  if ((!draftMotionEdit.test(text) && !draftMotionCameraEdit.test(text)) ||
      /\b(?:post|publish|upload|instead of|from|different draft|new carousel)\b/i.test(text)) return null;
  const target = quoted || db.prepare(`SELECT t.* FROM personal_work w JOIN tasks t ON t.id=w.current_task
    WHERE w.id=? AND t.channel=?`).get(projectFocus(db,channel),channel);
  if (!target || target.channel !== channel || target.quotedImage || target.quotedVideo || target.state === "cancelled") return null;
  const work = workRun(db,target.id);
  const pin = draftMotionPin(db,target.id);
  if (!work || !pin || !quoted && work.revision !== work.run_revision) return null;
  return {target,work:work.id,label:work.objective.slice(0,72),pin};
}

export function continueDraftMotion(db, task, previous, instruction, isolated) {
  db.prepare("INSERT INTO personal_draft_motion(task,draft,version,source,frames,brief,isolated) VALUES(?,?,?,?,?,?,?)")
    .run(task,previous.pin.draft,previous.pin.version,previous.pin.source,previous.pin.frames,
      previous.pin.brief+"\n"+instruction,Number(isolated));
  if (["queued","working","waiting"].includes(previous.target.state)) retireRun(db,previous.target);
}

function draftMotionImages(db, draft, request) {
  const frames = JSON.parse(draft.frames);
  const positions = savedSlidePositions(request) ?? draft.brief.split("\n").map(savedSlidePositions).findLast(selection=>selection !== null) ?? null;
  if (positions?.length === 0 || positions === null && frames.length>1 && singleMotionScene.test(request))
    return {images:[],problem:chooseMotionScene};
  const chosen = positions === null ? frames : selectedSlideImages(frames,positions);
  const bytes = db.prepare("SELECT length(bytes) AS size FROM result_bytes WHERE hash=?");
  if (!chosen.length || chosen.some(frame=>!frame?.size || !editableImage.test(frame.mime) || bytes.get(frame.sha256)?.size !== frame.size))
    return {images:[],problem:"I couldn’t recover those images from the selected Instagram draft. Reply with the saved slide you want me to use."};
  return {images:chosen.map(frame=>({...frame,sourceTask:draft.source}))};
}

function pinnedMotionSource(db, pin) {
  if (!pin?.source) return null;
  if (pin.file) return pin.source;
  const refs = db.prepare(`SELECT ref.value AS path,file.mime FROM personal_final final
    JOIN json_each(CASE WHEN json_valid(final.refs) THEN final.refs ELSE '[]' END) ref
    LEFT JOIN result_files file ON file.id=final.task||':'||ref.value AND file.task=final.task
    WHERE final.task=? AND final.verification='verified'`).all(pin.source);
  // A missing file row does not turn a verified image manifest into a text anchor.
  return refs.some(({path,mime}) => mime ? mime.startsWith("image/") :
    typeof path === "string" && /\.(?:png|jpe?g|webp|gif|heic|heif|avif|bmp|tiff?|svg)$/i.test(path)) ? pin.source : null;
}

function deliveredDraftSlide(db, task, session, pin) {
  if (!pin?.file) return null;
  const delivered = db.prepare(`SELECT 1 FROM result_delivery d
    JOIN outbox o ON o.id=d.id AND o.state IN ('sent','delivered','read')
    JOIN result_requests r ON r.channel=o.channel AND d.id='resend:'||r.id||':'||substr(d.file,instr(d.file,':')+1)
    JOIN result_request_scopes s ON s.request=r.id AND s.kind='saved-draft-slides'
    WHERE r.task=? AND r.channel=? AND d.file=? LIMIT 1`).get(pin.source,task.channel,pin.file);
  if (!delivered) return null;
  const exact = pinnedRevisionMedia(db,{...task,session});
  return exact?.size && editableImage.test(exact.mime)
    ? {images:[{...exact,sourceTask:pin.source}]}
    : {images:[],problem:"I couldn’t recover the saved slide from that draft. Reply with an original image."};
}

export function savedMotionImages(db, task, session, request, {ignorePinnedProduct = false} = {}) {
  const draft = draftMotionPin(db,task.id);
  if (draft) return draftMotionImages(db,draft,request);
  let pin = db.prepare(`SELECT s.source,i.file FROM personal_revision_sources s
    LEFT JOIN personal_revision_images i USING(task) WHERE s.task=?`).get(task.id);
  if (ignorePinnedProduct && pin?.file) {
    const media = pinnedRevisionMedia(db,{...task,session});
    if (media && media.id === pin.file && isOfficialProductFile(media)) pin = null;
  }
  const savedSlide = deliveredDraftSlide(db,task,session,pin);
  if (savedSlide) return savedSlide;
  const positions = savedSlidePositions(request);
  if (!pin?.file && positions?.length === 0) return {images:[],problem:chooseMotionScene};
  const pinnedSource = pinnedMotionSource(db,pin);
  const slides = positions !== null || slideWork.test(request);
  const singular = positions === null && singleMotionScene.test(request);
  const candidates = db.prepare(`SELECT t.id,t.text,t.progress,w.objective,f.refs FROM personal_work_runs current
    JOIN personal_work w ON w.id=current.work
    JOIN personal_work_runs prior ON prior.work=current.work AND prior.revision<=current.revision
    JOIN tasks t ON t.id=prior.task
    JOIN personal_final f ON f.task=t.id
    WHERE current.task=? AND t.id<current.task AND t.channel=? AND t.session=?
      AND t.state='success' AND f.verification='verified' AND json_valid(f.refs)
      AND t.request NOT LIKE 'watch-%' AND (? IS NULL OR t.id=?)
    ORDER BY (t.id=?) DESC,t.id DESC`).all(task.id,task.channel,session,pinnedSource,pinnedSource,pin?.source ?? null);
  const file = db.prepare(`SELECT f.id,f.hash AS sha256,f.name,f.mime,length(b.bytes) AS size FROM result_files f
    LEFT JOIN result_bytes b ON b.hash=f.hash WHERE f.id=? AND f.task=?`);
  const imagesReady = images => images.every(image=>image?.size && editableImage.test(image.mime));
  const unavailable = {images:[],problem:"I couldn’t verify the saved scene images for this video. Reply to the scene image you want me to use."};
  for (const candidate of candidates) {
    const refs = JSON.parse(candidate.refs);
    if (!Array.isArray(refs) || !refs.length) continue;
    const ordered = refs.map(ref=>file.get(candidate.id+":"+ref,candidate.id));
    if (pin?.file) {
      const quoted = ordered.find(image=>image?.id===pin.file);
      return quoted && imagesReady([quoted]) ? {images:[{...quoted,sourceTask:candidate.id}]} : unavailable;
    }
    // Keep a missing slot in position, so it cannot shift every later slide.
    const scenes = ordered.filter(image=>!image || image.mime.startsWith("image/") && !isOfficialProductFile(image));
    const images = scenes.filter(Boolean);
    if (!images.length) continue;
    if (refs.length === 1 && photoOnlyMotionReference(db,candidate)) continue;
    if (slides && !slideWork.test(candidate.text+" "+(candidate.progress || "")) &&
        !images.every(image=>/\bslide[-_ ]?\d+\b/i.test(image.name))) continue;
    if (singular && images.length>1) return {images:[],problem:chooseMotionScene};
    const chosen = positions === null ? (pinnedSource === null ? images : scenes) : selectedSlideImages(scenes,positions);
    if (!chosen.length || !imagesReady(chosen)) return unavailable;
    return {images:chosen.map(image=>({...image,sourceTask:candidate.id}))};
  }
  return unavailable;
}

export function savedRevisionImages(db, task, session) {
  const selected = db.prepare(`SELECT s.source,i.file FROM personal_revision_sources s
    LEFT JOIN personal_revision_images i USING(task) WHERE s.task=?`).get(task.id);
  const savedSlide = deliveredDraftSlide(db,task,session,selected);
  if (savedSlide) return savedSlide;
  const source = selected?.source ?? null;
  const candidates = db.prepare(`SELECT t.id, f.refs FROM personal_work_runs current
    JOIN personal_work_runs prior ON prior.work=current.work
    JOIN tasks t ON t.id=prior.task
    JOIN personal_final f ON f.task=t.id
    WHERE current.task=? AND t.id<current.task AND (? IS NULL OR t.id=?)
      AND t.channel=? AND t.session=? AND t.state='success' AND f.verification='verified'
      AND t.request NOT LIKE 'watch-%'
      AND json_array_length(f.refs)>0 ORDER BY t.id DESC`).all(task.id,source,source,task.channel,session);
  const image = db.prepare(`SELECT f.hash AS sha256,f.name,f.mime,length(b.bytes) AS size FROM result_files f
    LEFT JOIN result_bytes b ON b.hash=f.hash WHERE f.id=? AND f.task=? AND f.mime LIKE 'image/%'`);
  for (const candidate of candidates) {
    const images = JSON.parse(candidate.refs).flatMap(path => {
      const id = candidate.id + ":" + path;
      if (selected?.file && selected.file !== id) return [];
      const saved = image.get(id,candidate.id);
      return saved ? [{...saved}] : [];
    });
    if (!images.length) continue;
    if (images.some(({mime}) => !editableImage.test(mime))) {
      return {images:[],problem:"The saved slides include a format this editor cannot use. Please send a supported image version."};
    }
    return {images};
  }
  return source == null ? {images:[]} : {images:[],problem:"I couldn’t find saved images in the result you selected."};
}

export function workContext(db, task) {
  const work = workRun(db, task);
  if (!work) return null;
  const topic = topicTranscript(db,work.id,task);
  const recent = db.prepare(`SELECT r.correction,t.id,t.progress,t.state FROM personal_work_runs r
    JOIN tasks t ON t.id=r.task WHERE r.work=? AND t.id<? AND r.revision<=?
    AND t.request NOT LIKE 'watch-%' ORDER BY t.id DESC LIMIT 12`)
    .all(work.id,task,work.run_revision).reverse();
  // The root task may contain a transcribed voice request. Later revisions
  // keep earlier owner updates, and an explicit correction replaces its prompt.
  const initialRequest = db.prepare("SELECT text FROM tasks WHERE id=?").get(work.id)?.text || work.objective;
  const ownerUpdates = db.prepare(`SELECT coalesce(r.correction,t.text) AS text
    FROM personal_work_runs r JOIN tasks t ON t.id=r.task
    WHERE r.work=? AND r.revision<=? AND r.task<>r.work
      AND r.task<=? AND (r.task<? OR r.correction IS NOT NULL)
      AND t.state<>'cancelled' AND t.request NOT LIKE 'watch-%'
      AND NOT EXISTS(SELECT 1 FROM personal_media_recovery m WHERE m.continuation=r.task)
      AND NOT EXISTS(SELECT 1 FROM personal_connection_attempts c WHERE c.task=r.task)
    ORDER BY r.task`).all(work.id,work.run_revision,task,task);
  const result = {
    hard_constraints:taskConstraints([initialRequest,...ownerUpdates.map(update=>update.text)]),
    objective: work.objective.slice(0,4000),
    revision: work.run_revision,
    corrections: recent.map(r => r.correction).filter(Boolean).map(text => text.slice(0,1200)),
    next_step: recent.findLast(r => !["error","failed","cancelled"].includes(r.state))?.progress?.slice(0,1200) || null,
    files: recent.flatMap(r => {
      const saved = db.prepare("SELECT refs FROM personal_final WHERE task=?").get(r.id);
      return saved ? JSON.parse(saved.refs) : [];
    }).filter(ref => typeof ref === "string" && ref.length <= 240).slice(-16),
  };
  if (topic) {
    result.topic = topic;
    while (topic.timeline.length > 2 && Buffer.byteLength(JSON.stringify(result)) > 19000)
      topic.timeline.splice(1,1);
    while (result.corrections.length && Buffer.byteLength(JSON.stringify(result)) > 19000)
      result.corrections.shift();
    while (topic.earlier_owner_updates.length && Buffer.byteLength(JSON.stringify(result)) > 19000)
      topic.earlier_owner_updates.shift();
  }
  return result;
}

const videoDurationValue = "(\\d{1,3}(?:\\.\\d+)?|" + Object.keys(NUMBER_WORDS).join("|") + ")";
const videoDurationUnit = "[ -]+(?:seconds?|secs?|s)\\b";
const videoDurationBeforeFormat = new RegExp("\\b" + videoDurationValue + videoDurationUnit +
  "(?:[ -]long)?(?:[ -](?:mp4|motion|animated|short|product)){0,4} (?:videos?|clips?|mp4s?|gifs?|reels?)\\b","gi");
const videoDurationChange = new RegExp("(?:^|[,;])\\s*(?:(?:actually|instead|no|just|only|exactly|please)[, ]+)*(?:(?:make (?:it|this|that)|trim (?:it|this|that) to|(?:set|change) (?:the )?duration to)\\s+)?" +
  videoDurationValue + videoDurationUnit,"gi");
const videoEditText = request => request.trim().replace(/^(?:(?:now|please|actually|instead|(?:can|could|would) you)[, ]+)*/i,"");
const makesStillDeliverable = request => {
  const text = videoEditText(request);
  return wantsPicture(text) || /^(?:make|create|generate|render|send|give|export)\b[^.!?\n]{0,65}\b(?:stills?|slides?|carousels?)\b/i.test(text);
};

export function videoDuration(request) {
  const values = request.split("\n").flatMap(line => [...line.matchAll(videoDurationBeforeFormat),...line.matchAll(videoDurationChange)]
    .sort((a,b)=>a.index-b.index).map(match=>NUMBER_WORDS[match[1].toLowerCase()] ?? Number(match[1])));
  return values.findLast(value => Number.isFinite(value) && value>0);
}

export function revisesVideo(request) {
  const text = videoEditText(request);
  if (makesStillDeliverable(text) || /^(?:what|which|why|when|where|how|is|does|can|should|explain|review|describe|research|inspect|summarize|compare)\b/i.test(text) ||
      /\b(?:without|no|instead of) (?:any |a |the )?(?:videos?|mp4s?|clips?|gifs?)\b|\b(?:text[- ]only|caption only|only the (?:caption|script))\b|\b(?:as|into) (?:an? |the )?(?:still|image|photo|picture|script|storyboard|thumbnail)\b/i.test(text) ||
      /^(?:(?:make|change|edit|write|rewrite|give|send|show|create) (?:me )?(?:(?:just|only|the|my|that|a|an|new) )*(?:captions?|copy|text|script|outline|storyboard|thumbnail|cover))\b/i.test(text)) return false;
  const reference = savedProductReference(text);
  return !!videoDuration(text) || requiresSceneMotion(text) || localVideoRenderingOnly.test(text) || revisesVisual(text,"video") ||
    (!!reference?.standalone && !reference.fresh) ||
    /^(?:keep|preserve|retain)\b[^.!?\n]{0,100}\b(?:same|consistent|unchanged|bowl|packaging|preview|framing|lighting|motion)\b/i.test(text) ||
    /^(?:continue with|edit|revise|finish|update|adjust|fix|rework|trim)\s+(?:(?:this|that|the|saved|latest|current)\s+)*(?:video|clip|mp4|animation)\b/i.test(text);
}

export function videoRequest(taskText, objective = "", {earlier = [], sourceMime = null} = {}) {
  if (wantsVideoDeliverable(taskText)) return taskText;
  if (awaitsVisualApproval(taskText)) return "";
  const executesPlan = executionFollowupKind(taskText.trim()) === "go" ||
    /^go ahead and carry out the plan we just agreed on\b/i.test(taskText);
  if (!executesPlan && !revisesVideo(taskText)) return "";
  const sourceIsVideo = sourceMime?.startsWith("video/") || sourceMime === "image/gif";
  if (sourceMime && !sourceIsVideo) return "";
  const history = [objective,...earlier];
  const base = history.findLastIndex(text=>wantsVideoDeliverable(text,{afterApproval:executesPlan}));
  if (base<0 && !sourceIsVideo) return "";
  if (!sourceIsVideo && history.slice(base+1).some(makesStillDeliverable)) return "";
  const kind = sourceMime === "video/mp4" ? "MP4 video" : sourceMime === "image/gif" ? "animated GIF" : "video";
  return [base>=0 ? history[base] : "Revise the saved " + kind + ".",
    ...history.slice(base+1).filter(revisesVideo),...(!executesPlan ? [taskText] : [])].filter(Boolean).join("\n");
}

export function executesSavedPlan(text) {
  return executionFollowupKind(text.trim()) === "go" || /^go ahead and carry out the plan we just agreed on\b/i.test(text);
}

// A packaging-only instruction can carry a prior motion request only inside
// its original work and native session, with an exact scene still available.
export function savedPackagingMotion(db, {work,revision,channel,session,before,quotedScene = false}, reference) {
  if (!reference?.standalone || reference.fresh || !reference.subject || !session) return "";
  const rows = db.prepare(`SELECT t.*,w.objective FROM personal_work_runs r
    JOIN personal_work w ON w.id=r.work JOIN tasks t ON t.id=r.task
    WHERE r.work=? AND r.revision<=? AND (? IS NULL OR r.task<?)
      AND t.channel=? AND t.session=? AND t.request NOT LIKE 'watch-%'
      AND t.state IN ('working','waiting','success','unverified')
    ORDER BY r.task DESC LIMIT 60`).all(work,revision,before??null,before??null,channel,session);
  if (!rows.length) return "";
  const history = [rows[0].objective,...rows.map(row=>row.text)];
  const lex = text => text.normalize("NFKC").trim().toLowerCase().match(/[\p{L}\p{N}]+/gu)?.join(" ") || "";
  const hasPhrase = phrase => history.some(text=>(" "+lex(text)+" ").includes(" "+lex(phrase)+" "));
  if (!hasPhrase(reference.subject) || (reference.title && !hasPhrase(reference.title))) return "";
  if (reference.source && !history.some(text=>
    [...text.matchAll(/\b[a-z0-9-]+(?:\.[a-z0-9-]+)+\b/gi)].some(([host])=>host.toLowerCase()===reference.source.hostname))) return "";

  const finalFiles = db.prepare(`SELECT file.id,file.mime,file.hash AS sha256
    FROM personal_final final JOIN json_each(final.refs) ref
    JOIN result_files file ON file.id=final.task||':'||ref.value AND file.task=final.task
    WHERE final.task=? AND final.verification='verified'`);
  const recentEdits = [];
  for (const row of rows) {
    const plan = executesSavedPlan(row.text) && savedVisualPlan(db,row.id,row.objective);
    const motion = plan?.video ? plan.text : wantsVideoDeliverable(row.text) ? row.text : "";
    if (motion) {
      if (!quotedScene && !wantsSavedMotion(motion) && !hasPinnedRevisionImage(db,row,session)) return "";
      if (!quotedScene && !savedMotionImages(db,row,session,motion,{ignorePinnedProduct:true}).images.length) return "";
      return [motion,...recentEdits.reverse()].join("\n");
    }
    const files = row.state === "success" ? finalFiles.all(row.id) : [];
    const verifiedStill = files.length && files.every(file=>editableImage.test(file.mime)) &&
      files.some(file=>!isOfficialProductFile(file));
    if ((verifiedStill || makesStillDeliverable(row.text)) && !photoOnlyMotionReference(db,row)) return "";
    if (revisesVideo(row.text) && !savedProductReference(row.text)?.standalone) recentEdits.push(row.text);
  }
  return "";
}

export function videoContext(db,task,objective) {
  const draftMotion = draftMotionPin(db,task.id);
  if (draftMotion) return {request:"Animate the selected Instagram draft as a video.\n"+draftMotion.brief,singleClip:false};
  const executing = executesSavedPlan(task.text);
  const plan = executing && savedVisualPlan(db,task.id,objective);
  if (plan && !plan.video) return {request:""};
  const direct = videoRequest(task.text);
  const work = !direct && workRun(db,task.id);
  if (!direct && (!work || !revisesVideo(task.text) && !executing)) return {request:""};
  const pinned = pinnedRevisionMedia(db,task);
  const reference = !direct && savedProductReference(task.text);
  if (reference?.standalone && !reference.fresh) {
    const session = task.session || topicSession(db,work.id);
    const quotedScene = pinned?.mime?.startsWith("image/") && !isOfficialProductFile(pinned);
    const motion = savedPackagingMotion(db,{work:work.id,revision:work.run_revision,channel:task.channel,
      session,before:task.id,quotedScene},reference);
    const source = motion && pinned?.mime?.startsWith("video/") ? pinned : null;
    return {request:motion && motion+"\n"+task.text,source,singleClip:!!source};
  }
  const runs = work ? db.prepare(`SELECT t.id,t.text,t.state FROM personal_work_runs r JOIN tasks t ON t.id=r.task
    WHERE r.work=? AND r.revision<=? AND t.id<? AND t.request NOT LIKE 'watch-%' ORDER BY t.id`).all(work.id,work.run_revision,task.id) : [];
  if (work && executing && !plan && !pinned) {
    const motion = runs.findLast(run=>wantsVideoDeliverable(run.text,{afterApproval:true}));
    if (motion?.state === "cancelled" || motionWasSuperseded(db,work.id,task.channel,motion?.id ?? work.id,task.id)) return {request:""};
  }
  const earlier = runs.map(row=>row.text);
  const request = direct || videoRequest(task.text,plan?.text ?? objective,{earlier,sourceMime:pinned?.mime});
  const source = request && pinned?.mime?.startsWith("video/") ? pinned : null;
  return {request,source,singleClip:!!source && !direct};
}

const captionMarker = /^\s*(?:[*_]{1,2})?(?:(?:instagram|suggested|final) )?caption(?: to copy)?\s*:\s*(?:[*_]{1,2})?\s*(.*)$/i;
const captionSection = /^(?:#{1,6}\s|(?:\d+[.)]|[-*])\s|\[[^\]]+\]\(|(?:[*_]{1,2})?(?:sources?|references?|evidence(?: for the creative team)?|alt text|research notes|visual direction|next steps|notes)\s*:)/i;

function captionBlock(message) {
  const lines = (message || "").split("\n");
  for (const [index,line] of lines.entries()) {
    const marker = captionMarker.exec(line);
    if (!marker) continue;
    const first = marker[1] ? index : lines.findIndex((next,at)=>at > index && next.trim());
    if (first < 0) continue;
    const content = [marker[1] || lines[first]];
    const quoted = /^\s*>/.test(content[0]);
    let end = first + 1;
    if (!captionArtifactRef(content[0])) {
      if (!quoted && captionSection.test(content[0].trim())) continue;
      while (end < lines.length) {
        const next = lines[end];
        if (quoted ? !/^\s*>/.test(next) : captionSection.test(next.trim())) break;
        content.push(next);
        end++;
      }
      while (content.length > 1 && !content.at(-1).trim()) {
        content.pop();
        end--;
      }
    }
    return {lines,index,end,text:content.map(next=>next.trim().replace(/^>\s*/, "")).join("\n")
      .trim().replace(/^[“"]|[”"]$/g, "")};
  }
  return null;
}

export function carouselCaptionReference(message) {
  return captionArtifactRef(captionBlock(message)?.text);
}

export function inlineCarouselCaption(message) {
  const text = captionBlock(message)?.text;
  return text && !captionArtifactRef(text) ? [...text].slice(0,2200).join("") : null;
}

const numberedCarouselLink = /^[\t ]*(?:(?:[-*]|\d{1,2}\.)[\t ]+)?\[(?:final )?slide (\d{1,2})(?: [—–-] [^\]\r\n]+)?\]\(<?((?:artifacts|workspace\/outputs)\/[^\s)>]+)>?\)[\t ]*\r?$/gim;

export function carouselSlideLinks(message) {
  const slides = [];
  for (const match of (message || "").matchAll(numberedCarouselLink)) {
    let ref;
    try { ref = decodeURIComponent(match[2]); } catch { continue; }
    if (!/\.(?:png|jpe?g|webp|gif|heic|heif)$/i.test(ref) || /[\\\x00-\x1f]/.test(ref) ||
        ref.split("/").some(part=>!part || part.startsWith("."))) continue;
    slides.push({position:Number(match[1]),ref});
  }
  return slides;
}

export function replaceCarouselSlideLinks(message, refs) {
  const slides = refs.map((ref,index)=>`[Slide ${index+1}](${ref.split("/").map(encodeURIComponent).join("/")})`);
  const rest = message.replace(numberedCarouselLink,"").trim();
  return [slides.join("\n"),rest].filter(Boolean).join("\n\n");
}

function carouselOutput(request, taskText) {
  const textOnly = /\b(?:text[- ]only|text outline|outline only|no image(?:s| generation)?|without (?:any )?images?|caption only)\b/i.test(taskText);
  const carousel = /\b(?:carousel|slides)\b/i.test(request);
  const count = /\b(\d{1,2}|two|three|four|five|six|seven|eight|nine|ten)[ -](?:slides?\b|(?:image|slide) carousel\b)/i.exec(request)?.[1]?.toLowerCase();
  const expected = Number(count) || ["","one","two","three","four","five","six","seven","eight","nine","ten"].indexOf(count);
  const mediaDue = !awaitsVisualApproval(taskText) || wantsPicture(taskText);
  return {carousel,expected,textOnly,mediaDue};
}

export function carouselAnswerSlides(message, request, taskText) {
  const expected = expectedCarouselSlides(request,taskText);
  if (!expected) return [];
  const slides = carouselSlideLinks(message).sort((a,b)=>a.position-b.position);
  if (slides.length !== expected || new Set(slides.map(slide=>slide.ref)).size !== expected ||
      slides.some((slide,index)=>slide.position !== index+1)) return [];
  return slides.map(slide=>slide.ref);
}

export function expectedCarouselSlides(request, taskText) {
  const {carousel,expected,textOnly,mediaDue} = carouselOutput(request,taskText);
  return carousel && expected >= 2 && !textOnly && mediaDue ? expected : 0;
}

export function selectFinal(files, message, request, sources = [], taskText = request, motion = videoRequest(taskText, request), singleClip = false, singlePicture = false) {
  const byPath = new Map(files.map(file => [file.ref,file]));
  const refs = [];
  for (const ref of (message || "").matchAll(/\]\(<?((?:artifacts|workspace\/outputs)\/[^\s)>]+)>?\)/g)) {
    let path;
    try { path = decodeURIComponent(ref[1]); } catch { continue; }
    if (byPath.has(path) && !refs.includes(path)) refs.push(path);
  }
  const {carousel,expected,textOnly,mediaDue} = carouselOutput(request,taskText);
  const slides = !motion && !singlePicture ? carouselAnswerSlides(message,request,taskText) : [];
  const ordered = slides.length && slides.every(ref=>byPath.has(ref))
    ? [...slides,...refs.filter(ref=>!slides.includes(ref))] : refs;
  const chosen = ordered.length ? ordered.map(ref=>byPath.get(ref)) : files;
  const block = captionBlock(message);
  const captionRef = captionArtifactRef(block?.text);
  const caption = captionRef ? captionArtifactText(byPath.get(captionRef)) : [...(block?.text || "")].slice(0,2200).join("") || null;
  const captionSidecar = captionRef && carousel && !textOnly && chosen.some(file=>file.mime?.startsWith("image/"));
  const deliverables = captionSidecar ? chosen.filter(file=>file.ref !== captionRef) : chosen;
  const hasVisualOutput = chosen.some(file => file.mime?.startsWith("image/") || file.error);
  const taskRequestsSlides = /\b(?:create|make|generate|draw|send|give|attach|post|prepare|render|design|redo|update|revise)\b.{0,80}\b(?:carousel|slides?|images?)\b/i.test(taskText);
  const expectsImages = !motion && !singlePicture && carousel && expected > 0 && !textOnly && mediaDue && (hasVisualOutput || taskRequestsSlides);
  const mp4 = /\bmp4s?\b/i.test(motion);
  const selected = motion ? deliverables.filter(file => mp4 ? file.mime === "video/mp4"
    : file.mime?.startsWith("video/") || file.mime === "image/gif")
    : expectsImages || singlePicture ? deliverables.filter(file => file.mime?.startsWith("image/") || file.error) : deliverables;
  const clipCount = motion && /\b(\d{1,2}|one|two|three|four|five|six|seven|eight|nine|ten)(?: (?:short|separate|motion|animated|video|(?:\d+(?:\.\d+)?|[a-z]+)[- ](?:seconds?|secs?|s))){0,4} (?:videos?|clips?|mp4s?|gifs?)\b/i
    .exec(motion)?.[1].toLowerCase();
  const complete = (!expectsImages || selected.length === expected) && (!singlePicture || selected.length <= 1)
    && (!motion || (singleClip ? selected.length === 1 && selected[0].videoVerified
      : selected.filter(file => file.videoVerified).length >= (clipCount ? parsePartyCount(clipCount) : 1)))
    && selected.every(file => !file.error);
  const evidence = Array.isArray(sources) ? sources.filter(source => typeof source === "string").slice(0,12) : [];
  const captionMessage = captionRef && (caption || captionSidecar) && [...block.lines.slice(0,block.index),
    caption ? "Caption:\n\n" + caption : "I couldn’t verify a readable caption from its file.",
    ...block.lines.slice(block.end)].join("\n");
  return { files: selected, complete, caption, evidence, ...(captionMessage && {captionMessage}) };
}

export function recordFinal(db, task, final, verification) {
  db.prepare("INSERT OR REPLACE INTO personal_final VALUES(?,?,?,?,?)")
    .run(task, JSON.stringify(final.files.filter(file => !file.error).map(file => file.ref)), final.caption, verification, JSON.stringify(final.evidence));
}

export function preferenceSignal(text) {
  const value = text.trim().replace(/[.!]$/, "").toLowerCase()
    .replace(/^(?:i(?:'d|’d| would)? (?:prefer|like)(?: to)?|to)\s+/, "");
  if (/^(?:please )?(?:keep (?:your )?(?:repl(?:y|ies)|answers?|updates?) short|one short (?:tip|answer)|(?:a )?(?:short|brief|concise) (?:answers?|replies)|short|briefly)$/.test(value)) return ["format","brief"];
  if (/^(?:please )?(?:use (?:a )?bullet points?|answer in bullets|bullet points?|bullets)$/.test(value)) return ["format","bullets"];
  if (/^(?:please )?(?:be direct|straight to the point|direct)$/.test(value)) return ["tone","direct"];
  if (/^(?:please )?(?:be warm|use a warm tone|warm(?: tone)?)$/.test(value)) return ["tone","warm"];
  if (/^(?:please )?(?:just tell me when it.s done|only update me when it.s done)$/.test(value)) return ["updates","final only"];
  if (/^(?:please )?(?:keep me posted at milestones|give me milestone updates)$/.test(value)) return ["updates","milestones"];
  return null;
}

export function readPreferences(db) {
  return db.prepare("SELECT key,value,origin,source FROM personal_preferences WHERE origin!='removed' ORDER BY key").all()
    .map(row => ({...row, source: JSON.parse(row.source)}));
}

export function setPreference(db, key, value, source = {kind:"desk"}) {
  if (!Object.hasOwn(preferenceValues,key) || !preferenceValues[key].includes(value))
    throw Object.assign(Error("Choose a supported communication preference."), {status:400});
  db.prepare("INSERT OR REPLACE INTO personal_preferences VALUES(?,?,'explicit',?)")
    .run(key,value,JSON.stringify(source));
}

export function removePreference(db, key) {
  if (!Object.hasOwn(preferenceValues,key))
    throw Object.assign(Error("Unknown communication preference."), {status:400});
  db.prepare("INSERT OR REPLACE INTO personal_preferences VALUES(?,'','removed','{}')").run(key);
  db.prepare("DELETE FROM personal_preference_signals WHERE key=?").run(key);
}

export function learnPreference(db, work, text) {
  // Match whole low-risk clauses. Owner task constraints, contacts and permissions
  // never enter this vocabulary, even when they appear repeatedly.
  const signal = text.split(/[,.!?\n]/).reverse().map(preferenceSignal).find(Boolean);
  if (!signal) return;
  const [key,value] = signal;
  db.prepare("INSERT OR REPLACE INTO personal_preference_signals VALUES(?,?,?)").run(work,key,value);
  const recent = db.prepare("SELECT work,value FROM personal_preference_signals WHERE key=? ORDER BY rowid DESC LIMIT 3").all(key);
  if (recent.length === 3 && recent.every(item => item.value === value)) {
    db.prepare(`INSERT INTO personal_preferences VALUES(?,?,'learned',?)
      ON CONFLICT(key) DO UPDATE SET value=excluded.value,source=excluded.source
      WHERE personal_preferences.origin='learned'`)
      .run(key,value,JSON.stringify({kind:"tasks",ids:recent.map(item => item.work)}));
  }
}

export function candidateTasks(db, channel, acrossChannels = false) {
  return db.prepare(`SELECT t.*,w.objective FROM tasks t LEFT JOIN personal_work_runs r ON r.task=t.id
    LEFT JOIN personal_work w ON w.id=r.work
    WHERE (t.channel=? OR (? AND t.channel IN ('imessage','whatsapp'))) AND t.request NOT LIKE 'watch-%'
    AND (w.id IS NULL OR w.current_task=t.id)
    AND t.state IN ('queued','working','waiting','success','unverified','error','failed')
    ORDER BY t.id DESC LIMIT 12`).all(channel,Number(acrossChannels && enabled.get(db) === true));
}

export function chooseTask(candidates, text) {
  const live = candidates.filter(t => ["queued","working","waiting"].includes(t.state));
  const words = text.toLowerCase().match(/[a-z]{4,}/g) || [];
  const matches = candidates.filter(t => words.some(word =>
    !["actually","please","after","before","change","update","give","send","finish","revise","only","that","here","task","work","working","ahead","could","would","when","what","which","time","retry","again","status","news","continue","instead"].includes(word)
    && (t.objective || t.text).toLowerCase().includes(word)));
  if (matches.length === 1) return {task:matches[0]};
  if (matches.length > 1) return {choices:matches.slice(0,3)};
  if (live.length === 1) return {task: live[0]};
  if (live.length > 1) return {choices:live.slice(0,3)};
  if (/\b(?:after|before|time)\b.*\d/i.test(text)) {
    const timed = candidates.filter(t => errand.test(t.objective || t.text));
    if (timed.length === 1) return {task:timed[0]};
    if (timed.length > 1) return {choices:timed.slice(0,3)};
  }
  if (live.length === 1) return {task: live[0]};
  if (live.length > 1) return {choices:live.slice(0,3)};
  return {task:candidates.find(t => substantive.test(t.objective || t.text) || attachmentSubject.test(t.objective || t.text)) || candidates[0]};
}
