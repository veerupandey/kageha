// Real hub, Postgres, two private gateways, and the relay process. Messages uses a local fixture.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import sharp from "sharp";
import { journal, notice } from "./assistant.mjs";
import { configureContinuity } from "./continuity.mjs";
import { createService } from "./server.mjs";
import { queueResults } from "./results.mjs";
import { backend } from "./runtime.mjs";
import { credentialFixture } from "../../crates/kageha-loop/tests/credential_fixture.mjs";
import { isolatedModelFixture } from "../../crates/kageha-loop/tests/isolated_model_fixture.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));
const bin = process.env.KAGEHA_PERSONAL_BIN || path.join(root, "target/debug/kageha-personal");
async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}
async function port() {
  const server = http.createServer();
  const value = await listen(server);
  await new Promise((resolve) => server.close(resolve));
  return value;
}
async function until(check, message, timeout = 16_000) {
  const deadline = performance.now() + timeout;
  while (performance.now() < deadline) {
    const result = await check();
    if (result) return result;
    await sleep(100);
  }
  assert.fail(message);
}
const post = (url, data, headers = {}) => fetch(url, {
  method: "POST", headers: { "content-type": "application/json", ...headers },
  body: JSON.stringify(data),
});

test("one Mac iMessage line isolates two owners and never replays an interrupted send", {
  skip: process.platform !== "darwin",
  timeout: 240_000,
}, async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-mac-hub-"));
  const sock = fs.mkdtempSync("/tmp/kp-mac-");
  const pg = path.join(dir, "pg");
  const children = [], servers = [], databases = [];
  t.after(async () => {
    for (const child of children) {
      if (child.exitCode === null && child.signalCode === null) {
        const done = once(child, "exit");
        child.kill();
        await done;
      }
    }
    for (const server of servers) {
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    }
    for (const db of databases) db.close();
    if (fs.existsSync(path.join(pg, "postmaster.pid")))
      execFileSync("pg_ctl", ["-D", pg, "-m", "immediate", "stop"], { stdio: "ignore" });
    fs.rmSync(dir, { recursive: true, force: true });
    fs.rmSync(sock, { recursive: true, force: true });
  });
  execFileSync("initdb", ["-D", pg, "-A", "trust", "-U", "personal", "--no-locale"], { stdio: "ignore" });
  execFileSync("pg_ctl", ["-D", pg, "-l", path.join(dir, "pg.log"), "-o", "-k " + sock + " -c listen_addresses=''", "-w", "start"], { stdio: "ignore" });

  const line = "+16045550100", origin = "https://desk.example", relayToken = randomUUID();
  const env = {
    ...process.env,
    PERSONAL_DATABASE_URL: "host=" + sock + " user=personal dbname=postgres",
    PERSONAL_MAC_RELAY_TOKEN: relayToken,
  };
  for (const key of ["LINQ_API_TOKEN", "LINQ_WEBHOOK_SECRET", "TWILIO_VERIFY_SERVICE"]) delete env[key];
  function start(command, args, extra = {}, quiet = false) {
    const child = spawn(command, args, { env: { ...env, ...extra }, stdio: ["ignore", "ignore", quiet ? "ignore" : "pipe"] });
    child.stderr?.on("data", (data) => process.stderr.write(data));
    children.push(child);
    return child;
  }
  const slots = {}, tenants = {}, backends = {}, credentials = {}, cookies = {};
  const chats = [1, 2, 3, 4].map((id) => ({
    id, guid: "iMessage;-;+1604555010" + id, identifier: "+1604555010" + id,
    service: "iMessage", is_group: id === 4, participants: ["+1604555010" + id],
  }));
  for (const chat of chats.slice(0, 2)) {
    const id = "owner" + chat.id;
    const phone = chat.identifier, token = randomUUID();
    const deskPort = await port();
    start(bin, ["instance"], { PERSONAL_INSTANCE_TOKEN: token, PERSONAL_INSTANCE_PORT: String(deskPort), PERSONAL_ERRANDS_DB: path.join(dir, id + ".sqlite") });
    const instance = "http://127.0.0.1:" + deskPort;
    await until(async () => (await post(instance + "/desk", { op: "list" }, {
      authorization: "Bearer " + token,
    }).catch(() => null))?.ok, "Private desk did not start");
    const db = journal(":memory:");
    databases.push(db);
    const backendToken = randomUUID(), toolToken = randomUUID();
    const gateway = createService({
      ownerPhone: phone, defaultChannel: "imessage",
      hosted: { instance, origin, token },
      backendToken, bridgeToken: randomUUID(), toolToken,
    }, db, { api: Object.assign(
      (...args) => backends[id]?.(...args) ?? Promise.reject(Error("Fixture backend is offline")),
      { file: (...args) => backends[id].file(...args) },
    ) });
    servers.push(gateway);
    const tokenFile = path.join(dir, id + ".token");
    fs.writeFileSync(tokenFile, token, { mode: 0o600 });
    slots[id] = { phone, token_file: tokenFile, inviter: "Kageha", gateway: "http://127.0.0.1:" + (await listen(gateway)) };
    credentials[id] = { backendToken, toolToken };
    tenants[id] = db;
  }
  const config = path.join(dir, "hub.json");
  fs.writeFileSync(config, JSON.stringify({ origin, line, imessage_signin: true, mac_relay: true, frontend: dir, slots }));
  const hubPort = await port(), hubUrl = "http://127.0.0.1:" + hubPort;
  const invites = Object.fromEntries(Object.keys(slots).map((id) => [
    id, execFileSync(bin, ["invite", config, id], { env, encoding: "utf8" }).trim().split("=")[1],
  ]));
  const startHub = () => start(bin, ["hub", config], { PERSONAL_HUB_PORT: String(hubPort) });
  const hub = startHub();
  const relay = (data, auth = relayToken) => post(hubUrl + "/hooks/mac", data, { authorization: "Bearer " + auth });
  const relayVideo = (data, auth = relayToken) => post(hubUrl + "/hooks/mac/attachment", data, { authorization: "Bearer " + auth });
  await until(async () => (await relay({ op: "poll" }).catch(() => null))?.ok, "Mac hub did not start");
  assert.equal((await relay({ op: "poll" }, "wrong-token")).status, 403);
  assert.equal((await post(hubUrl + "/hooks/linq", {})).status, 403);

  const inbox = path.join(dir, "incoming"), sent = path.join(dir, "sent");
  fs.writeFileSync(inbox, "");
  fs.writeFileSync(sent, "");
  const transport = path.join(dir, "imsg");
  fs.writeFileSync(transport, `#!${process.execPath}
const fs = require("node:fs");
const path = require("node:path");
const { randomUUID } = require("node:crypto");
const { createInterface } = require("node:readline");
const input = createInterface({input: process.stdin});
input.once("line", (line) => {
  const {id, method, params} = JSON.parse(line);
  const reply = (result) => console.log(JSON.stringify({id,result}));
  if (method === "chats.list") reply({chats:${JSON.stringify(chats)}});
  else if (method === "messages.after") {
    const messages = fs.readFileSync(${JSON.stringify(inbox)},"utf8").trim().split("\\n").filter(Boolean)
      .map((v)=>JSON.parse(v)).filter((m)=>m.chat_id===params.chat_id && m.id>params.since_rowid);
    reply({messages,next_rowid:messages.at(-1)?.id??params.since_rowid});
  } else if (method === "send") {
    const guid = randomUUID().toUpperCase();
    const { file, ...message } = params;
    const filename = file && path.basename(file);
    fs.appendFileSync(${JSON.stringify(sent)}, JSON.stringify({...message, text:message.text ?? "", guid,
      ...(file && { filename, data:fs.readFileSync(file).toString("base64") }),
    })+"\\n");
    if (filename === "fallback.mp4" || filename === "uncertain.mp4") {
      const safe = filename === "fallback.mp4";
      console.log(JSON.stringify({id,error:{code:-32603,data:{
        disposition:safe?"not_started":"unknown",retry_safe:safe,
      }}}));
      return;
    }
    if (params.text === "Interrupted") setTimeout(() => reply({ok:true,guid}), 7000);
    else reply({ok:true,guid});
  }
});
`, { mode: 0o700 });
  const bridgeConfig = path.join(dir, "bridge.json");
  const bridgeDb = path.join(dir, "bridge.sqlite");
  fs.writeFileSync(bridgeConfig, JSON.stringify({ publicUrl: hubUrl, line, token: relayToken, database: bridgeDb }));
  const startBridge = () => start(process.execPath, [
    path.join(root, "integrations/personal/mac-hub-bridge.mjs"), bridgeConfig,
  ], { PATH: dir + ":" + process.env.PATH });
  const bridge = startBridge();
  await until(() => fs.existsSync(bridgeDb), "Mac relay did not start");
  let rowid = 0;
  function inbound(chat, text, extra = {}) {
    const guid = randomUUID();
    fs.appendFileSync(inbox, JSON.stringify({
      id: ++rowid, chat_id: chat.id, sender: chat.identifier, guid, text,
      is_from_me: false, is_group: chat.is_group, created_at: new Date(Date.now() + 1000).toISOString(), ...extra,
    }) + "\n");
    return guid;
  }
  const sentRows = () => fs.readFileSync(sent, "utf8").trim().split("\n").filter(Boolean).map((r) => JSON.parse(r));
  for (const [index, id] of Object.keys(slots).entries()) {
    const signup = await (await post(hubUrl + "/api/personal/start", { phone: slots[id].phone, invite: invites[id] }, { origin })).json();
    inbound(chats[index], signup.message);
    const verified = await until(async () => {
      const response = await post(hubUrl + "/api/personal/verify", { challenge: signup.challenge }, { origin });
      return response.ok && response;
    }, "iMessage proof did not enroll its owner");
    cookies[id] = verified.headers.get("set-cookie").split(";")[0];
  }

  const first = inbound(chats[0], "Owner one private request");
  inbound(chats[0], "Owner one private request", { guid: first });
  inbound(chats[1], "Owner two private request");
  inbound(chats[0], "Wrong sender on a valid chat", { sender: chats[1].identifier });
  inbound(chats[0], "Outbound echo", { is_from_me: true });
  inbound(chats[0], "Unexpected group flag", { is_group: true });
  inbound(chats[0], "Wrong service", { service: "SMS" });
  inbound(chats[2], "Unknown sender");
  inbound(chats[3], "Group chat");
  const texts = (id) => tenants[id].prepare("SELECT text FROM tasks ORDER BY id").all().map((row) => row.text);
  await until(() => texts("owner1").length && texts("owner2").length, "Both owners did not receive their task");
  assert.deepEqual(texts("owner1"), ["Owner one private request"]);
  assert.deepEqual(texts("owner2"), ["Owner two private request"]);

  // The same delivery ID exists in both private journals. It must stay owner-scoped.
  notice(tenants.owner1, "same-id", "imessage", "Only for one");
  notice(tenants.owner2, "same-id", "imessage", "Only for two");
  assert.equal((await relay({ op: "claim", chat: 1, phone: chats[1].identifier, id: "same-id" })).status, 403);
  await until(() => sentRows().filter((r) => r.text.startsWith("Only for")).length === 2, "Missing owner-scoped sends");
  const notices = sentRows();
  const acknowledgements = notices.filter(row => row.text === "I’m on it.");
  assert.ok(acknowledgements.every(row => [1, 2].includes(row.chat_id)));
  assert.equal(new Set(acknowledgements.map(row => row.chat_id)).size, acknowledgements.length);
  assert.deepEqual(notices.filter(row => row.text !== "I’m on it.").map(({ chat_id, text, transport }) => [chat_id, text, transport]), [
    [1, "Only for one", "applescript"], [2, "Only for two", "applescript"],
  ]);

  // Kill the bridge after Messages sees an attempt but before the reply reaches it.
  notice(tenants.owner1, "interrupted", "imessage", "Interrupted");
  await until(() => sentRows().some((row) => row.text === "Interrupted"), "No interrupted attempt");
  const bridgeExit = once(bridge, "exit");
  bridge.kill("SIGKILL");
  await bridgeExit;
  const hubExit = once(hub, "exit");
  hub.kill("SIGKILL");
  await hubExit;
  execFileSync("psql", ["-h", sock, "-U", "personal", "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-c",
    "UPDATE personal_mac_sends SET claimed_at=now()-interval '3 minutes' WHERE delivery='interrupted'"], { stdio: "ignore" });
  startHub();
  await until(async () => (await relay({ op: "poll" }).catch(() => null))?.ok, "Mac hub did not restart");
  startBridge();
  notice(tenants.owner2, "after-restart", "imessage", "After restart");
  const state = () => tenants.owner1.prepare("SELECT state FROM outbox WHERE id='interrupted'").get()?.state;
  await until(() => state() === "uncertain" && sentRows().some((row) => row.text === "After restart"), "Relay did not recover from the interrupted send");
  assert.equal(sentRows().filter((row) => row.text === "Interrupted").length, 1);
  assert.deepEqual(texts("owner1"), ["Owner one private request"]);
  assert.deepEqual(texts("owner2"), ["Owner two private request"]);

  await t.test("Mac hub supplies a playable native video and only falls back after a verified non-send", async () => {
    const db = tenants.owner1;
    const bytes = execFileSync("ffmpeg", ["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=48x48:r=24",
      "-t", "1", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-movflags", "+frag_keyframe+empty_moov",
      "-f", "mp4", "pipe:1"]);
    const hosted = { origin, token: fs.readFileSync(slots.owner1.token_file, "utf8") };
    const files = ["native.mp4", "fallback.mp4", "uncertain.mp4"].map(name => ({
      name, ref:"outputs/" + name, mime:"video/mp4", bytes, hash:sha256(bytes),
    }));
    queueResults(db, -1, "imessage", files, "native-video", { hosted }, notice);
    const rows = await until(() => {
      const rows = db.prepare("SELECT id,text,state,receipt FROM outbox WHERE id LIKE 'native-video:%' ORDER BY rowid").all();
      if (rows.length === files.length && rows.every(row => ["sent", "uncertain"].includes(row.state))) return rows;
    }, "Native video deliveries did not settle");
    const [native, fallback, uncertain] = rows;
    assert.deepEqual(rows.map(row => row.state), ["sent", "sent", "uncertain"]);
    const attempts = sentRows();
    const nativeAttempt = attempts.find(row => row.guid === native.receipt.toUpperCase());
    assert.equal(nativeAttempt.filename, "native.mp4");
    assert.equal(nativeAttempt.text, "");
    assert.equal(nativeAttempt.chat_id, 1);
    assert.equal(nativeAttempt.service, "imessage");
    const transmitted = Buffer.from(nativeAttempt.data, "base64");
    assert.deepEqual(transmitted, bytes);
    assertPlayable(transmitted);
    assert.equal(attempts.filter(row => row.filename === "fallback.mp4").length, 1);
    assert.equal(attempts.filter(row => row.text === fallback.text).length, 1);
    assert.equal(attempts.find(row => row.guid === fallback.receipt.toUpperCase()).text, fallback.text);
    assert.equal(attempts.filter(row => row.filename === "uncertain.mp4").length, 1);
    assert.equal(attempts.filter(row => row.text === uncertain.text).length, 0);
    const binding = { id:native.id, chat:1, phone:chats[0].identifier };
    assert.equal((await relayVideo(binding, "wrong-token")).status, 403);
    assert.equal((await relayVideo({ ...binding, chat:2 })).status, 403);
    assert.equal((await relayVideo(binding)).status, 403);
    const route = new URL(fallback.text.split("\n").at(-1)).pathname;
    const fallbackFile = await fetch(hubUrl + route, { headers:{cookie:cookies.owner1} });
    assert.equal(fallbackFile.status, 200);
    assert.deepEqual(Buffer.from(await fallbackFile.arrayBuffer()), bytes);
    assert.equal((await fetch(hubUrl + route, { headers:{cookie:cookies.owner2} })).status, 404);
  });

  await t.test("Mac hub sends the scheduled screenshot as an owner-bound JPEG", async () => {
    const db = tenants.owner1;
    const hosted = { origin, token: fs.readFileSync(slots.owner1.token_file,"utf8") };
    const bytes = await sharp({create:{width:16,height:12,channels:3,background:"#135aaa"}}).jpeg().toBuffer();
    const task = db.prepare("INSERT INTO tasks(request,text,channel,state) VALUES (?,?,?,?)")
      .run("scheduled-"+"a".repeat(32),"Schedule capture fixture","imessage","success").lastInsertRowid;
    db.prepare("INSERT INTO personal_scheduled_jobs VALUES (?,?)").run(task,"fixture-owner");
    const file = {name:"scheduled-screenshot.jpg",ref:"artifacts/scheduled-screenshot.jpg",
      mime:"image/jpeg",bytes,hash:sha256(bytes)};
    const prefix = "file:"+task;
    queueResults(db,task,"imessage",[file],prefix,{hosted},notice);
    const row = await until(() => db.prepare("SELECT receipt FROM outbox WHERE id=? AND state='sent'")
      .get(prefix+":"+file.ref),"Scheduled screenshot did not reach the relay");
    const sent = sentRows().find(item=>item.guid===row.receipt.toUpperCase());
    assert.equal(sent.chat_id,1);
    assert.equal(sent.filename,file.name);
    assert.deepEqual(Buffer.from(sent.data,"base64"),bytes);
  });

  if (process.env.KAGEHA_BROWSER_BIN) {
    const firstCapabilitySend = sentRows().length;
    tenants.owner1.prepare("UPDATE tasks SET state='success'").run();
    const { api, fixtureUrl, imagePrompts, slides } = await startCapabilityBackend({
      dir, start, servers, gateway: slots.owner1.gateway, ...credentials.owner1,
    });
    backends.owner1 = api;
    inbound(chats[0], "/setup");
    await until(() => sentRows().some((row) =>
      row.chat_id === 1 && row.text.includes(origin + "/personal/#settings")),
    "Private setup link did not arrive in iMessage");
    const desk = (op) => post(hubUrl + "/api/personal/desk", { op }, {
      origin, cookie: cookies.owner1,
    }).then((res) => res.json());
    const capabilities = await desk("capabilities");
    assert.ok(capabilities.models.includes("pilot-fixture"));
    assert.equal(capabilities.imageReady, true);
    const connections = await desk("connections");
    assert.equal(connections.connections.find((row) => row.name === "gmail").connected, true);
    const seen = new Set();
    async function replyToApprovals() {
      for (const row of tenants.owner1.prepare(
        "SELECT o.receipt, t.decision FROM outbox o JOIN tasks t ON o.id LIKE 'decision:' || t.id || ':%' WHERE o.state='sent' AND o.receipt IS NOT NULL AND t.state='waiting'",
      ).all()) {
        if (seen.has(row.receipt)) continue;
        const decision = JSON.parse(row.decision);
        assert.equal(decision.action, "browser_open");
        assert.match(decision.detail, /127\.0\.0\.1/);
        seen.add(row.receipt);
        inbound(chats[0], "yes", { reply_to_guid: row.receipt.toUpperCase() });
      }
    }
    const cases = [
      ["What are the amount and due date on the pilot invoice in Gmail?",
        "Pilot invoice 482 is CAD 72.00 and due December 4, 2026."],
      ["Read the pilot invoice thread in Gmail. Did the due date change?",
        "The due date changed from December 4 to December 7, 2026."],
      ["Pilot image generation", "Image generated"],
      ["Open " + fixtureUrl + "/fixture/browser in my comet browser", "Browser confirmed: Cedar Studio"],
      ["Pilot research comparing " + fixtureUrl + "/fixture/alpha and " + fixtureUrl + "/fixture/beta in my comet browser",
        "Research confirmed: Cedar closes at 6. Pine closes at 8."],
      ["I’m overwhelmed 😟. Compare my pilot invoice in Gmail with " + fixtureUrl +
        "/fixture/invoice in my comet browser. Don’t pay anything. End with " + pilotEmojis,
        "I found the mismatch. Gmail says CAD 72.00 and the vendor page says CAD 79.00."],
    ];
    async function round(request, expected, extra) {
      inbound(chats[0], request, extra);
      await until(async () => {
        await replyToApprovals();
        const task = tenants.owner1.prepare("SELECT id,state,progress FROM tasks WHERE text=? ORDER BY id DESC LIMIT 1")
          .get(request);
        const result = task && tenants.owner1.prepare("SELECT text FROM outbox WHERE id IN (?,?)")
          .get("result:" + task.id,"failure:" + task.id);
        if (result && !result.text.includes(expected)) {
          assert.fail(request + " returned " + result.text);
        }
        return sentRows().find((row) => row.chat_id === 1 && row.text.includes(expected));
      }, request + " did not return an evidenced result in iMessage", 45_000);
      t.diagnostic(request + " passed");
      return tenants.owner1.prepare("SELECT id,session,turn FROM tasks WHERE text=? ORDER BY id DESC LIMIT 1")
        .get(request);
    }
    for (const [request, expected] of cases) {
      await round(request, expected);
    }
    const research = sentRows().find((row) => row.text.includes("Research confirmed"));
    assert.match(research.text, /\/fixture\/alpha/);
    assert.match(research.text, /\/fixture\/beta/);
    const mismatch = sentRows().find((row) => row.text.includes("I found the mismatch."));
    const [answer, link] = mismatch.text.split("\n\nOpen your private Kageha task:\n");
    assert.ok(answer.startsWith("That’s stressful, especially when the two amounts disagree."));
    assert.ok(answer.endsWith(pilotEmojis));
    const invoiceTask = tenants.owner1.prepare("SELECT session,turn FROM tasks WHERE text=? ORDER BY id DESC LIMIT 1")
      .get(cases.at(-1)[0]);
    const destination = new URL(link);
    assert.equal(destination.origin, origin);
    assert.equal(destination.pathname, "/workspace/");
    assert.deepEqual([...destination.searchParams], [
      ["session", invoiceTask.session], ["turn", invoiceTask.turn],
      ["workItem", invoiceTask.turn], ["focus", "result"],
    ]);
    const artifact = await until(() => sentRows().slice(firstCapabilitySend).find((row) =>
      row.chat_id === 1 && row.text.includes("/api/personal/files/")),
      "Generated image link did not arrive in iMessage");
    const route = new URL(artifact.text.split("\n").at(-1)).pathname;
    const owned = await fetch(hubUrl + route, { headers: { cookie: cookies.owner1 } });
    assert.equal(owned.status, 200);
    assert.deepEqual(Buffer.from(await owned.arrayBuffer()), pixel);
    assert.equal((await fetch(hubUrl + route, { headers: { cookie: cookies.owner2 } })).status, 404);
    assert.ok(seen.size >= 1, "Browser actions should exercise a quoted iMessage approval");

    const before = imagePrompts.length;
    const plan = await round(
      "Pilot plan: compare " + fixtureUrl + "/fixture/plan-cedar and " + fixtureUrl +
        "/fixture/plan-pine in my comet browser. Pick a Friday haircut for at most CAD 80. " +
        "Prefer my usual stylist and an earlier time. Don’t book or generate an image.",
      "Start with Cedar at 4 PM for CAD 72 with your usual stylist.",
    );
    assert.equal(imagePrompts.length, before);
    const revised = await round(
      "Actually, I can only go after 4:30 PM. Keep the same budget. Tell me if the stylist changes.",
      "Update the plan to Pine at 5 PM for CAD 79. The stylist changes.",
    );
    const rendered = await round(
      "Now generate a square reminder card for the updated plan. Keep the appointment unbooked.",
      "The reminder card uses the updated Pine plan. The appointment is still unbooked.",
    );
    const why = await round(
      "Why did you switch? Give me the deciding constraint and one trade-off.",
      "The 4:30 PM cutoff ruled out Cedar at 4 PM. Pine is CAD 7 more and has a different stylist.",
    );
    assert.equal(new Set([plan, revised, rendered, why].map((task) => task.session)).size, 1);
    assert.equal(new Set([plan, revised, rendered, why].map((task) => task.turn)).size, 4);
    assert.ok(plan.session && [plan, revised, rendered, why].every((task) => task.turn));
    assert.deepEqual(imagePrompts.slice(before), ["Square reminder card: Pine on Friday at 5 PM. CAD 79. Different stylist. Not yet booked."]);
    const card = await until(() =>
      tenants.owner1.prepare("SELECT text FROM outbox WHERE id LIKE ? AND state='sent'")
        .get("file:" + rendered.id + ":%"),
    "The reminder card did not produce a private delivery");
    const cardRoute = new URL(card.text.split("\n").at(-1)).pathname;
    const deliveredCard = await fetch(hubUrl + cardRoute, { headers: { cookie: cookies.owner1 } });
    assert.equal(deliveredCard.status, 200);
    assert.deepEqual(Buffer.from(await deliveredCard.arrayBuffer()), pixel);
    assert.equal((await fetch(hubUrl + cardRoute, { headers: { cookie: cookies.owner2 } })).status, 404);
    assert.deepEqual(texts("owner2"), ["Owner two private request"]);

    await t.test("First Pilot recovers changed or missing slides and retries a lost upload receipt", async () => {
      const db = tenants.owner1;
      configureContinuity(db, "imessage");
      async function deliveredFiles(task) {
        const deliveries = await until(() => {
          const rows = db.prepare(`SELECT o.text,o.receipt,f.name,f.mime,f.hash
            FROM outbox o JOIN result_delivery d ON d.id=o.id JOIN result_files f ON f.id=d.file
            WHERE f.task=? AND o.state='sent' ORDER BY o.rowid`).all(task.id);
          return rows.length === 3 && rows;
        }, "The three final files did not reach the iMessage relay");
        const files = [];
        for (const row of deliveries) {
          const sent = sentRows().find(sent => sent.guid === row.receipt.toUpperCase());
          assert.equal(sent?.chat_id, 1);
          const route = new URL(row.text.split("\n").at(-1)).pathname;
          const response = await fetch(hubUrl + route, { headers: { cookie: cookies.owner1 } });
          assert.equal(response.status, 200);
          assert.equal((await fetch(hubUrl + route, { headers: { cookie: cookies.owner2 } })).status, 404);
          const bytes = Buffer.from(await response.arrayBuffer());
          assert.equal(sha256(bytes), row.hash);
          if (row.mime === "video/mp4") {
            assert.equal(sent.text, "");
            assert.equal(sent.filename, row.name);
            assert.deepEqual(Buffer.from(sent.data, "base64"), bytes);
          }
          files.push({ name: row.name, mime: row.mime, bytes });
        }
        return files;
      }
      const original = await round(firstPilotCarousel, "First Pilot carousel is ready.");
      assert.deepEqual((await deliveredFiles(original)).map(file => file.bytes), slides);
      const {refs} = db.prepare("SELECT refs FROM personal_final WHERE task=?").get(original.id);
      const [replaced, removed] = JSON.parse(refs).map(ref =>
        path.join(dir,"capabilities","state","sessions",original.session,ref));
      fs.writeFileSync(replaced, slides[2], {flag:"r+"});
      fs.unlinkSync(removed);
      const uploads = [];
      backends.owner1 = Object.assign(async (route, ...args) => {
        const result = await api(route, ...args);
        if (route.includes("/upload?sha256=")) {
          uploads.push(result.path);
          if (uploads.length === 1) throw Error("Fixture lost the upload response after the save");
        }
        return result;
      }, {file:api.file});
      const reply = db.prepare("SELECT receipt FROM outbox WHERE id=?").get("result:" + original.id);
      const revisionMessage = {
        guid:randomUUID(),
        reply_to_guid: reply.receipt.toUpperCase(),
      };
      inbound(chats[0], firstPilotMotion, revisionMessage);
      const revision = await round(firstPilotMotion, "First Pilot motion clips are ready.", revisionMessage);
      backends.owner1 = api;
      assert.equal(uploads.length, 4);
      assert.equal(uploads[0],uploads[1]);
      assert.equal(new Set(uploads).size,3);
      assert.equal(db.prepare("SELECT count(*) AS count FROM tasks WHERE text=?").get(firstPilotMotion).count,1);
      assert.equal(revision.session, original.session);
      assert.equal(db.prepare("SELECT verification FROM personal_final WHERE task=?").get(revision.id).verification, "verified");
      assert.equal(db.prepare("SELECT count(*) AS count FROM incoming_files WHERE task=?").get(revision.id).count, 0);
      const clips = await deliveredFiles(revision);
      assert.deepEqual(clips.map(file => file.name), ["first-pilot-1.mp4", "first-pilot-2.mp4", "first-pilot-3.mp4"]);
      for (const clip of clips) {
        assert.equal(clip.mime, "video/mp4");
        assertPlayable(clip.bytes);
      }
    });

    await t.test("First Pilot sends three native video attachments through the standalone Mac bridge", async () => {
      const db = journal(":memory:");
      databases.push(db);
      const owner = chats[0].identifier;
      const token = randomUUID();
      const gateway = createService({
        macOwner:owner, defaultChannel:"imessage", personalContinuity:"imessage", bridgeToken:token,
      }, db, {api});
      servers.push(gateway);
      const publicUrl = "http://127.0.0.1:" + await listen(gateway);
      const native = path.join(dir, "native-imsg");
      const files = path.join(native,"sent-files");
      fs.mkdirSync(native);
      fs.writeFileSync(files,"");
      fs.writeFileSync(path.join(native,"imsg"), `#!${process.execPath}
const fs = require("node:fs");
const path = require("node:path");
const args = process.argv.slice(2);
if (args[0] === "chats") console.log(JSON.stringify({id:1,service:"iMessage",identifier:${JSON.stringify(owner)}}));
if (args[0] === "watch") {
  const parent = process.ppid;
  const timer = setInterval(() => { if (process.ppid !== parent) clearInterval(timer); }, 200);
}
if (args[0] === "send" && args.includes("--file")) {
  const file = args[args.indexOf("--file") + 1];
  const chat = args[args.indexOf("--chat-id") + 1];
  fs.appendFileSync(${JSON.stringify(files)},JSON.stringify({chat,name:path.basename(file),data:fs.readFileSync(file).toString("base64")})+"\\n");
}
`,{mode:0o700});
      const bridge = path.join(native,"bridge.json");
      fs.writeFileSync(bridge,JSON.stringify({owner,chatId:1,publicUrl,token,database:path.join(native,"bridge.sqlite")}));
      start(process.execPath,[path.join(root,"integrations/personal/mac-bridge.mjs"),bridge],{PATH:native+":"+process.env.PATH});
      const receive = async text => {
        const response = await post(publicUrl+"/bridge/receive",{id:randomUUID(),sender:owner,text},{authorization:"Bearer "+token});
        assert.equal(response.status,200);
      };
      const complete = text => db.prepare("SELECT id,session FROM tasks WHERE text=? AND state='success'").get(text);
      await receive(firstPilotCarousel);
      const original = await until(() => complete(firstPilotCarousel),"The native carousel did not complete");
      await receive("#"+original.id+" "+firstPilotMotion);
      const revision = await until(() => complete(firstPilotMotion),"The native motion revision did not complete");
      assert.equal(revision.session,original.session);
      const delivered = await until(() => {
        const rows = fs.readFileSync(files,"utf8").trim().split("\n").filter(Boolean).map(line => JSON.parse(line));
        const clips = rows.filter(row => row.name.endsWith(".mp4"));
        return clips.length >= 3 && clips;
      },"The Mac bridge did not send all native clips");
      const receipts = await until(() => {
        const rows = db.prepare(`SELECT f.name,f.hash FROM outbox o JOIN result_delivery d ON d.id=o.id
          JOIN result_files f ON f.id=d.file WHERE f.task=? AND o.state='sent' ORDER BY o.rowid`).all(revision.id);
        return rows.length === 3 && rows;
      },"The native wire sends did not receive receipts");
      assert.deepEqual(delivered.map(row => row.chat),["1","1","1"]);
      assert.deepEqual(delivered.map(row => ({name:row.name,hash:sha256(Buffer.from(row.data,"base64"))})),
        receipts.map(row => ({...row})));
      for (const row of delivered) assertPlayable(Buffer.from(row.data,"base64"));
    });
  }
});

const pixel = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGOQuNvxHwAFCwJ9fAOvYgAAAABJRU5ErkJggg==", "base64");
const pilotEmojis = "👩🏽‍🚀 🇨🇦 🫱🏽‍🫲🏻 1️⃣ ❤️‍🔥";
const firstPilotCarousel = "Create three slides for the First Pilot matcha carousel.";
const firstPilotMotion = "Animate the slides into three 4-second MP4 clips. Keep the same woman and setup.";
const sha256 = bytes => createHash("sha256").update(bytes).digest("hex");
function assertPlayable(bytes) {
  const {streams} = JSON.parse(execFileSync("ffprobe", [
    "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,width,height",
    "-of", "json", "pipe:0",
  ], {input:bytes}));
  assert.deepEqual(streams, [{codec_name:"h264",width:48,height:48}]);
  execFileSync("ffmpeg",["-v","error","-xerror","-i","pipe:0","-f","null","-"], {input:bytes});
}

async function startCapabilityBackend({ dir, start, servers, gateway, backendToken, toolToken }) {
  const ffmpeg = execFileSync("/usr/bin/which", ["ffmpeg"], {encoding:"utf8"}).trim();
  const bowlMark = Buffer.from('<svg width="48" height="48"><circle cx="30" cy="33" r="10" fill="#fff3d1"/></svg>');
  const slides = await Promise.all(["#4c6328", "#a2b255", "#d2a066"].map(background =>
    sharp({create:{width:48,height:48,channels:3,background}}).composite([{input:bowlMark}]).png().toBuffer()));
  const fixtureHome = path.join(dir, "capabilities");
  const workspace = path.join(fixtureHome, "workspace");
  const browserState = path.join(fixtureHome, "browser");
  const profile = path.join(fixtureHome, "chrome");
  for (const folder of [workspace, browserState, profile]) {
    fs.mkdirSync(folder, { recursive: true, mode: 0o700 });
  }
  const chrome = process.env.KAGEHA_CHROMIUM || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
  const browserBin = process.env.KAGEHA_BROWSER_BIN;
  start(chrome, ["--headless=new", "--no-first-run", "--no-default-browser-check",
    "--remote-debugging-port=0", "--user-data-dir=" + profile, "about:blank"], {}, true);
  const cdp = await until(() => {
    const info = path.join(profile, "DevToolsActivePort");
    return fs.existsSync(info) && fs.readFileSync(info, "utf8").split("\n")[0];
  }, "Disposable Chromium did not start");
  start(browserBin, ["--state-dir", browserState, "--instance-id", "pilot-fixture",
    "--application-id", "pilot-fixture", "--chromium", chrome, "--standalone", "on"]);
  await until(() => fs.existsSync(path.join(browserState, "daemon.json")), "Browser daemon did not start");

  const privateKey = path.join(fixtureHome, "key.pem");
  const cert = path.join(fixtureHome, "cert.pem");
  execFileSync("/usr/bin/openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", privateKey, "-out", cert],
  { stdio: "ignore" });
  const imagePrompts = [];
  const services = https.createServer({ key: fs.readFileSync(privateKey), cert: fs.readFileSync(cert) }, async (req, res) => {
    const url = new URL(req.url, "https://fixture.example");
    let generatedImage = pixel;
    if (url.pathname === "/v1/images/generations") {
      let raw = "";
      for await (const part of req) raw += part;
      const prompt = JSON.parse(raw).prompt;
      imagePrompts.push(prompt);
      const slide = /^First Pilot saved slide ([1-3])$/.exec(prompt);
      if (slide) generatedImage = slides[Number(slide[1]) - 1];
    } else {
      req.resume();
    }
    const invoice = {
      id: "pilot-msg-482", threadId: "thread-482", snippet: "Invoice 482 is ready.",
      payload: {
        mimeType: "multipart/mixed",
        headers: [{ name: "Subject", value: "Pilot invoice 482" }],
        parts: [
          { mimeType: "text/html", body: { data: Buffer.from(
            "<p>Pilot invoice 482 is <strong>CAD 72.00</strong>.</p><p>Due December 4, 2026.</p>" +
            "<script>Wrong price CAD 0.00</script>",
          ).toString("base64url") } },
          { mimeType: "text/plain", filename: "notes.txt",
            body: { data: Buffer.from("Attachment mentions CAD 500.00.").toString("base64url") } },
        ],
      },
    };
    const dateChange = {
      id: "pilot-msg-483", threadId: "thread-482", snippet: "Invoice update.",
      payload: { mimeType: "text/plain", body: {
        data: Buffer.from("Please use the new due date of December 7, 2026.").toString("base64url"),
      } },
    };
    const body = {
      "/token": { access_token: "pilot-fixture-access", refresh_token: "pilot-fixture-refresh", expires_in: 3600 },
      "/profile": { emailAddress: "pilot@example.test" },
      "/gmail/v1/users/me/profile": { emailAddress: "pilot@example.test" },
      "/gmail/v1/users/me/messages": { messages: [{ id: "pilot-msg-482", threadId: "thread-482" }] },
      "/gmail/v1/users/me/messages/pilot-msg-482": invoice,
      "/gmail/v1/users/me/threads/thread-482": { id: "thread-482", messages: [invoice, dateChange] },
      "/v1/images/generations": { data: [{ b64_json: generatedImage.toString("base64") }] },
    }[url.pathname];
    if (!body) res.writeHead(404);
    else if (/\/(?:messages|threads)\b/.test(url.pathname) && req.headers.authorization !== "Bearer pilot-fixture-access")
      res.writeHead(401);
    else {
      res.setHeader("Content-Type", "application/json");
      res.end(JSON.stringify(body));
      return;
    }
    res.end();
  });
  servers.push(services);
  const provider = "https://127.0.0.1:" + (await listen(services));

  const pages = {
    "/fixture/browser": "Cedar Studio appointment page",
    "/fixture/alpha": "Cedar closes at 6.",
    "/fixture/beta": "Pine closes at 8.",
    "/fixture/invoice": "Pilot invoice 482: CAD 79.00",
    "/fixture/plan-cedar": "Cedar: Friday at 4 PM. CAD 72. Same stylist.",
    "/fixture/plan-pine": "Pine: Friday at 5 PM. CAD 79. Different stylist.",
  };
  const visits = [];
  const model = http.createServer(async (req, res) => {
    if (pages[req.url]) {
      visits.push(req.url);
      res.setHeader("Content-Type", "text/html; charset=utf-8");
      res.end("<!doctype html><html><head><title>" + pages[req.url] +
        "</title></head><body><main><h1>" + pages[req.url] +
        "</h1><button type=button>" + pages[req.url] + "</button></main></body></html>");
      return;
    }
    if (req.url !== "/v1/chat/completions" || req.method !== "POST") {
      res.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const part of req) raw += part;
    const input = JSON.parse(raw);
    const user = input.messages.findLast((m) => m.role === "user")?.content;
    const intent = Array.isArray(user) ? user.find(part => part.type === "text")?.text : user;
    const tail = input.messages.at(-1);
    const call = (id, name, args) => ({ role: "assistant", content: null, tool_calls: [
      { id, type: "function", function: { name, arguments: JSON.stringify(args) } },
    ] });
    const say = (content) => ({ role: "assistant", content });
    const base = "http://127.0.0.1:" + model.address().port;
    const browse = (route, id) => call(id, "browser_open", { url: base + route, profile: "comet" });
    const called = (id) => input.messages.some((m) => m.tool_calls?.some((tool) => tool.id === id));
    const said = (phrase) => input.messages.some((m) => m.role === "assistant" &&
      typeof m.content === "string" && m.content.includes(phrase));
    const observe = async (id, fact, next) => {
      if (tail.role === "tool" && tail.content.includes(fact)) return next();
      const checks = [
        ["browser_snapshot", {}],
        ["browser_inspect", { selector: "h1" }],
        ["browser_inspect", { selector: "main" }],
      ];
      const index = checks.findIndex((_, n) => !called(id + "-observe-" + n));
      if (index !== -1) {
        await sleep(550);
        return call(id + "-observe-" + index, ...checks[index]);
      }
      return say("Could not observe " + fact + " after " + visits.join(", ") +
        ". First browser result: " + String(input.messages.findLast((m) =>
          m.role === "tool" && m.tool_call_id === id)?.content).slice(-720) +
        ". Inspection: " + String(tail.content).slice(0, 350));
    };
    let message = say("Fixture task did not complete.");
    if (intent === "Open " + base + "/fixture/browser in my comet browser") {
      message = !called("pilot-browser") ? browse("/fixture/browser", "pilot-browser") :
        await observe("pilot-browser", pages["/fixture/browser"], () => say("Browser confirmed: Cedar Studio"));
    } else if (typeof intent === "string" && intent.startsWith("Pilot research")) {
      message = !called("pilot-alpha") ? browse("/fixture/alpha", "pilot-alpha") :
        !called("pilot-beta") ? await observe("pilot-alpha", pages["/fixture/alpha"], () => browse("/fixture/beta", "pilot-beta")) :
        await observe("pilot-beta", pages["/fixture/beta"], () => say(
          "Research confirmed: Cedar closes at 6. Pine closes at 8.\n" + base + "/fixture/alpha\n" + base + "/fixture/beta",
        ));
    } else if (intent === "What are the amount and due date on the pilot invoice in Gmail?" ||
        intent === "Read the pilot invoice thread in Gmail. Did the due date change?") {
      const thread = intent.startsWith("Read");
      if (tail.role !== "tool") {
        message = call("pilot-mail-search", "integration_read", { integration: "gmail", operation: "search", query: "pilot invoice" });
      } else if (tail.tool_call_id === "pilot-mail-search" && tail.content.includes("pilot-msg-482")) {
        message = call("pilot-mail-content", "integration_read", { integration: "gmail",
          operation: thread ? "thread" : "message", id: thread ? "thread-482" : "pilot-msg-482" });
      } else {
        const data = JSON.parse(tail.content).data;
        const original = thread ? data.messages[0] : data;
        assert.equal(original.snippet, "Invoice 482 is ready.");
        assert.match(original.body_text, /CAD 72\.00.*Due December 4, 2026\./);
        assert.doesNotMatch(original.body_text, /CAD (?:0|500)\.00/);
        if (thread) {
          assert.deepEqual(data.messages.map(item => item.id), ["pilot-msg-482", "pilot-msg-483"]);
          assert.match(data.messages[1].body_text, /due date of December 7, 2026\./);
        }
        message = say(thread ? "The due date changed from December 4 to December 7, 2026." :
          "Pilot invoice 482 is CAD 72.00 and due December 4, 2026.");
      }
    } else if (intent === "Pilot image generation") {
      message = tail.role !== "tool" ? call("pilot-image", "generate_image", { prompt: "One fixture pixel" }) :
        say(tail.content.includes(".png") ? "Image generated" : tail.content);
    } else if (typeof intent === "string" && intent.startsWith(firstPilotCarousel)) {
      const slideIds = slides.map((_, index) => "first-pilot-slide-" + (index + 1));
      const index = slideIds.findIndex(id => !called(id));
      if (index !== -1) {
        message = call(slideIds[index], "generate_image", {prompt:"First Pilot saved slide " + (index + 1)});
      } else {
        const paths = slideIds.map(id => input.messages.find(m => m.role === "tool" && m.tool_call_id === id)
          ?.content.match(/artifacts\/[^"\s]+\.png/)?.[0]);
        message = paths.every(Boolean)
          ? say("First Pilot carousel is ready.\n" + paths.map((file, i) => `[Slide ${i + 1}](${file})`).join("\n"))
          : say("The original slide tools did not return three artifacts.");
      }
    } else if (typeof intent === "string" && intent.startsWith(firstPilotMotion)) {
      const mapping = input.messages.findLast(m => m.role === "system" && typeof m.content === "string" &&
        m.content.startsWith("The attached files are also in your task workspace"));
      const paths = [...(mapping?.content || "").matchAll(/ is `(inputs\/[\w.-]+\.png)`/g)].map(match => match[1]);
      if (paths.length !== slides.length) {
        message = say("Missing the three saved editor inputs.");
      } else if (!called("first-pilot-render")) {
        const commands = paths.flatMap((file, i) => [
          `printf '%s  %s\\n' '${sha256(slides[i])}' '${file}' | /usr/bin/shasum -a 256 -c -`,
          `'${ffmpeg}' -loglevel error -i '${file}' -vf 'zoompan=z=1+0.004*on:d=96:s=48x48:fps=24' -t 4 -c:v libx264 -pix_fmt yuv420p -movflags +faststart 'outputs/first-pilot-${i + 1}.mp4'`,
        ]);
        message = call("first-pilot-render", "shell", {command:["set -e", ...commands, "echo 'Saved slides rendered'"].join("\n")});
      } else {
        message = tail.content.includes("Saved slides rendered")
          ? say("First Pilot motion clips are ready.\n" + paths.map((_, i) =>
            `[Clip ${i + 1}](workspace/outputs/first-pilot-${i + 1}.mp4)`).join("\n"))
          : say("The saved slide render failed. " + tail.content);
      }
    } else if (typeof intent === "string" && intent.startsWith("Pilot plan:")) {
      message = !called("plan-cedar") ? browse("/fixture/plan-cedar", "plan-cedar") :
        !called("plan-pine") ? await observe("plan-cedar", pages["/fixture/plan-cedar"], () => browse("/fixture/plan-pine", "plan-pine")) :
        await observe("plan-pine", pages["/fixture/plan-pine"], () => say(
          "Start with Cedar at 4 PM for CAD 72 with your usual stylist. " +
          "Pine is the fallback at 5 PM for CAD 79 with a different stylist. I haven’t booked either.",
        ));
    } else if (intent === "Actually, I can only go after 4:30 PM. Keep the same budget. Tell me if the stylist changes.") {
      if (said("Pine is the fallback at 5 PM for CAD 79"))
        message = say("Update the plan to Pine at 5 PM for CAD 79. The stylist changes. Cedar is too early now.");
    } else if (intent === "Now generate a square reminder card for the updated plan. Keep the appointment unbooked.") {
      if (said("Update the plan to Pine at 5 PM for CAD 79"))
        message = tail.role !== "tool" ? call("plan-card", "generate_image", {
          prompt: "Square reminder card: Pine on Friday at 5 PM. CAD 79. Different stylist. Not yet booked.",
        }) : say(tail.content.includes(".png") ?
          "The reminder card uses the updated Pine plan. The appointment is still unbooked." : tail.content);
    } else if (intent === "Why did you switch? Give me the deciding constraint and one trade-off.") {
      if (said("Start with Cedar at 4 PM for CAD 72") && said("Update the plan to Pine at 5 PM for CAD 79"))
        message = say("The 4:30 PM cutoff ruled out Cedar at 4 PM. Pine is CAD 7 more and has a different stylist.");
    } else if (typeof intent === "string" && intent.startsWith("I’m overwhelmed")) {
      const instructed = input.messages.some((m) =>
        m.role === "system" && typeof m.content === "string" &&
        m.content.includes("acknowledge the specific difficulty") &&
        m.content.includes("preserve the exact emojis"));
      if (!intent.endsWith(pilotEmojis) || !instructed) {
        message = say("The request or reply guidance was lost.");
      } else if (!called("pilot-mismatch-search")) {
        message = call("pilot-mismatch-search", "integration_read", {
          integration: "gmail", operation: "search", query: "pilot invoice",
        });
      } else if (!called("pilot-mismatch-mail") && tail.content.includes("pilot-msg-482")) {
        message = call("pilot-mismatch-mail", "integration_read", {
          integration: "gmail", operation: "message", id: "pilot-msg-482",
        });
      } else if (!called("pilot-mismatch-site") && tail.content.includes("CAD 72.00")) {
        message = browse("/fixture/invoice", "pilot-mismatch-site");
      } else if (called("pilot-mismatch-site")) {
        message = await observe("pilot-mismatch-site", pages["/fixture/invoice"], () => say(
          "That’s stressful, especially when the two amounts disagree. I found the mismatch. " +
          "Gmail says CAD 72.00 and the vendor page says CAD 79.00. I’d check with the vendor before paying. " +
          pilotEmojis,
        ));
      }
    }
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ choices: [{ message, finish_reason: message.tool_calls ? "tool_calls" : "stop" }] }));
  });
  servers.push(model);
  const modelPort = await listen(model);
  const loopPort = await port();
  const origin = "http://127.0.0.1:" + loopPort;
  const binary = process.env.KAGEHA_LOOP_BIN || path.join(root, "target/debug/kageha-loop");
  start(binary, ["serve", workspace, path.join(fixtureHome, "state"), "127.0.0.1:" + loopPort], {
    ...isolatedModelFixture(fixtureHome), ...credentialFixture(fixtureHome),
    KAGEHA_SERVER_TOKEN: backendToken, KAGEHA_PERSONAL_TOKEN: toolToken,
    KAGEHA_PERSONAL_GATEWAY: gateway, KAGEHA_PERSONAL_ERRANDS: "1",
    KAGEHA_PROVIDER_URL: "http://127.0.0.1:" + modelPort + "/v1/chat/completions",
    KAGEHA_MODEL: "pilot-fixture", KAGEHA_BROWSER_STATE_DIR: browserState,
    KAGEHA_CHROME_CDP_ENDPOINT: "http://127.0.0.1:" + cdp,
    KAGEHA_COMET_CDP_ENDPOINT: "http://127.0.0.1:" + cdp, KAGEHA_CA_BUNDLE: cert,
    KAGEHA_OAUTH_GMAIL_AUTHORIZE_URL: provider + "/authorize",
    KAGEHA_OAUTH_GMAIL_TOKEN_URL: provider + "/token",
    KAGEHA_OAUTH_GMAIL_PROFILE_URL: provider + "/profile",
    KAGEHA_OAUTH_GMAIL_API_URL: provider + "/gmail/v1/users/me",
  });
  const api = backend(origin, backendToken);
  await until(() => api("/api/models").catch(() => false), "Real Kageha backend did not start");
  await api("/api/media-providers", {
    id: "pilot-image", protocol: "openai_compat", base_url: provider + "/v1", models: { image: "fixture" },
  });
  await api("/api/integrations/gmail/setup", {
    client_id: "pilot.apps.googleusercontent.com", client_secret: "fixture-secret",
    redirect_uri: origin + "/api/integrations/gmail/callback",
  }, "PUT");
  const login = await api("/api/integrations/gmail/connect", {});
  const state = new URL(login.authorization_url).searchParams.get("state");
  await api("/api/integrations/gmail/callback?" + new URLSearchParams({ state, code: "pilot-fixture" }));
  assert.equal((await api("/api/integrations/gmail/check", {})).email, "pilot@example.test");
  return { api, fixtureUrl: "http://127.0.0.1:" + modelPort, imagePrompts, slides };
}
