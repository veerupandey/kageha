// Local, single-conversation API for mac-bridge.mjs.
import { createHash, timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { DatabaseSync } from "node:sqlite";

import { decodeFiles, mediaBodyLimit } from "./message-media.mjs";

process.umask(0o077);
const config = JSON.parse(readFileSync(process.argv[2], "utf8"));
const { port, owner, database, apiToken, bridgeToken } = config;
if (
  !Number.isInteger(port) || port < 1 || port > 65535 ||
  typeof owner !== "string" || !owner.trim() ||
  typeof database !== "string" || !database || database === ":memory:" ||
  ![apiToken, bridgeToken].every((token) =>
    typeof token === "string" && /^[A-Za-z0-9_-]{32,}$/.test(token)
  ) ||
  apiToken === bridgeToken
) {
  throw new Error("Configure a port, paired owner, durable database, and distinct API and bridge tokens");
}

const db = new DatabaseSync(database);
db.exec(`
  PRAGMA journal_mode=WAL;
  PRAGMA synchronous=FULL;
  PRAGMA busy_timeout=5000;
  CREATE TABLE IF NOT EXISTS pairing (slot INTEGER PRIMARY KEY CHECK (slot=1), owner TEXT NOT NULL);
  CREATE TABLE IF NOT EXISTS outgoing (
    sequence INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    text TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued'
  );
  CREATE TABLE IF NOT EXISTS incoming (
    sequence INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    sender TEXT NOT NULL,
    text TEXT NOT NULL
  );
  CREATE TABLE IF NOT EXISTS incoming_media (
    sequence INTEGER PRIMARY KEY, message TEXT NOT NULL, name TEXT NOT NULL, mime TEXT NOT NULL, bytes BLOB NOT NULL
  );
  CREATE INDEX IF NOT EXISTS media_by_message ON incoming_media(message);
  CREATE TABLE IF NOT EXISTS reply_payload (
    id TEXT PRIMARY KEY, reply_to TEXT, name TEXT, mime TEXT, bytes BLOB, digest TEXT
  );
  CREATE TABLE IF NOT EXISTS bridge_status (slot INTEGER PRIMARY KEY CHECK (slot=1), seen_at INTEGER NOT NULL);
`);
db.prepare("INSERT OR IGNORE INTO pairing VALUES (1, ?)").run(owner);
if (db.prepare("SELECT owner FROM pairing WHERE slot=1").get().owner !== owner) {
  throw new Error("Use a new API database when changing the paired owner");
}

function fail(status, message) {
  throw Object.assign(new Error(message), { status });
}

function authorized(header, token) {
  const actual = Buffer.from(header ?? "");
  const expected = Buffer.from("Bearer " + token);
  return actual.length === expected.length && timingSafeEqual(actual, expected);
}

async function body(req, limit = 128 * 1024) {
  const parts = [];
  let length = 0;
  for await (const part of req) {
    length += part.length;
    if (length > limit) fail(413, "Request too large");
    parts.push(part);
  }
  let data;
  try {
    data = JSON.parse(Buffer.concat(parts).toString("utf8"));
  } catch {
    fail(400, "Expected a JSON object");
  }
  if (!data || typeof data !== "object" || Array.isArray(data)) fail(400, "Expected a JSON object");
  return data;
}

const validId = (value) => typeof value === "string" && /^[A-Za-z0-9_-]{1,128}$/.test(value);
const validText = (value) =>
  typeof value === "string" && value.trim() && value.length <= 16000 && !value.includes("\0");
const outgoing = db.prepare("SELECT id, text, state FROM outgoing WHERE id=?");

async function route(req) {
  const url = new URL(req.url, "http://127.0.0.1");
  const path = url.pathname;
  const bridge = path.startsWith("/bridge/");
  if (!authorized(req.headers.authorization, bridge ? bridgeToken : apiToken)) {
    fail(401, "Unauthorized");
  }

  if (req.method === "POST" && path === "/v1/messages") {
    const id = req.headers["idempotency-key"];
    const { text = "", attachment, reply_to = null } = await body(req, mediaBodyLimit);
    const [file] = decodeFiles(attachment === undefined ? [] : [attachment]);
    if (!validId(id) || !(validText(text) || (text === "" && file)))
      fail(400, "Provide an Idempotency-Key and text or an attachment");
    if (reply_to !== null && (!validId(reply_to) || !db.prepare("SELECT 1 FROM incoming WHERE id=?").get(reply_to)))
      fail(400, "Unknown inbound message for this conversation");
    const digest = file && createHash("sha256").update(file.bytes).digest("hex");
    db.exec("BEGIN IMMEDIATE");
    try {
      const inserted = db.prepare("INSERT OR IGNORE INTO outgoing (id,text) VALUES (?,?)").run(id, text);
      if (inserted.changes && (file || reply_to))
        db.prepare("INSERT INTO reply_payload VALUES (?,?,?,?,?,?)")
          .run(id, reply_to, file?.name ?? null, file?.mime ?? null, file?.bytes ?? null, digest ?? null);
      const previous = db.prepare("SELECT reply_to,name,mime,digest FROM reply_payload WHERE id=?").get(id);
      const message = outgoing.get(id);
      if (text !== message.text || (previous?.reply_to ?? null) !== reply_to ||
          (previous?.digest ?? undefined) !== digest || (previous?.name ?? undefined) !== file?.name ||
          (previous?.mime ?? undefined) !== file?.mime)
        fail(409, "Idempotency-Key already used for a different message");
      db.exec("COMMIT");
      return [inserted.changes ? 202 : 200, message];
    } catch (error) {
      db.exec("ROLLBACK");
      throw error;
    }
  }

  if (req.method === "GET" && path.startsWith("/v1/messages/")) {
    const id = path.slice("/v1/messages/".length);
    const message = validId(id) && outgoing.get(id);
    if (!message) fail(404, "Unknown message");
    return [200, message];
  }

  if (req.method === "GET" && path === "/v1/inbox") {
    const after = url.searchParams.get("after") ?? "0";
    if (!/^\d+$/.test(after) || !Number.isSafeInteger(Number(after))) fail(400, "Invalid inbox cursor");
    const messages = db.prepare(
      "SELECT sequence, id, sender, text FROM incoming WHERE sequence>? ORDER BY sequence LIMIT 100"
    ).all(Number(after));
    const media = db.prepare("SELECT sequence,name,mime,length(bytes) AS size FROM incoming_media WHERE message=? ORDER BY sequence");
    for (const message of messages) {
      message.attachments = media.all(message.id).map(({ sequence, ...file }) => ({
        ...file, url: "/v1/attachments/" + sequence,
      }));
    }
    return [200, { messages, next: messages.at(-1)?.sequence ?? Number(after) }];
  }

  if (req.method === "GET" && /^\/v1\/attachments\/\d+$/.test(path)) {
    const file = db.prepare("SELECT mime,bytes FROM incoming_media WHERE sequence=?").get(path.split("/").pop());
    if (!file) fail(404, "Unknown attachment");
    return [200, file.bytes, file.mime];
  }

  if (req.method === "POST" && path === "/bridge/attachment") {
    const { id } = await body(req);
    const file = validId(id) && db.prepare("SELECT mime,bytes FROM reply_payload WHERE id=? AND bytes IS NOT NULL").get(id);
    if (!file) fail(404, "Unknown attachment");
    return [200, file.bytes, file.mime];
  }

  if (req.method === "GET" && path === "/v1/status") {
    const seen = db.prepare("SELECT seen_at FROM bridge_status WHERE slot=1").get();
    return [200, { bridge_last_seen_at: seen ? new Date(seen.seen_at).toISOString() : null }];
  }

  if (req.method === "POST" && path === "/bridge/receive") {
    const { id, sender, text = "", files } = await body(req, mediaBodyLimit);
    if (sender !== owner) fail(403, "Unknown owner");
    const media = decodeFiles(files);
    if (!validId(id) || !(validText(text) || (text === "" && media.length))) fail(400, "Invalid inbound message");
    db.exec("BEGIN IMMEDIATE");
    try {
      const inserted = db.prepare("INSERT OR IGNORE INTO incoming (id,sender,text) VALUES (?,?,?)").run(id, sender, text);
      if (inserted.changes) {
        const save = db.prepare("INSERT INTO incoming_media (message,name,mime,bytes) VALUES (?,?,?,?)");
        for (const file of media) save.run(id, file.name, file.mime, file.bytes);
      }
      db.exec("COMMIT");
    } catch (error) {
      db.exec("ROLLBACK");
      throw error;
    }
    return [200, { ok: true }];
  }

  if (req.method === "POST" && path === "/bridge/poll") {
    await body(req);
    db.prepare("INSERT OR REPLACE INTO bridge_status VALUES (1, ?)").run(Date.now());
    const messages = db.prepare(
      "SELECT o.id,o.text,p.name AS attachment FROM outgoing o LEFT JOIN reply_payload p ON p.id=o.id WHERE state='queued' ORDER BY sequence LIMIT 10"
    ).all();
    return [200, { messages, files: [] }];
  }

  if (req.method === "POST" && path === "/bridge/receipt") {
    const { id, kind, state } = await body(req);
    const states = { sent: "submitted", uncertain: "unknown", failed: "failed" };
    if (kind !== "message" || !validId(id) || typeof state !== "string" || !Object.hasOwn(states, state)) {
      fail(400, "Invalid receipt");
    }
    const updated = db.prepare("UPDATE outgoing SET state=? WHERE id=? AND state='queued'")
      .run(states[state], id);
    if (!updated.changes && !outgoing.get(id)) fail(404, "Unknown message");
    return [200, { ok: true }];
  }

  fail(404, "Unknown route");
}

createServer(async (req, res) => {
  let status, result, mime;
  try {
    [status, result, mime] = await route(req);
  } catch (error) {
    status = error.status ?? 500;
    result = { error: error.status ? error.message : "Internal error" };
    if (status === 500) console.error("iMessage API request failed:", error.code ?? error.name);
  }
  res.writeHead(status, { "Content-Type": mime ?? "application/json", "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store" });
  res.end(mime ? result : JSON.stringify(result));
}).listen(port, "127.0.0.1", () => console.log(`iMessage API listening on http://127.0.0.1:${port}`));
