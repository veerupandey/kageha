import { createHash } from "node:crypto";
import { mediaLimit } from "./message-media.mjs";

// Files sent by the owner in the paired conversation.
export function initIncomingFiles(db) {
  db.exec(`CREATE TABLE IF NOT EXISTS incoming_files(
    id TEXT PRIMARY KEY, name TEXT NOT NULL, mime TEXT NOT NULL, bytes BLOB NOT NULL,
    task INTEGER, command TEXT, session TEXT, path TEXT)`);
}

export function bindIncomingFiles(db, task, command = null) {
  db.prepare(`UPDATE incoming_files SET task=?,command=? WHERE id IN (
    SELECT id FROM incoming_files WHERE task IS NULL AND command IS NULL AND (
      session IS NULL OR session=(SELECT session FROM tasks WHERE id=?)
    ) ORDER BY rowid LIMIT 8)`).run(task, command, task);
}

export async function uploadIncomingFiles(db, task, session, api, command = null) {
  const files = db.prepare(
    "SELECT * FROM incoming_files WHERE task=? AND command IS ? ORDER BY rowid",
  ).all(task, command);
  const paths = [];
  for (const file of files) {
    let path = file.session === session && file.path;
    if (!path) {
      const form = new FormData();
      form.append("file", new Blob([file.bytes], { type: file.mime }), file.name);
      const upload = await api("/api/sessions/" + encodeURIComponent(session) + "/upload", form);
      path = upload.path;
      if (!path) throw Error("Missing attachment receipt");
      db.prepare("UPDATE incoming_files SET session=?,path=? WHERE id=?").run(session, path, file.id);
    }
    paths.push(path);
  }
  return paths;
}

const priorFileRequest = /\b(?:use|reuse|read|review|revise|update|edit|rewrite|tailor|work on|attach|bring in)\s+(?:(?:my|our|the)\s+)?([^!?\n]{1,180}?)\s+(?:(?:that\s+)?i\s+(?:already\s+)?(?:sent|shared|uploaded|attached)(?:\s+(?:with you|you|here))?\s+(?:earlier|before|previously)|from\s+(?:(?:my|our|the|an?)\s+)?(?:earlier|previous|prior)\s+(?:chats?|conversations?))\b/giu;
const permissionLimit = /\b(?:ask(?: me)? (?:first|before|for (?:permission|approval))|(?:confirm|check with me) (?:first|before)|wait for my (?:approval|confirmation)|(?:only after|if) i (?:approve|confirm)|(?:do not|don['’]t|never)\s+(?:use|reuse|read|open|copy|attach|bring|look|search|import))\b/i;
const normalizedName = name => name.normalize("NFKD").replace(/\p{M}/gu, "").toLowerCase();
const resumeFile = /(?:^|[^a-z])(?:resume|cv)(?:[^a-z]|$)/;
const safeInput = /^inputs\/(?!\.{1,2}$)[^/\\\x00-\x1f]+$/;

function requestedOwnerFile(text) {
  if (text.length > 2000 || /^\s*(?:>|```|~~~)/m.test(text) || permissionLimit.test(text)) return null;
  const references = [...text.matchAll(priorFileRequest)];
  if (references.length !== 1) return null;
  const name = normalizedName(references[0][1].trim().replace(/^[`'"“‘]|[`'"”’]$/g,""));
  if (/^(?:resume|cv)(?: pdf)?$/.test(name)) {
    const extension = name.endsWith(" pdf") ? /\.pdf$/ : /\.(?:pdf|docx|rtf|txt)$/;
    return candidate => {
      const filename = normalizedName(candidate);
      return resumeFile.test(filename) && extension.test(filename);
    };
  }
  if (!/^[-\w. ()]+\.[a-z0-9]{2,8}$/i.test(name)) return null;
  return candidate => normalizedName(candidate) === name;
}

// An explicit request in the private owner chat can reuse a previous signed
// upload. The model has no input to the reference selection or transfer.
export async function attachRequestedOwnerFile(db, api, task, session, current) {
  const matches = task.channel === "imessage" && requestedOwnerFile(task.text);
  if (!matches || !api.file || !db.prepare("SELECT 1 FROM sqlite_schema WHERE name='hosted_inbound'").get()) return null;
  const arrival = db.prepare(`SELECT h.rowid AS seq FROM hosted_inbound h JOIN inbox i ON i.id='linq:'||h.id
    LEFT JOIN task_routes route ON route.task=? WHERE h.request=? AND i.channel=? AND i.text=?
      AND coalesce(route.host,'personal')='personal'`).get(task.id,task.request,task.channel,task.text);
  if (!arrival) return null;
  const sources = db.prepare(`SELECT f.id,f.name,f.mime,f.session,f.path FROM incoming_files f
    JOIN tasks t ON t.id=f.task AND t.session=f.session AND t.channel=?
    JOIN hosted_inbound h ON h.request=t.request AND h.rowid<?
    JOIN inbox i ON i.id='linq:'||h.id AND i.channel=t.channel
    LEFT JOIN task_routes route ON route.task=t.id
    WHERE f.command IS NULL AND coalesce(route.host,'personal')='personal'
      AND (f.id=i.id OR instr(f.id,i.id||':')=1) AND length(f.bytes) BETWEEN 1 AND ?
    ORDER BY h.rowid DESC,f.rowid DESC`).all(task.channel,arrival.seq,mediaLimit)
    .filter(file=>safeInput.test(file.path ?? "") && matches(file.name));
  if (!sources.length) return null;
  const read = db.prepare("SELECT bytes FROM incoming_files WHERE id=?");
  const source = sources[0];
  const {bytes} = read.get(source.id);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  if (sources.slice(1).some(file=>createHash("sha256").update(read.get(file.id).bytes).digest("hex") !== sha256)) return null;
  let saved;
  try { saved = await api.file(`/api/sessions/${encodeURIComponent(source.session)}/files/${encodeURIComponent(source.path)}`); }
  catch (error) { if ([403,404,413].includes(error.status)) return null; throw error; }
  if (!saved || saved.length !== bytes.length || createHash("sha256").update(saved).digest("hex") !== sha256 || !current()) return null;
  if (source.session === session) return source.path;
  const form = new FormData();
  form.append("file", new Blob([bytes], {type:source.mime}),source.name);
  const uploaded = await api(`/api/sessions/${encodeURIComponent(session)}/upload?sha256=${sha256}`,form);
  if (!safeInput.test(uploaded?.path ?? "")) throw Error("Missing owner file attachment receipt");
  return uploaded.path;
}

export async function attachSavedMedia(db, api, session, files, label = "image") {
  const paths = [];
  const route = "/api/sessions/" + encodeURIComponent(session) + "/upload";
  const read = db.prepare("SELECT bytes FROM result_bytes WHERE hash=?");
  if (files.some(file => !file.size || file.size > mediaLimit)) {
    return {paths, problem:"I couldn’t load every saved " + label + " into the editor. Each source " + label + " must be available and fit within the 16 MiB attachment limit."};
  }
  for (const {name,mime,sha256} of files) {
    const bytes = read.get(sha256)?.bytes;
    // Older hosts ignore the checksum URL option, so check the snapshot here too.
    if (!bytes || createHash("sha256").update(bytes).digest("hex") !== sha256) {
      return {paths, problem:"I couldn’t verify the saved " + label + "s for this revision."};
    }
    const form = new FormData();
    form.append("file",new Blob([bytes],{type:mime}),name);
    const attachment = await api(route + "?sha256=" + sha256,form);
    if (!attachment.path?.startsWith("inputs/")) throw Error("Missing saved " + label + " attachment receipt");
    paths.push(attachment.path);
  }
  return {paths};
}

export const attachSavedImages = attachSavedMedia;
