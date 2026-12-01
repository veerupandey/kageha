// Run in the dedicated Messages login session on the pilot Mac.
import { spawn } from "node:child_process";
import { createWriteStream, readFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { readMessageAttachments } from "./mac-attachments.mjs";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { Transform } from "node:stream";
import { pipeline } from "node:stream/promises";
import { setTimeout as sleep } from "node:timers/promises";

process.umask(0o077);
const cfg = JSON.parse(readFileSync(process.argv[2], "utf8"));
const origin = new URL(cfg.publicUrl);
const phone = (value) => typeof value === "string" && /^\+[1-9]\d{6,14}$/.test(value);
const guid = (value) => typeof value === "string" && /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value);
const loopback = origin.protocol === "http:" && origin.hostname === "127.0.0.1";
if (
  process.platform !== "darwin" || origin.origin !== cfg.publicUrl ||
  (!loopback && origin.protocol !== "https:") ||
  !phone(cfg.line) || typeof cfg.token !== "string" || cfg.token.length < 32 ||
  typeof cfg.database !== "string" || !cfg.database.startsWith("/")
) throw Error("Configure a dedicated Messages line, private hub origin, relay token and database");

const db = new DatabaseSync(cfg.database);
db.exec(`
  PRAGMA journal_mode=WAL;
  PRAGMA synchronous=FULL;
  CREATE TABLE IF NOT EXISTS relay(slot INTEGER PRIMARY KEY CHECK(slot=1),origin TEXT,line TEXT,enrolled TEXT);
  CREATE TABLE IF NOT EXISTS cursor(chat TEXT PRIMARY KEY,last INTEGER NOT NULL);
  CREATE TABLE IF NOT EXISTS receipts(phone TEXT,chat INTEGER,id TEXT,state TEXT,receipt TEXT,PRIMARY KEY(phone,id));
`);
db.prepare("INSERT OR IGNORE INTO relay VALUES(1,?,?,?)")
  .run(cfg.publicUrl, cfg.line, new Date().toISOString());
const settings = db.prepare("SELECT * FROM relay WHERE slot=1").get();
if (settings.origin !== cfg.publicUrl || settings.line !== cfg.line)
  throw Error("Use a separate database for this line and hub");
const enrolled = Date.parse(settings.enrolled);

async function post(op, payload = {}) {
  const res = await fetch(new URL("/hooks/mac", origin), {
    method: "POST",
    headers: { authorization: "Bearer " + cfg.token, "content-type": "application/json" },
    body: JSON.stringify({ ...payload, op }),
    redirect: "error",
    signal: AbortSignal.timeout(40000),
  });
  if (!res.ok) throw Object.assign(Error("Hub returned HTTP " + res.status), { status: res.status });
  return res.json();
}

function rpc(method, params) {
  return new Promise((resolve, reject) => {
    const child = spawn("imsg", ["rpc"], { stdio: ["pipe", "pipe", "ignore"] });
    const timer = setTimeout(() => finish(Error("Messages timed out during " + method)), 35000);
    const output = createInterface({ input: child.stdout });
    let finished = false;
    function finish(error, result) {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      output.close();
      child.kill("SIGKILL");
      if (error) reject(error);
      else resolve(result);
    }
    child.once("error", finish);
    child.stdin.once("error", finish);
    child.once("close", () => finish(Error("Messages RPC exited during " + method)));
    output.on("line", (line) => {
      try {
        const response = JSON.parse(line);
        if (response.id !== 1) return;
        if (response.error || !response.result)
          finish(Object.assign(
            Error("Messages refused " + method + " (" + (response.error?.code ?? "invalid response") + ")"),
            { notStarted: response.error?.data?.disposition === "not_started" && response.error?.data?.retry_safe === true },
          ));
        else finish(null, response.result);
      } catch {
        finish(Error("Invalid Messages RPC response"));
      }
    });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }) + "\n");
  });
}

async function receive(chat) {
  const key = chat.guid + ":" + chat.id;
  const last = db.prepare("SELECT last FROM cursor WHERE chat=?").get(key)?.last ?? 0;
  const page = await rpc("messages.after", { chat_id: chat.id, since_rowid: last, limit: 50, attachments: true });
  if (!Array.isArray(page.messages) || !Number.isSafeInteger(page.next_rowid) || page.next_rowid < last)
    throw Error("Invalid Messages cursor");
  for (const msg of page.messages) {
    if (
      msg.type || msg.is_group || msg.is_from_me !== false || msg.chat_id !== chat.id ||
      msg.sender !== chat.identifier || !guid(msg.guid) || !(Date.parse(msg.created_at) >= enrolled) ||
      (msg.service && msg.service !== "iMessage")
    ) continue;
    const text = typeof msg.text === "string" ? msg.text : "";
    if (Buffer.byteLength(text) > 16000) {
      console.error("Skipped an oversized pilot message.");
      continue;
    }
    const files = msg.attachments?.length ? await readMessageAttachments(msg.attachments) : [];
    const note = files.length < (msg.attachments?.length ?? 0)
      ? [text, "[An iMessage attachment was unavailable or exceeded the pilot file limit.]"].filter(Boolean).join("\n")
      : text;
    if (note.trim() || files.length) await post("receive", {
      phone: chat.identifier, chat: chat.id, id: msg.guid,
      reply: guid(msg.reply_to_guid) ? msg.reply_to_guid : null,
      text: Buffer.byteLength(note) <= 16000 ? note : text, files,
    });
  }
  db.prepare("INSERT OR REPLACE INTO cursor VALUES(?,?)").run(key, page.next_rowid);
}

async function flushReceipts() {
  for (const row of db.prepare("SELECT * FROM receipts ORDER BY rowid").all()) {
    try {
      await post("receipt", row);
    } catch (error) {
      if (error.status !== 403) throw error;
    }
    db.prepare("DELETE FROM receipts WHERE phone=? AND id=?").run(row.phone, row.id);
  }
}

async function stageAttachment(binding, { name, mime, size }) {
  const screenshot = name === "scheduled-screenshot.jpg" && mime === "image/jpeg";
  const video = typeof name === "string" && /\.(?:mp4|mov|m4v)$/i.test(name) &&
    ["video/mp4","video/quicktime","video/x-m4v"].includes(mime);
  if ((!screenshot && !video) || /[/\\\x00-\x1f\x7f]/u.test(name) ||
      !Number.isSafeInteger(size) || size < 1 || size > (screenshot ? 3 : 16) * 1024 * 1024) {
    throw Error("Invalid native attachment metadata");
  }
  const dir = await mkdtemp(join(tmpdir(), "kageha-imsg-video-"));
  try {
    const response = await fetch(new URL("/hooks/mac/attachment", origin), {
      method: "POST",
      headers: { authorization: "Bearer " + cfg.token, "content-type": "application/json" },
      body: JSON.stringify(binding),
      redirect: "error",
      signal: AbortSignal.timeout(40000),
    });
    if (!response.ok || response.headers.get("content-type") !== mime || !response.body) {
      await response.body?.cancel().catch(() => {});
      throw Object.assign(Error("Native attachment download failed"), { status: response.status });
    }
    const path = join(dir, name);
    let received = 0;
    const bound = new Transform({
      transform(chunk, encoding, callback) {
        received += chunk.length;
        if (received > size) callback(Error("Native attachment exceeded its registered size"));
        else callback(null, chunk);
      },
    });
    await pipeline(response.body, bound, createWriteStream(path, { flags:"wx", mode:0o600 }));
    if (received !== size) throw Error("Incomplete native attachment");
    return {dir, path};
  } catch (error) {
    await rm(dir, {recursive:true,force:true}).catch(() => {});
    throw error;
  }
}

async function send(item, chat) {
  if (!chat || item.phone !== chat.identifier || typeof item.text !== "string" || !item.text.trim()) return;
  const binding = { id: item.id, phone: item.phone, chat: chat.id };
  if (!(await post("claim", binding)).send) return;
  let receipt = null;
  let staged;
  try {
    if (item.attachment) {
      try {
        staged = await stageAttachment(binding, item.attachment);
      } catch (error) {
        if (error.status === 403) throw error;
        console.error("An attachment could not be staged. Sending its private download link.");
      }
    }
    const target = { chat_id: chat.id, service:"imessage", transport: "applescript" };
    const link = () => rpc("send", { ...target, text:item.text });
    // File-only sends let Messages verify the outgoing attachment itself.
    // A fallback is allowed only before any native send was attempted or if
    // Messages explicitly proves the attempt did not start.
    const result = staged
      ? await rpc("send", { ...target, file:staged.path }).catch(error => {
        if (!error.notStarted) throw error;
        return link();
      })
      : await link();
    if (result.ok && guid(result.guid)) receipt = result.guid;
  } catch {
    console.error("A pilot send has an unknown outcome. It will not be retried.");
  } finally {
    if (staged) await rm(staged.dir, {recursive:true,force:true}).catch(() => {});
  }
  db.prepare("INSERT OR REPLACE INTO receipts VALUES(?,?,?,?,?)")
    .run(item.phone, chat.id, item.id, receipt ? "sent" : "uncertain", receipt);
  await flushReceipts();
}

let reported = "";
for (;;) {
  try {
    const { line, phones, messages } = await post("poll");
    if (line !== cfg.line || !Array.isArray(phones) || !Array.isArray(messages))
      throw Error("Hub line or response does not match the relay configuration");
    const { chats } = await rpc("chats.list", { limit: 100 });
    const allowed = new Map(chats.filter((c) =>
      c.is_group === false && c.service === "iMessage" && phones.includes(c.identifier) &&
      typeof c.guid === "string" && Number.isSafeInteger(c.id) && c.id > 0 &&
      (!c.participants?.length || (c.participants.length === 1 && c.participants[0] === c.identifier))
    ).map((c) => [c.id, c]));

    await flushReceipts();
    for (const chat of allowed.values()) {
      try {
        await receive(chat);
      } catch (error) {
        console.error("Mac relay could not read or forward a pilot chat:", error.message);
      }
    }
    for (const item of messages) {
      try {
        await send(item, allowed.get(item.chat));
      } catch (error) {
        console.error("Mac relay could not process an outbound message:", error.message);
      }
    }
    reported = "";
  } catch (error) {
    if (reported !== error.message) console.error("Mac relay:", error.message);
    reported = error.message;
  }
  await sleep(2000);
}
