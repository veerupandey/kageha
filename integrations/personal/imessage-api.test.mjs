import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

async function eventually(check) {
  const deadline = Date.now() + 8000;
  while (Date.now() < deadline) {
    const result = await check();
    if (result) return result;
    await delay(40);
  }
  assert.fail("Expected condition did not occur");
}

test("Mac bridge recovers after a send is interrupted without sending it again", {
  skip: process.platform !== "darwin",
  timeout: 30000,
}, async () => {
  const dir = mkdtempSync(join(tmpdir(), "kageha-imessage-test-"));
  const fixture = join(dir, "imsg");
  const sends = join(dir, "sends");
  const attachmentDir = join(dir, "Library", "Messages", "Attachments", "aa");
  mkdirSync(attachmentDir, { recursive: true });
  const clip = join(attachmentDir, "clip.mov");
  const clipBytes = Buffer.from("test video bytes");
  writeFileSync(clip, clipBytes);
  const release = join(dir, "release");
  const processes = [];
  const token = () => randomBytes(32).toString("base64url");
  const apiToken = token();
  const bridgeToken = token();
  const owner = "+15550100101";
  const bridgeState = join(dir, "bridge.sqlite");
  const probe = createServer();
  await new Promise((resolve) => probe.listen(0, "127.0.0.1", resolve));
  const port = probe.address().port;
  await new Promise((resolve) => probe.close(resolve));
  const origin = `http://127.0.0.1:${port}`;
  const apiConfig = join(dir, "api.json");
  const bridgeConfig = join(dir, "bridge.json");
  writeFileSync(apiConfig, JSON.stringify({
    owner, port, apiToken, bridgeToken, database: join(dir, "api.sqlite"),
  }));
  writeFileSync(bridgeConfig, JSON.stringify({
    owner, chatId: 1, selfChat: true, selfChatPrefix: "Test:",
    publicUrl: origin, token: bridgeToken, database: bridgeState,
  }));
  writeFileSync(sends, "");
  writeFileSync(fixture, `#!${process.execPath}
const fs = require("node:fs");
const args = process.argv.slice(2);
switch (args[0]) {
  case "chats":
    console.log(JSON.stringify({ id: 1, service: "iMessage", identifier: ${JSON.stringify(owner)} }));
    break;
  case "watch":
    if (args[args.indexOf("--since-rowid") + 1] === "0") {
      console.log(JSON.stringify({ id: 1, guid: "inbound-1", chat_id: 1, is_from_me: true, text: "Test: hello", attachments: args.includes("--attachments") ? [{original_path:${JSON.stringify(clip)},mime_type:"video/quicktime"}] : [] }));
    }
    setTimeout(() => {}, 3000);
    break;
  case "send": {
    if (args.includes("--file")) {
      const chat = args[args.indexOf("--chat-id") + 1];
      fs.appendFileSync(${JSON.stringify(sends)}, chat + ":" + fs.readFileSync(args[args.indexOf("--file") + 1]).toString("base64") + "\\n");
      break;
    }
    const text = args[args.indexOf("--text") + 1].replace(/^Kageha Personal · /, "");
    fs.appendFileSync(${JSON.stringify(sends)}, text + "\\n");
    if (text === "interrupted") {
      const timer = setInterval(() => {
        if (fs.existsSync(${JSON.stringify(release)})) clearInterval(timer);
      }, 30);
      setTimeout(() => clearInterval(timer), 3000).unref();
    }
    break;
  }
}
`, { mode: 0o700 });

  function start(script, config) {
    const child = spawn(process.execPath, [fileURLToPath(new URL(script, import.meta.url)), config], {
      env: { ...process.env, HOME: dir, PATH: dir + ":" + process.env.PATH },
      stdio: "ignore",
    });
    const exited = new Promise((resolve) => child.once("exit", resolve));
    const handle = { child, async stop() {
      child.kill("SIGKILL");
      await exited;
    } };
    processes.push(handle);
    return handle;
  }

  async function request(path, { key, data, credential = apiToken } = {}) {
    const headers = { Authorization: "Bearer " + credential };
    if (key) headers["Idempotency-Key"] = key;
    const res = await fetch(origin + path, {
      method: data ? "POST" : "GET", headers, body: data && JSON.stringify(data),
    });
    return { status: res.status, data: await res.json() };
  }

  const sentLines = () => readFileSync(sends, "utf8").trim().split("\n").filter(Boolean);
  const status = async (id) => (await request("/v1/messages/" + id)).data.state;
  const enqueue = (key, text) => request("/v1/messages", { key, data: { text } });

  try {
    let api = start("./imessage-api.mjs", apiConfig);
    await eventually(() => request("/v1/status").catch(() => null));
    assert.equal((await request("/v1/status", { credential: bridgeToken })).status, 401);
    assert.equal((await request("/bridge/poll", { data: {} })).status, 401);
    const accepted = await Promise.all([enqueue("crash", "interrupted"), enqueue("crash", "interrupted")]);
    assert.deepEqual(accepted.map(({ status }) => status).sort(), [200, 202]);
    assert.equal((await enqueue("crash", "different")).status, 409);

    const bridge = start("./mac-bridge.mjs", bridgeConfig);
    await eventually(() => sentLines().includes("interrupted"));
    assert.equal(await status("crash"), "queued");
    await bridge.stop();
    writeFileSync(release, "");
    await api.stop();

    api = start("./imessage-api.mjs", apiConfig);
    await eventually(() => request("/v1/status").catch(() => null));
    start("./mac-bridge.mjs", bridgeConfig);
    await eventually(async () => (await status("crash")) === "unknown");
    assert.equal((await enqueue("crash", "interrupted")).data.state, "unknown");

    const incoming = (await request("/v1/inbox")).data;
    assert.deepEqual(incoming.messages.map(({ id, text }) => [id, text]), [["inbound-1", "hello"]]);
    await request("/bridge/receive", {
      credential: bridgeToken, data: { id: "inbound-1", sender: owner, text: "hello" },
    });
    assert.deepEqual((await request("/v1/inbox")).data, incoming);
    assert.deepEqual((await request("/v1/inbox?after=" + incoming.next)).data.messages, []);

    assert.equal((await enqueue("after", "recovered")).status, 202);
    await eventually(async () => (await status("after")) === "submitted");
    assert.deepEqual(sentLines(), ["interrupted", "recovered"]);
    const [file] = incoming.messages[0].attachments;
    assert.equal(file.mime, "video/quicktime");
    const download = await fetch(origin + file.url, {headers: {Authorization: "Bearer " + apiToken}});
    assert.deepEqual(Buffer.from(await download.arrayBuffer()), clipBytes);
    assert.equal((await fetch(origin + file.url)).status, 401);

    const attachment = { name: "frame.png", mime: "image/png", data: "iVBORw0KGgo=" };
    const reply = { reply_to: "inbound-1", attachment };
    assert.equal((await request("/v1/messages", { key: "bad", data: {...reply, reply_to: "other"} })).status, 400);
    assert.equal((await request("/v1/messages", { key: "bad", data: {...reply, attachment: {...attachment, name: "../frame"}} })).status, 400);
    assert.equal((await request("/v1/messages", { key: "frame", data: reply })).status, 202);
    await eventually(async () => (await status("frame")) === "submitted");
    assert.equal((await request("/v1/messages", { key: "frame", data: reply })).status, 200);
    assert.equal((await request("/v1/messages", { key: "frame", data: {...reply, attachment: {...attachment, data: "AA=="}} })).status, 409);
    assert.deepEqual(sentLines(), ["interrupted", "recovered", "1:" + attachment.data]);
  } finally {
    await Promise.all(processes.map((handle) => handle.stop()));
    rmSync(dir, { recursive: true, force: true });
  }
});
