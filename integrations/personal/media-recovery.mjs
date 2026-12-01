import { createHash, randomUUID } from "node:crypto";
import { atomic, requestId } from "./assistant.mjs";
import { linkTopicTurn, workRun } from "./continuity.mjs";
import { mediaLimit } from "./message-media.mjs";
import { verifyVideoFiles } from "./video-verification.mjs";

const videoMention = /\b(?:videos?|clips?|mp4s?|mov|m4v|webm)\b/i;
const missingVideo = /\b(?:(?:can[’']t|couldn[’']t|don[’']t|didn[’']t|cannot|could not|do not|did not) (?:see|find|receive|locate|have|access) (?:(?:any|the|your|a|an|original|source|uploaded|attached|requested) ){0,4}(?:video|clip|file|attachment)\b(?! (?:generator|editor|tool|provider))|please (?:re[ -]?)?(?:attach|upload|send)\b|(?:video|clip|file|attachment) (?:hasn[’']t arrived|didn[’']t (?:arrive|come through)|wasn[’']t attached)|no (?:video|clip|file|attachment) (?:arrived|was attached|came through))/i;
const uploadQuestion = /\b(?:(?:can|could|would) you|please) (?:re[ -]?)?(?:attach|upload|send)\b/i;
const mimes = {mp4:"video/mp4",mov:"video/quicktime",m4v:"video/x-m4v",webm:"video/webm"};
const uploadTypes = new Set([...Object.values(mimes),"application/octet-stream"]);
const tokenFormat = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
const error = (message,status) => Object.assign(Error(message),{status});
const fileId = token => "reference-upload:" + token;

const hexDigest = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
export const videoGenerationLimitNotice = status => status === 402
  ? "Gemini reported that the connected project’s prepaid credits are depleted."
  : "Gemini reported a quota or rate limit for this video.";

export function recordVideoGenerationLimit(db,task,turn,events) {
  for (const event of events) {
    const card = event.tool_card;
    if (event.kind !== "tool_card" || event.turn_id !== turn || card?.name !== "generate_video" ||
        card.status !== "done" || typeof card.result_preview !== "string" || card.result_preview.length > 4096) continue;
    let result;
    try { result = JSON.parse(card.result_preview); } catch { continue; }
    if (result?.ok === false && [402,429].includes(result.status) && hexDigest(result.arguments_sha256) &&
        Array.isArray(result.reference_sha256) && result.reference_sha256.length > 0 &&
        result.reference_sha256.length <= 3 && result.reference_sha256.every(hexDigest)) {
      db.prepare("INSERT INTO personal_video_generation_limits VALUES(?,?,?) ON CONFLICT(task) DO UPDATE SET turn=excluded.turn,status=excluded.status")
        .run(task,turn,result.status);
      break;
    }
  }
  return db.prepare("SELECT status FROM personal_video_generation_limits WHERE task=? AND turn=?").get(task,turn)?.status;
}

export function holdVideoReference(db,task,context,report,origin,approval,generationLimit) {
  const asksForClip = (missingVideo.test(report) || approval && uploadQuestion.test(report)) &&
    (videoMention.test(report) || /\b(?:files?|attachments?)\b/i.test(report));
  if (task.channel !== "imessage" || !task.session || !videoMention.test(context) ||
      (!asksForClip && (!generationLimit || approval)) ||
      db.prepare("SELECT 1 FROM incoming_files WHERE task=? AND mime LIKE 'video/%'").get(task.id)) return null;
  db.prepare("INSERT OR IGNORE INTO personal_media_recovery(task,token,approval) VALUES(?,?,?)")
    .run(task.id,randomUUID(),approval ?? null);
  const hold = db.prepare("SELECT token,approval,digest FROM personal_media_recovery WHERE task=?").get(task.id);
  if (hold.digest || hold.approval !== (approval ?? null)) return null;
  const url = origin + "/personal/#reference=" + hold.token;
  if (generationLimit) return videoGenerationLimitNotice(generationLimit) +
    " I’ve saved your scene and instructions. Upload footage of the requested movement here or reply with the clip.\n" + url;
  return "I’m missing the video for this request. I’ve saved your instructions. Upload the clip here or reply to this message with the video.\n" + url;
}

function findReference(db,token) {
  if (typeof token !== "string" || !tokenFormat.test(token)) throw error("This upload is unavailable.",404);
  const row = db.prepare(`SELECT r.*,t.text,t.state,t.channel,t.session,t.turn,t.decision
    FROM personal_media_recovery r JOIN tasks t ON t.id=r.task WHERE r.token=? AND t.channel='imessage'`).get(token);
  if (!row) throw error("This upload is unavailable.",404);
  const work = workRun(db,row.task);
  if (!row.session || row.state === "cancelled" || work && work.revision !== work.run_revision)
    throw error("That request has changed. Open the upload link for the current request.",409);
  if (!row.digest && !["unverified","failed"].includes(row.state)) {
    const decision = row.decision && JSON.parse(row.decision);
    if (row.state !== "waiting" || !row.approval || decision?.action !== "ask_human" || decision.approval_id !== row.approval)
      throw error("That request is no longer waiting for this clip.",409);
  }
  return row;
}

export function videoReferenceStatus(db,token) {
  const row = findReference(db,token);
  return {state:row.digest ? "received" : "waiting",request:row.text.slice(0,360)};
}

export function quotedVideoReference(db,receipt) {
  if (!receipt || typeof receipt !== "string") return null;
  return db.prepare(`SELECT r.token FROM personal_media_recovery r JOIN outbox o
    ON o.id=CASE WHEN r.approval IS NULL THEN 'result:'||r.task ELSE 'decision:'||r.task||':'||r.approval END
    WHERE o.channel='imessage' AND o.receipt=? AND o.state IN ('sent','delivered','read')`).get(receipt)?.token;
}

function queueContinuation(db,row) {
  const request = requestId(fileId(row.token));
  db.prepare("INSERT OR IGNORE INTO tasks(request,text,channel,session) VALUES(?,?,?,?)")
    .run(request,row.text,row.channel,row.session);
  const child = db.prepare("SELECT id FROM tasks WHERE request=?").get(request).id;
  const work = workRun(db,row.task);
  if (work) linkTopicTurn(db,child,work.id,row.text);
  db.prepare("INSERT OR IGNORE INTO task_routes SELECT ?,host FROM task_routes WHERE task=?").run(child,row.task);
  db.prepare("INSERT OR IGNORE INTO personal_revision_sources SELECT ?,source FROM personal_revision_sources WHERE task=?").run(child,row.task);
  db.prepare("INSERT OR IGNORE INTO personal_revision_images SELECT ?,file FROM personal_revision_images WHERE task=?").run(child,row.task);
  db.prepare("UPDATE incoming_files SET task=?,command=NULL WHERE id=?").run(child,fileId(row.token));
  db.prepare("UPDATE personal_media_recovery SET continuation=? WHERE task=?").run(child,row.task);
}

export function recoverClosedVideoQuestion(db,task,command) {
  const row = db.prepare("SELECT * FROM personal_media_recovery WHERE task=? AND digest IS NOT NULL AND continuation IS NULL")
    .get(task.id);
  if (!row || !row.approval || command !== fileId(row.token) || !["unverified","failed"].includes(task.state)) return false;
  queueContinuation(db,{...task,...row});
  return true;
}

export async function submitVideoReference(db,token,file) {
  const row = findReference(db,token);
  const suffix = /\.([a-z0-9]+)$/i.exec(file.name)?.[1].toLowerCase();
  if (!Object.hasOwn(mimes,suffix) || !uploadTypes.has(file.mime) ||
      !file.bytes?.length || file.bytes.length > mediaLimit) throw error("Choose an MP4, MOV, M4V or WebM video up to 16 MiB.",400);
  const digest = createHash("sha256").update(file.bytes).digest("hex");
  if (!row.digest) {
    const video = {...file,mime:mimes[suffix]};
    await verifyVideoFiles([video],{sampleFrames:2});
    if (!video.videoVerified) throw error("Choose a video that opens and plays on your device.",400);
  }
  return atomic(db, () => {
    const current = findReference(db,token);
    if (current.digest) {
      if (current.digest !== digest) throw error("A different clip was already received for this request.",409);
      return {received:true};
    }
    const pending = current.state === "waiting";
    const id = fileId(token);
    db.prepare("INSERT INTO incoming_files(id,name,mime,bytes,task,command) VALUES(?,?,?,?,?,?)")
      .run(id,file.name,mimes[suffix],file.bytes,current.task,pending ? id : null);
    db.prepare("UPDATE personal_media_recovery SET digest=? WHERE token=?").run(digest,token);
    if (pending) {
      db.prepare("INSERT INTO commands(id,task,kind,text,decision) VALUES(?,?,'answer',?,?)")
        .run(id,current.task,"Here is the owner’s video. Use this exact clip and continue the original request.",current.decision);
      db.prepare("UPDATE tasks SET retry=0 WHERE id=?").run(current.task);
    } else queueContinuation(db,current);
    return {received:true};
  });
}
