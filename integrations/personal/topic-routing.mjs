import { requestedConnection } from "./connections.mjs";
import { awaitsVisualApproval, revisesVisual, wantsVideoDeliverable } from "./phone-text.mjs";
import { appointmentFollowupIntent, savedAppointmentFollowup } from "./appointment-followup.mjs";
import { draftMotionFollowup, pendingReferenceNarrowing, pendingVideoGenerationChange, quotedTask, savedPackagingMotion, workRun } from "./continuity.mjs";
import { savedProductReference } from "./storefront-reference.mjs";
import { instagramCaptionEdit, instagramDraftLookupIntent, instagramPrivateDraftRequest, instagramReviewLinks } from "./instagram-assets.mjs";
const NEW_TOPIC = /^(?:\/new(?:\s|$)|(?:new topic|switching topics?)[.!,:—-]*\s*)/i;
const REFERENCE = /\b(?:it|that|this|them|those|earlier|previous|again|instead|same|we (?:set|agreed|discussed)|you (?:made|said|suggested)|revised)\b|^(?:back to|what else|how else)\b/i;
const SKIP = /^(?:\/(?!new\b)|[?？]+$|(?:what|which) model (?:are you using|is this|are you|(?:did you|do you) use)[.!? ]*$|(?:yes|no|approve|deny|sure|okay|ok|thanks|hello|hey|hi|status|continue|go ahead|there|you there|still there|are you there|are you around|you around|oye|any news)(?: please| thanks)?[?!.\s]*$|(?:please )?(?:cancel|stop|pause|resume|approve|deny|book|reserve|reschedule|call|send|publish|remember|forget)\b)/i;
const OWNER_UPDATE = /\b(?:must|keep|avoid|without|no more than|instead|change|move|replace|use (?:the|that)|more (?:people|guests|friends) are coming)\b/i;
const ANSWER_VALUE = /^(?:\d{1,2}(?::\d{2})?(?:\s*[ap]m)?(?:\s+please)?|\+?[\d() -]{7,22}|[^\s@]+@[^\s@]+\.[^\s@]+|[\p{Lu}][\p{Ll}]+(?: [\p{Lu}][\p{Ll}]+){0,2})[.!]?$/u;
const MEDIA_QUESTION = /^(?:(?:can|could) you tell me )?(?:(?:what|which) (?:direction|way) (?:does|did|is) (?:it|the (?:mark|dot|bowl|object|camera))\b|what (?:does|did) (?:the|that|this) (?:label|packaging|tin|frame|photo|image|clip|video) (?:say|show)\b)/i;
const SAME_VISUAL = /\b(?:same|current|saved|approved)(?: (?:current|saved|approved))? (?:preview|image|photo|slide|clip|video)s?\b/i;
const STANDALONE_URL = /^https?:\/\/\S+$/i;
const LIGHT_CONVERSATION = /^(?:(?:hi|hey|hello)[, ]+)?(?:how(?:['’]s| is| was) (?:life|your (?:day|afternoon|evening|weekend))(?: going)?|how are you(?: doing)?|how have you been|who are you|what can you do|(?:please )?tell me a joke)[.!?\s]*$/i;
const workerNumbers = ["one","two","three","four","five","six","seven","eight"];
const workers = `(?:(?:parallel|real) )*(?:([1-8]|${workerNumbers.join("|")}) )?(?:(?:parallel|real) )*(?:sub[- ]?)?agents?`;
const research = "(?:research|investigate|look into)(?: (?:it|this|that|the same (?:task|topic)|the previous plan))?";
const delegatedFollowup = new RegExp(
  `^(?:(?:can|could|would) you |please )*(?:(?:use|have|ask) ${workers} (?:to )?${research}|${research} (?:with|using) ${workers})(?: please)?[.!?]*$`,"i");
const socialDraftResearch = /^(?:(?:this (?:is|looks) good|(?:sounds|looks) good)[,.!]\s+)?(?:please )?(?:make|revise) (?:it|this|that) (?:more |for )?gen[- ]?z[,.;]?\s+(?:and )?(?:let|have|ask) (?:the )?insta(?:gram)? (?:experts|(?:expert )?(?:sub[- ]?)?agents?) (?:to )?(?:do (?:all kinds? of )?research|research(?: it| this| that)?)(?: please)?[.!?]*$/i;
const researchSentences = /(?<=[.!?])\s+|\r?\n+/;
const researchSourceDirective = /^(?:please )?(?:use|read|check|consult|cite|keep|verify against)\s+(?:(?:the|this|that) )?(?:(official|public) (?:[a-z][a-z-]* ){0,5})?(?:(?:at|on) )?(https:\/\/[^\s<>"\x60’”\[\]()]+)$/i;
const publicResearchHostname = /^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/i;
const localResearchSuffix = /\.(?:example|home|internal|invalid|lan|local|localhost|test)$/i;

function researchSourceUrl(sentence) {
  const parts = researchSourceDirective.exec(sentence.trim());
  if (!parts) return null;
  const link = URL.parse(parts[2].replace(/[.,!?;:]+$/,""));
  if (link?.protocol !== "https:" || link.username || link.password || link.port || link.search || link.hash ||
      !publicResearchHostname.test(link.hostname) || localResearchSuffix.test(link.hostname)) return null;
  if (!parts[1] && !["kageha.ca","www.kageha.ca"].includes(link.hostname)) return null;
  return link.href;
}

export function ownerResearchSource(text) {
  const found = [...new Set(text.trim().split(researchSentences).map(researchSourceUrl).filter(Boolean))];
  return found.length === 1 ? found[0] : null;
}

export function delegatedResearchFollowup(text) {
  const clean = text.trim();
  const match = delegatedFollowup.exec(clean);
  if (!match) {
    if (socialDraftResearch.test(clean)) return {workerLimit:2,draftStyle:"Gen Z"};
    const sentences = clean.split(researchSentences);
    const source = researchSourceUrl(sentences.pop());
    return source && socialDraftResearch.test(sentences.join(" ")) ? {workerLimit:2,draftStyle:"Gen Z",source} : null;
  }
  const requested = (match[1] || match[2])?.toLowerCase();
  return {workerLimit:requested && (Number(requested) || workerNumbers.indexOf(requested)+1)};
}
export const isDelegatedResearchFollowup = text => delegatedResearchFollowup(text) !== null;
export const isSavedReferenceFollowup = text =>
  /^(?:(?:h|hey|no)[, ]+)?(?:you(?: should)? already (?:have|got)|i already (?:sent|shared|uploaded|attached)(?: (?:you|it to you))?)(?: (?:it|that|them|those|this|(?:(?:the|that|those) )?(?:(?:original|product|tin|bowl) )?(?:references?|files?|videos?|clips?|images?|pictures?|photos?)))?(?: (?:earlier|above|here))?[.!?]*$/i.test(text);
const GO_FOLLOWUP = /^(?:(?:can|could|would) you |please )*(?:go|(?:run|carry out|execute) (?:the|that|our) plan|go ahead with (?:the|that|our) plan)(?: (?:now|please))*[.!]*$/i;
const GO_OR_OFFER = /^(?:(?:sounds good|okay)[, ]+)?(?:go ahead|proceed)(?: (?:now|please))*[.!]*$/i;
const SEND_FINAL = /^(?:(?:can|could|would) you |please )*(?:give me|send(?: me)?|deliver) (?:the )?(?:final|finished|completed) (slides|carousel|ones)(?: here)?(?: please)?[.!?]*$/i;
const SEND_FINAL_VIDEO = /^(?:(?:can|could|would) you |please )*(?:give me|(?:re)?send(?: me)?|deliver) (?:(?:the|this|that) )?(?:final|finished|completed) (?:video|clip|movie|mp4)(?: here| again){0,2}(?:,? please)?[.!?]*$/i;
const RESEARCH_RECAP = /^(?:(?:so|and),? )?(?:what(?: did| does| has|['’]s) (?:the |our )?(?:research|research results|findings) (?:say|show|turn(?:ed)? up|find)|what (?:are|were) (?:the|our) (?:research )?findings|what did (?:the |our )?(?:subagents|agents) (?:find|conclude|turn up))[.!?]*$/i;

const TOPIC_PREFIX = /^(back to|return(?:ing)? to|for|on|about) (?:the |my |our )?([^.!?\n,:;]{2,80})(?:[.!?,:;]\s+|\n\s*)([\s\S]+)$/i;
const RETRY_CORRECTION = /^(?:please )?(?:(?:try (?:it )?again|retry)|(?:retry|try again with) (?:the |this |that |these |those )?(?:carousel correction|correction|carousel|slides?|slide edits?|product cutouts?))(?:,? please)?[.!?]*$/i;

function followupAction(action) {
  const final = SEND_FINAL.exec(action);
  if (final) return {action,execution:"final-slides",implicitSlides:final[1].toLowerCase() === "ones"};
  if (SEND_FINAL_VIDEO.test(action)) return {action,execution:"final-video"};
  if (GO_FOLLOWUP.test(action)) return {action,execution:"go"};
  if (GO_OR_OFFER.test(action)) return {action,execution:"go",canAcceptOffer:true};
  if (RESEARCH_RECAP.test(action)) return {action,researchRecap:true};
  if (RETRY_CORRECTION.test(action)) return {action,retryCorrection:true};
  const research = delegatedResearchFollowup(action);
  if (research) return {action,delegatedResearch:true,...(research.draftStyle && {draftStyle:research.draftStyle})};
  return null;
}

export function conversationFollowupIntent(text) {
  const clean = text.trim();
  const prefix = TOPIC_PREFIX.exec(clean);
  const suffix = /^(.*?)\s+(?:for|from) (?:the |my |our )?([^.!?\n,:;]{2,80})[.!?]*$/i.exec(clean);
  const scoped = prefix ? {topic:prefix[2],action:prefix[3]} : suffix ? {topic:suffix[2],action:suffix[1]} : null;
  const intent = scoped && followupAction(scoped.action);
  return intent ? {...intent,topic:scoped.topic.trim()} : followupAction(clean);
}

export const executionFollowupKind = text => conversationFollowupIntent(text)?.execution ?? null;
export const isLightConversation = text => typeof text === "string" && LIGHT_CONVERSATION.test(text.trim());
const screenshotReferent = `(?:(?:this|that|(?:the )?(?:attached|pictured|shown|same)) (?:(?:saved|instagram) ){0,2}(?:draft|carousel|post|screenshot|one)|(?:these|those) slides)`;
const screenshotScope = new RegExp(`^${screenshotReferent}$`,"i");
const screenshotSlideSuffix = new RegExp(` (?:of|from|for) ${screenshotReferent}[.!?]*$`,"i");
const screenshotOrdinal = String.raw`(?:first|second|third|fourth|fifth|sixth|seventh|eighth|ninth|tenth|last|\d+(?:st|nd|rd|th))`;
const screenshotNumber = String.raw`(?:${screenshotOrdinal}|one|two|three|four|five|six|seven|eight|nine|ten|#?\d+)`;
const screenshotSlide = `(?:the )?(?:slides? (?:number )?${screenshotNumber}(?:(?:[-–—]| (?:and|through|to) )${screenshotNumber})*|${screenshotOrdinal} slide)`;
const screenshotMotionSource = `(?:${screenshotReferent}|${screenshotSlide}(?: (?:of|from|in) ${screenshotReferent})?)`;
const screenshotVideo = String.raw`(?:a |an )?(?:short |quick |brief )?(?:(?:\d+(?:\.\d+)?|one|two|three|four|five|six|seven|eight|nine|ten)[ -]?(?:second|sec|s)[ -])?(?:video|clip|reel|mp4|gif|animation)`;
const motionFrom = source => new RegExp(`^(?:(?:please|(?:can|could|would) you) )*(?:(?:make|create|render|generate|produce)(?: me)? ${screenshotVideo} (?:from|using|based on) ${source}|animate ${source}|(?:turn|convert) ${source} into ${screenshotVideo}|use ${source} to (?:make|create|render) ${screenshotVideo})(?:,? please)?[.!?]*$`,"i");
const screenshotMotion = motionFrom(screenshotMotionSource);
const quotedSlideMotion = motionFrom("(?:this|that) (?:slide|image|photo|frame)");

export function instagramQuotedSlideMotion(text) {
  return typeof text === "string" && text.length <= 2500 && quotedSlideMotion.test(text.trim());
}

// A recognized screenshot can resolve the current carousel, a numbered slide,
// or a request that points back to the screenshot. Named work, links and
// compound instructions still belong to normal topic routing.
export function instagramScreenshotMediaIntent(text) {
  if (typeof text !== "string") return null;
  const clean = text.trim();
  if (clean.length > 2500 || /(?:https?:\/\/|\bwww\.|#instagram=)/i.test(clean)) return null;
  const slideCommand = clean.replace(/,?\s+please(?=[.!?]*$)/i,"").replace(screenshotSlideSuffix,"");
  const followup = conversationFollowupIntent(slideCommand);
  if (followup?.execution === "final-slides" && !followup.implicitSlides &&
      (!followup.topic || screenshotScope.test(followup.topic))) return "slides";
  return screenshotMotion.test(clean) ? "motion" : null;
}
export function requiresSavedDraftForMotion(text) {
  return /\b(?:this|that|the (?:attached|pictured|shown|same)) (?:(?:saved|instagram) ){0,2}(?:draft|carousel|post|screenshot)\b/i.test(text) &&
    instagramScreenshotMediaIntent(text) === "motion";
}
const normalize = text => text.toLowerCase().match(/[\p{L}\p{N}]+/gu)?.join(" ") || "";
const contains = (text,label) => !!label && (" "+text+" ").includes(" "+label+" ");
const STOP_WORDS = new Set(["the","and","for","with","this","that","from","about","into","your","plan","new","topic"]);
const DRAFT_WORDS = new Set(["existing","latest","original","current","previous","saved","instagram","draft","post","carousel"]);
const DRAFT_TRANSFER = /^(?:(?:yes|yeah|okay|ok|sure)[, ]+)?(?:(?:can|could|would) you |please )*(?:apply|adapt|incorporate|use) (?:that|the|this) (?:concept|idea|approach|advice|feedback|strategy|style|research|findings)\b[^.!?\n]{0,80}?\b(?:to|into|for|on) (?:our|my|the) (.+)$/i;
const DRAFT_EDIT_TARGET = /\b(?:on|of|for|in) (?:our|my|the) (.+)$/i;
const DRAFT_END = /^(?:saved |existing )?(.*?) (?:(?:instagram )?(?:post |carousel )?draft|carousel)[.!?]*$/i;
const MOTION_DRAFT_NAME = /(?=\b(?:from|of|using|based on|animate|turn|convert|start(?:ing)? with)\s+(?:the|my|our)\s+(?:(?:saved|existing|older|original)\s+)?([^.!?\n,:;<>`]{2,85}?)\s+(?:(?:saved|instagram|post|carousel)\s+){0,2}(?:draft|carousel)\b)/gi;
const MOTION_DRAFT_SOURCE = /\b(?:from|with|using|based on|animate|turn|convert|start(?:ing)? with)\b/i;
const DRAFT_SLIDES_SEND = /^(?:(?:can|could|would) you |please )*(?:give me|(?:re)?send(?: me)?|deliver) (?:the )?(?:final|finished|completed) (?:slides|carousel)\b/i;
const DRAFT_WRITE = /(?:^|[.!?;,:]\s*|\b(?:and|then|also)\s+)(?:(?:please|(?:can|could|would) you)\s+)*(?:post|publish|stage|archive|discard|delete|upload|schedule)\b/i;
const DRAFT_SLIDE_EDIT = /(?:[.!?;,:]\s*|\b(?:and|then|also)\s+)(?:please\s+)?(?:edit|update|change|revise|rewrite|improve|tweak|replace|polish|shorten)\s+(?:(?:its|their|the|a|an)\s+)?(?:captions?|slides?|images?|carousel)\b/i;
const MOTION_PLANNING = /\b(?:video|clip|animation|reel)\s+(?:plans?|ideas?|concepts?|scripts?|storyboards?|outlines?|briefs?)\b/i;
const sharesMeaningfulWord = (subject, label) => {
  const words = new Set(normalize(subject).split(" ").filter(w => w.length >= 2 && !STOP_WORDS.has(w)));
  return normalize(label).split(" ").some(w => w.length >= 2 && !STOP_WORDS.has(w) && words.has(w));
};

function draftTarget(text) {
  const transfer = DRAFT_TRANSFER.exec(text.trim());
  const edit = !transfer && instagramCaptionEdit(text) && DRAFT_EDIT_TARGET.exec(text.trim());
  const name = DRAFT_END.exec((transfer || edit)?.[1] || "")?.[1];
  if (!name || name.length > 85 || /\b(?:and|then) (?:post|publish|upload)\b/i.test(name)) return null;
  const words = [...new Set(normalize(name).split(" "))].filter(word=>word.length >= 4 && !DRAFT_WORDS.has(word));
  return words.length >= 2 && words.length <= 6 ? {words,transfer:!!transfer} : null;
}

function instagramReference(db,channel,work,before) {
  const source = db.prepare(`SELECT t.id,i.text FROM personal_topic_routes r
    JOIN tasks t ON t.id=r.task AND t.channel=? JOIN inbox i ON i.id=r.message AND i.channel=t.channel
    JOIN outbox o ON o.id='result:'||t.id AND o.channel=t.channel AND o.state IN ('sent','delivered','read')
    WHERE r.work=? AND t.id<=? AND t.state='success' AND trim(i.text)=trim(t.text)
    ORDER BY t.id DESC LIMIT 12`).all(channel,work,before);
  for (const row of source) {
    const url = URL.parse(row.text.trim());
    if (url?.protocol === "https:" && /^(?:www\.)?instagram\.com$/i.test(url.hostname) && !url.username && !url.password && !url.port &&
        /^\/(?:p|reel|reels)\/[\w-]+\/?$/i.test(url.pathname))
      return {work,task:row.id,url:url.origin+url.pathname};
  }
  return null;
}

function savedDraftChoice(db,input,scope) {
  const {channel,instagramLookup,connectionOrigin,quotedReceipt} = input;
  // An exact whole-caption result for a single word can hide longer matches.
  // A complete non-exact search supplies every candidate with that word.
  const probes = scope.words.map(word=>{const result=instagramLookup({query:word}); return {word,...result};});
  const complete = probes.filter(probe=>probe.total === probe.drafts.length &&
    !probe.drafts.some(draft=>normalize(draft.caption) === probe.word));
  if (!complete.length) return null;
  const catalog = complete.reduce((best,probe)=>probe.total < best.total ? probe : best).drafts;
  const matches = catalog.filter(draft=>{
    const title = normalize(draft.caption);
    return scope.words.every(word=>contains(title,word)) && typeof draft.review === "string" &&
      instagramReviewLinks(draft.review,connectionOrigin)?.ids[0] === draft.id;
  });
  if (!matches.length) return null;
  const quoted = quotedReceipt && (quotedTask(db,channel,quotedReceipt) || db.prepare(`SELECT t.* FROM personal_topic_routes r
    JOIN tasks t ON t.id=r.task AND t.channel=? WHERE r.message=?`).get(channel,"linq:"+quotedReceipt));
  if (quotedReceipt && (!scope.transfer || !quoted)) return null;
  const source = quoted ? workRun(db,quoted.id)?.id : projectFocus(db,channel);
  const reference = scope.transfer && source ? instagramReference(db,channel,source,quoted?.id ?? Number.MAX_SAFE_INTEGER) : null;
  if (quotedReceipt && !reference) return null;
  const project = db.prepare(`SELECT p.label,w.revision,w.current_task AS currentTask FROM personal_topics p
    JOIN personal_work w ON w.id=p.work JOIN personal_work_runs r ON r.work=p.work
    JOIN tasks t ON t.id=r.task AND t.channel=? AND t.session=p.session WHERE p.work=? LIMIT 1`);
  const choices = matches.flatMap(draft=>{
    if (!draft.work || quotedReceipt && source === draft.work) return [];
    const target = project.get(channel,draft.work);
    if (!target) return [];
    return [{work:draft.work,...target,draft:{id:draft.id,version:draft.version,state:draft.state,review:draft.review},
      caption:(draft.caption.split(/\r?\n/,1)[0] || target.label).slice(0,76),
      ...(reference && source !== draft.work && {sourceReference:{...reference,quoted:!!quotedReceipt}})}];
  });
  if (matches.length > 1 && choices.length)
    return {work:null,label:"",reason:"ambiguous-draft",choices:choices.slice(0,3)};
  return choices[0] ? {...choices[0],reason:"named-draft"} : null;
}

function draftMediaTarget(db,{text,channel,quotedReceipt,connectionOrigin}) {
  // Quoted notes are evidence only through their actual carrier receipt.
  const clean = text.split(/\r?\n/).filter(line=>!/^\s*>/.test(line)).join("\n").trim();
  const slides = DRAFT_SLIDES_SEND.test(clean);
  if (NEW_TOPIC.test(clean) || awaitsVisualApproval(clean) || DRAFT_WRITE.test(clean) ||
      MOTION_PLANNING.test(clean) || (slides ? DRAFT_SLIDE_EDIT.test(clean) : !wantsVideoDeliverable(clean))) return null;
  const links = instagramReviewLinks(clean,connectionOrigin);
  const attachedReview = clean.split(/\r?\n/).some(line=>STANDALONE_URL.test(line.trim()) && /#instagram=/i.test(line));
  if ((MOTION_DRAFT_SOURCE.test(clean) || attachedReview) && /#instagram=/i.test(clean)) return {ids:links?.ids ?? [],slides};
  const names = [...new Set([...clean.matchAll(MOTION_DRAFT_NAME)].map(match=>normalize(match[1])))]
    .filter(name=>name.split(" ").some(word=>word.length>=4 && !DRAFT_WORDS.has(word)));
  const quote = quotedReceipt && db.prepare(`SELECT text FROM outbox WHERE channel=? AND receipt=?
    AND state IN ('sent','delivered','read') ORDER BY rowid DESC LIMIT 1`).get(channel,quotedReceipt)?.text;
  const quotedIds = quote && instagramReviewLinks(quote,connectionOrigin)?.ids;
  if (names.length && (!slides || /\b(?:instagram|draft)\b/i.test(clean))) return {names,quotedIds,slides};
  return quotedIds?.length && (slides || MOTION_DRAFT_SOURCE.test(clean)) ? {ids:quotedIds,slides} : null;
}

export function savedDraftMediaChoice(db,{channel,instagramMotionLookup,connectionOrigin,quotedReceipt},scope) {
  const missing = {work:null,label:"",reason:scope.slides ? "missing-draft-slides" : "missing-draft-motion"};
  const results = scope.ids ? scope.ids.map(id=>instagramMotionLookup({id,channel})) : [instagramMotionLookup({channel})];
  if (!results.length || results.some(result=>!result || result.total !== result.drafts.length) ||
      scope.ids && results.some(result=>result.total !== 1)) return missing;
  const choices = [];
  const project = db.prepare(`SELECT p.label,w.revision,w.current_task AS currentTask FROM personal_topics p
    JOIN personal_work w ON w.id=p.work JOIN personal_work_runs r ON r.work=p.work
    JOIN tasks t ON t.id=r.task AND t.channel=? AND t.session=p.session AND t.state='success'
    WHERE p.work=? AND t.id=?`);
  for (const draft of results.flatMap(result=>result.drafts)) {
    if (!Number.isSafeInteger(draft.sourceTask) || !Number.isSafeInteger(draft.work) ||
        typeof draft.review !== "string" || instagramReviewLinks(draft.review,connectionOrigin)?.ids[0] !== draft.id) continue;
    if (scope.names) {
      const caption = draft.caption || "", source = draft.sourceText || "";
      const labels = scope.titlesOnly ? [caption.split(/\r?\n/,1)[0],source.split(/\r?\n/,1)[0],
        ...[...source.slice(0,1800).matchAll(/\[([^\]\r\n]+)\]\((?:workspace\/outputs|artifacts)\//g)].map(match=>match[1])] : [caption,source];
      const excerpts = labels.map(value=>normalize(value.slice(0,6000).replace(/https?:\/\/\S+/gi," ")));
      if (!scope.names.some(name=>excerpts.some(excerpt=>contains(excerpt,name)))) continue;
      if (scope.quotedIds?.length && !scope.quotedIds.includes(draft.id)) continue;
    }
    const target = project.get(channel,draft.work,draft.sourceTask);
    if (!target) continue;
    choices.push({work:draft.work,...target,...(scope.slides ? {draftSlides:true} : {draftMotion:true}),
      draft:{id:draft.id,version:draft.version,state:draft.state,review:draft.review,sourceTask:draft.sourceTask},
      caption:((draft.caption || "").split(/\r?\n/,1)[0] || target.label).slice(0,76)});
  }
  if (!choices.length || scope.ids && choices.length !== scope.ids.length) return missing;
  if (choices.length > 1) return {work:null,label:"",reason:"ambiguous-draft",choices:choices.slice(0,3)};
  return {...choices[0],reason:scope.slides ? "named-draft-slides" : "named-draft-motion",quoted:!!quotedReceipt};
}

export function initTopics(db) {
  db.exec("CREATE TABLE IF NOT EXISTS personal_topics(work INTEGER PRIMARY KEY, label TEXT NOT NULL, session TEXT);" +
    "CREATE TABLE IF NOT EXISTS personal_topic_focus(channel TEXT PRIMARY KEY, work INTEGER NOT NULL);" +
    "CREATE TABLE IF NOT EXISTS personal_topic_routes(message TEXT PRIMARY KEY, task INTEGER, work INTEGER, reason TEXT NOT NULL);" +
    "CREATE TABLE IF NOT EXISTS personal_topic_choices(message TEXT PRIMARY KEY, channel TEXT NOT NULL, action TEXT NOT NULL, options TEXT NOT NULL, used INTEGER NOT NULL DEFAULT 0);" +
    "CREATE INDEX IF NOT EXISTS personal_topic_routes_work ON personal_topic_routes(work,reason);");
}

const sideReason = "side-conversation";

export function projectFocus(db, channel) {
  const row = db.prepare(`SELECT f.work,w.objective,EXISTS(SELECT 1 FROM personal_topic_routes r WHERE r.work=f.work AND r.reason=?) AS side
    FROM personal_topic_focus f JOIN personal_work w ON w.id=f.work WHERE f.channel=?`).get(sideReason,channel);
  return row && !row.side && !isLightConversation(row.objective) ? row.work : null;
}

export function topicOptions(db, works) {
  const find = db.prepare(`SELECT w.id AS work,w.revision,w.current_task,w.objective,p.label FROM personal_work w
    LEFT JOIN personal_topics p ON p.work=w.id WHERE w.id=?`);
  return [...new Set(works)].slice(0,3).flatMap(id=>{
    const row = find.get(id);
    return row ? [{work:row.work,revision:row.revision,currentTask:row.current_task,
      label:declaredLabel(row.objective) || row.label || guessLabel(row.objective)}] : [];
  });
}

function routeClarification(db, works) {
  const options = topicOptions(db,works);
  const objective = db.prepare("SELECT objective FROM personal_work WHERE id=?");
  const choices = options.map(option=>{
    const sharedLabel = options.some(other=>other.work !== option.work && normalize(other.label) === normalize(option.label));
    return {...option,topicRoute:true,...(sharedLabel && {detail:objective.get(option.work).objective})};
  });
  return {work:null,label:"",reason:"clarify",choices};
}

function pendingTopicChoice(db, channel, receipt) {
  return receipt ? db.prepare(`SELECT c.* FROM personal_topic_choices c JOIN outbox o ON o.id='ack:'||c.message
    WHERE c.channel=? AND o.channel=c.channel AND o.receipt=? AND o.state IN ('sent','delivered','read')`).get(channel,receipt)
    : db.prepare(`SELECT c.* FROM personal_topic_choices c JOIN outbox o ON o.id='ack:'||c.message
      WHERE c.channel=? AND c.message=(SELECT id FROM inbox WHERE channel=? ORDER BY rowid DESC LIMIT 1)
        AND o.channel=c.channel AND o.state IN ('sent','delivered','read')`).get(channel,channel);
}

export function topicChoiceReply(db, channel, text, receipt, consume = true) {
  const row = pendingTopicChoice(db,channel,receipt);
  if (!row) return null;
  const options = JSON.parse(row.options);
  const response = normalize(text).replace(/^(?:use|choose|pick) /,"").replace(/^the /,"");
  const ordinal = /^(first|second|third|[123])(?: one)?$/.exec(response);
  const names = options.filter(item=>normalize(item.caption || item.label).replace(/^the /,"") === response);
  const positions = {first:0,second:1,third:2,1:0,2:1,3:2};
  const option = ordinal ? options[positions[ordinal[1]]] : names.length === 1 ? names[0] : null;
  if (!option) return receipt ? {reply:"Reply with the project name or its position in the list."} : null;
  return takeTopicChoice(db,row,option,consume);
}

function takeTopicChoice(db,row,option,consume) {
  if (!consume) return true;
  if (row.used) return {reply:"I already received your choice for that request."};
  db.prepare("UPDATE personal_topic_choices SET used=1 WHERE message=?").run(row.message);
  const current = db.prepare("SELECT revision,current_task FROM personal_work WHERE id=?").get(option.work);
  if (!current || !option.draftMotion && !option.draftSlides && (current.revision !== option.revision || current.current_task !== option.currentTask))
    return {reply:"That project changed after I asked. Name the project or reply to its latest result with your request."};
  return {action:row.action,work:option.work,...(option.topicRoute && {topicRoute:true,label:option.label}),
    ...(option.draft && {topicRoute:true,label:option.label,draft:option.draft,sourceReference:option.sourceReference}),
    ...(option.draftMotion && {draftMotion:true}),...(option.draftSlides && {draftSlides:true}),
    ...(option.appointmentEvent && {appointmentEvent:option.appointmentEvent})};
}

const offeredDraftConfirmation = /^(?:(?:yes|yeah|yep|ok(?:ay)?|sure)[, ]+)?(?:(?:please )?use )?(?:this|that) (?:one|draft|carousel)[.!?]*$/i;
const draftSelectionVerb = /^(?:(?:please|(?:can|could|would) you) )*(?:use|choose|pick|go with) /i;
const unrelatedChoice = /^(?:show|find|look|check|where|what|which|did|do|will|would|how|remember|cancel|stop|send|publish|post|upload|make|create|animate|use|choose|pick)\b/i;

function alternateDraftSelection(text,origin) {
  const verb = draftSelectionVerb.exec(text);
  const value = (verb ? text.slice(verb[0].length) : text).trim()
    .replace(/[.!?]+$/,"").replace(/(?:,?\s+please|\s+instead){1,2}$/i,"").trim();
  if (STANDALONE_URL.test(value)) {
    const link = instagramReviewLinks(value,origin);
    return link?.ids.length === 1 && !link.settings ? {ids:link.ids,slides:false} : null;
  }
  const name = value.replace(/^(?:the|my|our) /i,"").replace(/^["“‘']|["”’']$/g,"")
    .replace(/ (?:(?:saved|instagram) )*(?:draft|carousel|post)$/i,"");
  if (!/^[\p{L}\p{N}][\p{L}\p{N} '&’–-]{2,79}$/u.test(name) ||
      (!verb && unrelatedChoice.test(name)) || /\b(?:and|then) (?:post|publish|upload|send|render|start|make|animate)\b/i.test(name)) return null;
  const normalized = normalize(name);
  const words = normalized.split(" ");
  if (words.length<2 || words.length>7 || !words.some(word=>word.length>=4 && !DRAFT_WORDS.has(word))) return null;
  return {names:[normalized],titlesOnly:!verb,slides:false};
}

function deliveredDraftPrompt(db,row,{channel,id,quotedReceipt,messageTime}) {
  const outbox = "ack:"+row.message;
  if (quotedReceipt) return !!db.prepare(`SELECT 1 FROM outbox WHERE id=? AND state IN ('delivered','read')
    AND rowid=(SELECT rowid FROM outbox WHERE channel=? AND receipt=? ORDER BY rowid DESC LIMIT 1)`)
    .get(outbox,channel,quotedReceipt);
  const now = Date.now();
  if (!id?.startsWith("linq:") || !Number.isFinite(messageTime) || messageTime > now+5000 ||
      db.prepare(`SELECT count(*) AS n FROM sqlite_schema WHERE type='table' AND name IN ('hosted_inbound','imessage_tapbacks')`).get().n !== 2) return false;
  const arrived = id.slice(5);
  return !!db.prepare(`SELECT 1 FROM hosted_inbound h WHERE h.id=$arrived
    AND h.rowid=(SELECT max(rowid) FROM hosted_inbound)
    AND $message=(SELECT 'linq:'||id FROM hosted_inbound WHERE rowid<h.rowid ORDER BY rowid DESC LIMIT 1)
    AND $outbox=(SELECT o.id FROM outbox o JOIN phone_delivery_times d ON d.id=o.id
      WHERE o.channel=$channel AND o.receipt IS NOT NULL AND o.state IN ('delivered','read')
      AND d.delivered BETWEEN $recent AND $sent
      AND NOT EXISTS(SELECT 1 FROM imessage_tapbacks a WHERE a.ack=o.id AND a.outcome!='rejected')
      ORDER BY d.delivered DESC,o.rowid DESC LIMIT 1)`).get({arrived,message:row.message,outbox,channel,
        recent:now-15*60_000,sent:Math.min(messageTime,now)});
}

export function draftTopicChoiceReply(db, {channel,id,text,quotedReceipt,messageTime,instagramMotionLookup,connectionOrigin}, consume = true) {
  if (channel !== "imessage" || !instagramMotionLookup) return null;
  const row = pendingTopicChoice(db,channel,quotedReceipt);
  if (!row) return null;
  const options = JSON.parse(row.options);
  if (instagramScreenshotMediaIntent(row.action) !== "motion" || !options.every(option=>option.draftMotion && option.draft)) return null;
  const clean = text.trim();
  const confirms = offeredDraftConfirmation.test(clean) || quotedReceipt && /^yes(?: please)?[.!?]*$/i.test(clean);
  const scope = !confirms && alternateDraftSelection(clean,connectionOrigin);
  if ((!confirms && !scope) || !deliveredDraftPrompt(db,row,{channel,id,quotedReceipt,messageTime})) return null;
  if (confirms) return options.length === 1 ? takeTopicChoice(db,row,options[0],consume) : null;
  const found = savedDraftMediaChoice(db,{channel,instagramMotionLookup,connectionOrigin},scope);
  if (found.draft) return takeTopicChoice(db,row,found,consume);
  if (found.choices?.length) {
    if (!consume) return true;
    if (row.used) return {reply:"I already received your choice for that request."};
    db.prepare("UPDATE personal_topic_choices SET used=1 WHERE message=?").run(row.message);
    return {action:row.action,choices:found.choices};
  }
  return scope.ids || quotedReceipt ? (consume ? {reply:"I couldn’t verify that saved draft. Reply with its name or private review link."} : true) : null;
}

export function topicSession(db, work) {
  return db.prepare("SELECT session FROM personal_topics WHERE work=?").get(work)?.session || null;
}

export function bindTopicSession(db, work, session) {
  db.prepare("UPDATE personal_topics SET session=? WHERE work=? AND session IS NULL").run(session,work);
  return topicSession(db,work);
}

export function namedFollowupWork(db, channel, topic, {includeQueued = false} = {}) {
  const name = normalize(topic);
  if (!name) return {};
  const rows = db.prepare(`SELECT w.id AS work,w.objective,p.label FROM personal_work w
    LEFT JOIN personal_topics p ON p.work=w.id
    WHERE EXISTS(SELECT 1 FROM personal_work_runs r JOIN tasks t ON t.id=r.task
      WHERE r.work=w.id AND t.channel=? AND (t.session IS NOT NULL OR (? AND t.state='queued')) AND t.request NOT LIKE 'watch-%')
    ORDER BY w.updated DESC,w.id DESC`).all(channel,Number(includeQueued));
  const knownLabel = row => declaredLabel(row.objective) || row.label || guessLabel(row.objective);
  const exact = rows.filter(row=>normalize(knownLabel(row)) === name);
  const alias = name.split(" ").filter(word=>!STOP_WORDS.has(word) && !["project","task","thread","work"].includes(word)).join(" ");
  const recent = db.prepare(`SELECT t.text FROM personal_work_runs r JOIN tasks t ON t.id=r.task
    WHERE r.work=? AND t.channel=? AND t.request NOT LIKE 'watch-%' AND t.state<>'cancelled'
    ORDER BY t.id DESC LIMIT 12`);
  const matches = exact.length ? exact : alias ? rows.filter(row=>{
    const includesName = text => {
      const normalized = normalize(text);
      return contains(normalized,name) || alias !== name && contains(normalized,alias);
    };
    return includesName(knownLabel(row)) || includesName(row.objective) ||
      recent.all(row.work,channel).some(item=>includesName(item.text));
  }) : [];
  if (matches.length === 1) return {work:matches[0].work};
  if (matches.length > 1) return {choices:topicOptions(db,matches.map(row=>row.work))};
  return {};
}

export function recordTopic(db, {id,channel}, task, work, choice, session) {
  db.prepare("INSERT OR IGNORE INTO personal_topic_routes VALUES(?,?,?,?)").run(id,task,work,choice.reason);
  if (work === null) return;
  db.prepare("INSERT OR IGNORE INTO personal_topics VALUES(?,?,?)").run(work,choice.label,session);
  if (choice.reason === sideReason) {
    db.prepare("UPDATE personal_work_runs SET lane='foreground' WHERE task=? AND work=?").run(task,work);
    return;
  }
  db.prepare("INSERT INTO personal_topic_focus VALUES(?,?) ON CONFLICT(channel) DO UPDATE SET work=excluded.work")
    .run(channel,work);
}

function candidates(db, channel, cross, current, text, scope) {
  // Established names remain addressable after unrelated conversations.
  const established = db.prepare("SELECT p.work,p.label,w.objective FROM personal_topics p JOIN personal_work w ON w.id=p.work " +
    "JOIN tasks t ON t.id=w.current_task WHERE t.channel=? OR (? AND t.channel IN ('imessage','whatsapp')) " +
    "ORDER BY (w.id=?) DESC,w.updated DESC,w.id DESC").all(channel,Number(cross),current ?? null);
  const labelled = established.flatMap(row=>{
    const declared = declaredLabel(row.objective);
    if (!declared && /^(?:back to|for the|what|how|could|can|should|there\??$)/i.test(row.label)) return [];
    const label = declared || row.label;
    return [{...row,label,key:normalize(label)}];
  });
  let matches;
  if (scope) {
    const reference = normalize(scope);
    const exact = labelled.filter(row=>row.key === reference);
    matches = exact.length ? exact : labelled.filter(row=>contains(row.key,reference));
  } else {
    const words = normalize(text);
    const mentioned = labelled.filter(row=>contains(words,row.key));
    matches = mentioned.filter(row=>!mentioned.some(other=>other.key !== row.key && contains(other.key,row.key)));
  }
  if (matches.length === 1) return {named:matches[0]};
  if (matches.length > 1 && (scope || new Set(matches.map(row=>row.key)).size === 1))
    return {ambiguous:matches.map(row=>row.work)};
  const recent = db.prepare("SELECT w.id AS work,w.updated,p.label,w.objective, EXISTS(SELECT 1 FROM personal_topic_routes r WHERE r.work=w.id AND r.reason='side-conversation') AS side FROM personal_work w " +
    "JOIN tasks t ON t.id=w.current_task LEFT JOIN personal_topics p ON p.work=w.id " +
    "WHERE w.id=? OR t.channel=? OR (? AND t.channel IN ('imessage','whatsapp')) " +
    "ORDER BY (w.id=?) DESC,(p.work IS NOT NULL) DESC,w.updated DESC,w.id DESC LIMIT 8")
    .all(current ?? null,channel,Number(cross),current ?? null);
  const now = Date.now();
  return {mentioned:matches.map(row=>row.work),rows:recent.map(t=>({
    work:t.work, label:t.label || guessLabel(t.objective), is_active:t.work === current,
    is_side:!!t.side || isLightConversation(t.objective),
    minutes_ago:t.updated ? Math.max(0,Math.round((now - t.updated) / 60000)) : null,
    objective:t.objective.slice(0,400),
    recent:db.prepare("SELECT t.text,coalesce(o.text,json_extract(t.decision,'$.question')) AS reply FROM personal_work_runs r JOIN tasks t ON t.id=r.task " +
      "LEFT JOIN outbox o ON o.id='result:'||t.id AND o.state IN ('sent','delivered','read') " +
      "WHERE r.work=? AND t.request NOT LIKE 'watch-%' ORDER BY t.id DESC LIMIT 4").all(t.work)
      .reverse().map(row=>({text:row.text.slice(0,260),reply:row.reply?.slice(0,350)})),
  }))};
}

function guessLabel(text) {
  const cleaned = text.replace(NEW_TOPIC,"").trim();
  if (STANDALONE_URL.test(cleaned)) {
    try {
      const u = new URL(cleaned);
      const path = u.pathname === "/" ? "" : u.pathname.replace(/\/+$/,"");
      return (u.hostname.replace(/^www\./i,"") + path).slice(0,60);
    } catch { /* fall back */ }
  }
  return declaredLabel(text) || cleaned.split(/\s+/).slice(0,7).join(" ").slice(0,72);
}

function declaredLabel(text) {
  return (/\b(?:called|named|titled)\s+([^.!?,]{2,55})/i.exec(text)?.[1] ||
    /\b(?:planning|writing|building|making|organizing|setting up|creating|designing|preparing)\s+(?:a|an|the)\s+(?:(?:fictional|mock|sample|test)\s+)?(.{2,55}?)(?=\s+(?:for|on|with|about|that|using)\b|[,.!?]|$)/i.exec(text)?.[1])?.trim();
}

const SCHEMA = {
  type:"object",
  required:["route","work","label"],
  additionalProperties:false,
  properties:{route:{enum:["new","continue","tie","side"]},work:{type:["integer","null"]},label:{type:"string",maxLength:72}},
};
const INSTRUCTIONS = [
  "Route a Personal assistant's message to a topic. Use the message, recency (minutes_ago, is_active), and recent exchanges to select its topic.",
  "Return continue and the existing work id for a follow-up, change, complaint, question or revision about that topic. An implicit follow-up or complaint often refers to the most recent active topic (smallest minutes_ago), mentions something from its last exchange, or uses a pronoun.",
  "Use new for a genuinely different subject, a standalone URL on a new link, a request naming a different service/brand/website, or when force_new is true. For new, give a concise label from the owner's wording, using their exact title or name when present.",
  "Use side for an independent casual exchange or question about the assistant. A work-related check-in, request to do work or follow-up about a project remains part of the relevant topic. If an is_side topic matches a continued casual exchange, return continue for that side topic.",
  "Use tie only if several topics genuinely fit equally well. Use null for work on new, tie or side. Return JSON only.",
].join("\n");

export function topicReceiver(db, cfg, api, receive) {
  const queues = new Map();
  const cross = cfg.personalTopicRouting === true && cfg.personalContinuity === true;
  return input => {
    const {channel,text,id} = input;
    const enabled = cross || (channel === "imessage" &&
      [true,"imessage"].includes(cfg.personalContinuity) && [true,"imessage"].includes(cfg.personalTopicRouting));
    if (!enabled || !["imessage","whatsapp"].includes(channel) || typeof text !== "string" || !text.trim() ||
        !id || id.length > 200 || text.length > 16000 || input.standaloneMemory ||
        ((input.media || input.document || input.documents?.length) && !NEW_TOPIC.test(text.trim()))) return receive(db,input);
    const noAttachment = !input.media && !input.document && !input.documents?.length;
    if (input.instagramEnabled && noAttachment && instagramPrivateDraftRequest(text)) return receive(db,input);
    if (noAttachment && draftTopicChoiceReply(db,input,false)) return receive(db,input);
    const mediaScope = noAttachment && input.instagramMotionLookup && draftMediaTarget(db,input);
    if (!mediaScope && noAttachment && !input.quotedReceipt && draftMotionFollowup(db,channel,text.trim(),null)) return receive(db,input);
    const scope = !mediaScope && input.instagramLookup && noAttachment && draftTarget(text);
    const skip = input.quotedReceipt ||
        requestedConnection(text) || SKIP.test(text.trim()) || ANSWER_VALUE.test(text.trim()) ||
        (!(input.media || input.document || input.documents?.length) &&
          (input.instagramLookup && instagramDraftLookupIntent(text,input.connectionOrigin) ||
            conversationFollowupIntent(text) || isSavedReferenceFollowup(text.trim()) || topicChoiceReply(db,channel,text,null,false) ||
            input.instagramMotionLookup && requiresSavedDraftForMotion(text) ||
            pendingReferenceNarrowing(db,channel,text) || pendingVideoGenerationChange(db,channel,text) ||
            id.startsWith("linq:") && savedAppointmentFollowup(db,channel,appointmentFollowupIntent(text))));
    if (skip && !scope && !mediaScope) return receive(db,input);
    const key = cross ? "phone" : channel;
    const job = (queues.get(key) || Promise.resolve()).then(async () => {
      const saved = db.prepare("SELECT reply FROM inbox WHERE id=?").get(id);
      if (saved) return saved.reply;
      const draft = mediaScope ? savedDraftMediaChoice(db,input,mediaScope) : scope && savedDraftChoice(db,input,scope);
      if (!draft && skip) return receive(db,input);
      const choice = draft || await resolve(db,api,channel,cross,text.trim());
      return receive(db,{...input,topicChoice:choice});
    });
    const tail = job.catch(() => {});
    queues.set(key,tail);
    void tail.then(() => { if (queues.get(key) === tail) queues.delete(key); });
    return job;
  };
}

async function resolve(db, api, channel, cross, text) {
  const current = projectFocus(db,channel);
  const fresh = NEW_TOPIC.test(text);
  const subject = text.replace(NEW_TOPIC,"").trim();
  if (fresh) {
    const label = declaredLabel(subject) || guessLabel(subject);
    return {work:null,label:label || "New topic",reason:"new-topic"};
  }
  if (isLightConversation(subject)) return {work:null,label:guessLabel(subject),reason:sideReason};
  const packaging = savedProductReference(subject);
  if (current && packaging?.standalone && !packaging.fresh) {
    const focused = db.prepare(`SELECT w.revision,p.label,p.session FROM personal_work w
      JOIN personal_topics p ON p.work=w.id WHERE w.id=?`).get(current);
    if (focused?.session && savedPackagingMotion(db,{work:current,revision:focused.revision,
      channel,session:focused.session},packaging)) {
      return {work:current,label:focused.label,reason:"saved-packaging"};
    }
  }
  const prefix = TOPIC_PREFIX.exec(subject);
  const {named,ambiguous,mentioned,rows} = candidates(db,channel,cross,current,subject,prefix?.[2]);
  if (ambiguous) return routeClarification(db,ambiguous);
  if (named) return {work:named.work,label:named.label,reason:"named"};
  if (prefix) {
    const lookup = namedFollowupWork(db,channel,prefix[2]);
    if (lookup.work) {
      const [saved] = topicOptions(db,[lookup.work]);
      return {work:lookup.work,label:saved?.label || prefix[2],reason:"named"};
    }
    if (lookup.choices?.length) return routeClarification(db,lookup.choices.map(choice=>choice.work));
    if (/^(?:back|return)/i.test(prefix[1])) return {work:null,label:"",reason:"missing-topic"};
  }
  const active = rows.find(row=>row.work === current);
  // An upload starts work before the topic classifier runs. An explicit visual
  // revision can still identify that work when it is the sole conversation with evidence.
  if (rows.length === 1 && SAME_VISUAL.test(subject) && revisesVisual(subject)) {
    const [visual] = rows;
    const saved = db.prepare(`SELECT 1 FROM personal_work_runs r JOIN tasks t ON t.id=r.task
      WHERE r.work=? AND t.channel=? AND t.session IS NOT NULL AND (
        EXISTS(SELECT 1 FROM incoming_files i WHERE i.task=t.id AND i.session=t.session AND i.path IS NOT NULL
          AND (i.mime LIKE 'image/%' OR i.mime LIKE 'video/%')) OR
        EXISTS(SELECT 1 FROM result_files f JOIN result_delivery d ON d.file=f.id JOIN outbox o ON o.id=d.id
          WHERE f.task=t.id AND o.channel=t.channel AND o.state IN ('sent','delivered','read')
          AND (f.mime LIKE 'image/%' OR f.mime LIKE 'video/%'))) LIMIT 1`).get(visual.work,channel);
    if (saved) return {work:visual.work,label:visual.label,reason:"same-visual"};
  }
  if (active && MEDIA_QUESTION.test(subject) && db.prepare(`SELECT 1 FROM personal_work_runs r
      JOIN personal_work w ON w.id=r.work AND w.revision=r.revision
      JOIN tasks t ON t.id=r.task JOIN commands c ON c.task=t.id
      WHERE r.work=? AND t.channel=? AND t.state='success' AND t.session IS NOT NULL
      AND c.kind='approval' AND c.state='done' AND c.text LIKE 'approve %'
      AND json_extract(c.decision,'$.action')='attach_past_files' LIMIT 1`).get(active.work,channel)) {
    return {work:active.work,label:active.label,reason:"approved-media"};
  }
  const input = {message:subject.slice(0,1600),active:current ?? null,force_new:false,topics:rows};
  const answer = await api("/api/decide", {purpose:"route",instructions:INSTRUCTIONS,input,schema:SCHEMA,timeout_ms:5000},
    "POST",AbortSignal.timeout(5500)).catch(() => null);
  const value = answer?.ok && answer.value;
  const target = value?.route === "continue" && rows.find(row=>row.work === value.work);
  if (target) return {work:target.work,label:target.label,reason:target.is_side ? sideReason : "classified"};
  if (value?.route === "side" && !STANDALONE_URL.test(subject)) return {work:null,label:guessLabel(subject),reason:sideReason};
  const bareUrl = STANDALONE_URL.test(subject);
  if (!bareUrl && value?.route === "tie" && rows.length > 1)
    return routeClarification(db,mentioned.length > 1 ? mentioned : rows.map(row=>row.work));
  if (!bareUrl && value?.route !== "new" && active && (value?.route === "tie" || REFERENCE.test(text)))
    return {work:active.work,label:active.label,reason:"focus"};
  if (!bareUrl && value?.route !== "new" && !active && rows.length && REFERENCE.test(text))
    return routeClarification(db,rows.map(row=>row.work));
  const suggested = value?.route === "new" && typeof value.label === "string" && value.label.trim() &&
    !STANDALONE_URL.test(value.label.trim()) && sharesMeaningfulWord(subject,value.label) ? value.label.trim() : null;
  const label = declaredLabel(subject) || suggested || guessLabel(subject);
  return {work:null,label:label || "New topic",reason:"new"};
}

const nextCreativeBrief = /^(?:(?:actually|instead|now|please|then)[, ]+)*(?:(?:start(?: over with)?|create|make|design|plan|propose|pitch) (?:me )?(?:an? |the )?(?:brand[- ]new|new|fresh|next|different) (?:concept|direction|post idea)\b|(?:this (?:one )?is already (?:posted|published)[,.! ]+)?(?:the )?(?:next|new|fresh) post idea\b|we were talking about (?:the )?concept\s+[“"])/i;
const creativeDirectionPatterns = {
  audience: [
    /^(?:and |please )*(?:target(?:ing)?|aim at|appeal to|(?:the )?audience (?:is|should be|must be))\s+[^.!?;,\n]{2,100}/i,
    /^(?:and |please )*make (?:it|this) (?:more )?Gen[ -]?Z\b/i,
  ],
  mood: [
    /^(?:and |please )*(?:change|set|adjust|make|keep|switch|use) (?:the |a )?(?:overall )?(?:mood|tone|vibe)\b[^.!?;,\n]{2,100}/i,
    /^(?:please )?(?:(?:keep|use) (?:a |the )?)?(?:festive|cozy|calm|cheerful|playful|quiet|joyful|warm|moody|bright|dreamy|minimal) (?:mood|tone|vibe)\b/i,
  ],
  style: [
    /^(?:and |please )*(?:change|set|adjust|make|keep|switch|use) (?:the |a )?(?:(?:visual|illustration|art|photo) )?style\b[^.!?;,\n]{2,100}/i,
    /^(?:please )?(?:(?:keep|use|make) (?:a |the )?)?(?:sketchy|sketched|hand[- ]drawn|photorealistic|realistic|cinematic|illustrated|watercolor|watercolour|minimalist|retro) (?:style|slides?|illustrations?|images?|art|photos?)\b/i,
  ],
};

function cleanDirectionText(text) {
  let fence = null;
  return text.split(/\r?\n/).filter(line=>{
    if (/^\s*>/.test(line)) return false;
    const marker = /^\s*(`{3,}|~{3,})/.exec(line)?.[1];
    if (!marker) return !fence;
    if (!fence) fence = marker;
    else if (fence[0] === marker[0] && marker.length >= fence.length) fence = null;
    return false;
  }).join("\n");
}

function creativeDirections(text) {
  const found = new Map();
  const directionText = text.replace(/^(?:(?:this|that|it) (?:is|looks) (?:good|great)|(?:looks|sounds) (?:good|great)|nice|yes|i like (?:it|this|that))\s*,\s*(?:but\s+)?/gim,"");
  const clauses = directionText.split(/[;\n]|(?<=[.!?])\s+|\s+(?:and\s+)?(?=please\s+(?:target|aim|change|make|keep|use)\b)|\s+and\s+(?=(?:target|aim|change|make|keep|use|sketchy|sketched|hand[- ]drawn|photorealistic|realistic|cinematic|illustrated|watercolou?r|minimalist|retro)\b)/i);
  for (const clause of clauses) {
    const text = clause.trim().replace(/^(?:(?:actually|instead|now|then)[, ]+)*/i,"");
    for (const [kind, patterns] of Object.entries(creativeDirectionPatterns)) {
      const match = patterns.map(pattern=>pattern.exec(text)?.[0]).find(Boolean);
      if (match) found.set(kind,match.replace(/\s+instead\s*$/i,"").trim());
    }
  }
  return found;
}

export function topicTranscript(db, work, before) {
  const topic = db.prepare("SELECT label FROM personal_topics WHERE work=?").get(work);
  if (!topic) return null;
  const query = order => db.prepare("SELECT t.id,t.text, " +
    "coalesce((SELECT group_concat(s.text,char(10)) FROM (SELECT o.text FROM outbox o " +
    "WHERE (o.id='result:'||t.id OR o.id GLOB 'result:'||t.id||':*') AND o.state IN ('sent','delivered','read') " +
    "ORDER BY o.rowid) s), " +
    "(SELECT o.text FROM outbox o WHERE o.id='task-ack:'||t.id AND o.state IN ('sent','delivered','read'))) AS reply " +
    "FROM personal_work_runs r JOIN tasks t ON t.id=r.task " +
    "WHERE r.work=? AND r.task<? AND t.request NOT LIKE 'watch-%' AND (t.state<>'cancelled' OR r.task=r.work) " +
    "ORDER BY t.id "+order+" LIMIT ?");
  const first = query("ASC").all(work,before,5);
  const last = query("DESC").all(work,before,10);
  const ownerUpdates = db.prepare("SELECT t.id,coalesce(r.correction,t.text) AS text FROM personal_work_runs r JOIN tasks t ON t.id=r.task " +
    "WHERE r.work=? AND r.task<? AND t.request NOT LIKE 'watch-%' AND (t.state<>'cancelled' OR r.task=r.work) " +
    "AND NOT EXISTS(SELECT 1 FROM personal_media_recovery m WHERE m.continuation=r.task) " +
    "AND NOT EXISTS(SELECT 1 FROM personal_connection_attempts c WHERE c.task=r.task) ORDER BY t.id DESC LIMIT ?");
  const retained = new Set([...first,...last].map(row=>row.id));
  const updates = [];
  const directions = new Map();
  const current = db.prepare("SELECT coalesce(r.correction,t.text) AS text FROM personal_work_runs r JOIN tasks t ON t.id=r.task " +
    "WHERE r.work=? AND r.task=?").get(work,before);
  let sameCreativeBrief = !current || !nextCreativeBrief.test(cleanDirectionText(current.text).trim());
  const pageSize = 64;
  history: for (let cursor = before; cursor !== null;) {
    const page = ownerUpdates.all(work,cursor,pageSize);
    cursor = page.length === pageSize ? page.at(-1).id : null;
    for (const row of page) {
      const text = cleanDirectionText(row.text);
      if (sameCreativeBrief) {
        for (const [kind,owner] of creativeDirections(text)) {
          if (!directions.has(kind)) directions.set(kind,{kind,turn:row.id,owner});
        }
        if (nextCreativeBrief.test(text.trim())) sameCreativeBrief = false;
      }
      if (updates.length < 12 && !retained.has(row.id) && OWNER_UPDATE.test(text))
        updates.push({turn:row.id,owner:text.slice(0,400)});
      if (updates.length === 12 && (!sameCreativeBrief || directions.size === Object.keys(creativeDirectionPatterns).length)) break history;
    }
  }
  const timeline = [...new Map([...first,...last].map(row=>[row.id,row])).values()]
    .sort((a,b)=>a.id-b.id).map(row=>({
      turn:row.id, owner:row.text.slice(0,430),
      ...(row.reply && {assistant:row.reply.slice(0,500)}),
    }));
  return {label:topic.label,active_owner_directions:[...directions.values()].sort((a,b)=>a.turn-b.turn),
    earlier_owner_updates:updates.reverse(),timeline};
}
