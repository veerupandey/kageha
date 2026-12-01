// Two real Rust hubs, a shared disposable PostgreSQL directory, real tenant
// gateways, and loopback Linq. Every phone number and credential is synthetic.
import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { journal } from "./assistant.mjs";
import { createService } from "./server.mjs";

const bin = process.env.KAGEHA_PERSONAL_BIN ||
  fileURLToPath(new URL("../../target/debug/kageha-personal", import.meta.url));
const line = "+16045550100";
const origin = "https://desk.example";

async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}

function close(server) {
  server.closeAllConnections();
  return new Promise(resolve => server.close(resolve));
}

async function stop(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  child.kill("SIGKILL");
  await exited;
}

async function until(value, description) {
  const deadline = Date.now() + 8_000;
  while (Date.now() < deadline) {
    const result = await value();
    if (result) return result;
    await sleep(50);
  }
  assert.fail("Timed out waiting for " + description);
}

async function setup(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-multi-hub-"));
  const sock = fs.mkdtempSync("/tmp/kp-dispatch-");
  const pg = path.join(dir, "pg");
  const servers = [], children = [], journals = [];
  t.after(async () => {
    await Promise.all(children.map(stop));
    await Promise.all(servers.map(close));
    for (const db of journals) db.close();
    if (fs.existsSync(path.join(pg, "postmaster.pid"))) {
      execFileSync("pg_ctl", ["-D", pg, "-m", "immediate", "stop"], { stdio: "ignore" });
    }
    fs.rmSync(dir, { recursive: true, force: true });
    fs.rmSync(sock, { recursive: true, force: true });
  });
  execFileSync("initdb", ["-D", pg, "-A", "trust", "-U", "personal", "--no-locale"], { stdio: "ignore" });
  execFileSync("pg_ctl", ["-D", pg, "-l", path.join(dir, "pg.log"), "-o", `-k ${sock} -c listen_addresses=''`, "-w", "start"], { stdio: "ignore" });
  const database = `host=${sock} user=personal dbname=postgres`;

  const messages = new Map();
  const accepted = new Map();
  const provider = http.createServer(async (req, res) => {
    const chat = /^\/chats\/([a-f0-9-]+)\/messages$/.exec(req.url)?.[1];
    if (req.method !== "POST" || !chat) return res.writeHead(404).end();
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const { message } = JSON.parse(Buffer.concat(chunks));
    const text = message.parts[0].value;
    const key = message.idempotency_key;
    const delivery = messages.get(text);
    if (!delivery || !key) return res.writeHead(400).end();
    const receipt = accepted.get(key) ?? { id: randomUUID() };
    accepted.set(key, receipt);
    delivery.posts.push({ chat, key, text, receipt: receipt.id, hub: req.headers.authorization });
    if (delivery.holdCarrier && delivery.posts.length === 1) {
      delivery.carrierResponse = res;
      return;
    }
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify({ message: receipt }));
  });
  servers.push(provider);
  const providerPort = await listen(provider);
  const desk = http.createServer((req, res) => {
    if (req.method !== "POST" || req.url !== "/desk") return res.writeHead(404).end();
    req.resume();
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify({ events: [], unresolved: [] }));
  });
  servers.push(desk);
  const instance = `http://127.0.0.1:${await listen(desk)}`;
  const slots = {};
  const owners = {};
  for (const [index, id] of ["primary", "secondary"].entries()) {
    const phone = `+1604555010${index + 1}`;
    const chat = randomUUID();
    const token = randomUUID();
    const tokenFile = path.join(dir, `${id}.token`);
    fs.writeFileSync(tokenFile, token, { mode: 0o600 });
    const db = journal(path.join(dir, `${id}.sqlite`));
    journals.push(db);
    const owner = owners[id] = { chat, db, phone, holdNextReceipt: false, receiptRequests: 0, deliveryChecks: 0 };
    const server = createService({
      ownerPhone: phone,
      defaultChannel: "imessage",
      hosted: { token, origin, instance },
    }, db, { api() { throw Error("This delivery fixture has no model backend"); } });
    // Hold the first receipt before the real handler commits it. Other calls
    // follow the ordinary authenticated hosted gateway route.
    const [serve] = server.listeners("request");
    server.removeListener("request", serve);
    server.on("request", (req, res) => {
      if (req.method === "POST" && req.url === "/hosted/allow-delivery") owner.deliveryChecks++;
      if (req.method === "POST" && req.url === "/hosted/receipt") {
        owner.receiptRequests++;
        if (owner.holdNextReceipt) {
          owner.holdNextReceipt = false;
          owner.receiptResponse = res;
          return;
        }
      }
      return serve(req, res);
    });
    servers.push(server);
    slots[id] = { phone, gateway: `http://127.0.0.1:${await listen(server)}`, token_file: tokenFile, inviter: "Fixture" };
  }
  const config = path.join(dir, "hub.json");
  const firstConfig = path.join(dir, "first-hub.json");
  const frontend = path.join(dir, "frontend");
  fs.mkdirSync(frontend);
  fs.writeFileSync(path.join(frontend, "index.html"), "ready");
  const settings = { origin, line, frontend, imessage_signin: true };
  fs.writeFileSync(config, JSON.stringify({ ...settings, slots }));
  fs.writeFileSync(firstConfig, JSON.stringify({ ...settings, slots: { primary: slots.primary } }));

  async function start(hub, hubConfig = config) {
    const reservation = http.createServer();
    const port = await listen(reservation);
    await close(reservation);
    let errors = "";
    const child = spawn(bin, ["hub", hubConfig], {
      env: {
        ...process.env,
        PERSONAL_DATABASE_URL: database,
        PERSONAL_HUB_PORT: String(port),
        PERSONAL_PROVIDER_FIXTURE: `http://127.0.0.1:${providerPort}`,
        LINQ_WEBHOOK_SECRET: "whsec_" + Buffer.alloc(32, 42).toString("base64"),
        LINQ_API_TOKEN: hub,
      },
      stdio: ["ignore", "ignore", "pipe"],
    });
    children.push(child);
    child.stderr.on("data", chunk => { errors += chunk; });
    await until(async () => {
      assert.equal(child.exitCode, null, `${hub} exited early: ${errors}`);
      return fetch(`http://127.0.0.1:${port}/personal/index.html`)
        .then(response => response.ok, () => false);
    }, `${hub} HTTP service`);
    return child;
  }

  const first = await start("first-hub", firstConfig);
  for (const [id, { phone, chat }] of Object.entries(owners)) {
    // Seed verified owner routing directly in this isolated cluster. No
    // enrollment or carrier activity is needed to create the fixture owners.
    execFileSync("psql", [database, "-v", "ON_ERROR_STOP=1", "-c",
      `INSERT INTO personal_owners(id, phone, active, chat) VALUES ('${id}', '${phone}', true, '${chat}')`], { stdio: "ignore" });
  }

  function enqueue(owner, id, text, { holdCarrier = false } = {}) {
    const { db, chat } = owners[owner];
    const delivery = {
      id, posts: [], holdCarrier,
      status: () => db.prepare("SELECT state,receipt FROM outbox WHERE id=?").get(id),
      key: createHash("sha256").update(`${owner}/${chat}/${id}`).digest("hex"),
      rewriteText(next) {
        messages.set(next, delivery);
        db.prepare("UPDATE outbox SET text=? WHERE id=?").run(next, id);
      },
    };
    messages.set(text, delivery);
    db.prepare("INSERT INTO outbox(id,channel,text,created) VALUES(?,'imessage',?,?)").run(id, text, Date.now());
    return delivery;
  }

  return { accepted, enqueue, first, owners, start };
}

function assertPending(delivery) {
  assert.deepEqual({ ...delivery.status() }, { state: "pending", receipt: null });
}

async function assertSent(delivery, receipt) {
  await until(() => delivery.status().state === "sent", `gateway receipt for ${delivery.id}`);
  assert.deepEqual({ ...delivery.status() }, { state: "sent", receipt });
}

test("two hubs offer one Linq send in flight, then recover an unreturned receipt with the original key", { timeout: 35_000 }, async t => {
  const { accepted, enqueue, first, owners, start } = await setup(t);
  const text = "Primary owner's held result";
  const delivery = enqueue("primary", "result:101", text, { holdCarrier: true });
  await until(() => delivery.carrierResponse, "first carrier acceptance with response held");
  const post = delivery.posts[0];
  assert.deepEqual(post, { chat: owners.primary.chat, key: delivery.key, text, receipt: accepted.get(delivery.key)?.id, hub: "Bearer first-hub" });
  const standby = await start("standby-hub");

  const ack = enqueue("primary", "task-ack:101", "Primary owner's independent acknowledgement");
  const other = enqueue("secondary", "result:102", "Secondary owner's independent result");
  await until(() => ack.status().state === "sent" && other.status().state === "sent", "other lane and owner to progress while the first carrier response is held");
  await sleep(1_250); // More than two dispatcher poll intervals with both hubs listening.
  assert.equal(delivery.posts.length, 1, "the standby must not post while the first carrier request is in flight");
  assert.equal(ack.posts.length, 1);
  assert.equal(other.posts.length, 1);
  assert.equal(ack.posts[0].chat, owners.primary.chat);
  assert.equal(other.posts[0].chat, owners.secondary.chat);
  assert.equal(other.posts[0].hub, "Bearer standby-hub");
  assert.equal(first.exitCode, null);
  assert.equal(standby.exitCode, null);
  assertPending(delivery);
  assert.equal(delivery.carrierResponse.destroyed, false);

  await stop(first);
  await assertSent(delivery, post.receipt);
  assert.deepEqual(delivery.posts, [post, { ...post, hub: "Bearer standby-hub" }], "an unknown carrier response needs one replay of the same Linq key");
  assert.equal(accepted.size, 3, "each of the three logical deliveries was accepted once");
});

test("a standby replays a saved carrier receipt after the first hub dies before gateway commit", { timeout: 35_000 }, async t => {
  const { accepted, enqueue, first, owners, start } = await setup(t);
  const owner = owners.primary;
  owner.holdNextReceipt = true;
  const delivery = enqueue("primary", "result:201", "Carrier accepted before the gateway commit");
  await until(() => owner.receiptResponse, "the first hub to reach the gateway receipt route");
  const post = delivery.posts[0];
  assert.equal(post.hub, "Bearer first-hub");
  assert.equal(post.key, delivery.key);
  assertPending(delivery);
  const standby = await start("standby-hub");
  await sleep(1_250);
  assert.equal(standby.exitCode, null);
  assert.equal(owner.receiptResponse.destroyed, false);
  assert.equal(owner.receiptRequests, 1, "the standby must wait while the first receipt is in flight");
  assertPending(delivery);

  await stop(first);
  await assertSent(delivery, post.receipt);
  assert.equal(owner.receiptRequests, 2, "the standby delivers the saved receipt to the gateway");
  assert.deepEqual(delivery.posts, [post], "a durable carrier receipt suppresses another outbound Linq POST");
  assert.equal(accepted.size, 1);
});

test("a standby refuses to send a changed payload under an unresolved Linq key", { timeout: 35_000 }, async t => {
  const { accepted, enqueue, first, owners, start } = await setup(t);
  const original = "Original result with a lost carrier response";
  const delivery = enqueue("primary", "result:301", original, { holdCarrier: true });
  await until(() => delivery.carrierResponse, "first carrier acceptance of the original payload");
  const post = delivery.posts[0];
  assert.equal(post.key, delivery.key);
  assertPending(delivery);

  delivery.rewriteText("Changed text under the same outbox ID");
  await stop(first);
  const previousChecks = owners.primary.deliveryChecks;
  await start("standby-hub");
  await until(() => owners.primary.deliveryChecks >= previousChecks + 2 || delivery.posts.length > 1,
    "the standby to reconsider the changed pending row");
  assert.deepEqual(delivery.posts, [post], "the changed payload must never reach Linq");
  assertPending(delivery);

  delivery.rewriteText(original);
  await assertSent(delivery, post.receipt);
  assert.deepEqual(delivery.posts, [post, { ...post, hub: "Bearer standby-hub" }]);
  assert.equal(accepted.size, 1);
});
