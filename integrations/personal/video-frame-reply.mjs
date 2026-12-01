// Independent assistant example: needs only the local HTTP API and FFmpeg.
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";

const [configFile, sequence] = process.argv.slice(2);
if (!configFile || !/^[1-9]\d*$/.test(sequence) || !Number.isSafeInteger(Number(sequence)))
  throw Error("Usage: node video-frame-reply.mjs client.json INBOX_SEQUENCE");
const { origin, apiToken } = JSON.parse(await readFile(configFile, "utf8"));
if (new URL(origin).origin !== origin || new URL(origin).hostname !== "127.0.0.1")
  throw Error("Configure a local API origin");
async function request(path, options = {}) {
  const url = new URL(path, origin);
  if (url.origin !== origin) throw Error("Invalid API attachment origin");
  const res = await fetch(url, { ...options, redirect: "error", signal: AbortSignal.timeout(30000),
    headers: { ...options.headers, Authorization: "Bearer " + apiToken } });
  if (!res.ok) throw Error("API returned HTTP " + res.status);
  return res;
}
const page = await (await request("/v1/inbox?after=" + (Number(sequence) - 1))).json();
const message = page.messages.find(m => m.sequence === Number(sequence));
const video = message?.attachments.find(f => f.mime.startsWith("video/"));
if (!video) throw Error("No video in that inbox entry");
const dir = await mkdtemp(join(tmpdir(), "kageha-frame-"));
try {
  const input = join(dir, "input");
  const output = join(dir, "frame.png");
  const bytes = Buffer.from(await (await request(video.url)).arrayBuffer());
  if (bytes.length !== video.size) throw Error("Incomplete video");
  await writeFile(input, bytes, { mode: 0o600 });
  await promisify(execFile)("ffmpeg", ["-nostdin", "-loglevel", "error", "-protocol_whitelist", "file",
    "-format_whitelist", "mov,matroska,webm", "-i", input, "-map", "0:v:0", "-frames:v", "1",
    "-vf", "scale=320:-2,format=gray", output], { timeout: 30000 });
  const image = await readFile(output);
  const key = "frame-" + createHash("sha256").update(message.id).digest("hex");
  const response = await request("/v1/messages", { method: "POST",
    headers: { "Content-Type": "application/json", "Idempotency-Key": key },
    body: JSON.stringify({ reply_to: message.id,
      attachment: { name: "frame.png", mime: "image/png", data: image.toString("base64") } }) });
  console.log(JSON.stringify({ received: bytes.length, imageBytes: image.length, message: await response.json() }));
} finally {
  await rm(dir, { recursive: true, force: true });
}
