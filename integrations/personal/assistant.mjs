import { connectionLabel, connectionLink, connectionRecoveries, initConnectionRecovery, recoveryAccount, requestedConnection } from "./connections.mjs";
import { reservationIntent, redactChatLinks } from "./reservation-mail.mjs";
import { appointmentFollowupIntent, savedAppointmentFollowup } from "./appointment-followup.mjs";
import { pendingProductQuestion, pendingProductReference } from "./storefront-reference.mjs";
import { zonedInstantParts } from "./zoned-time.mjs";
import {
  artifactCorrection, bindDraftMotion, bindVisualPlan, candidateTasks, changesSlideOutput, chooseTask, continueDraftMotion, continuityEnabled, conversationFollowup, correctsWork, deferredVisualPlan, deliveredFollowup, draftMotionFollowup, executesSavedPlan, followsWork, initContinuity,
  eventPreparation, finalVideoFollowup, instagramLink, latestDeliverables, learnPreference, linkScheduledWork, linkTopicTurn, linkWork, managedTaskStatus, modelQuestion,
  pendingReferenceNarrowing, pendingReferenceSet, pendingVideoGenerationChange, preferenceSignal, publishCheck, quotedTask, readPreferences, resendRequest, revisesAnswer, revisesVideo, revisionForSavedSlides, savedVisualPlan, setPreference, workRun,
} from "./continuity.mjs";
// A single owner's delivery journal. Kageha owns the actual tasks and their evidence.
import { initIncomingFiles, bindIncomingFiles } from "./incoming-files.mjs";
import { initResults } from "./results.mjs";
import { awaitsVisualApproval, phoneCompletion, phoneText, revisesVisual } from "./phone-text.mjs";
import { decideAction } from "./actions.mjs";
import { instagramCaptionEdit, instagramCaptionOnlyEdit, instagramCaptionTarget, instagramDraftLookupIntent, instagramPostReplySource, instagramPrivateDraftRequest, instagramReplyPostRequest, instagramRequest, instagramReviewLinks, instagramScreenshotIntent, instagramSource, isInstagramCaptionImage, quotedInstagramLookup } from "./instagram-assets.mjs";
import { historicalInstagramScreenshotSource, initInstagramScreenshotSightings, instagramCaptionConfirmation, instagramDeliveredSlidesSighting, instagramLookupContinuation, instagramQuotedCaptionConfirmation, instagramScreenshotSighting, recentInstagramDraftReview, recordInstagramScreenshotSighting } from "./instagram-screenshot.mjs";
import { closedCreativeBrowserReply, publicCreativeBrowserApproval } from "./public-creative.mjs";
import { publicCreativeTaskSources } from "./public-creative-context.mjs";
import { incompleteCarouselFiles } from "./carousel-revision.mjs";
import { bindCarouselCorrectionRetry, carouselCorrectionRetry } from "./carousel-correction.mjs";
import { DatabaseSync } from "node:sqlite";
import { createHash } from "node:crypto";
import { initMonitors, monitorNotice, stopAllMonitors, stopMonitoring } from "./monitors.mjs";
import { conversationFollowupIntent, draftTopicChoiceReply, initTopics, instagramQuotedSlideMotion, instagramScreenshotMediaIntent, isLightConversation, isSavedReferenceFollowup, namedFollowupWork, projectFocus, recordTopic, requiresSavedDraftForMotion, savedDraftMediaChoice, topicChoiceReply, topicOptions, topicSession } from "./topic-routing.mjs";

const graphemes = new Intl.Segmenter(undefined, { granularity: "grapheme" });
const standardizedEmoji = /^\p{RGI_Emoji}$/v;
const pictograph = /^\p{Extended_Pictographic}[\uFE0E\uFE0F\p{Emoji_Modifier}]*$/u;
const isEmoji = (segment) =>
  standardizedEmoji.test(segment) ||
  segment.split("\u200D").every((part) => pictograph.test(part));
const requestsPreview = /^(?:(?:please|(?:can|could|would) you) )*(?:prepare|make|create|render|generate|send|show|give|design) (?:me )?(?:only |just )?(?:an? |the |one )?(?:(?:quick|rough|early|initial|first|sample) )?(?:preview|draft|mock[- ]?up)\b/i;
const requestsQuotedPdf = /^(?:(?:can|could|would) you |please )*(?:send|resend|give|attach|deliver) (?:me )?(?:(?:the|this|that) )?(?:(?:final|finished|saved) )?pdf(?: here)?(?: please)?[.!?]*$/i;
const deliversPreview = /^\s*(?:here(?:[’']s| is)|(?:this|that) is) (?:an? |the |your )?(?:(?:quick|rough|early|initial|first|sample) )?(?:preview|draft|mock[- ]?up)\b/i;
const requestsSlides = /^(?:(?:please|now|actually,|(?:can|could|would) you) )*(?:prepare|make|create|render|generate|send|show|give|design|attach|redo|remake|update|revise|finish|finali[sz]e) (?:me )?(?:(?:all|an?|the|some|these|those|new|agreed|updated|final|revised|instagram|one|two|three|four|five|six|seven|eight|nine|ten|\d{1,2}) ){0,5}(?:slides?|carousel)\b/i;
const deliversSlides = /\b(?:here(?:[’']s| are| is)|i(?:[’']ve| have)? (?:attached|created|finished|delivered|rendered)) (?:(?:all|an?|the|your|one|two|three|four|five|six|seven|eight|nine|ten|\d{1,2}) ){0,4}(?:slides?|carousel)\b/i;
const linkedSlide = /\[(?:final )?slides?(?: \d{1,2})?(?: [—–-] [^\]\n]+)?\]\((?:artifacts|workspace\/outputs)\//i;
const deliversFinalSlides = /\b(?:here(?:[’']s| are| is)|i(?:[’']ve| have)? (?:attached|created|finished|delivered|rendered)) (?:all )?(?:the |your )?final (?:slides?|carousel)\b/i;
const requestsVisualSet = /\b(?:animate|turn|convert|edit|revise|update|adjust|fix|use|finish|rework|start from|work from|build on)\s+(?:(?:these|those|them)\b|(?:(?:all|both|the|this|that|our|whole|entire|saved|existing|previous|earlier|original|current|same|one|two|three|four|five|six|seven|eight|nine|ten|\d{1,2}) ){0,5}(?:slides|images|pictures|photos|frames|illustrations|posters|banners|graphics|carousel|set|series)\b)/i;
const revisesConnectorRead = /^(?:(?:sorry[,. ]+)?(?:actually|instead|only)[, ]+(?:please )?(?:search|find|list|read|check|open|show|locate|look up|summarize|compare|use)|(?:please )?(?:change|replace|switch) (?:it|that|the (?:lookup|search|document|file|quote|source|account))|(?:(?:actually|sorry|no)[,. ]+)?i meant)\b/i;

function savedFinalSlides(db, current, work) {
  const revision = revisionForSavedSlides(db,work);
  const candidates = db.prepare(`SELECT t.id,t.channel,t.session,t.text,t.progress,
    NOT EXISTS (SELECT 1 FROM json_each(f.refs) ref
      LEFT JOIN result_files file ON file.task=t.id AND file.id=t.id||':'||ref.value
      LEFT JOIN result_bytes bytes ON bytes.hash=file.hash
      WHERE coalesce(length(bytes.bytes),0)=0) AS complete
    FROM tasks t JOIN personal_final f ON f.task=t.id
    WHERE t.channel=? AND t.state='success' AND t.session IS NOT NULL AND t.turn IS NOT NULL
      AND f.verification='verified' AND (t.id=? OR t.id IN (
        SELECT task FROM personal_work_runs WHERE work=? AND revision BETWEEN ? AND ?))
      AND EXISTS (SELECT 1 FROM json_each(f.refs) ref JOIN result_files file ON file.id=t.id||':'||ref.value
        WHERE file.mime LIKE 'image/%')
    ORDER BY t.id DESC`).all(current.channel,current.id,work?.id ?? null,revision,work?.revision ?? null);
  for (const slides of candidates) {
    if (savedVisualPlan(db,slides.id,work?.objective ?? "")?.singlePicture) continue;
    const preview = requestsPreview.test(slides.text) || deliversPreview.test(slides.progress);
    const hasSlideEvidence = requestsSlides.test(slides.text) || deliversSlides.test(slides.progress) ||
      linkedSlide.test(slides.progress);
    if (deliversFinalSlides.test(slides.progress) || !preview && hasSlideEvidence) return slides;
  }
  return null;
}

function recoverableFinalSlides(db, current, work, session, message) {
  if (!work || !session || current.session !== session || !/\b(?:carousels?|slides?)\b/i.test(work.objective)) return null;
  const projectSession = topicSession(db,work.id);
  if (projectSession && projectSession !== session) return null;
  if (!db.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hosted_inbound'").get()) return null;
  const candidate = db.prepare(`SELECT t.* FROM personal_work_runs r JOIN tasks t ON t.id=r.task
    JOIN personal_final f ON f.task=t.id
    JOIN hosted_inbound original ON original.request=t.request
    JOIN inbox owner ON owner.id='linq:'||original.id AND owner.channel=t.channel
    WHERE r.work=? AND r.revision=? AND t.id<=? AND t.channel='imessage' AND t.session=?
      AND t.turn IS NOT NULL AND t.cursor>0 AND t.state='unverified' AND t.progress=? AND t.decision IS NULL
      AND f.verification='unverified' AND f.refs='[]'
      AND EXISTS (SELECT 1 FROM hosted_inbound arrival WHERE arrival.id=? AND arrival.request=?)
    ORDER BY t.id DESC LIMIT 1`).get(work.id,revisionForSavedSlides(db,work),current.id,session,
    incompleteCarouselFiles,message.slice("linq:".length),requestId(message));
  return candidate && !requestsPreview.test(candidate.text) &&
    !savedVisualPlan(db,candidate.id,work.objective)?.singlePicture ? candidate : null;
}

function pendingFinalSlides(db, slides, work) {
  if (!work) return null;
  const runs = db.prepare(`SELECT t.* FROM tasks t JOIN personal_work_runs r ON r.task=t.id
    WHERE r.work=? AND r.revision=? AND t.channel=? AND t.id>? AND t.request NOT LIKE 'watch-%'
      AND t.state IN ('queued','working','waiting') ORDER BY t.id DESC`)
    .all(work.id,work.revision,slides.channel,slides.id);
  for (const run of runs) {
    const plan = savedVisualPlan(db,run.id,work.objective);
    if (changesSlideOutput(run.text,{ignoreSideWork:true}) ||
        plan && !plan.singlePicture && changesSlideOutput(plan.text,{afterApproval:true,ignoreSideWork:true}) ||
        !plan && executesSavedPlan(run.text)) return run;
  }
  return null;
}

export function messagePreview(text, limit) {
  for (const { index, segment } of graphemes.segment(text)) {
    if (index + segment.length > limit) return text.slice(0, index);
  }
  return text;
}

export function journal(path) {
  const db = new DatabaseSync(path);
  db.exec(`PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
    CREATE TABLE IF NOT EXISTS inbox(id TEXT PRIMARY KEY, channel TEXT, text TEXT, reply TEXT);
    CREATE TABLE IF NOT EXISTS tasks(id INTEGER PRIMARY KEY, request TEXT UNIQUE, text TEXT, channel TEXT,
      created INTEGER DEFAULT (unixepoch()*1000), session TEXT, turn TEXT, cursor INTEGER DEFAULT 0, state TEXT DEFAULT 'queued', progress TEXT DEFAULT '',
      decision TEXT, media TEXT, attempts INTEGER DEFAULT 0, retry INTEGER DEFAULT 0);
    CREATE TABLE IF NOT EXISTS commands(id TEXT PRIMARY KEY, task INTEGER, kind TEXT, text TEXT, decision TEXT,
      state TEXT DEFAULT 'pending');
    CREATE TABLE IF NOT EXISTS outbox(id TEXT PRIMARY KEY, channel TEXT, text TEXT, state TEXT DEFAULT 'pending',
      receipt TEXT, created INTEGER, retry INTEGER DEFAULT 0);
    CREATE TABLE IF NOT EXISTS watches(id TEXT PRIMARY KEY, instruction TEXT, due INTEGER, interval_ms INTEGER, channel TEXT);
    CREATE TABLE IF NOT EXISTS digest(id TEXT PRIMARY KEY, channel TEXT, note TEXT, created INTEGER);
    CREATE TABLE IF NOT EXISTS grants(id TEXT PRIMARY KEY, detail TEXT);
    CREATE TABLE IF NOT EXISTS meta(id TEXT PRIMARY KEY, value TEXT);
    CREATE TABLE IF NOT EXISTS reservation_requests(task INTEGER PRIMARY KEY, mode TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS reservation_questions(task INTEGER PRIMARY KEY, reservation INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS phone_turn_times(task INTEGER PRIMARY KEY, received INTEGER, started INTEGER, completed INTEGER);
    CREATE TABLE IF NOT EXISTS phone_delivery_times(id TEXT PRIMARY KEY, offered INTEGER, accepted INTEGER, delivered INTEGER);
    CREATE TRIGGER IF NOT EXISTS phone_task_received AFTER INSERT ON tasks
      WHEN NEW.channel IN ('imessage','whatsapp','sms') BEGIN
      INSERT OR IGNORE INTO phone_turn_times(task,received) VALUES(NEW.id,CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
    CREATE TRIGGER IF NOT EXISTS phone_result_ready AFTER UPDATE OF state ON tasks
      WHEN NEW.state NOT IN ('queued','working','waiting') BEGIN
      UPDATE phone_turn_times SET completed=COALESCE(completed,CAST(unixepoch('subsec')*1000 AS INTEGER)) WHERE task=NEW.id; END;
    CREATE TRIGGER IF NOT EXISTS phone_message_receipt AFTER UPDATE OF state ON outbox
      WHEN NEW.channel IN ('imessage','whatsapp','sms') AND NEW.state IN ('sent','delivered','read') BEGIN
      INSERT INTO phone_delivery_times(id,accepted,delivered) VALUES(NEW.id,CAST(unixepoch('subsec')*1000 AS INTEGER),
        CASE WHEN NEW.state IN ('delivered','read') THEN CAST(unixepoch('subsec')*1000 AS INTEGER) END)
      ON CONFLICT(id) DO UPDATE SET accepted=COALESCE(accepted,excluded.accepted),delivered=COALESCE(delivered,excluded.delivered); END;
    UPDATE outbox SET state='uncertain' WHERE state='sending';`);
  initResults(db);
  initIncomingFiles(db);
  initConnectionRecovery(db);
  initMonitors(db);
  initContinuity(db);
  initTopics(db);
  initInstagramScreenshotSightings(db);
  db.exec("CREATE TABLE IF NOT EXISTS instagram_requests(task INTEGER PRIMARY KEY,source INTEGER NOT NULL)");
  return db;
}

export function atomic(db, operation) {
  db.exec("BEGIN IMMEDIATE");
  try {
    const value = operation();
    db.exec("COMMIT");
    return value;
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

export function markOffered(db, id) {
  if (id.startsWith("task-ack:") || id.startsWith("result:"))
    db.prepare("INSERT OR IGNORE INTO phone_delivery_times(id,offered) VALUES(?,?)").run(id, Date.now());
}

export function cancelAck(db, task) {
  db.prepare(`DELETE FROM outbox WHERE id=? AND state IN ('scheduled','pending')
    AND NOT EXISTS (SELECT 1 FROM phone_delivery_times WHERE id=outbox.id AND offered IS NOT NULL)`).run("task-ack:" + task);
}

export function notice(db, id, channel, text, style) {
  const phone = isTextChannel(channel);
  if (phone) text = redactChatLinks(text);
  if (phone && /^(?:result|milestone):/.test(id)) {
    text = phoneText(text, channel, style);
  }
  let points = 0;
  const parts = Array.from(graphemes.segment(text), ({ segment }) => {
    points += Array.from(segment).length;
    return { segment, end: points };
  });
  if (!parts.length) return;
  const insert = db.prepare(
    "INSERT OR IGNORE INTO outbox(id,channel,text,created) VALUES(?,?,?,?)",
  );
  db.exec("SAVEPOINT notice_delivery");
  try {
    for (let start = 0; start < parts.length; ) {
      const offset = parts[start - 1]?.end ?? 0;
      let end = start, paragraph = 0, newline = 0, space = 0;
      while (end < parts.length) {
        const { segment, end: boundary } = parts[end];
        if (end > start && boundary - offset > 1200) break;
        end++;
        if (boundary - offset < 601) continue;
        if (segment === "\n" || segment === "\r\n") {
          newline = end;
          if (/\n$/.test(parts[end - 2]?.segment || "")) paragraph = end;
        }
        else if (segment === " ") space = end;
      }
      if (phone && end < parts.length) end = paragraph || newline || space || end;
      const saved = insert.run(
        offset ? id + ":" + offset : id,
        channel,
        parts.slice(start, end).map(({ segment }) => segment).join(""),
        Date.now(),
      );
      // Existing IDs may have been segmented by an earlier version.
      if (!offset && !saved.changes) break;
      start = end;
    }
    db.exec("RELEASE notice_delivery");
  } catch (error) {
    db.exec("ROLLBACK TO notice_delivery; RELEASE notice_delivery");
    throw error;
  }
}

export const isTextChannel = channel => ["whatsapp", "imessage", "sms"].includes(channel);
export function active(db) {
  return db
    .prepare("SELECT * FROM tasks WHERE state IN ('queued','working','waiting') ORDER BY id DESC")
    .all();
}
function summary(db, task, numbered = true) {
  const call = db
    .prepare(
      "SELECT status,answer FROM calls WHERE task=? ORDER BY rowid DESC LIMIT 1",
    )
    .get(task.id);
  const follow = call
    ? "\nCall " + call.status + (call.answer ? ": " + call.answer : "")
    : "";
  if (!numbered) {
    if (call?.answer) return "They said: “" + call.answer + "”";
    if (task.decision) {
      const pending = JSON.parse(task.decision);
      const prompt = db.prepare("SELECT text FROM outbox WHERE id=?").get("decision:" + task.id + ":" + pending.approval_id);
      return prompt?.text.replace("Swipe right on this message", "Swipe right on the original approval message") || pending.question || pending.detail || "I’m waiting for your reply.";
    }
    if (task.progress && !/^\w+ \([\w -]+\)$/.test(task.progress)) return phoneCompletion(task.progress, task.state);
    const subject = messagePreview(task.text.trim().replace(/\s+/g, " "), 90);
    if (task.state === "queued") return "I have “" + subject + "” queued.";
    if (task.state === "working") return "I’m still working on “" + subject + "”.";
    return "The request ended with status “" + task.state + "”.";
  }
  return (
    "#" +
    task.id +
    " " +
    messagePreview(task.text, 90) +
    " — " +
    (task.progress || task.state) +
    follow
  );
}

const savedConnectionUrl = /https:\/\/[^\s/]+\/personal\/#connection=[\w-]+&recovery=[a-f0-9-]{36}/i;
function connectionTaskStatus(db, task, origin) {
  const work = workRun(db,task.id);
  const root = db.prepare(`SELECT t.* FROM tasks t LEFT JOIN personal_work_runs r ON r.task=t.id
    WHERE t.channel=? AND t.state IN ('unverified','failed') AND EXISTS (
      SELECT 1 FROM personal_connection_waits q WHERE q.task=t.id AND q.retired=0
      AND (? IS NOT NULL OR t.id=? OR q.continuation=?))
    AND (? IS NULL OR (r.work=? AND r.revision=?))
    ORDER BY (t.id=?) DESC,t.id DESC LIMIT 1`)
    .get(task.channel,work?.id ?? null,task.id,task.id,work?.id ?? null,work?.id ?? null,work?.revision ?? null,task.id);
  if (!root) return work && work.revision !== work.run_revision && db.prepare(`SELECT 1 FROM personal_connection_waits
    WHERE task=? OR continuation=?`).get(task.id,task.id)
    ? "That lookup was replaced. Ask for status on the current request." : null;

  const taskById = db.prepare("SELECT * FROM tasks WHERE id=? AND channel=?");
  const reads = connectionRecoveries(db,root.id).filter(read=>!read.retired)
    .map(read=>({read,child:read.continuation && taskById.get(read.continuation,task.channel)}));
  const completed = reads.filter(({child})=>child?.state === "success").map(({child})=>child).sort((a,b)=>a.id-b.id);
  const pending = reads.filter(({read,child})=>!read.continuation || ["queued","working","waiting"].includes(child?.state));
  const saved = db.prepare("SELECT text FROM personal_connection_findings WHERE task=?");
  const finding = row => (saved.get(row.id)?.text ?? row.progress).split("\n")
    .filter(line=>!savedConnectionUrl.test(line) && !/^I still need to check .+\.$/.test(line)).join("\n").trim();
  const savedFindings = [...new Set([root,...completed].map(finding).filter(Boolean))];
  const findings = savedFindings.filter(text=>!savedFindings.some(other=>other!==text && other.includes(text)));
  const linkOrigin = origin || root.progress.match(savedConnectionUrl)?.[0].split("/personal/")[0];
  const scopes = pending.map(({read,child})=>{
    const label = connectionLabel(read.connector) + (read.metadata_account ? " file lists and metadata" : read.content_account ? " file contents" : "");
    if (read.provider_disabled) {
      if (child || read.requested) return "I’m checking the saved Google Calendar lookup.";
      return "The Google Calendar lookup is saved. Once the API is enabled, say “Retry Calendar lookup.”";
    }
    const account = recoveryAccount(read);
    const accountTag = account && account !== read.connector && pending.filter(scope=>scope.read.connector===read.connector).length>1
      ? " (account …" + account.slice(-8) + ")" : "";
    const status = child ? " is in progress." : read.requested ? " is queued to resume." : " still needs access.";
    return label + accountTag + status + (linkOrigin && !child && !read.requested ? " " + connectionLink(linkOrigin,read.connector,read.token) : "");
  });
  return [...findings,...scopes].join("\n\n") || "I couldn’t verify the remaining lookup.";
}

export const reservationRequest = /^(?:(?:can|could|would) you |(?:i(?:’d|'d) like (?:you )?to |i want (?:you )?to )|please |just )*(?:make|book|reserve|arrange|find|get)\b.{0,90}\b(?:table|reservation|dinner|lunch|breakfast|brunch)\b/i;
const resumeBooking = /^(?:(?:please|just) )?(?:book|reserve)(?: (?:it|that|the (?:table|reservation)))?(?: (?:at|for) \d{1,2}(?::\d{2})?(?: ?[ap]m)?)?(?: and confirm)?(?: (?:please|man))?[.!]?$/i;
const restaurantQuestion = /\b(?:veg(?:an|etarian)?|menu|price|budget|rating|rated|parking|accessibility|gluten.free)\b/i;
const statusRequest =
  /^(?:so,? )?(what happened|status|progress|updates?|any (news|updates?)|are we done(?: yet)?|did it work|is it (?:ready|okay)(?: yet| now)?|what(?:'s|’s| is) (happening|the status)|what are you (doing|working on)|are you (?:still )?working on (?:it|this|that)|what did (they|the office|the vendor) say|did (they|the office|the vendor) (reply|answer|call back)|how(?:'s|’s| is) (it|that)( going)?|where are we)[\s.!?]*$/i;
const correction =
  /^(only\b|actually\b|instead\b|make (it|that)\b|also\b|change\b|use\b.*instead|after \d|before \d|steer\b)/i;

function smallTalk(text) {
  const greeting = text.trim();
  if (/^👋\uFE0F?\p{Emoji_Modifier}?$/u.test(greeting))
    return "Hey 👋 What’s on your mind?";
  if (/^(?:👍\uFE0F?\p{Emoji_Modifier}?|👌\uFE0F?\p{Emoji_Modifier}?)$/u.test(greeting))
    return "Got it.";
  const parts = Array.from(graphemes.segment(greeting), ({ segment }) => segment);
  const decoration = (part) => isEmoji(part) || /^[.!?,…\s]+$/u.test(part);
  const first = parts.findIndex((part) => !decoration(part));
  if (first === -1) return null;
  const end = parts.findLastIndex((part) => !decoration(part));
  const words = parts.slice(first, end + 1).join("").toLowerCase();
  if (/^(?:hi|hey|hello)(?: there| kageha)?$/.test(words))
    return "Hey 👋 What’s on your mind?";
  if (
    /^(?:there|you there|are you there|still there|are you around|you around)$/.test(
      words,
    )
  )
    return "Yep, I’m here.";
  if (/^(?:thanks|thank you|thanks a lot|thank you so much)$/.test(words))
    return "Anytime 😊";
  if (words === "good morning") return "Morning ☀️";
  if (words === "good night" || words === "goodnight") return "Good night 🌙";
  if (["good afternoon", "good evening"].includes(words))
    return words[0].toUpperCase() + words.slice(1) + "!";
  return null;
}

function checkIn(db, text, tasks) {
  if (!/^(?:oye[\s!.?,…]*|[?？][?？!\s]*|(?:are you |you |still )there[?!.\s]*)$/iu.test(text.trim())) return null;
  if (!tasks.length && /there/i.test(text)) return "Yep, I’m here.";
  if (!tasks.length) return "I’m here 👋 What’s up?";
  if (tasks.length > 1) return "I’m here. Which request would you like an update on?";
  return summary(db, tasks[0], false);
}

export function approvalQuestion(action, detail) {
  if (redactChatLinks(detail)!==detail) return "May I continue in the private restaurant chat?";
  const navigation = action === "browser_navigate" && /^Navigate the selected tab from (https?:\/\/\S+) to (https?:\/\/\S+)\? Unsaved entries may be lost\.$/.exec(detail);
  if (navigation) {
    try {
      const from = new URL(navigation[1]);
      const to = new URL(navigation[2]);
      const destination = to.origin + (to.pathname === "/" && !to.search && !to.hash ? "" : to.pathname + to.search + to.hash);
      return "Can I open " + destination + "? This will leave " + from.hostname + " and could discard anything typed there.";
    } catch { /* Keep the original detail if either address is malformed. */ }
  }
  const control = /^(browser_fill|browser_click) on (https?:\/\/\S+) using observed control (.+)$/u.exec(detail);
  if (control && control[1] === action) {
    const label = control[3].replace(/\p{Co}/gu, "").trim();
    if (action === "browser_click" && /^https:\/\/www\.tbdine\.com\/book\/restaurant\//i.test(control[2]) &&
        /^(?:1[0-2]|[1-9]):[0-5]\d [AP]M$/i.test(label)) {
      return "Shall I select " + label + " for your table?";
    }
    const question = action === "browser_fill"
      ? "May I fill in “" + control[3] + "” on this form?"
      : "May I click “" + control[3] + "” on this page?";
    return question + "\n" + control[2];
  }
  const copy = action === "attach_past_file" && /^Copy (.+) from an earlier chat into this chat$/u.exec(detail);
  if (copy) return "May I bring " + copy[1] + " into this chat from our earlier conversation?";
  const copies = action === "attach_past_files" && /^Copy these files from earlier chats into this chat\n(- [\s\S]+)$/u.exec(detail);
  if (copies) return "May I bring these files into this chat from our earlier conversations?\n" + copies[1];
  if (action === "generate_video" && /^May I send these reference images to Google Gemini /u.test(detail)) return detail;
  const mcp = /^Use MCP tool ([\w.-]+) on server ([\w.-]+)$/i.exec(detail);
  if (mcp) {
    const tool = mcp[1].replace(/[_-]+/g, " ");
    const server = mcp[2].replace(/[-_]+/g, " ").replace(/\b\w/g, c => c.toUpperCase());
    return "May I run “" + tool + "” in " + server + "?";
  }
  const plugin = action === "plugin_install" && /^Install the inspected plugin package and supported components:\s*(\{[\s\S]+\})$/.exec(detail);
  if (plugin) {
    try {
      const pkg = JSON.parse(plugin[1]);
      const name = String(pkg?.name || "").trim() || "this";
      const parts = [];
      if (Array.isArray(pkg?.skills) && pkg.skills.length) parts.push(pkg.skills.length + " skill" + (pkg.skills.length === 1 ? "" : "s"));
      if (Array.isArray(pkg?.apps) && pkg.apps.length) parts.push(pkg.apps.length + " app" + (pkg.apps.length === 1 ? "" : "s"));
      if (Array.isArray(pkg?.mcpServers) && pkg.mcpServers.length) parts.push(pkg.mcpServers.length + " MCP server" + (pkg.mcpServers.length === 1 ? "" : "s"));
      const summary = parts.length ? ` (${parts.join(", ")})` : "";
      return `May I install the “${name}” plugin${summary}? Open your desk for full details.`;
    } catch {}
  }
  const skill = action === "skill_install" && /^Install the inspected skill package:\s*(\{[\s\S]+\})$/.exec(detail);
  if (skill) {
    try {
      const pkg = JSON.parse(skill[1]);
      const name = String(pkg?.name || "").trim() || "this";
      let sourceHost = "";
      try {
        if (pkg?.source) sourceHost = " from " + new URL(String(pkg.source)).hostname;
      } catch {}
      const parts = [];
      if (Array.isArray(pkg?.files) && pkg.files.length) parts.push(pkg.files.length + " file" + (pkg.files.length === 1 ? "" : "s"));
      if (Array.isArray(pkg?.required_runtimes) && pkg.required_runtimes.length) parts.push("uses " + pkg.required_runtimes.join("/"));
      const summary = parts.length ? ` (${parts.join(", ")})` : "";
      return `May I install the “${name}” skill${sourceHost}${summary}?`;
    } catch {}
  }
  return "May I do this?\n" + detail;
}

export function machineTask(message) {
  return /^(?:\/(?:machine|vm)\s+|(?:please\s+)?use (?:the |my )?(?:vm|virtual machine|docker workstation) to\s+)([\s\S]+)$/i.exec(message.trim())?.[1];
}

export function requestId(messageId) {
  return "personal-" + createHash("sha256").update(messageId).digest("hex").slice(0, 32);
}

export function instagramDraftLinkQuestion(question) {
  if (typeof question !== "string" || /\b(?:password|token|verification code)\b/i.test(question)) return false;
  return (/\b(?:share|send|paste|provide|give|forward)\b/i.test(question) &&
    /\b(?:link|url)\b/i.test(question) && /\b(?:draft|carousel|personal desk)\b/i.test(question)) ||
    /\b(?:could|can|would) you (?:open|share|open or share) (?:the|this|that|my|your) personal desk draft\b/i.test(question);
}

const confirmsSavedCarousel = /^(?:(?:yes|yeah|yep|correct|right)[, ]+)?(?:(?:i am|i['’]m) (?:talking about|referring to) )?(?:this|that|these|those|the) (?:same )?(?:slides?|carousel|draft) (?:you|we) (?:created|made|saved|prepared|staged)[.!?]*$/i;

function pendingInstagramCaption(db, lookup, origin, {channel,text,quotedReceipt,files,screenshotDraft,rememberedScreenshot,quotedConfirmation,unquotedConfirmation}) {
  const instruction = text.trim();
  const edit = instagramCaptionOnlyEdit(instruction);
  if (!edit && instagramCaptionEdit(instruction)) return null;
  const referentialEdit = edit && instagramScreenshotIntent(instruction) === "edit";
  const directLink = /^https:\/\/\S+$/i.test(instruction) && instagramReviewLinks(instruction,origin)?.ids.length === 1;
  const confirms = quotedConfirmation || unquotedConfirmation || confirmsSavedCarousel.test(instruction);
  const imageOnlyReply = !instruction && (quotedReceipt || screenshotDraft) && isInstagramCaptionImage(files);
  const fragment = !files.length && !directLink && !confirms && !edit && instruction.length >= 22 &&
    instruction.length <= 2200 && instruction.split(/\s+/).length >= 4 && !/https?:\/\//i.test(instruction);
  if (!screenshotDraft && !directLink && !confirms && !fragment && !(edit && (quotedReceipt || referentialEdit)) && !imageOnlyReply) return null;
  if (!screenshotDraft && files.length && !imageOnlyReply && !(edit && quotedReceipt && isInstagramCaptionImage(files))) return null;
  const decisions = db.prepare(`SELECT t.*,r.work AS caption_work,o.receipt AS caption_receipt FROM tasks t
    JOIN personal_work_runs r ON r.task=t.id JOIN personal_work w ON w.id=r.work AND w.revision=r.revision
    JOIN outbox o ON o.channel=t.channel AND o.id='decision:'||t.id||':'||json_extract(t.decision,'$.approval_id')
    WHERE t.channel=? AND t.state='waiting' AND t.session IS NOT NULL AND t.turn IS NOT NULL AND
      json_extract(t.decision,'$.action')='ask_human' AND o.receipt IS NOT NULL AND o.state IN ('delivered','read')`)
    .all(channel).filter(task => (quotedConfirmation || unquotedConfirmation ? instagramCaptionOnlyEdit(task.text) : instagramCaptionEdit(task.text)) &&
      instagramDraftLinkQuestion(JSON.parse(task.decision).question));
  if (unquotedConfirmation) return decisions.length ? {needsQuote:true} : null;
  const checkQuote = quotedReceipt && (!files.length || screenshotDraft);
  const quotedDecision = checkQuote && db.prepare(`SELECT id FROM outbox WHERE channel=? AND receipt=?
    AND state IN ('delivered','read') AND id GLOB 'decision:*' ORDER BY rowid DESC LIMIT 1`).get(channel,quotedReceipt)?.id;
  if (quotedDecision && decisions.some(task=>quotedDecision.startsWith(`decision:${task.id}:`) && task.caption_receipt !== quotedReceipt))
    return {expired:true};
  const originTask = checkQuote && quotedTask(db,channel,quotedReceipt,requestId("linq:"+quotedReceipt));
  const originWork = originTask && workRun(db,originTask.id);
  const originalRequest = quotedConfirmation && !quotedDecision && db.prepare(`SELECT arrival.request FROM hosted_inbound arrival
    JOIN inbox owner ON owner.id='linq:'||arrival.id AND owner.channel=? WHERE arrival.id=?`)
    .get(channel,quotedReceipt)?.request;
  const choiceNotice = checkQuote ? db.prepare(`SELECT id FROM outbox WHERE channel=? AND receipt=?
    AND state IN ('delivered','read') AND id GLOB 'instagram-caption-choice:*'`).get(channel,quotedReceipt)?.id : null;
  const focus = (!quotedReceipt || rememberedScreenshot) && db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
  const focusedSession = focus && topicSession(db,focus);
  const quotedTaskMatches = task => task.caption_receipt === quotedReceipt || (quotedConfirmation
    ? originalRequest === task.request
    : choiceNotice?.startsWith(instagramCaptionChoiceKey(task)) ||
      (!quotedDecision && originWork?.id === task.caption_work && originWork.run_revision === originWork.revision && originTask.session === task.session));
  const focused = task => task.caption_work === focus && task.session === focusedSession;
  const scoped = decisions.filter(task => !screenshotDraft && (quotedReceipt ? quotedTaskMatches(task) : focused(task)));
  if (screenshotDraft?.state === "draft") {
    for (const task of decisions) {
      const explicit = !!quotedReceipt && !rememberedScreenshot && quotedTaskMatches(task);
      if (quotedReceipt && !rememberedScreenshot && !explicit) continue;
      const saved = instagramCaptionTarget(db,lookup,task,origin,{requireExactEvidence:true});
      if (saved && saved.id !== screenshotDraft.id) {
        if (explicit) return {conflict:true};
        continue;
      }
      if (quotedConfirmation && (!saved || saved.version !== screenshotDraft.version)) continue;
      const fallback = rememberedScreenshot && !screenshotDraft.work && focused(task);
      if (saved || explicit || task.caption_work === screenshotDraft.work || fallback) scoped.push(task);
    }
    if (scoped.length > 1) return {ambiguous:true};
  }
  if (scoped.length !== 1) return null;
  const [task] = scoped;
  const literal = !screenshotDraft && fragment && lookup({query:instruction.replace(/^["“]|["”]$/g,"")});
  if (literal && literal.total !== 1) return null;
  const draft = screenshotDraft ?? (literal ? literal.drafts[0] :
    instagramCaptionTarget(db,lookup,task,origin,{quotedReceipt,text:instruction,requireExactEvidence:true}));
  if (draft?.state !== "draft" || typeof draft.id !== "string" || typeof draft.review !== "string" ||
      instagramReviewLinks(draft.review,origin)?.ids[0] !== draft.id.toLowerCase()) return directLink || fragment ? null : {task};
  const next = "Confirmed saved-draft reference: " + draft.review;
  const ownerText = screenshotDraft ? instruction.slice(0,3000) || "Attached screenshot identifies the saved draft for the existing caption request."
    : imageOnlyReply ? "Attached screenshot in reply to the saved draft question." : instruction.slice(0,3000);
  const answer = `${ownerText}\n\n${next}` +
    (files.length && !screenshotDraft ? "\nCheck that the attached screenshot agrees with this saved draft." : "");
  return {task,answer,draft};
}

function instagramCaptionChoiceKey(task) {
  return `instagram-caption-choice:${task.id}:${JSON.parse(task.decision).approval_id}:`;
}

function savedInstagramReply(db, lookup, origin, {id,channel,text,quotedReceipt,fromScreenshot = false}) {
  const intent = instagramDraftLookupIntent(text,origin);
  const fromQuote = quotedReceipt && (intent || quotedInstagramLookup.test(text.trim())) &&
    db.prepare(`SELECT text FROM outbox WHERE channel=? AND receipt=? AND state IN ('sent','delivered','read')
      ORDER BY rowid DESC LIMIT 1`).get(channel,quotedReceipt)?.text;
  const quoted = fromQuote ? instagramReviewLinks(fromQuote,origin) : null;
  if (!intent && !quoted) return null;
  const settings = intent?.settings || !intent?.ids.length && !intent?.query && quoted?.settings;
  const implicit = !settings && !intent?.query;
  const ids = intent?.ids.length ? intent.ids : implicit ? quoted?.ids ?? [] : [];
  const quotedSource = implicit && !ids.length && quotedReceipt &&
    quotedTask(db,channel,quotedReceipt,requestId("linq:"+quotedReceipt));
  const work = implicit && !ids.length && (quotedReceipt ? quotedSource && workRun(db,quotedSource.id)?.id :
    db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work);
  let matches;
  let choicesOnly = !!(quotedReceipt && !quoted && !work && implicit);
  if (ids.length) {
    const drafts = ids.slice(0,8).flatMap(draftId=>lookup({id:draftId}).drafts);
    matches = {drafts,total:drafts.length};
  } else {
    matches = lookup(intent?.query ? {query:intent.query} : work ? {work} : {});
    if (work && !matches.total) {
      matches = lookup();
      choicesOnly = true;
    }
  }
  const {drafts,total} = matches;
  if (!drafts.length) return ids.length || intent?.query
    ? "I couldn’t find that draft in the Instagram account saved in this Personal desk."
    : "I couldn’t find any saved Instagram drafts in this Personal desk.";
  if (total > 1 || ids.length > 1 || choicesOnly) {
    const examples = drafts.slice(0,5).map(draft => "• " + messagePreview(draft.caption || "Instagram draft",76) +
      "\n" + (draft.permalink || draft.review));
    return "Which Instagram draft did you mean?\n" + examples.join("\n") +
      (total > 5 ? "\nSend a few words from the caption to search the other saved drafts." : "");
  }
  const [draft] = drafts;
  if ((ids.length || intent?.query) && draft.work && !draft.stale) {
    const topic = db.prepare(`SELECT p.label,p.session,w.current_task FROM personal_topics p JOIN personal_work w ON w.id=p.work
      JOIN tasks t ON t.id=w.current_task WHERE p.work=? AND t.channel=?`).get(draft.work,channel);
    if (topic) recordTopic(db,{id,channel},topic.current_task,draft.work,{label:topic.label,reason:"instagram-lookup"},topic.session);
  }
  if (draft.permalink) return "I found the published Instagram post. " + draft.permalink;
  const status = fromScreenshot ? `I found the saved Instagram draft from your screenshot. It has ${draft.count} ${draft.count === 1 ? "slide" : "slides"}.` :
    draft.detail || (draft.stale ? "This saved draft has a newer source revision." :
    ["queued","publishing","checking"].includes(draft.state) ? "Instagram is processing the saved draft." :
      "I found the saved Instagram draft for @" + draft.username + ".");
  return status + "\nReview this draft here. " + draft.review;
}

export const referenceAffirmative = /^yes(?:[ \t]*,[ \t]*|[ \t]+)babes?[.!]?$/i;

export function receive(db, { id, channel, text, media, document, documents, quotedReceipt, messageTime, topicChoice, instagramEnabled, instagramLookup, instagramMotionLookup, instagramMotionSource, instagramDeliverSlides, instagramScreenshot, instagramHistoricalScreenshot, instagramCaptionPin, connectionOrigin, standaloneMemory, referenceConsent }, spoken = false) {
  if (
    !id ||
    id.length > 200 ||
    typeof text !== "string" ||
    text.length > 16000 ||
    (!text.trim() && !media && !document)
  )
    throw Error("Invalid message");
  return atomic(db, () => {
    const prior = db.prepare("SELECT reply FROM inbox WHERE id=?").get(id);
    if (prior) return prior.reply;
    if (!media && !document && !documents?.length && stopMonitoring(text)) {
      const reply = stopAllMonitors(db);
      db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(id, channel, text, reply);
      if (!spoken) notice(db, "ack:" + id, channel, reply);
      return reply;
    }
    const hosted = channel === "imessage" && id.startsWith("linq:");
    const threaded = channel === "whatsapp" || hosted || (channel === "imessage" && id.startsWith("imsg:"));
    const phone = isTextChannel(channel);
    const continuous = phone && continuityEnabled(db, channel);
    if (continuous && !topicChoice && !quotedReceipt && !media && !document && !documents?.length && isLightConversation(text))
      topicChoice = {work:null,label:text.trim().slice(0,72),reason:"side-conversation"};
    function respond(reply, quiet = false) {
      db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(id,channel,incomingText,reply);
      if (!quiet && !spoken) notice(db,"ack:"+id,channel,reply);
      return reply;
    }
    function referenceStatus(task) {
      if (hosted && !spoken) db.prepare("INSERT OR IGNORE INTO personal_reference_approval_status VALUES(?,?,?)")
        .run("ack:"+id,task.id,JSON.parse(task.decision).approval_id);
      return respond("I found the references for the same task. The approval above is still pending.");
    }
    function holdQuestionFile(file) {
      db.prepare(`UPDATE incoming_files SET command=?
        WHERE id=? AND task IS NULL AND command IS NULL AND session IS NULL`).run(id,file);
    }
    function answerQuestion(task, answer, reply, file = null, commandId = id) {
      const approval = JSON.parse(task.decision).approval_id;
      const queued = db.prepare(`SELECT 1 FROM commands WHERE task=? AND kind='answer' AND state IN ('pending','done')
        AND json_extract(decision,'$.approval_id')=?`).get(task.id,approval);
      if (queued) {
        if (file) holdQuestionFile(file);
        return respond("I’ve got your answer.",true);
      }
      if (file && !db.prepare(`UPDATE incoming_files SET task=?,command=?
        WHERE id=? AND task IS NULL AND command IS NULL AND session IS NULL`).run(task.id,commandId,file).changes)
        return respond("I couldn’t read that photo. Reply to the product photo question with the image again.");
      db.prepare("INSERT INTO commands(id,task,kind,text,decision) VALUES(?,?,'answer',?,?)")
        .run(commandId,task.id,answer,task.decision);
      db.prepare("UPDATE tasks SET retry=0 WHERE id=?").run(task.id);
      return respond(reply,true);
    }
    const verify = phone && !media && !document && !documents?.length && reservationIntent(text);
    if (verify) {
      const reply = "I’ll check the existing reservation.";
      const row = db.prepare("INSERT INTO tasks(request,text,channel) VALUES(?,?,?)").run(requestId(id),text,channel);
      db.prepare("INSERT INTO reservation_requests(task,mode) VALUES(?,?)").run(row.lastInsertRowid,verify);
      if (continuous) linkWork(db,Number(row.lastInsertRowid),text);
      db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(id,channel,text,reply);
      if (!spoken) {
        const now=Date.now();
        db.prepare("INSERT INTO outbox(id,channel,text,state,created,retry) VALUES(?,?,?,'scheduled',?,?)")
          .run("task-ack:"+row.lastInsertRowid,channel,reply,now,now+2000);
      }
      return reply;
    }
    const incomingText = text;
    const referenceReply = hosted && !media && !document && !documents?.length && referenceAffirmative.test(text.trim()) && referenceConsent;
    if (referenceReply === "unbound")
      return respond("Reply directly to the file approval so I can use the right references.");
    const connection = phone && connectionOrigin && !media && !document && !documents?.length && requestedConnection(text);
    if (connection) return respond("Open your private desk to manage " + connection.label + ". " +
      connectionLink(connectionOrigin,connection.id));
    const files = documents?.length ? documents : document ? [document] : [];
    const draftContext = !standaloneMemory && continuous && hosted && !media && instagramLookup;
    function askWhichCarousel(options = [],action = text) {
      db.prepare("INSERT INTO personal_topic_choices(message,channel,action,options) VALUES(?,?,?,?)")
        .run(id,channel,action,JSON.stringify(options));
      const list = options.map((choice,index)=>`${index+1}. ${choice.caption}\n${choice.draft.review}`).join("\n");
      const instruction = options.length === 1 ? "Reply 1 for that draft, or send the name or private review link of another carousel."
        : options.length ? "Reply with the draft number or its private review link." : "Reply with its name or private review link.";
      return respond("Which carousel should I use for the video?\n" + (list ? list+"\n" : "") + instruction);
    }
    const selectedDraftTopic = draftContext && !files.length && draftTopicChoiceReply(db,{
      id,channel,text,quotedReceipt,messageTime,instagramMotionLookup,connectionOrigin,
    });
    if (selectedDraftTopic?.reply) return respond(selectedDraftTopic.reply);
    if (selectedDraftTopic?.choices) return askWhichCarousel(selectedDraftTopic.choices,selectedDraftTopic.action);
    const mediaIntent = draftContext && !selectedDraftTopic && instagramScreenshotMediaIntent(text);
    const lookupContinuation = draftContext && !files.length && instagramLookupContinuation(text);
    const quotedConfirmation = draftContext && !selectedDraftTopic && !files.length &&
      instagramQuotedCaptionConfirmation(db,{id,channel,text,quotedReceipt});
    const confirmation = draftContext && !selectedDraftTopic && !files.length && instagramCaptionConfirmation(text);
    const unquotedConfirmation = !quotedReceipt && (confirmation === "draft" || confirmation === "carousel");
    const screenshotIntent = draftContext && !selectedDraftTopic && (mediaIntent ||
      (lookupContinuation ? "lookup" : quotedConfirmation ? "reference" : instagramScreenshotIntent(text)));
    const screenshotLookup = screenshotIntent === "lookup";
    const captionEdit = screenshotIntent === "edit" && instagramCaptionOnlyEdit(text);
    const screenshotScope = {id,channel,quotedReceipt,messageTime,lookupContinuation};
    const captionReview = captionEdit && !files.length && (quotedReceipt ? db.prepare(`SELECT text FROM outbox
      WHERE channel=? AND receipt=? AND state IN ('delivered','read') ORDER BY rowid DESC LIMIT 1`).get(channel,quotedReceipt)?.text
      : recentInstagramDraftReview(db,screenshotScope));
    const reviewIds = captionReview && instagramReviewLinks(captionReview,connectionOrigin)?.ids;
    if (reviewIds?.length > 1) return respond("Which draft should I use for the caption? Reply to its individual review message.");
    const reviewDraft = reviewIds?.length === 1 && instagramLookup({id:reviewIds[0]}).drafts[0];
    if (reviewIds?.length === 1 && (reviewDraft?.state !== "draft" || reviewDraft.id !== reviewIds[0] ||
        instagramReviewLinks(reviewDraft.review || "",connectionOrigin)?.ids[0] !== reviewDraft.id))
      return respond("I couldn’t find a private draft at that review link.");
    const individual = !!quotedReceipt && instagramQuotedSlideMotion(text);
    const delivered = draftContext && !files.length && (mediaIntent || individual || screenshotLookup) &&
      instagramDeliveredSlidesSighting(db,screenshotScope,{individual,carousel:mediaIntent === "slides" || screenshotLookup,motion:mediaIntent === "motion"});
    const boundDelivery = delivered?.ambiguous ? null : delivered;
    const screenshotMedia = !!mediaIntent || !!(individual && boundDelivery);
    if (boundDelivery && !boundDelivery.ready)
      return respond("I haven’t confirmed delivery of all the slides yet. Reply to the draft’s caption to use that carousel now.");
    const historical = screenshotIntent && !files.length && !boundDelivery && instagramHistoricalScreenshot &&
      historicalInstagramScreenshotSource(db,screenshotScope)?.id === instagramHistoricalScreenshot.source && instagramHistoricalScreenshot.draft;
    const rememberedScreenshot = screenshotIntent && !files.length && !boundDelivery &&
      (instagramScreenshotSighting(db,screenshotScope) || historical);
    const sighting = boundDelivery || rememberedScreenshot || (screenshotIntent && isInstagramCaptionImage(files) && instagramScreenshot);
    if (!sighting && delivered?.ambiguous && instagramMotionLookup) {
      const choice = savedDraftMediaChoice(db,{channel,instagramMotionLookup,connectionOrigin},{ids:[delivered.id],slides:false});
      return askWhichCarousel(choice.draft?.sourceTask === delivered.source ? [choice] : []);
    }
    if (draftContext && !files.length && !sighting && !topicChoice && requiresSavedDraftForMotion(text)) {
      const quoted = quotedReceipt && quotedTask(db,channel,quotedReceipt,requestId("linq:"+quotedReceipt));
      const hasSlides = quoted && db.prepare(`SELECT 1 FROM personal_final f JOIN json_each(f.refs) ref
        JOIN result_files file ON file.id=f.task||':'||ref.value AND file.task=f.task
        WHERE f.task=? AND f.verification='verified' AND file.mime LIKE 'image/%' LIMIT 1`).get(quoted.id);
      if (!quoted?.quotedImage && !hasSlides) return askWhichCarousel();
    }
    if ((screenshotMedia || screenshotLookup) && instagramHistoricalScreenshot && !sighting)
      return respond("Reply directly to the carousel screenshot you want me to use so I can keep the right draft selected.");
    const currentScreenshot = sighting && instagramLookup({id:sighting.id}).drafts[0];
    // A staged draft's slide files are immutable. Updates to the caption do not change its identity for media retrieval.
    const screenshotDraft = reviewDraft || (currentScreenshot && (screenshotMedia || screenshotLookup || currentScreenshot.version === sighting.version) &&
      typeof currentScreenshot.review === "string" && instagramReviewLinks(currentScreenshot.review,connectionOrigin)?.ids[0] === currentScreenshot.id
      ? currentScreenshot : null);
    function storeScreenshot(task = null) {
      if (!files.length) return;
      const [file] = files;
      db.prepare("INSERT INTO incoming_files(id,name,mime,bytes,task,command) VALUES(?,?,?,?,?,?)")
        .run(id,file.name,file.mime,file.bytes,task,"local:"+id);
    }
    const quotedReviews = screenshotDraft && !boundDelivery && quotedReceipt && db.prepare(`SELECT text FROM outbox WHERE channel=? AND receipt=?
      AND state IN ('sent','delivered','read') ORDER BY rowid DESC LIMIT 1`).get(channel,quotedReceipt)?.text;
    const differentQuotedDraft = quotedReviews && instagramReviewLinks(quotedReviews,connectionOrigin)?.ids
      .some(draftId=>draftId !== screenshotDraft.id);
    if (screenshotLookup && differentQuotedDraft) {
      storeScreenshot();
      return respond("The screenshot and the message you replied to point to different drafts. Which draft should I look up?");
    }
    if (screenshotMedia && sighting) {
      storeScreenshot();
      if (!screenshotDraft) return respond("I couldn’t find that saved draft anymore. Send its current review link or the original slides.");
      if (differentQuotedDraft) return respond("The screenshot and the message you replied to point to different drafts. Which draft should I use?");
      if (!instagramMotionLookup) return respond("I found the saved draft, but I couldn’t verify its slide files. Send the original slides here.");
      topicChoice = savedDraftMediaChoice(db,{channel,instagramMotionLookup,connectionOrigin,quotedReceipt},
        {ids:[screenshotDraft.id],slides:mediaIntent === "slides"});
      if (!topicChoice.draft || (boundDelivery && topicChoice.draft.sourceTask !== boundDelivery.source))
        return respond("I found the saved draft, but I couldn’t verify its slide files. Send the original slides here.");
      // The screenshot or delivery identifies the draft. Use its original slides for motion.
      document = null;
      documents = [];
    }
    const draftMediaChoice = () => ["named-draft-motion","missing-draft-motion","draft-motion-followup","named-draft-slides","missing-draft-slides"].includes(topicChoice?.reason) ||
      topicChoice?.reason === "ambiguous-draft" && topicChoice.choices.some(choice=>choice.draftMotion || choice.draftSlides);
    const motionFollowup = continuous && !standaloneMemory && !media && !files.length && !draftMediaChoice() &&
      draftMotionFollowup(db,channel,text.trim(),quotedReceipt &&
        (quotedTask(db,channel,quotedReceipt,requestId("linq:"+quotedReceipt)) || {}));
    if (motionFollowup) topicChoice = {work:motionFollowup.work,label:motionFollowup.label,reason:"draft-motion-followup"};
    let caption = differentQuotedDraft ? {conflict:true} :
      !selectedDraftTopic && !screenshotLookup && !standaloneMemory && continuous && threaded && !media && instagramLookup && topicChoice?.reason !== "named-draft" && !draftMediaChoice() &&
      pendingInstagramCaption(db,instagramLookup,connectionOrigin,{channel,text,quotedReceipt,files,screenshotDraft,
        rememberedScreenshot:rememberedScreenshot || reviewDraft,quotedConfirmation,unquotedConfirmation});
    if (caption?.needsQuote) return respond("Reply to the caption question or the carousel screenshot so I can use the right draft.");
    if (caption?.expired) return respond("That earlier caption question has closed. Reply to the current caption question.");
    if (caption?.answer && instagramCaptionPin && !instagramCaptionPin(caption.task,caption.draft)) {
      // An explicit reply to the current draft review can start a fresh edit.
      // It cannot change the version already selected for the older question.
      if (quotedReceipt && reviewDraft) caption = null;
      else if (screenshotDraft) caption = {conflict:true};
      else
        return respond("The saved draft changed after I identified it. Reply to its current review message to start a new caption edit.");
    }
    if (caption?.task) {
      if (screenshotDraft) {
        storeScreenshot(caption.task.id);
        // An image resolves this question only. It cannot become a new turn if
        // the question closes before the worker sees the answer.
        return answerQuestion(caption.task,caption.answer,"I’ll continue the caption for that saved draft.",null,"instagram-screenshot:"+id);
      }
      if (files.length) {
        const [file] = files;
        db.prepare("INSERT INTO incoming_files(id,name,mime,bytes,command) VALUES(?,?,?,?,?)")
          .run(id,file.name,file.mime,file.bytes,caption.answer ? null : id);
      }
      if (!caption.answer) {
        const reply = "Which saved draft should I use? Reply with a few words from its caption or its private review link.";
        if (!spoken) notice(db,instagramCaptionChoiceKey(caption.task)+id,channel,reply);
        return respond(reply,true);
      }
      return answerQuestion(caption.task,caption.answer,"I’ll continue the caption for that saved draft.",files.length ? id : null);
    }
    if (sighting && !screenshotDraft) {
      storeScreenshot();
      return respond("That saved draft has changed since I saw the screenshot. Send its current caption or private review link so I can check the latest version.");
    }
    if (screenshotDraft && !screenshotMedia) {
      if (caption?.ambiguous) {
        storeScreenshot();
        return respond("I found more than one caption request for that draft. Reply directly to the one you want me to continue.");
      }
      const conflicts = caption?.conflict || caption?.task;
      if (screenshotIntent === "edit" && !conflicts && screenshotDraft.state === "draft" && instagramCaptionPin) {
        const project = screenshotDraft.work && db.prepare(`SELECT p.label,p.session FROM personal_topics p
          WHERE p.work=? AND EXISTS(SELECT 1 FROM tasks t JOIN personal_work_runs r ON r.task=t.id
            WHERE r.work=p.work AND t.channel=? AND t.session=p.session) AND NOT EXISTS(
            SELECT 1 FROM tasks t WHERE t.session=p.session AND t.state IN ('queued','working','waiting'))`)
          .get(screenshotDraft.work,channel);
        const prompt = instagramCaptionEdit(text) ? text : "Edit the caption on the saved Instagram draft.\n\n"+text;
        const session = project?.session ?? null;
        const task = Number(db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
          .run(requestId(id),prompt,channel,session).lastInsertRowid);
        if (!instagramCaptionPin({id:task,text:prompt},screenshotDraft)) throw Error("Could not pin the saved Instagram draft");
        storeScreenshot(task);
        const work = project ? linkTopicTurn(db,task,screenshotDraft.work,prompt) : linkWork(db,task,prompt);
        recordTopic(db,{id,channel},task,work,{label:project?.label || "Instagram caption",reason:project ? "instagram-caption" : "side-conversation"},session);
        return respond("I’ll revise the caption on that saved draft.");
      }
      storeScreenshot();
      const found = savedInstagramReply(db,instagramLookup,connectionOrigin,{id,channel,text:screenshotDraft.review,fromScreenshot:screenshotLookup});
      const reply = respond(conflicts ? "That screenshot points to a different draft than the caption question.\n"+found : found);
      if (!spoken && screenshotDraft.state === "draft") recordInstagramScreenshotSighting(db,{id,channel,draft:screenshotDraft});
      return reply;
    }
    const instagramReply = !selectedDraftTopic && !standaloneMemory && phone && instagramLookup && !media && !document && !documents?.length && !instagramCaptionEdit(text) && !draftMediaChoice() &&
      savedInstagramReply(db,instagramLookup,connectionOrigin,{id,channel,text,quotedReceipt});
    if (instagramReply) {
      const links = draftContext && !spoken && instagramReviewLinks(instagramReply,connectionOrigin)?.ids;
      if (links?.length === 1 && !/^Which Instagram draft\b/.test(instagramReply)) {
        const draft = instagramLookup({id:links[0]}).drafts[0];
        if (draft?.state === "draft" && draft.version) recordInstagramScreenshotSighting(db,{id,channel,draft});
      }
      return respond(instagramReply);
    }
    const explicitInstagramCaptionEdit = !standaloneMemory && threaded && instagramLookup && instagramCaptionEdit(text) &&
      instagramReviewLinks(text,connectionOrigin)?.ids.length === 1;
    const selectedTopic = selectedDraftTopic || (!standaloneMemory && continuous && !media && !document && !documents?.length && topicChoiceReply(db,channel,text,quotedReceipt));
    if (selectedTopic?.reply) return respond(selectedTopic.reply);
    if (selectedTopic) {
      text = selectedTopic.action;
      quotedReceipt = null;
      topicChoice = selectedTopic.topicRoute ? {work:selectedTopic.work,label:selectedTopic.label,reason:"named"} : null;
      if (selectedTopic.draft) {
        const exactMedia = selectedTopic.draftMotion || selectedTopic.draftSlides;
        const lookup = exactMedia ? instagramMotionLookup : instagramLookup;
        const saved = lookup?.({id:selectedTopic.draft.id,channel}).drafts[0];
        // Caption edits can change the draft version, but the original slides stay attached to the same draft and source.
        if (!saved || saved.review !== selectedTopic.draft.review ||
            (exactMedia ? saved.sourceTask !== selectedTopic.draft.sourceTask
              : saved.version !== selectedTopic.draft.version || saved.state !== selectedTopic.draft.state))
          return respond("That saved Instagram draft changed after I asked. Open its current review link to check the latest version.");
        topicChoice = {...topicChoice,reason:selectedTopic.draftSlides ? "named-draft-slides" : selectedTopic.draftMotion ? "named-draft-motion" : "named-draft",
          draft:saved,sourceReference:selectedTopic.sourceReference};
      }
    }
    if (topicChoice?.reason === "clarify") {
      const choices = topicChoice.choices;
      db.prepare("INSERT INTO personal_topic_choices(message,channel,action,options) VALUES(?,?,?,?)")
        .run(id,channel,text,JSON.stringify(choices));
      recordTopic(db,{id,channel},null,null,topicChoice,null);
      const list = choices.map((choice,index)=>`${index + 1}. ${messagePreview(choice.label,65)}` +
        (choice.detail ? ` — ${messagePreview(choice.detail.replace(/\s+/g," "),100)}` : ""));
      const instruction = choices.some(choice=>choice.detail) ? "Reply with the project number." :
        "Reply with the project name or its number.";
      return respond("Which project should I use?\n" + list.join("\n") + "\n" + instruction);
    }
    if (topicChoice?.reason === "missing-topic") {
      recordTopic(db,{id,channel},null,null,topicChoice,null);
      return respond("I couldn’t find that project. Use its saved name or reply to an earlier result with your request.");
    }
    if (topicChoice?.reason === "ambiguous-draft") {
      const {choices} = topicChoice;
      db.prepare("INSERT INTO personal_topic_choices(message,channel,action,options) VALUES(?,?,?,?)")
        .run(id,channel,text,JSON.stringify(choices));
      recordTopic(db,{id,channel},null,null,topicChoice,null);
      return respond("I found more than one saved Instagram draft with that name. Reply with the draft number.\n" +
        choices.map((choice,index)=>`${index + 1}. ${choice.caption}\n${choice.draft.review}`).join("\n"));
    }
    if (topicChoice?.reason === "missing-draft-motion" || topicChoice?.reason === "missing-draft-slides") {
      recordTopic(db,{id,channel},null,null,topicChoice,null);
      return respond("I couldn’t identify that saved Instagram draft. Send its private review link or reply to the saved draft.");
    }
    const wantsDraftSlides = topicChoice?.reason === "named-draft-slides";
    const wantsDraftMotion = topicChoice?.reason === "named-draft-motion";
    const draftMedia = (wantsDraftSlides || wantsDraftMotion) && instagramMotionSource?.({
      id:topicChoice.draft.id,version:topicChoice.draft.version,channel,
    });
    if ((wantsDraftSlides || wantsDraftMotion) && (!draftMedia || draftMedia.problem ||
        draftMedia.work !== topicChoice.work || draftMedia.sourceTask !== topicChoice.draft.sourceTask)) {
      return respond(wantsDraftMotion && draftMedia?.problem || "I couldn’t recover the saved images for that Instagram draft. Send the original slides here.");
    }
    if (wantsDraftSlides) return instagramDeliverSlides?.(draftMedia,channel,id)
      ? respond("I’ll send the slides from that saved draft here.",true)
      : respond("I couldn’t recover the complete set for that Instagram draft. Send the original slides here.");
    const motionDraft = wantsDraftMotion && draftMedia;
    const appointmentIntent = hosted && !media && !document && !documents?.length && appointmentFollowupIntent(text);
    if (appointmentIntent) {
      const quoted = quotedReceipt && quotedTask(db,channel,quotedReceipt,requestId("linq:"+quotedReceipt));
      const quotedEvent = quoted && eventPreparation(db,quoted,true)?.event;
      const savedAppointment = savedAppointmentFollowup(db,channel,appointmentIntent,{
        quoted:!!quotedReceipt,event:selectedTopic?.appointmentEvent ?? quotedEvent,
        work:selectedTopic?.work ?? (quoted && workRun(db,quoted.id)?.id),
      });
      if (savedAppointment?.target) {
        const target = savedAppointment.target;
        const request = requestId(id);
        const session = target.work && topicSession(db,target.work) || target.session;
        const task = Number(db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
          .run(request,text,channel,session).lastInsertRowid);
        db.prepare("INSERT INTO personal_event_preparations VALUES(?,?,?)").run(request,target.event,target.invitation);
        if (continuous && target.work) {
          linkTopicTurn(db,task,target.work,text);
          const topic = db.prepare("SELECT label FROM personal_topics WHERE work=?").get(target.work);
          recordTopic(db,{id,channel},task,target.work,{label:topic?.label || target.label || "Appointment",reason:"appointment-followup"},session);
        }
        const reply = appointmentIntent.kind === "time" ? "I’ll check the current appointment time." : "I’ll check the organizer’s current instructions.";
        if (!spoken && !readPreferences(db).some(preference=>preference.key === "updates" && preference.value === "final only")) {
          const now = Date.now();
          db.prepare("INSERT INTO outbox(id,channel,text,state,created,retry) VALUES(?,?,?,'scheduled',?,?)")
            .run("task-ack:"+task,channel,reply,now,now+2000);
        }
        return respond(reply,true);
      }
      if (savedAppointment?.options) {
        const options = savedAppointment.options.slice(0,3).flatMap(row=>topicOptions(db,[row.work]).map(option=>
          ({...option,label:row.label || option.label,appointmentEvent:row.event})));
        if (continuous && options.length >= 2) {
          db.prepare("INSERT INTO personal_topic_choices(message,channel,action,options) VALUES(?,?,?,?)")
            .run(id,channel,text,JSON.stringify(options));
          const list = options.map((option,index)=>`${index+1}. ${messagePreview(option.label,65)}`).join("  ");
          return respond("Which appointment do you mean? " + list + " Reply with its name or number.");
        }
        return respond("Which appointment do you mean? Send its name or reply to its invitation.");
      }
    }
    const explicitPreference = continuous && !media && !document &&
      /^(?:remember(?: that)?|from now on[,]?|always|i prefer) (.+)$/i.exec(text.trim());
    const preference = explicitPreference && preferenceSignal(explicitPreference[1]);
    if (preference) {
      setPreference(db, ...preference, {kind:"message",id});
      return respond("Got it. I’ll use that as your default.");
    }
    const emojiSetting = "phone-emoji:" + channel;
    if (phone && /^(?:please )?(?:no emojis?|(?:skip|avoid|stop using|don[’']t use) emojis?)(?: please)?[.!]?$/i.test(text.trim())) {
      db.prepare("INSERT OR REPLACE INTO meta VALUES(?, 'off')").run(emojiSetting);
    } else if (phone && /^(?:please )?(?:use|send|include) emojis?(?: again)?(?: please)?[.!]?$/i.test(text.trim())) {
      db.prepare("DELETE FROM meta WHERE id=?").run(emojiSetting);
    }
    const selfChat = threaded && id.startsWith("wa-self:");
    const referenceYes = referenceReply === "bound" && !!quotedReceipt;
    const binaryReply = referenceYes || !media && !document && /^(?:yes(?: please)?|approve|no(?: thanks)?|deny)[.!]?$/i.test(text.trim());
    const quotedGo = quotedReceipt && !media && !document && !documents?.length && /^go[.!]?$/i.test(text.trim());
    const ownerYes = hosted && binaryReply && !documents?.length && /^yes[.!]?$/i.test(text.trim()) &&
      db.prepare(`SELECT count(*) AS n FROM sqlite_schema WHERE type='table'
        AND name IN ('hosted_inbound','hosted_receipts','imessage_tapbacks')`).get().n === 3 &&
      db.prepare("SELECT rowid AS seq FROM hosted_inbound WHERE id=? AND request=?").get(id.slice(5),requestId(id));
    if (selfChat) {
      const row = db.prepare("DELETE FROM meta WHERE id='wa-reply-prompt' RETURNING value").get();
      if (!quotedReceipt && binaryReply && row) {
        const {receipt,sentAt} = JSON.parse(row.value);
        if (Number.isFinite(messageTime) && messageTime >= sentAt) quotedReceipt = receipt;
      }
    }
    if (threaded && quotedReceipt && (binaryReply || quotedGo)) {
      const quoted = db.prepare("SELECT id,text FROM outbox WHERE channel=? AND receipt=? AND id LIKE 'decision:%'").get(channel, quotedReceipt);
      const match = /^decision:(\d+):([^:]+)(?::confirm-[\w-]+)?$/.exec(quoted?.id || "");
      if (referenceYes && !match) return respond("That file approval has expired. Reply to the current request.");
      if (match) {
        const task = db.prepare("SELECT id,request,channel,session,decision,state,text FROM tasks WHERE id=?").get(Number(match[1]));
        const pending = task?.state === "waiting" && task.decision && JSON.parse(task.decision);
        if (referenceYes && (task?.channel !== channel || pending?.action !== "attach_past_files" || pending.approval_id !== match[2]))
          return respond("That file approval has expired. Reply to the current request.");
        if (task?.channel !== channel || pending?.approval_id !== match[2]) {
          const detail = quoted.text.split("\n")[1];
          const creativeSources = task?.channel === channel && publicCreativeTaskSources(db,task,connectionOrigin);
          const creativeBrowser = creativeSources?.length && ["browser_script","browser_close"]
            .some(action=>publicCreativeBrowserApproval(task.text,{action,detail},creativeSources));
          if (binaryReply || creativeBrowser) {
            const expired = creativeBrowser ? closedCreativeBrowserReply
              : "That request has expired. Please reply to the latest request.";
            db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(id,channel,text,expired);
            if (!spoken) notice(db, "ack:" + id, channel, expired);
            return expired;
          }
        } else if (binaryReply && pending.action !== "ask_human") {
          const saved = db.prepare(`SELECT text FROM commands WHERE task=? AND kind='approval'
            AND json_extract(decision,'$.approval_id')=? AND state IN ('pending','done') LIMIT 1`).get(Number(match[1]),match[2]);
          if (saved) {
            const response = "I already received your answer to that step.";
            db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(id,channel,text,response);
            if (!spoken && /^approve/i.test(saved.text) !== /^(yes|approve)/i.test(text.trim()))
              notice(db,"ack:"+id,channel,response);
            return response;
          }
          text = (/^(yes|approve)/i.test(text.trim()) ? "approve" : "deny") + " #" + match[1] + " " + match[2];
        } else if (binaryReply) {
          text = "#" + match[1] + " " + text;
        }
      } else if (ownerYes) {
        const origin = db.prepare(`SELECT t.* FROM hosted_inbound arrival
          JOIN inbox owner ON owner.id='linq:'||arrival.id AND owner.channel=?
          JOIN tasks t ON t.request=arrival.request AND t.channel=owner.channel
          WHERE arrival.id=? AND arrival.request=? AND t.state='success'
            AND t.session IS NOT NULL AND t.turn IS NOT NULL AND t.decision IS NULL`)
          .get(channel,quotedReceipt,requestId("linq:"+quotedReceipt));
        const sources = origin && publicCreativeTaskSources(db,origin,connectionOrigin);
        if (sources?.length) {
          const prompts = db.prepare(`SELECT o.text FROM outbox o
            JOIN hosted_receipts r ON r.receipt=o.receipt AND r.state='delivered'
            WHERE o.channel=? AND o.id GLOB ? AND o.state IN ('delivered','read')`)
            .all(channel,`decision:${origin.id}:*`);
          if (prompts.some(({text:prompt})=>["browser_script","browser_close"].some(action=>
              publicCreativeBrowserApproval(origin.text,{action,detail:prompt.split("\n")[1]},sources))))
            return respond(closedCreativeBrowserReply);
        }
      }
    }
    if (document && threaded) {
      for (const [i,file] of (documents || [document]).entries()) {
        db.prepare("INSERT INTO incoming_files(id,name,mime,bytes) VALUES(?,?,?,?)").run(i ? id+":"+i : id,file.name,file.mime,file.bytes);
      }
    }
    const allTasks = active(db);
    const sameChannel = allTasks.filter(t => t.channel === channel);
    const tasks = threaded ? sameChannel : allTasks;
    const reservations = threaded ? sameChannel.filter(t => reservationRequest.test(t.text)) : [];
    const focusKey = "reservation-focus:" + channel;
    const pinned = db.prepare("SELECT value FROM meta WHERE id=?").get(focusKey)?.value;
    let focus = reservations.find(t => String(t.id) === pinned) || (reservations.length === 1 ? reservations[0] : null);
    const choiceKey = "reservation-options:" + channel;
    const options = db.prepare("DELETE FROM meta WHERE id=? RETURNING value").get(choiceKey);
    let choseReservation = false;
    if (options) {
      const choice = /^(?:the )?(first|second|third)(?: one)?[.!]?$/i.exec(text.trim());
      const offered = JSON.parse(options.value);
      const named = reservations.filter(t => offered.includes(t.id) && text.trim().length >= 3 && t.text.toLowerCase().includes(text.trim().toLowerCase()));
      const chosen = choice ? reservations.find(t => t.id === offered[["first","second","third"].indexOf(choice[1].toLowerCase())]) : named.length === 1 ? named[0] : null;
      if (chosen) {
        choseReservation = true;
        focus = chosen;
        db.prepare("INSERT OR REPLACE INTO meta VALUES(?,?)").run(focusKey,String(chosen.id));
      }
    }
    const resume = choseReservation || (!!focus && resumeBooking.test(text.trim()));
    const budgetAnswer = !!focus && /^\$?\d+(?:\.\d{2})?$/.test(text.trim()) &&
      !!db.prepare("SELECT 1 FROM reservation_questions q JOIN tasks t ON t.id=q.task WHERE q.reservation=? AND t.id=(SELECT max(id) FROM tasks WHERE channel=?) AND lower(t.text||' '||t.progress) LIKE '%budget%'").get(focus.id,channel);
    const sideQuestion = !standaloneMemory && !!focus && !quotedReceipt && (budgetAnswer || restaurantQuestion.test(text)) && !reservationRequest.test(text) && !media && !document;
    const workspaceTask = !!machineTask(text) || /^\/image\s+\S/i.test(text);
    const number = workspaceTask || standaloneMemory ? null : text.match(/(?:^|\s)#(\d+)\b/);
    const conversational =
      /^(and |also |actually |only |instead |what about |what did |did they |did it |can you (change|move|update) |tell me more|why (did|was) |what do you mean)/i.test(
        text,
      );
    const recent = threaded
      ? db.prepare("SELECT * FROM tasks WHERE channel=? AND session IS NOT NULL ORDER BY id DESC LIMIT 1").get(channel)
      : !tasks.length && conversational
        ? db.prepare("SELECT * FROM tasks ORDER BY id DESC LIMIT 1").get()
        : null;
    const questions = tasks.filter(t => t.decision && JSON.parse(t.decision).action === "ask_human");
    let target;
    if (number) {
      target = db.prepare("SELECT * FROM tasks WHERE id=?").get(Number(number[1]));
    } else if (tasks.length === 1) {
      target = tasks[0];
    } else if (phone && questions.length === 1 && questions[0].channel === channel) {
      target = questions[0];
    } else if (!tasks.length) {
      target = recent;
      if (!target && allTasks.length === 1 && (conversational || correction.test(text))) {
        target = allTasks[0];
      }
    }
    const instruction = text.replace(/(?:^|\s)#\d+\b/, "").trim();
    const plain = !media && !document;
    const followupIntent = plain && !number ? conversationFollowupIntent(instruction) : null;
    const delegatedResearchRequested = threaded && followupIntent?.delegatedResearch;
    const contact = target?.channel === channel && target?.state === "waiting" && target?.decision
      ? JSON.parse(target.decision) : null;
    const resolveContact = contact?.action === "reservation_contact" && plain &&
      (/^(?:approve|deny) R-[a-f0-9]{24}[.!]?$/i.test(instruction) ||
        /^(?:cancel|stop)(?: (?:it|that|task))?[.!]?$/i.test(instruction));
    if (resolveContact) {
      const [op, proposal] = instruction.replace(/[.!?]$/, "").split(/\s+/);
      if (/^(?:approve|deny)$/i.test(op) && proposal?.toLowerCase() !== contact.approval_id.toLowerCase()) {
        return respond("That contact proposal has expired. Use the current approval message.");
      }
      const approved = /^approve$/i.test(op);
      const saved = db.prepare("UPDATE personal_contact_decisions SET state=? WHERE task=? AND proposal=? AND state='pending'")
        .run(approved ? "approved" : "denied",target.id,contact.approval_id);
      if (!saved.changes) return respond("That contact proposal has expired.");
      db.prepare("UPDATE tasks SET state=?,decision=NULL,progress=? WHERE id=?")
        .run(approved ? "queued" : "cancelled",approved ? "Approved contact is queued." : "Contact cancelled.",target.id);
      return respond(approved ? "I’ll send the approved message." : "I’ll leave the restaurant chat alone.");
    }
    const originalRequest = hosted && typeof quotedReceipt === "string" && quotedReceipt
      ? requestId("linq:" + quotedReceipt)
      : null;
    const quotedWork = !standaloneMemory && (continuous || delegatedResearchRequested) && quotedTask(db, channel, quotedReceipt, originalRequest);
    const candidates = continuous && candidateTasks(db, channel);
    if (continuous && plain && !documents?.length && followupIntent?.execution === "final-video") {
      if (quotedReceipt && !quotedWork)
        return respond("I couldn’t match that message to a saved video. Name the video project here.");
      const video = finalVideoFollowup(db,channel,{topic:followupIntent.topic,chosenWork:selectedTopic?.work,quoted:quotedWork});
      if (video.choices?.length) {
        db.prepare("INSERT INTO personal_topic_choices(message,channel,action,options) VALUES(?,?,?,?)")
          .run(id,channel,followupIntent.action,JSON.stringify(video.choices));
        return respond("Which video should I send? " + video.choices.map((choice,index)=>`${index + 1}. ${messagePreview(choice.label,65)}`).join("  ") +
          " Reply with the project name or its position.");
      }
      const file = video.files?.includes(quotedWork?.quotedVideo) ? quotedWork.quotedVideo :
        video.files?.length === 1 ? video.files[0] : null;
      if (file) {
        db.prepare("INSERT INTO result_requests(id,task,channel) VALUES(?,?,?)").run(id,video.task.id,channel);
        db.prepare("INSERT INTO result_request_scopes VALUES(?,'final-video',?)").run(id,file);
        const work = workRun(db,video.task.id);
        const existing = work && db.prepare("SELECT label FROM personal_topics WHERE work=?").get(work.id);
        if (existing) recordTopic(db,{id,channel},video.task.id,work.id,{...existing,reason:"final-video"},video.task.session);
        return respond("I’ll send the saved final video here.",true);
      }
      if (video.files?.length > 1) return respond("I found several finished clips for that project. Reply to the specific clip you want me to send.");
      if (["queued","working"].includes(video.task?.state)) return respond("I’m already working on that video. I’ll send it here when it’s ready.");
      if (video.task?.state === "waiting") return respond(summary(db,video.task,false));
      return respond(quotedWork || followupIntent.topic || selectedTopic ?
        "I don’t have a verified final video for that project yet." :
        "I couldn’t find a verified final video. Name the project or reply to its video.");
    }
    if (continuous && plain && quotedReceipt && !number && requestsQuotedPdf.test(instruction)) {
      const file = quotedWork?.quotedPdf && quotedWork.state === "success" && db.prepare(`SELECT 1 FROM personal_final f
        JOIN json_each(f.refs) ref JOIN result_files r ON r.id=f.task||':'||ref.value JOIN result_bytes b ON b.hash=r.hash
        WHERE f.task=? AND f.verification='verified' AND r.id=? AND r.mime='application/pdf'`).get(quotedWork.id,quotedWork.quotedPdf);
      if (!file) return respond("I couldn’t verify a finished PDF in the message you replied to.");
      db.prepare("INSERT INTO result_requests(id,task,channel) VALUES(?,?,?)").run(id,quotedWork.id,channel);
      db.prepare("INSERT INTO result_request_scopes VALUES(?,'quoted-pdf',?)").run(id,quotedWork.quotedPdf);
      return respond("I’ll send the saved PDF here.",true);
    }
    if (continuous && plain && resendRequest.test(instruction)) {
      const requested = number ? candidates.find(t => t.id === Number(number[1])) ??
        db.prepare("SELECT * FROM tasks WHERE id=? AND channel=?").get(Number(number[1]),channel) : quotedWork;
      const fileTask = (number && !requested) ? null : latestDeliverables(db, channel, requested);
      if (fileTask?.turn) {
        db.prepare("INSERT OR IGNORE INTO result_requests(id,task,channel) VALUES(?,?,?)").run(id,fileTask.id,channel);
        return respond("I’ll send the saved files here.", true);
      }
      return respond("I don’t have a finished set of files for that request. Which result should I look up?");
    }
    if (continuous && plain && modelQuestion.test(instruction) && !number) {
      const row = db.prepare("INSERT INTO tasks(request,text,channel) VALUES(?,?,?)").run(requestId(id),text,channel);
      linkWork(db,Number(row.lastInsertRowid),text);
      return respond("I’ll check the model settings.", true);
    }
    if (instagramEnabled && continuous && plain) {
      const choiceKey = "instagram-options:" + channel;
      const queueDraft = source => {
        const row = db.prepare("INSERT INTO tasks(request,text,channel) VALUES(?,?,?)").run(requestId(id),instruction,channel);
        db.prepare("INSERT INTO instagram_requests VALUES(?,?)").run(row.lastInsertRowid,source.id);
        db.prepare("DELETE FROM meta WHERE id=?").run(choiceKey);
        return respond("I’ll prepare the saved images for your Instagram draft.",true);
      };
      const savedChoice = !quotedWork && !number && db.prepare("SELECT value FROM meta WHERE id=?").get(choiceKey);
      if (savedChoice) {
        const {expires,options} = JSON.parse(savedChoice.value);
        if (expires > Date.now()) {
          const answer = instruction.replace(/^(?:(?:please )?(?:use|post|publish|the) )+/i,"").replace(/[.!?]$/,"").trim().toLowerCase();
          const ordinal = /^(first|second)(?: one)?$/.exec(answer);
          const matches = options.filter(item=>answer.length>=3 && item.label.toLowerCase().includes(answer));
          const candidate = ordinal ? options[ordinal[1] === "first" ? 0 : 1] : matches.length === 1 ? matches[0] : null;
          if (candidate) return queueDraft(candidate);
        }
      }
      const namedDestination = /\b(?:to|on)\s+instagram[.!?]*$/i.test(instruction);
      const replyPost = !documents?.length && instagramReplyPostRequest.test(instruction);
      if (replyPost && (!namedDestination || quotedReceipt || number)) {
        const explicit = number ? target?.channel === channel && target : quotedWork;
        const source = instagramPostReplySource(db,channel,explicit,{
          ownerRoot:hosted && originalRequest && explicit?.request === originalRequest && quotedReceipt,messageTime,namedDestination,
        });
        if (source) return queueDraft(source);
        return respond("Which carousel should I use? Reply to the current slides and name where you want to post them.");
      }
      if (instagramRequest.test(instruction) || instagramPrivateDraftRequest(instruction)) {
        const explicit = number ? target?.channel === channel && target : quotedWork;
        const contextual = /\b(?:it|that|this|them|those)\b/i.test(instruction) && topicChoice?.reason !== "named";
        if ((number || quotedReceipt) && (!explicit || explicit.quotedPdf || explicit.quotedVideo))
          return respond("I couldn’t match that reply to saved carousel images. Reply to the carousel or one of its slides.");
        const {source,choices} = instagramSource(db,channel,{
          target:explicit,work:contextual ? undefined : topicChoice?.work,
        });
        if (source) return queueDraft(source);
        if (explicit) return respond("I couldn’t verify the complete saved image set for that carousel.");
        if (choices.length > 1) {
          const options = choices.map(item=>({id:item.id,label:messagePreview(item.label,65)}));
          db.prepare("INSERT OR REPLACE INTO meta VALUES(?,?)").run(choiceKey,JSON.stringify({
            expires:Date.now()+10*60_000,options,
          }));
          return respond("Which carousel should I use, “" + options.map(item=>item.label).join("” or “") + "”?");
        }
        if (!/https:\/\//i.test(instruction))
          return respond("I couldn’t find a finished set of images in this topic. Reply to the carousel you want to post.");
      }
    }
    const instagram = instagramLink.exec(instruction)?.[0];
    if (continuous && plain && (publishCheck.test(instruction) ||
        instagram && instagram === instruction && candidates.some(t => publishCheck.test(t.text) && t.state === "unverified"))) {
      const lookup = instagram === instruction ? "Check this Instagram post " + instagram : instruction;
      const row = db.prepare("INSERT INTO tasks(request,text,channel) VALUES(?,?,?)").run(requestId(id),lookup,channel);
      linkWork(db,Number(row.lastInsertRowid),lookup);
      return respond("I’ll check whether there’s a matching post.", true);
    }
    const attentionPing = /^[?？]{2,}$/.test(instruction)
      || /^(?:(?:are )?you |still )?there[?!.\s]*$/i.test(instruction);
    if (continuous && plain && (statusRequest.test(instruction) || attentionPing)) {
      const selected = number ? target?.channel === channel && target : quotedWork;
      const focusWork = db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
      const focused = focusWork && db.prepare("SELECT t.* FROM personal_work w JOIN tasks t ON t.id=w.current_task WHERE w.id=?").get(focusWork);
      const post = db.prepare(`SELECT t.* FROM instagram_requests i JOIN tasks t ON t.id=i.task
        LEFT JOIN personal_work_runs source ON source.task=i.source
        WHERE t.channel=? AND (? IS NULL OR source.work=?) ORDER BY t.id DESC LIMIT 1`)
        .get(channel,focusWork ?? null,focusWork ?? null);
      const latest = post && (!focused || post.id > focused.id) ? post : focused;
      const running = candidates.filter(t => ["queued","working","waiting"].includes(t.state));
      if (attentionPing && !selected && !number && running.length === 0) {
        return respond(smallTalk(instruction) || "I’m here 👋 What’s up?");
      }
      const rows = selected ? [selected] : number ? [] : latest ? [latest] : running.length ? running.slice(0,3)
        : [chooseTask(candidates,instruction).task].filter(Boolean);
      const message = rows.length ? rows.map(task => {
        const subject = rows.length > 1 ? "#" + task.id + " " + messagePreview(task.objective || task.text,55) + " — " : "";
        return subject + (managedTaskStatus(db,task) || (phone && connectionTaskStatus(db,task,connectionOrigin)) || summary(db,task,false));
      }).join("\n") : "Which request would you like an update on?";
      return respond(phone ? phoneText(message,channel) : message);
    }
    // An older approval stays addressable by number or quoted reply while the
    // owner continues the newer, completed conversation in the same chat.
    const resumeRecent = !number && recent?.session && tasks.length > 0 &&
      tasks.every(t => t.state === "waiting" && t.id < recent.id) &&
      !binaryReply && !questions.length &&
      !/^(?:always approve|approve|deny|cancel|stop|status|\/files)\b/i.test(instruction);
    if (resumeRecent) target = recent;
    if (!number && focus && (resume || statusRequest.test(instruction))) target = focus;
    if (threaded && number && target?.channel !== channel) target = null;
    const targetActive = target && allTasks.some(t => t.id === target.id);
    const fresh = standaloneMemory || topicChoice?.reason === "side-conversation" ||
      threaded && (workspaceTask || /^\/(?:agents?\b|new(?:\s|$))/i.test(text));
    const slotUpdate = /^(?:(?:actually[, ]+)?(?:only )?(?:at |after |before )?)\d{1,2}(?::[0-5]\d)(?:\s*[ap]\.?m\.?)?(?:,? please)?[.!]?$|^(?:actually[, ]+)?(?:only )?(?:after|before|at) \d{1,2}(?:\s*[ap]\.?m\.?)?(?:,? please)?[.!]?$/i;
    if (continuous && plain && !fresh && !number && !quotedWork && slotUpdate.test(instruction)) {
      const booking = candidateTasks(db, channel, true).filter(t =>
        ["queued","working","waiting"].includes(t.state) &&
        (reservationRequest.test(t.objective || t.text) || /\b(?:appointment|dentist)\b/i.test(t.objective || t.text)));
      if (booking.length > 1 && booking.some(task => task.channel !== channel))
        return respond("Which booking should I update? Reply to its message with the time.");
      if (booking.length === 1 && booking[0].channel !== channel) {
        const task = booking[0];
        db.prepare("INSERT INTO commands(id,task,kind,text,decision) VALUES(?,?,'booking_time',?,?)")
          .run(id,task.id,"Preferred time: " + instruction,task.decision);
        return respond("I’ll check that time for the same booking.");
      }
    }
    const questionNotices = (task, approval) => ["decision:"+task+":"+approval,"packaging-choice:"+task+":"+approval];
    const quotedNotice = continuous && !media && !fresh && questions.length && quotedReceipt &&
      db.prepare(`SELECT id FROM outbox WHERE channel=? AND receipt=? AND state IN ('sent','delivered','read')
        ORDER BY rowid DESC LIMIT 1`).get(channel,quotedReceipt)?.id;
    const currentQuestion = task => {
      const work = workRun(db,task.id);
      return task.session && task.turn && (!work || work.revision === work.run_revision);
    };
    if (continuous && threaded && !media && !fresh && document && questions.length) {
      const waitingForPhoto = questions.filter(task => task.channel === channel && task.state === "waiting" &&
        pendingProductQuestion(JSON.parse(task.decision).question));
      const selected = quotedNotice && waitingForPhoto.filter(task=>
        questionNotices(task.id,JSON.parse(task.decision).approval_id).includes(quotedNotice));
      const files = documents ?? [document];
      if (selected?.length === 1 && currentQuestion(selected[0]) && files.length === 1 &&
          /^image\/(?:jpeg|png|webp|gif|heic|heif)$/i.test(files[0].mime))
        return answerQuestion(selected[0],instruction || "Here’s the product photo.","I’ll use that and continue.",id);
      if (selected?.length || waitingForPhoto.some(task=>task.id === target?.id)) {
        // Preserve this message's files without making them eligible for another task's answer.
        for (let index=0; index<files.length; index++) holdQuestionFile(index ? id+":"+index : id);
        return respond("Reply directly to the current product photo question with one image.");
      }
    }
    if (continuous && plain && !fresh && !number && !binaryReply && !explicitInstagramCaptionEdit && topicChoice?.reason !== "named-draft" && !draftMediaChoice() &&
        !/^(?:approve|deny|cancel|stop)\b/i.test(instruction)) {
      if (!documents?.length && questions.length) {
        const lookupNotices = db.prepare(`SELECT id FROM outbox WHERE id IN (?,?) AND channel=? AND state IN ('sent','delivered','read')`);
        const matching = questions.flatMap(task => {
          const decision = JSON.parse(task.decision);
          if (task.channel !== channel || task.state !== "waiting" || !pendingProductReference(decision.question,instruction)) return [];
          const notices = lookupNotices.all(...questionNotices(task.id,decision.approval_id),channel).map(row=>row.id);
          return [{task,notices,work:workRun(db,task.id)}];
        });
        if (matching.length) {
          const quotedQuestion = quotedNotice && /^(?:decision|packaging-choice):/.test(quotedNotice);
          const active = matching.filter(({task,notices,work}) => notices.length && task.session && task.turn &&
            (!work || work.revision === work.run_revision));
          const quotedWorkRun = quotedReceipt && quotedWork && workRun(db,quotedWork.id);
          const focus = quotedReceipt ? quotedWorkRun?.id : selectedTopic?.work ??
            db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
          const session = quotedReceipt ? quotedWork?.session : focus && topicSession(db,focus);
          const scoped = active.filter(row => quotedQuestion ? row.notices.includes(quotedNotice) :
            focus && row.work?.id === focus && (!session || row.task.session === session));
          if (scoped.length === 1) return answerQuestion(scoped[0].task,instruction,"I’ll use that and continue.");
          const otherQuestion = quotedQuestion && questions.some(task =>
            task.channel === channel && task.state === "waiting" &&
            questionNotices(task.id,JSON.parse(task.decision).approval_id).includes(quotedNotice) &&
            !matching.some(row=>row.task.id === task.id));
          if (!otherQuestion) return respond("Reply to the product photo question you mean so I can continue that task.");
        }
      }
      const recall = isSavedReferenceFollowup(instruction);
      const reference = /\b(?:reference|files?|images?|photos?|pictures?|videos?|clips?|slides?|attachments?)\b/i;
      const focused = topicChoice?.work ?? db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
      let pending = quotedReceipt
        ? db.prepare(`SELECT t.* FROM tasks t JOIN outbox o
            ON o.id='decision:'||t.id||':'||json_extract(t.decision,'$.approval_id')
            WHERE t.channel=? AND o.channel=t.channel AND o.receipt=? AND t.state='waiting'
              AND json_extract(t.decision,'$.action')='ask_human'`).get(channel,quotedReceipt)
        : (topicChoice?.work || recall) && focused && db.prepare(`SELECT t.* FROM tasks t JOIN personal_work_runs r ON r.task=t.id
            JOIN outbox o ON o.id='decision:'||t.id||':'||json_extract(t.decision,'$.approval_id') AND o.channel=t.channel
            WHERE t.channel=? AND r.work=? AND t.state='waiting' AND o.state IN ('sent','delivered','read')
              AND json_extract(t.decision,'$.action')='ask_human' ORDER BY t.id DESC LIMIT 1`).get(channel,focused);
      if (recall && !pending && !focused && !quotedReceipt) {
        const visibleReferences = questions.filter(task => task.channel === channel).filter(task => {
          const waitingQuestion = JSON.parse(task.decision);
          return reference.test(waitingQuestion.question || "") && db.prepare(`SELECT 1 FROM outbox
            WHERE id=? AND channel=? AND state IN ('sent','delivered','read')`)
            .get("decision:" + task.id + ":" + waitingQuestion.approval_id,channel);
        });
        if (visibleReferences.length === 1) pending = visibleReferences[0];
      }
      const question = pending && JSON.parse(pending.decision);
      if (recall && !reference.test(question?.question || "")) {
        const activeWork = quotedWork || (!quotedReceipt && focused && db.prepare(`
          SELECT t.* FROM tasks t JOIN personal_work w ON w.current_task=t.id
          WHERE w.id=? AND t.channel=?`).get(focused,channel));
        if (pendingReferenceSet(activeWork)) return referenceStatus(activeWork);
        if (activeWork?.turn && !activeWork.decision && activeWork.state === "working" &&
            reference.test(workRun(db,activeWork.id)?.objective || activeWork.text)) {
          db.prepare("INSERT INTO commands(id,task,kind,text) VALUES(?,?,'steer',?)")
            .run(id,activeWork.id,"The owner says the reference is already available. Find the exact match in the current conversation and permitted prior work. Check the content before using it. Keep the current task and its preview.");
          return respond("I’ll look for the reference in the same task.",true);
        }
        return respond("Which reference should I look for? Reply to the message about that file.");
      }
      const sourceAnswer = /\b(?:source|reference|image|photo|link)\b/i.test(question?.question || "") &&
        /\b(?:from|use|look on|look at)\s+(?:(?:our|the|its|their)\s+)?(?:website|product page|https?:\/\/)/i.test(instruction);
      const newAsk = /^(?:what|which|who|when|why|how|can|could|do|does|is|are)\b.*\?$|^(?:(?:can|could|would) you |please )*(?:research|create|write|make|find|prepare|plan|compare|book|schedule|reserve)\b/i.test(instruction);
      if (question && (recall || quotedReceipt || sourceAnswer || !newAsk)) {
        const answer = recall ? "The owner says the requested reference is already available. Look first in this conversation and permitted prior work. Match the requested medium and subject before using a file, and request approval once for the exact set if access is needed. Keep the saved preview and continue this task." : instruction;
        return answerQuestion(pending,answer,recall ? "I’ll look for the reference in the same task." : "I’ll use that and continue.");
      }
    }
    const reuseWorkspaceSession = workspaceTask && recent?.session && !tasks.some(t => t.session === recent.session);
    let slowAck = false;
    let quiet = false;
    const plainText = phone && !document && !media;
    const ping = plainText && checkIn(db, text, sameChannel);
    if (ping && sameChannel.length === 1 && !spoken) {
      cancelAck(db, sameChannel[0].id);
    }
    let casual = ping || (plainText && !target?.decision && smallTalk(text));
    if (casual && !ping && db.prepare("SELECT 1 FROM meta WHERE id=?").get(emojiSetting)) {
      casual = Array.from(graphemes.segment(casual), ({segment}) => isEmoji(segment) ? "" : segment).join("").replace(/ {2,}/g, " ").trim();
    }
    let reply = casual || decideAction(db, text);
    let replyKey = "ack:" + id;
    if (
      !reply && plainText && target?.decision &&
      JSON.parse(target.decision).action !== "ask_human" &&
      Array.from(graphemes.segment(text.trim())).every(
        ({ segment }) => isEmoji(segment) || /^\s+$/u.test(segment),
      )
    ) {
      reply = "I’ll wait for your approval. Please reply to the approval request using the options shown.";
    }
    if (!reply && selfChat && binaryReply && !number && sameChannel.some(t => t.decision && JSON.parse(t.decision).action !== "ask_human")) {
      // Context changed, or this reply predates the prompt. Restate a specific
      // delivered action and wait for a fresh answer before recording consent.
      const last = db.prepare(`SELECT o.id,t.id AS task,t.decision FROM tasks t JOIN outbox o
        ON o.id='decision:'||t.id||':'||json_extract(t.decision,'$.approval_id')
        WHERE t.channel=? AND o.channel=t.channel AND t.state='waiting'
        AND o.receipt IS NOT NULL ORDER BY o.rowid DESC LIMIT 1`).get(channel);
      if (last) {
        const pending = JSON.parse(last.decision);
        if (db.prepare("SELECT 1 FROM commands WHERE task=? AND json_extract(decision,'$.approval_id')=? AND state IN ('pending','done')").get(last.task,pending.approval_id)) {
          reply = "I’ve got your answer.";
        } else {
          replyKey = last.id + ":confirm-" + requestId(id);
          reply = pending.action === "ask_human" ? pending.question || pending.detail :
            approvalQuestion(pending.action, pending.detail || pending.action) + "\nReply yes or no.";
        }
      } else reply = "I’ll send the question here as soon as it’s ready.";
    }
    if (!focus && reservations.length > 1 && plainText && !number && resumeBooking.test(text.trim()) && new Set(reservations.map(t=>t.text)).size > 1) {
      const choices = reservations.slice(0,3);
      db.prepare("INSERT OR REPLACE INTO meta VALUES(?,?)").run(choiceKey,JSON.stringify(choices.map(t=>t.id)));
      reply = "Which reservation do you mean? " + choices.map(t=>"“"+messagePreview(t.text,80)+"”").join(" or ") + "?";
    }
    if ((resume || (focus?.decision && statusRequest.test(instruction))) && plainText && !reply && !number) {
      const pending = focus.decision && JSON.parse(focus.decision);
      const time = /\b(?:at|for) (\d{1,2}(?::\d{2})?(?: ?[ap]m)?)/i.exec(instruction)?.[1];
      if (resume && time && !(pending?.detail || pending?.question || "").toLowerCase().includes(time.toLowerCase())) {
        db.prepare("INSERT INTO commands(id,task,kind,text) VALUES(?,?,'steer',?)").run(id,focus.id,"Check the owner’s time preference for this same reservation: " + text + ". Confirm the final terms before booking.");
        reply = "I’ll check " + time + " for the same table.";
      } else if (pending) {
        replyKey = "decision:" + focus.id + ":" + pending.approval_id + ":confirm-" + requestId(id);
        reply = pending.action === "ask_human" ? pending.question || pending.detail :
          approvalQuestion(pending.action, pending.detail || pending.action) + "\nReply yes or no.";
      } else reply = summary(db, focus, false);
    }
    if (hosted && plainText && !reply && !number) {
      if (ownerYes && !quotedReceipt && Number.isFinite(messageTime) && messageTime<=Date.now()+5000) {
        const closed = db.prepare(`SELECT 1 FROM outbox o
          JOIN phone_delivery_times time ON time.id=o.id AND time.delivered<=?
          JOIN hosted_receipts receipt ON receipt.receipt=o.receipt AND receipt.state='delivered'
          JOIN inbox anchor ON anchor.id=substr(o.id,5) AND anchor.channel=o.channel AND anchor.reply=o.text
          JOIN hosted_inbound arrival ON anchor.id='linq:'||arrival.id
          WHERE o.channel=? AND o.id GLOB 'ack:linq:*' AND o.state IN ('delivered','read') AND o.text=?
            AND o.rowid=(SELECT max(later.rowid) FROM outbox later
              WHERE later.channel=o.channel AND later.state NOT IN ('cancelled','failed')
              AND NOT EXISTS (SELECT 1 FROM imessage_tapbacks a WHERE a.ack=later.id AND a.outcome!='rejected'))
            AND NOT EXISTS (SELECT 1 FROM outbox other JOIN phone_delivery_times at ON at.id=other.id
              WHERE other.channel=o.channel AND other.rowid<o.rowid AND at.delivered>=time.delivered)
            AND arrival.rowid<? AND ?=(SELECT max(rowid) FROM hosted_inbound)
            AND NOT EXISTS (SELECT 1 FROM hosted_inbound intervening
              LEFT JOIN inbox answer ON answer.id='linq:'||intervening.id AND answer.channel=o.channel
              WHERE intervening.rowid>arrival.rowid AND intervening.rowid<?
                AND (answer.reply IS NOT o.text OR lower(trim(answer.text)) NOT IN ('yes','yes.','yes!')))`)
          .get(messageTime,channel,closedCreativeBrowserReply,ownerYes.seq,ownerYes.seq,ownerYes.seq);
        if (closed) return respond(closedCreativeBrowserReply,true);
      }
      const approvals = sameChannel.filter(t => t.state === "waiting" && t.decision && JSON.parse(t.decision).action !== "ask_human");
      const selectKey = "imessage-approval-choices";
      const previous = db.prepare("DELETE FROM meta WHERE id=? RETURNING value").get(selectKey);
      const stored = previous && JSON.parse(previous.value);
      // Older pilots stored a map keyed by task number.
      const options = Array.isArray(stored) ? stored : Object.entries(stored || {});
      const ordinal = /^(?:the )?(first|second|third)(?: one)?[.!]?$/i.exec(instruction);
      const selected = ordinal ? options[["first","second","third"].indexOf(ordinal[1].toLowerCase())] :
        options.find(([task]) => String(task) === instruction);
      const selectedId = selected?.[1];
      const bookingFollowUp = /^(?:please )?(?:book|reserve) (?:it|that|the (?:table|reservation))(?: (?:please|man))?[.!]?$/i.test(instruction);
      let choices = bookingFollowUp ? approvals.filter(t => /\b(book|reserve|reservation|table)\b/i.test(t.text)) : approvals;
      // Repeated booking requests can leave identical navigation steps pending.
      // Offer the newest equivalent step; each confirmation still owns one approval.
      if (bookingFollowUp) {
        const seen = new Set();
        choices = choices.filter(t => {
          const p = JSON.parse(t.decision);
          const key = JSON.stringify([p.action, p.detail]);
          if (seen.has(key)) return false;
          seen.add(key);
          return true;
        });
      }
      if (selectedId || (choices.length && (bookingFollowUp || (binaryReply && !questions.length && !quotedReceipt)))) {
        const choice = selectedId ? choices.find(t => String(t.id) === String(selected[0]) && JSON.parse(t.decision).approval_id === selectedId) :
          choices.length === 1 ? choices[0] : null;
        if (choice) {
          const pending = JSON.parse(choice.decision);
          replyKey = "decision:" + choice.id + ":" + pending.approval_id + ":confirm-" + requestId(id);
          reply = approvalQuestion(pending.action, pending.detail || pending.action) + "\nReply yes or no.";
        } else if (selectedId) {
          reply = "That step has changed. Please reply directly to the latest question.";
        } else {
          const shown = choices.slice(0,3);
          const labels = shown.map((t,i) => ["First","Second","Third"][i] + " — " + approvalQuestion(JSON.parse(t.decision).action, JSON.parse(t.decision).detail || "").split("\n")[0]);
          reply = "Which step do you mean?\n" + labels.join("\n");
          db.prepare("INSERT OR REPLACE INTO meta VALUES(?,?)").run(selectKey, JSON.stringify(shown.map(t => [t.id, JSON.parse(t.decision).approval_id])));
        }
      }
    }
    const activeFileTarget = target && tasks.length === 1 && !target.decision;
    const inspectMedia = threaded && document && /^(?:video|audio|image)\//i.test(document.mime);
    if (document && threaded && !inspectMedia && !text.trim() && !activeFileTarget && !(target?.decision && JSON.parse(target.decision).action==="ask_human")) {
      reply = "I’ve got " + document.name + ".";
    } else if (!continuous && !delegatedResearchRequested && threaded && !target && questions.length>1 && !fresh && !reply) {
      reply = "Which conversation is this for? " + questions.slice(0,4).map(t=>"#"+t.id+" ("+t.text.slice(0,60)+")").join(" or ") + "?";
    } else if (reply) {
      // Already answered without starting another task.
    } else if (channel !== "voice" && /^\/?(?:files|resend files)$/i.test(instruction)) {
      const fileTask = target || db.prepare("SELECT * FROM tasks WHERE turn IS NOT NULL ORDER BY id DESC LIMIT 1").get();
      if (fileTask && fileTask.turn) {
        db.prepare("INSERT OR IGNORE INTO result_requests(id,task,channel) VALUES(?,?,?)").run(id,fileTask.id,channel);
        reply = threaded ? "I’ll look up those files." : "I’ll look up the files for #" + fileTask.id + ".";
      } else reply = "Which task? Send /files followed by its number.";
    } else if (/^list permissions[.!]?$/i.test(instruction)) {
      reply =
        db
          .prepare("SELECT * FROM grants ORDER BY rowid")
          .all()
          .map((g) => g.id + " " + g.detail)
          .join("\n") || "No saved action grants.";
    } else if (/^revoke [a-f0-9]+$/i.test(instruction)) {
      reply = db
        .prepare("DELETE FROM grants WHERE id=?")
        .run(instruction.split(" ")[1]).changes
        ? "Standing permission revoked."
        : "Unknown permission.";
    } else if (number && !target)
      reply = "I could not find task #" + number[1] + ".";
    else if (
      /^(send|reply|deliver)(?: the)?(?: result)? (?:on|by|via|to) (whatsapp|sms|imessage)[.!]?$/i.test(
        instruction,
      )
    ) {
      if (!target)
        reply = "Include the task number to change its reply channel.";
      else if (target.request.startsWith("scheduled-"))
        reply = "Change the saved schedule to choose a different delivery channel for future runs.";
      else {
        const channelName = instruction
          .toLowerCase()
          .match(/(whatsapp|sms|imessage)[.!]?$/)[1];
        db.prepare("UPDATE tasks SET channel=? WHERE id=?").run(
          channelName,
          target.id,
        );
        if (target.turn && !targetActive) {
          notice(db,"redirect:"+id,channelName,"#"+target.id+" "+target.progress);
          db.prepare("INSERT OR IGNORE INTO result_requests(id,task,channel) VALUES(?,?,?)").run(id,target.id,channelName);
        }
        reply =
          "I’ll send the result for #" +
          target.id +
          " via " +
          channelName +
          ".";
      }
    } else if (statusRequest.test(instruction) || (number && !instruction)) {
      const rows = target
        ? [target]
        : tasks.length
          ? tasks
          : db.prepare("SELECT * FROM tasks ORDER BY id DESC LIMIT 1").all();
      reply = rows.length
        ? rows
            .slice(0, 6)
            .map((t) => summary(db, t, !!number || rows.length > 1 || !phone))
            .join("\n")
        : "Nothing’s in progress yet.";
    } else {
      let waiting = target?.decision && JSON.parse(target.decision);
      const decision = /^(always approve|approve|deny)(?:\s|$)/i.exec(
        instruction,
      );
      const cancel = /^(cancel|stop)(?:\s+(it|that|task))?[.!]?$/i.test(
        instruction,
      );
      const executionRequested = continuous && !fresh && followupIntent?.execution;
      const recapRequested = continuous && !fresh && followupIntent?.researchRecap;
      const conversation = (continuous || delegatedResearchRequested) && plain && !fresh && !number && !decision && !cancel &&
        (!(delegatedResearchRequested || executionRequested || recapRequested) || !quotedReceipt || quotedWork) &&
        conversationFollowup(db,channel,instruction,quotedWork,followupIntent,selectedTopic?.work);
      const narrowedBatch = continuous && plain && !documents?.length && !fresh && !number && !quotedReceipt &&
        pendingReferenceNarrowing(db,channel,instruction);
      const changedVideo = continuous && plain && !documents?.length && !fresh && !number && !quotedReceipt &&
        pendingVideoGenerationChange(db,channel,instruction);
      const approvalCorrection = narrowedBatch || changedVideo;
      const quotedSource = topicChoice?.reason === "named-draft" && topicChoice.sourceReference?.quoted;
      let topic = motionDraft || motionFollowup ? topicChoice : continuous && (plain || topicChoice) && !sideQuestion && !number && !decision && !cancel &&
        !conversation?.delegatedResearch && !conversation?.execution &&
        !binaryReply && (!quotedReceipt || quotedSource) && !workspaceTask && !approvalCorrection && !reservationRequest.test(instruction) ? topicChoice : null;
      const recordResumedTopic = (task, work, reason) => {
        if (!work) return;
        const existing = db.prepare("SELECT label FROM personal_topics WHERE work=?").get(work);
        if (existing) recordTopic(db,{id,channel},task.id,work,{...existing,reason},task.session);
      };
      const retryGo = executionRequested === "go" && /^go[.!]*$/i.test(followupIntent.action) &&
        !conversation?.execution && !conversation?.assent && !conversation?.topicChoices?.length && !conversation?.videoHold;
      const retryCorrection = followupIntent?.retryCorrection || retryGo;
      const correctionAnswer = /^(?:yes(?: please)?|no(?: thanks)?)[.!?]*$/i.test(instruction) && (quotedReceipt || !target?.decision);
      if (hosted && continuous && !spoken && plain && !documents?.length && !fresh && !number && !sideQuestion &&
          !workspaceTask && (retryCorrection || correctionAnswer)) {
        const named = followupIntent?.topic && namedFollowupWork(db,channel,followupIntent.topic);
        const quotedProject = quotedWork && workRun(db,quotedWork.id)?.id;
        const scope = quotedReceipt ? quotedProject : followupIntent?.topic ? named?.work : projectFocus(db,channel);
        if (retryCorrection && followupIntent?.topic && (!named?.work || quotedProject && named.work !== quotedProject)) {
          return respond("Which carousel should I retry? Reply to its last update or give me the exact project name.");
        }
        const retry = carouselCorrectionRetry(db,{id,request:requestId(id),work:scope,quoted:quotedWork,receipt:quotedReceipt,
          ownerQuote:!!originalRequest && quotedWork?.request === originalRequest,latestOnly:retryGo && !quotedReceipt,messageTime});
        if (retry?.message) return respond(retry.message);
        if (retry?.failed) {
          if (!retryCorrection) return respond("That carousel still needs a correction. Say “Try again” to continue it.");
          const {failed} = retry;
          const child = Number(db.prepare("INSERT INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
            .run(requestId(id),failed.text,channel,failed.session).lastInsertRowid);
          bindCarouselCorrectionRetry(db,child,failed);
          linkTopicTurn(db,child,scope,failed.text);
          recordResumedTopic({id:child,session:failed.session},scope,"carousel-correction-retry");
          return respond("I’ll retry the same carousel correction using the saved slides.");
        }
      }
      if (conversation?.topicChoices?.length) {
        const choices = conversation.topicChoices;
        db.prepare("INSERT INTO personal_topic_choices(message,channel,action,options) VALUES(?,?,?,?)")
          .run(id,channel,followupIntent.action,JSON.stringify(choices));
        const question = executionRequested === "go" ? "Which plan should I continue?" :
          executionRequested === "final-slides" ? "Which slides should I send?" : "Which topic did you mean?";
        return respond(question + " " + choices.map((choice,index)=>`${index + 1}. ${messagePreview(choice.label,65)}`).join("  ") +
          " Reply with the project name or its position.");
      }
      if (delegatedResearchRequested && !conversation?.delegatedResearch)
        return respond("Which topic should I research with subagents?");
      if (conversation?.videoHold) {
        const {task:videoTask,received} = conversation.videoHold;
        recordResumedTopic(videoTask,workRun(db,videoTask.id)?.id,"video-reference");
        return respond(received ? "I have the clip and I’m continuing the saved video request." :
          "Your video request is still open. Use the upload link I sent or reply to that message with the clip.");
      }
      if (executionRequested && !conversation?.execution && !conversation?.assent)
        return respond(executionRequested === "final-slides" ? "Which slides should I send? Name the project or reply to its result." : "Which plan should I continue?");
      if (recapRequested) {
        if (!conversation?.researchRecap) return respond(followupIntent.topic ?
          "I couldn’t find a saved research result for that topic. Reply to its research message if you have it." :
          "Which research do you mean? Name the topic or reply to its research message.");
        const {task:research,text:findings} = conversation;
        recordResumedTopic(research,research.work,"research-recap");
        return respond(findings || (["queued","working","success"].includes(research.state) ?
          "I’ll send the research findings here as soon as they’re ready." : summary(db,research,false)));
      }
      const referent = continuous && !fresh && !number && !quotedWork &&
        deliveredFollowup(db,channel,instruction);
      const preservesSavedVisuals = continuous && deferredVisualPlan(instruction)?.preservesSavedVisuals;
      if (topic && referent && revisesVisual(instruction)) {
        const priorWork = workRun(db,referent.id)?.id;
        const focusedWork = db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
        if (priorWork !== undefined && ((topic.work === priorWork && !preservesSavedVisuals) ||
            (topic.reason === "new" && focusedWork === priorWork))) {
          // Preserve the active delivered media as the revision's source.
          topic = null;
        }
      }
      let kind = decision
        ? "approval"
        : cancel
          ? "cancel"
          : waiting?.action === "ask_human"
            ? "answer"
            : number || conversational || correction.test(instruction)
              ? "steer"
              : "new";
      const savedReadRevision = topic?.work && revisesConnectorRead.test(instruction) && db.prepare(`
        SELECT current.* FROM personal_work w JOIN tasks current ON current.id=w.current_task
        WHERE w.id=? AND EXISTS (
          SELECT 1 FROM personal_work_runs run JOIN personal_connection_waits r ON r.task=run.task
          JOIN tasks pending ON pending.id=r.task
          LEFT JOIN tasks resumed ON resumed.id=r.continuation
          WHERE run.work=w.id AND run.revision=w.revision AND r.retired=0
            AND pending.state IN ('unverified','failed')
            AND (r.continuation IS NULL OR resumed.state IN ('queued','working','waiting')))`).get(topic.work);
      let revisionOf = savedReadRevision || null;
      let revisionSource = null;
      let researchWork = null;
      let plannedWork = null;
      const isCorrection = !!approvalCorrection || correctsWork.test(instruction) || artifactCorrection.test(instruction) || !!referent || (!!conversation && revisesAnswer.test(instruction) && !/^how\b/i.test(instruction));
      const isFollowUp = !topic && (continuous || conversation?.delegatedResearch) && !fresh && !decision && !cancel && !sideQuestion &&
        (conversation || followsWork.test(instruction) || isCorrection ||
          quotedWork && !!instruction || number && kind === "steer");
      if (isFollowUp && (!binaryReply || conversation)) {
        if (artifactCorrection.test(instruction) && !quotedWork && !number && !referent)
          return respond("Which file or page should I fix?");
        const selection = approvalCorrection ? {task:approvalCorrection} : conversation?.plan ? conversation : number ? {task:target} : quotedWork ? {task:quotedWork}
          : conversation || (referent ? {task:referent} : chooseTask(candidates,instruction));
        if (selection.choices) return respond("Which one should I update? " + selection.choices.map(t =>
          "#" + t.id + " " + messagePreview(workRun(db,t.id)?.objective || t.text,55)).join(" or ") + "?");
        const selectedWork = selection.task && workRun(db,selection.task.id);
        const current = selectedWork && selectedWork.current_task !== selection.task.id
          ? db.prepare("SELECT * FROM tasks WHERE id=?").get(selectedWork.current_task)
          : selection.task;
        if (conversation?.execution && current?.channel === channel) {
          // A side answer can advance the conversation while its revision is still executing.
          const origin = selectedWork && db.prepare(`SELECT t.* FROM tasks t
            WHERE t.id=(SELECT min(task) FROM personal_work_runs WHERE work=? AND revision=?)
              AND t.channel=? AND t.state IN ('queued','working','waiting')`)
            .get(selectedWork.id,selectedWork.revision,channel);
          const planRun = conversation.plan?.execution && db.prepare("SELECT * FROM tasks WHERE id=?").get(conversation.plan.execution);
          let underway = planRun || (conversation.plan?.confirmed ? null : conversation.plan) || origin || current;
          if (conversation.execution === "final-slides") {
            const saved = savedFinalSlides(db,current,selectedWork);
            let recovery;
            if (hosted && !spoken && !followupIntent?.implicitSlides && selectedWork) {
              const scopedWork = quotedWork || followupIntent?.topic ? selectedWork.id : selectedTopic?.work ??
                db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
              if (scopedWork === selectedWork.id)
                recovery = recoverableFinalSlides(db,current,selectedWork,selection.task.session,id);
            }
            const repair = recovery && (!saved || recovery.id > saved.id);
            const slides = repair ? recovery : saved;
            if (slides) {
              const pending = pendingFinalSlides(db,slides,selectedWork) ||
                (repair && underway.id>slides.id && ["queued","working","waiting"].includes(underway.state) ? underway : null);
              if (pending) {
                underway = pending;
              } else {
                if (!repair && !slides.complete) return respond("I found the saved final slides, but some of the files are missing.");
                db.prepare("INSERT OR IGNORE INTO result_requests(id,task,channel) VALUES(?,?,?)").run(id,slides.id,channel);
                db.prepare("INSERT INTO result_request_scopes VALUES(?,'final-slides',NULL)").run(id);
                recordResumedTopic(slides,selectedWork?.id,"execution-followup");
                return respond(repair ? "I’ll check the saved carousel files before sending the slides." :
                  "I’ll send the saved final slides here.",true);
              }
            }
          }
          if (underway.state === "waiting" && JSON.parse(underway.decision || "null")?.action === "ask_human") {
            recordResumedTopic(underway,selectedWork?.id,"execution-followup");
            return respond(conversation.execution === "final-slides"
              ? "I’ll finish and send the slides here once the reference requested above arrives."
              : "I’ll continue the same task once I have the information requested above. Your progress is saved.");
          }
          if (["queued","working"].includes(underway.state)) {
            recordResumedTopic(underway,selectedWork?.id,"execution-followup");
            return respond("I’m already working on the same task. I’ll send the result here.");
          }
          if (pendingReferenceSet(underway)) {
            recordResumedTopic(underway,selectedWork?.id,"execution-followup");
            return referenceStatus(underway);
          }
          if (underway.decision) return respond(summary(db,underway,false));
          if (conversation.plan?.execution) {
            recordResumedTopic(underway,selectedWork?.id,"execution-followup");
            return respond(summary(db,underway,false));
          }
          if (conversation.plan && !conversation.plan.confirmed) {
            return respond(["success","unverified"].includes(conversation.plan.state)
              ? "I’m still sending the latest plan confirmation. Say Go once it arrives."
              : "That plan is no longer pending. Tell me what you’d like me to pick up.");
          }
        }
        if (current?.decision && (!isCorrection || current.channel !== channel)) {
          // A conversational "go ahead" never authorizes a pending action.
          return respond(summary(db,current,false));
        }
        // Vendor and booking tasks already have an exact errand and approval history.
        // Steer that existing run in place, using the established booking controls.
        if (current && reservationRequest.test(selectedWork?.objective || current.text) &&
          ["queued","working","waiting"].includes(current.state) && correctsWork.test(instruction)) {
          target = current;
          db.prepare("INSERT INTO commands(id,task,kind,text,decision) VALUES(?,?,'booking_time',?,?)")
            .run(id,current.id,instruction,current.decision);
          bindIncomingFiles(db,current.id,id);
          return respond("I’ll update the time and keep the other details.", true);
        }
        if (current && conversation?.delegatedResearch && selectedWork && current.channel === channel &&
            !current.decision && ["queued","working"].includes(current.state)) {
          if (current.text.trim().toLowerCase() === followupIntent.action.trim().toLowerCase()) {
            recordResumedTopic(current,selectedWork.id,"delegated-research");
            return respond("I’m already working on that research. I’ll send the findings here.");
          }
          revisionOf = current;
          researchWork = selectedWork.id;
          kind = "new";
        } else if (current && (isCorrection || !current.decision && current.state !== "working")) {
          revisionOf = current;
          // A later plan can use the same work without replacing already
          // delivered creative assets, such as a finished carousel.
          if (selectedWork && (preservesSavedVisuals || conversation?.plan &&
              conversation.plan.id !== selectedWork.id && !awaitsVisualApproval(selectedWork.objective)))
            plannedWork = selectedWork.id;
          if (conversation?.delegatedResearch && ["success","unverified"].includes(current.state))
            researchWork = selectedWork?.id ?? null;
          const quotedImage = !number && quotedWork?.quotedImage;
          const quotedVideo = !number && quotedWork?.quotedVideo;
          if ((number || quotedWork) && (revisesVisual(instruction) ||
              (quotedImage && !conversation && revisesVisual(instruction,"image")) ||
              ((quotedVideo || quotedImage) && revisesVideo(instruction)))) {
            revisionSource = {id:selection.task.id,
              file:quotedVideo || (quotedImage && !requestsVisualSet.test(instruction) ? quotedImage : null)};
          }
          kind = "new";
        } else if (current && conversation?.delegatedResearch) {
          target = current;
          waiting = null;
          kind = "steer";
        } else if (current) {
          return respond(summary(db,current,false));
        }
      }
      if (continuous && !isFollowUp && !number && !binaryReply && kind === "answer" && !quotedWork &&
          (/^(?:what|which|who|when|why|how|can|could|do|does|is|are)\b.*\?$/i.test(instruction)
           || /^(?:(?:can|could|would) you |please )*(?:research|create|write|make|find|prepare|plan|compare|book|schedule|reserve)\b/i.test(instruction))) kind = "new";
      if (topic || explicitInstagramCaptionEdit) kind = "new";
      const continueSession = !continuous && !conversation?.delegatedResearch && kind === "steer" && target?.session && !targetActive;
      const newHostedErrand = (threaded && reservationRequest.test(instruction)) ||
        (hosted && /^(?:(?:can|could) you |please )?(?:book|reserve|find|arrange|schedule)\b/i.test(instruction));
      if (sideQuestion && !number) kind = "new";
      else if (fresh || continueSession || (threaded && kind === "steer" && !target && !tasks.length)) {
        kind = "new";
      } else if (!continuous && threaded && kind === "new" && !revisionOf && tasks.length === 1 && targetActive && !target.decision && !number && !newHostedErrand) {
        kind = "steer";
      }
      if (kind !== "new") {
        if (!target)
          reply = tasks.length
            ? "Which task? Include its number and your instruction. " +
              tasks
                .slice(0, 6)
                .map((t) => "#" + t.id)
                .join(", ")
            : "There is no active task for that update.";
        else if (
          kind === "approval" &&
          (!waiting ||
            waiting.action === "ask_human" ||
            !number ||
            instruction.toLowerCase() !==
              decision[1].toLowerCase() +
                " " +
                waiting.approval_id.toLowerCase())
        )
          reply =
            "Use the approval ID and task number from the current approval request.";
        else if (!allTasks.some(task => task.id === target.id))
          reply = summary(db, target);
        else {
          db.prepare(
            "INSERT INTO commands(id,task,kind,text,decision) VALUES(?,?,?,?,?)",
          ).run(
            id,
            target.id,
            kind,
            instruction || (document ? "Here’s the file I mentioned." : ""),
            waiting ? target.decision : null,
          );
          if (phone && target.channel === channel) quiet = true;
          if (threaded && ["answer","steer"].includes(kind)) {
            bindIncomingFiles(db,target.id,id);
            quiet = true;
          }
          reply =
            "Received your " +
            {
              steer: "update",
              cancel: "cancellation request",
              approval: "decision",
              answer: "answer",
            }[kind] +
            " for #" +
            target.id +
            ".";
        }
      } else {
        let prompt = (threaded ? text.replace(/^\/new(?:\s+|$)/i, "") : text).trim();
        if (!prompt) {
          if (inspectMedia) prompt = "Briefly describe what you can verify from the attached media. Mention speech only if it is intelligible.";
          else if (document) prompt = "Please read the attached file.";
          else prompt = media ? "Voice note" : "Start a new conversation.";
        }
        let session = null;
        let isolatedMotion = false;
        if (topic?.work) {
          session = topicSession(db,topic.work) ||
            db.prepare("SELECT t.session FROM tasks t JOIN personal_work_runs r ON r.task=t.id WHERE r.work=? AND t.session IS NOT NULL ORDER BY t.id LIMIT 1").get(topic.work)?.session || null;
          if (topic.reason === "named-draft") {
            prompt += "\n\nMatched saved Instagram item (" + topic.draft.state + "): " + topic.draft.review;
            if (topic.sourceReference) prompt += "\nEarlier Instagram reference for this request: " + topic.sourceReference.url;
          }
          if (motionDraft) {
            // An existing owner question owns its original native turn. Run
            // this independent video within the same project without taking it over.
            isolatedMotion = !!db.prepare(`SELECT 1 FROM tasks WHERE session=? AND state='waiting' AND decision IS NOT NULL LIMIT 1`).get(session);
            if (isolatedMotion) session = null;
          }
          if (motionFollowup) {
            const running = ["working","waiting"].includes(motionFollowup.target.state);
            isolatedMotion = !!motionFollowup.pin.isolated || running;
            session = running ? null : motionFollowup.target.session || session;
          }
        } else if (sideQuestion && !number) {
          session = db.prepare("SELECT t.session FROM reservation_questions q JOIN tasks t ON t.id=q.task WHERE q.reservation=? AND t.state='success' ORDER BY t.id DESC LIMIT 1").get(focus.id)?.session || null;
        } else if (revisionOf) {
          session = revisionOf.session;
          prompt = conversation?.delegatedResearch ? followupIntent.action : instruction;
          if (conversation?.execution === "go")
            prompt = "Go ahead and carry out the plan we just agreed on, using the work already saved in this conversation.";
          else if (conversation?.execution === "final-slides")
            prompt = "Finish the agreed slides using the work already saved in this conversation, then send the final files here.";
        } else if (reuseWorkspaceSession && !continuous) {
          session = recent.session;
        } else if (!continuous && !fresh && !newHostedErrand && (continueSession || resumeRecent || (threaded && !tasks.length && !number))) {
          session = target?.session || null;
        }
        const row = db
          .prepare(
            "INSERT INTO tasks(request,text,channel,media,session) VALUES(?,?,?,?,?)",
          )
          .run(
            requestId(id), prompt,
            channel === "voice" ? "sms" : channel,
            media || null,
            session,
          );
        if (continuous && !sideQuestion) {
          const task = Number(row.lastInsertRowid);
          if (motionDraft) {
            const brief = boundDelivery && individual ? `${instruction}\nUse slide ${boundDelivery.position} of this carousel.` : instruction;
            bindDraftMotion(db,task,motionDraft,brief,isolatedMotion);
          }
          else if (motionFollowup) continueDraftMotion(db,task,motionFollowup,instruction,isolatedMotion);
          const existingWork = savedReadRevision ? null : topic?.work ?? researchWork ?? plannedWork;
          const work = existingWork ? linkTopicTurn(db,task,existingWork,prompt)
            : linkWork(db,task,prompt,revisionOf,revisionOf ? instruction : null,revisionSource);
          if (motionDraft || motionFollowup) {
            const source = motionDraft ? {id:motionDraft.sourceTask,session:motionDraft.session} : motionFollowup.target;
            db.prepare(`INSERT OR IGNORE INTO task_routes(task,host)
              SELECT ?,route.host FROM task_routes route JOIN tasks prior ON prior.id=route.task
              WHERE prior.id=? OR prior.session=? ORDER BY (prior.id=?) DESC,prior.id DESC LIMIT 1`)
              .run(task,source.id,source.session,source.id);
          }
          if (conversation?.plan) bindVisualPlan(db,task,conversation.plan.id);
          if (topic) recordTopic(db,{id,channel},task,work,topic,session);
          else if (conversation?.delegatedResearch || conversation?.execution)
            recordResumedTopic({id:task,session},work,conversation.execution ? "execution-followup" : "delegated-research");
          learnPreference(db,work,instruction);
        }
        if (sideQuestion && !number) {
          db.prepare("INSERT INTO reservation_questions VALUES(?,?)").run(row.lastInsertRowid,focus.id);
          if (budgetAnswer) db.prepare("INSERT INTO commands(id,task,kind,text) VALUES(?,?,'steer',?)").run("budget:"+id,focus.id,"The owner gave this budget for the table: " + text.trim());
        } else if (threaded && reservationRequest.test(prompt)) {
          db.prepare("INSERT OR REPLACE INTO meta VALUES(?,?)").run(focusKey,String(row.lastInsertRowid));
        }
        if (threaded) bindIncomingFiles(db,row.lastInsertRowid);
        const finalOnly = continuous && readPreferences(db).some(p => p.key === "updates" && p.value === "final only");
        quiet = finalOnly;
        slowAck = phone && !spoken && !finalOnly;
        const learning = /\b(?:start with|teach me|help me study|help me learn)\b/i.test(prompt);
        const useEmoji = learning && !db.prepare("SELECT 1 FROM meta WHERE id=?").get(emojiSetting) && !/\b(?:no|without) emojis?\b/i.test(prompt);
        reply = narrowedBatch ? "I’ll replace the old approval with the shorter file list."
          : changedVideo ? "I’ll close the earlier video approval and use your latest instructions." : slowAck
          ? (learning ? "Let’s take it step by step." + (useEmoji ? " 👋" : "") : (reservationRequest.test(prompt) ? "I’ll check table availability." : "I’m on it."))
          : "Received your request (#" + row.lastInsertRowid + ").";
        if (slowAck) {
          const now = Date.now();
          db.prepare(
            "INSERT INTO outbox(id,channel,text,state,created,retry) VALUES(?,?,?,'scheduled',?,?)",
          ).run(
            "task-ack:" + row.lastInsertRowid,
            channel,
            reply,
            now,
            now + 2000,
          );
        }
      }
    }
    db.prepare("INSERT INTO inbox VALUES(?,?,?,?)").run(
      id,
      channel,
      incomingText,
      reply,
    );
    if (!spoken && !slowAck && !quiet) notice(db, replyKey, channel, reply);
    return reply;
  });
}

export function watch(db, id, instruction, due, interval, channel) {
  if (
    !instruction?.trim() ||
    !Number.isSafeInteger(due) ||
    !Number.isSafeInteger(interval) ||
    interval < 0 ||
    (interval && interval < 60000)
  )
    throw Error("Invalid watch");
  db.prepare("INSERT OR IGNORE INTO watches VALUES(?,?,?,?,?)").run(
    id,
    instruction,
    due,
    interval,
    channel,
  );
}

export function runDue(db, now = Date.now()) {
  for (const row of db
    .prepare("SELECT * FROM watches WHERE due<=? AND interval_ms=0 ORDER BY due LIMIT 16")
    .all(now)) {
    const key = "watch:" + row.id + ":" + row.due;
    atomic(db, () => {
      const current = db.prepare("SELECT due FROM watches WHERE id=?").get(row.id);
      if (current?.due !== row.due) return;
      const sourced = /^source:[a-f0-9]{64}$/.test(row.id);
      const source = sourced
        ? db.prepare("SELECT session,notification_text FROM source_reminders WHERE id=? AND due=? AND coalesce(cancelled,0)=0").get(row.id,row.due)
        : null;
      if (sourced && !source) {
        db.prepare("DELETE FROM watches WHERE id=?").run(row.id);
        return;
      }
      if (source) {
        // A newer revision can return to an earlier due time. Only a
        // retired notice with no prior handoff may reuse the original key.
        db.prepare(`DELETE FROM outbox WHERE (id=? OR id GLOB ?)
          AND state='cancelled' AND receipt IS NULL AND NOT EXISTS (
            SELECT 1 FROM outbox claimed WHERE (claimed.id=? OR claimed.id GLOB ?)
            AND (claimed.receipt IS NOT NULL OR claimed.state IN ('sending','uncertain','sent','delivered','read'))
          )`).run(key,key + ":*",key,key + ":*");
      }
      if (source?.notification_text) {
        notice(db, key, row.channel, source.notification_text);
      } else {
        const ownerTask = continuityEnabled(db,row.channel) ? Number(/^task:(\d+):/.exec(row.id)?.[1]) : null;
        const work = ownerTask && workRun(db,ownerTask);
        if (!work || work.revision === work.run_revision) {
          const reminder = /^(?:please )?remind (?:me|the (?:owner|user)) (to|that)\s+([\s\S]+)$/i.exec(row.instruction.trim());
          if (reminder) {
            notice(db, key, row.channel, `Reminder ${reminder[1].toLowerCase()} ${reminder[2]}`);
          } else {
            const origin = work && db.prepare("SELECT session FROM tasks WHERE id=? AND channel=?")
              .get(ownerTask,row.channel);
            const queued = db.prepare(
              "INSERT OR IGNORE INTO tasks(request,text,channel,session) VALUES(?,?,?,?)",
            ).run(
              "watch-" + createHash("sha256").update(key).digest("hex").slice(0, 24),
              row.instruction,row.channel,source?.session || origin?.session || null,
            );
            if (work && queued.changes) {
              const task = Number(queued.lastInsertRowid);
              linkScheduledWork(db,task,ownerTask);
              if (origin?.session) db.prepare(`INSERT OR IGNORE INTO task_routes(task,host)
                SELECT ?,host FROM task_routes WHERE task=?`).run(task,ownerTask);
            }
          }
        }
      }
      db.prepare("DELETE FROM watches WHERE id=?").run(row.id);
    });
  }
}

// One digest per owner-local day. A restart after the scheduled hour catches up.
export function flushDigest(db, zone, hour, now = new Date()) {
  const parts = zonedInstantParts(now,zone,{
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    hourCycle: "h23",
  });
  const field = (k) => parts.find((p) => p.type === k).value;
  if (Number(field("hour")) < hour) return;
  const day = [field("year"), field("month"), field("day")].join("-");
  for (const { channel, watch, stop_at } of db
    .prepare(`SELECT DISTINCT d.channel, m.watch, r.stop_at FROM digest d
      LEFT JOIN monitor_digest m ON m.id=d.id LEFT JOIN monitor_rules r ON r.watch=m.watch
      WHERE m.watch IS NULL OR (r.status='active' AND (r.stop_at IS NULL OR r.stop_at>?))`)
    .all(now.valueOf())) {
    atomic(db, () => {
      const key = watch ? "monitor-digest:" + day + ":" + channel + ":" + watch : "digest:" + day + ":" + channel;
      if (db.prepare("SELECT 1 FROM outbox WHERE id=?").get(key)) return;
      const rows = db
        .prepare(
          `SELECT d.* FROM digest d LEFT JOIN monitor_digest m ON m.id=d.id
          WHERE d.channel=? AND m.watch IS ? ORDER BY d.created LIMIT ?`,
        )
        .all(channel, watch, watch ? 5 : 24);
      const summary = rows.map((r) => "• " + r.note).join("\n");
      if (watch) monitorNotice(db, key, channel, summary, watch, stop_at);
      else notice(db, key, channel, summary);
      for (const r of rows) {
        db.prepare("DELETE FROM digest WHERE id=?").run(r.id);
        if (watch) db.prepare("DELETE FROM monitor_digest WHERE id=?").run(r.id);
      }
    });
  }
}
