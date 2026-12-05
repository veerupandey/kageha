// Disposable PostgreSQL cluster, two private instances, real hub and gateway.
// Providers run on loopback. No enrolled account, cloud host, or message recipient is used.
import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import { spawn, execFileSync, execFile } from "node:child_process";
import { promisify } from "node:util";
import { once } from "node:events";
import { createHash, createHmac, randomUUID } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { createService } from "./server.mjs";
import { ownerFileLink, queueResults } from "./results.mjs";
import { bookingScript } from "./booking-terms.mjs";
import { rememberedAppointmentTime } from "./appointment-followup.mjs";
import { connectionRecovery } from "./connections.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { advance } from "./runtime.mjs";
import { bindTopicSession, topicReceiver } from "./topic-routing.mjs";
import { vendorTurn } from "./vendor-dialogue.mjs";
import { hostedDesk } from "./hosted.mjs";
import { gmailInvitationWatch } from "./gmail-invitation-watch.mjs";
import {
  invitationMessage,
  scheduleInvitation,
} from "./invitation-message.mjs";
import { initActions } from "./actions.mjs";
import { runDue } from "./assistant.mjs";
import { monitorNotice } from "./monitors.mjs";
import twilio from "twilio";
const root = fileURLToPath(new URL("../../", import.meta.url));
const bin =
  process.env.KAGEHA_PERSONAL_BIN ||
  path.join(root, "target/debug/kageha-personal");
const now = () => Math.floor(Date.now() / 1000);
async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}
async function port() {
  const server = http.createServer();
  const p = await listen(server);
  await new Promise((r) => server.close(r));
  return p;
}
async function until(f) {
  for (let i = 0; i < 140; i++) {
    try {
      const v = await f();
      if (v) return v;
    } catch {}
    await sleep(100);
  }
  throw Error("Timed out waiting for local service");
}
const post = (url, data, headers = {}) =>
  fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: JSON.stringify(data),
  });

test("ordinary memory commands ignore parked questions and preserve exact Desk preference controls",async t=>{
  const db = journal(":memory:");
  initActions(db);
  configureContinuity(db,"imessage");
  const calls = [];
  const legacy = new Map([[41,"Quiet table"],[42,"Window seat"]]);
  const token = randomUUID();
  const backend = http.createServer(async (req,res) => {
    assert.equal(req.url,"/desk");
    assert.equal(req.headers.authorization,"Bearer "+token);
    const data = await new Promise((resolve,reject) => {
      const chunks = [];
      req.on("data",chunk=>chunks.push(chunk));
      req.on("end",()=>resolve(JSON.parse(Buffer.concat(chunks))));
      req.on("error",reject);
    });
    calls.push(data);
    let body;
    if (data.op === "list") body = {errands:[],preferences:[...legacy].map(([id,value])=>({id,value}))};
    if (data.op === "remember") {
      legacy.set(43,data.note);
      body = {saved:true};
    }
    if (data.op === "forget") {
      assert.ok(legacy.delete(data.preference),"Legacy forget must use the exact saved ID");
      body = {removed:true};
    }
    assert.ok(body,data.op);
    res.setHeader("content-type","application/json");
    res.end(JSON.stringify(body));
  });
  const port = await listen(backend);
  t.after(async ()=>{
    backend.closeAllConnections();
    await new Promise(resolve=>backend.close(resolve));
    db.close();
  });
  const ownerPhone = "+16045550100";
  const cfg = {ownerPhone,personalContinuity:"imessage",personalTopicRouting:"imessage",
    hosted:{token,instance:"http://127.0.0.1:"+port,origin:"https://desk.example"}};
  const unused = route => assert.fail("Explicit memory and exact controls need no classifier or native tool in this fixture: "+route);
  const prompts = [];
  const routed = topicReceiver(db,cfg,unused,receive);
  const service = hostedDesk(db,cfg,unused,null,input=>{
    prompts.push(input);
    return routed(input);
  });
  for (let index=1;index<=4;index++) {
    const decision = {action:"ask_human",approval_id:"parked-"+index,question:"Which image should I use?"};
    const task = db.prepare("INSERT INTO tasks(request,text,channel,session,turn,state,decision) VALUES(?,?,'imessage',?,?,'waiting',?)")
      .run("parked-"+index,"Unrelated image project "+index,"session-"+index,"turn-"+index,JSON.stringify(decision)).lastInsertRowid;
    const message = "decision:"+task+":"+decision.approval_id;
    notice(db,message,"imessage",decision.question);
    db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run("parked-receipt-"+index,message);
  }
  const send = (id,text,reply)=>service.inbox({id,text,reply,sender:ownerPhone,files:[]});
  const native = [
    ["save","Remember that the Alder prototype’s accent is burnt orange."],
    ["recall","What do you remember about the Alder prototype?"],
    ["correct","Correction for the same saved private note. The accent is terracotta."],
    ["note-update","The time in that saved clinic note is out of date. It is now 4:13 p.m. Please correct the note."],
    ["standing","My standing preference for prototype labels is three words without emoji."],
    ["forget","Could you please forget the private note about the Alder prototype."],
    ["exact-content","Remember the private note uses project code #300 for future chats.","parked-receipt-missing"],
  ];
  for (const [id,text,receipt] of native) {
    await send(id,text,receipt);
    const task = db.prepare("SELECT text,state,session FROM tasks WHERE request=?").get(requestId("linq:"+id));
    assert.deepEqual({...task},{text,state:"queued",session:null});
  }
  await send("save",native[0][1]);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks WHERE state='queued'").get().n,native.length);
  assert.ok(prompts.every(input=>input.standaloneMemory === true));
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks WHERE state='waiting'").get().n,4);

  const callCount = calls.length;
  assert.deepEqual(await send("dismiss","Forget it, please."),{reply:"Okay."});
  assert.equal(calls.length,callCount);
  assert.match((await send("setting","Please remember that I prefer brief answers.")).reply,/your default/);
  const listed = (await send("preferences","My preferences")).reply;
  assert.match(listed,/format — brief/);
  assert.match(listed,/41\. Quiet table/);
  assert.match((await send("clear-setting","Forget my communication format preference.")).reply,/cleared/);
  assert.equal((await send("booking","Remember for my bookings that I need a quiet corner.")).saved,true);
  assert.equal(legacy.get(43),"I need a quiet corner.");
  assert.equal((await send("legacy-id","Forget #42.")).removed,true);
  assert.equal((await send("legacy-value","Forget Quiet table")).removed,true);
  assert.equal((await send("legacy-value","Forget Quiet table")).removed,true);
  assert.deepEqual(calls.filter(call=>call.op==="forget").map(call=>call.preference),[42,41]);
  assert.deepEqual(calls.filter(call=>call.op==="remember").map(call=>call.note),["I need a quiet corner."]);

  await send("quoted","Remember the blue image for this layout.","parked-receipt-1");
  assert.equal(prompts.at(-1).quotedReceipt,"parked-receipt-1");
  assert.equal(prompts.at(-1).standaloneMemory,undefined);
});

test("the Personal desk manages the email home workspace through its owner route", async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "personal-email-workspace-"));
  const tokenFile = path.join(dir, "home.token");
  const token = randomUUID();
  fs.writeFileSync(tokenFile, token, { mode: 0o600 });
  const requests = [];
  const home = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString()) : null;
    requests.push([req.headers.authorization, req.method, req.url, body]);
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify({ state: body ? "paused" : "enabled", mailbox_email: "assistant@example.com" }));
  });
  const cfg = {
    ownerPhone: "+16045550100",
    hosted: { token: randomUUID(), origin: "https://desk.example", instance: "http://127.0.0.1:1" },
    emailCommandWorkspace: { origin: "http://127.0.0.1:" + await listen(home), tokenFile },
  };
  const db = journal(path.join(dir, "personal.sqlite"));
  let server;
  t.after(async () => {
    await Promise.all([server, home].filter(Boolean).map(listener => new Promise(resolve => listener.close(resolve))));
    db.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  server = createService(cfg, db, { api: async route => assert.fail(route) });
  const desk = "http://127.0.0.1:" + await listen(server) + "/hosted/desk";
  const headers = { "x-personal-owner": cfg.ownerPhone, authorization: "Bearer " + cfg.hosted.token };
  assert.equal((await post(desk, { op: "email_commands" })).status, 403);
  assert.deepEqual(await (await post(desk, { op: "email_commands" }, headers)).json(), {
    state: "enabled", mailbox_email: "assistant@example.com", separate_workspace: true,
  });
  const pause = await post(desk, { op: "email_commands", change: { op: "pause" } }, headers);
  assert.equal((await pause.json()).state, "paused");
  assert.deepEqual(requests, [
    ["Bearer " + token, "GET", "/api/email-commands", null],
    ["Bearer " + token, "POST", "/api/email-commands", { op: "pause" }],
  ]);
});

for (const imessageSignin of [false, true])
  test(
    "hosted owner isolation and errands with " +
      (imessageSignin ? "iMessage" : "SMS") +
      " verification",
    async (t) => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-desk-"));
      const pg = path.join(dir, "pg");
      // A short UNIX socket path also works on macOS.
      const sock = fs.mkdtempSync("/tmp/kp-pg-");
      const children = [],
        servers = [],
        journals = [];
      t.after(async () => {
        for (const c of children) {
          if (c.exitCode === null && c.signalCode === null) {
            const exit = once(c, "exit");
            c.kill();
            await exit;
          }
        }
        for (const s of servers) {
          s.closeAllConnections();
          await new Promise((r) => s.close(r));
        }
        for (const db of journals) db.close();
        if (fs.existsSync(path.join(pg, "postmaster.pid")))
          execFileSync("pg_ctl", ["-D", pg, "-m", "immediate", "stop"], {
            stdio: "ignore",
          });
        fs.rmSync(dir, { recursive: true, force: true });
        fs.rmSync(sock, { recursive: true, force: true });
      });
      execFileSync(
        "initdb",
        ["-D", pg, "-A", "trust", "-U", "personal", "--no-locale"],
        { stdio: "ignore" },
      );
      execFileSync(
        "pg_ctl",
        [
          "-D",
          pg,
          "-l",
          path.join(dir, "pg.log"),
          "-o",
          "-k " + sock + " -c listen_addresses=''",
          "-w",
          "start",
        ],
        { stdio: "ignore" },
      );
      const sends = [],
        uploads = [],
        deletedMedia = [];
      const tapbackRequests = new Map();
      const mediaId = randomUUID();
      const incomingVideoRequests = [];
      const durableVideo = Buffer.alloc(7 * 1024 * 1024, 37);
      const durableVideoRequests = [];
      const fixture = http.createServer(async (req, res) => {
        let body = "";
        for await (const b of req) body += b;
        res.setHeader("content-type", "application/json");
        if (req.url.endsWith("/Verifications"))
          return res.end('{"status":"pending"}');
        if (req.url.endsWith("/VerificationCheck"))
          return res.end(
            JSON.stringify({
              status:
                new URLSearchParams(body).get("Code") === "123456"
                  ? "approved"
                  : "pending",
            }),
          );
        if(req.url==="/incoming-test.mov" && req.method==="GET"){
          res.setHeader("content-type","video/quicktime");return res.end("fixture video bytes");
        }
        if (req.url === "/durable-incoming.mov" && req.method === "GET") {
          durableVideoRequests.push(req.headers.authorization);
          if (durableVideoRequests.length === 1) {
            // Hold the first transfer open until the hub process is killed.
            return;
          }
          res.setHeader("content-type", "video/quicktime");
          return res.end(durableVideo);
        }
        if (req.method === "GET" && req.url === "/incoming-expired.mov") {
          incomingVideoRequests.push(["expired", req.headers.authorization]);
          res.writeHead(403);
          return res.end();
        }
        if (req.method === "GET" && req.url === "/attachments/" + mediaId) {
          incomingVideoRequests.push(["metadata", req.headers.authorization]);
          return res.end(JSON.stringify({
            id: mediaId,
            filename: "recovered.mov",
            content_type: "video/quicktime",
            download_url: "http://127.0.0.1:" + fixture.address().port + "/incoming-fresh.mov",
          }));
        }
        if (req.method === "GET" && req.url === "/incoming-fresh.mov") {
          incomingVideoRequests.push(["fresh", req.headers.authorization]);
          res.setHeader("content-type", "video/quicktime");
          return res.end("recovered video bytes");
        }
        if (req.url === "/attachments" && req.method === "POST")
          return res.end(
            JSON.stringify({
              attachment_id: mediaId,
              upload_url:
                "http://127.0.0.1:" + fixture.address().port + "/upload",
              required_headers: { "content-type": JSON.parse(body).content_type },
            }),
          );
        if (req.url === "/upload" && req.method === "PUT") {
          uploads.push(body);
          return res.end("{}");
        }
        if (req.url.startsWith("/attachments/") && req.method === "DELETE") {
          deletedMedia.push(req.url);
          res.writeHead(204);
          return res.end();
        }
        const target = /^\/messages\/([a-f0-9-]+)(\/reactions)?$/.exec(req.url);
        const tapback = target && tapbackRequests.get(target[1]);
        if (tapback && req.method === "POST" && target[2]) {
          tapback.firstPostAt ??= Date.now();
          tapback.posts.push(JSON.parse(body));
          res.statusCode = tapback.status;
          return res.end("{}");
        }
        if (tapback && req.method === "GET" && !target[2]) {
          tapback.checks++;
          return res.end(JSON.stringify({
            id:target[1],parts:[{reactions:tapback.posts.map(body => ({
              is_me:true,type:body.type,custom_emoji:body.custom_emoji,
            }))}],
          }));
        }
        if (req.url.includes("/chats/")) {
          const data = JSON.parse(body);
          sends.push(data);
          return res.end(JSON.stringify({ message: { id: randomUUID() } }));
        }
        res.writeHead(404);
        res.end("{}");
      });
      servers.push(fixture);
      const providers = await listen(fixture);
      const key = Buffer.alloc(32, 41);
      const origin = "https://desk.example",
        line = "+16045550100";
      const env = {
        ...process.env,
        PERSONAL_DATABASE_URL:
          "host=" + sock + " user=personal dbname=postgres",
        LINQ_WEBHOOK_SECRET: "whsec_" + key.toString("base64"),
        LINQ_API_TOKEN: "fixture",
        TWILIO_ACCOUNT_SID: "fixture",
        TWILIO_AUTH_TOKEN: "fixture",
        TWILIO_VERIFY_SERVICE: "fixture",
        PERSONAL_PROVIDER_FIXTURE: "http://127.0.0.1:" + providers,
      };
      const start = (args, more) => {
        const child = spawn(bin, args, {
          env: { ...env, ...more },
          stdio: ["ignore", "ignore", "pipe"],
        });
        children.push(child);
        child.stderr.on("data", (chunk) => process.stderr.write(chunk));
        return child;
      };
      const slots = {},
        tenants = {};
      for (const [index, id] of ["one", "two"].entries()) {
        const deskPort = await port(),
          token = randomUUID();
        start(["instance"], {
          PERSONAL_INSTANCE_TOKEN: token,
          PERSONAL_INSTANCE_PORT: String(deskPort),
          PERSONAL_ERRANDS_DB: path.join(dir, id + ".db"),
        });
        const instance = "http://127.0.0.1:" + deskPort;
        await until(
          async () =>
            (
              await post(
                instance + "/desk",
                { op: "list" },
                { authorization: "Bearer " + token },
              )
            ).ok,
        );
        const db = journal(":memory:");
        journals.push(db);
        const phone = "+1604555010" + (index + 1),
          toolToken = randomUUID();
        const cfg = {
          ownerPhone: phone,
          hosted: { token, origin, instance },
          defaultChannel: "imessage",
          imessageTapbacks: imessageSignin && id === "one",
          backendToken: randomUUID(),
          bridgeToken: randomUUID(),
          toolToken,
        };
        const api = async (route) => {
          if (route === "/api/chat/cancel") return { cancelled: true };
          if (route.includes("/events?"))
            return {
              events: [
                {
                  tool_card: {
                    id: "browser-verified",
                    name: "browser_snapshot",
                    status: "done",
                    result_preview:
                      JSON.stringify({matches:{items:[{visible:true,text:"Orto\nReservation confirmed for four, Friday at 7:30 PM.\n\nReference RES-123."}]}}),
                  },
                },
                {
                  tool_card: {
                    id: "vendor-contact",
                    name: "browser_inspect",
                    status: "done",
                    result_preview:
                      "Cedar Hair Studio. Call +1 (604) 555-0135 for appointments.",
                  },
                },
                {
                  tool_card: {
                    id: "original-appointment",
                    name: "browser_snapshot",
                    status: "done",
                    result_preview:
                      "Cedar Hair Studio\nHaircut appointment confirmed for Friday at 3 PM. Reference HAIR-654.",
                  },
                },
                {
                  tool_card: {
                    id: "revised-appointment",
                    name: "browser_snapshot",
                    status: "done",
                    result_preview:
                      "Cedar Hair Studio\nHaircut appointment rescheduled to Friday at 4 PM. Reference HAIR-654.",
                  },
                },
                {
                  tool_card: {
                    id: "stale-amendment",
                    name: "browser_snapshot",
                    status: "done",
                    result_preview:
                      "Cedar Hair Studio\nHaircut appointment rescheduled to Friday at 3 PM. Reference HAIR-654.",
                  },
                },
              ],
            };
          if (route === "/api/models")
            return {
              all: [{ id: id + "/ready", ready: true }, { id: id + "/locked", ready: false }],
              default_model: id + "/ready",
            };
          if (route === "/api/media-providers")
            return { providers: { image: [{ id: "fixture-image", ready: id === "one" }] } };
          if (route === "/api/provider-setup/roles")
            return { saved: true };
          if (route === "/api/integrations/gmail/connect")
            return {
              authorization_url:
                "https://accounts.google.com/o/oauth2/v2/auth?state=" +
                id.repeat(12),
            };
          if (route.startsWith("/api/integrations/gmail/callback?")) {
            const answer = new URL(route, "http://localhost").searchParams;
            if (
              answer.get("state") !== id.repeat(12) ||
              answer.get("code") !== "test-code"
            )
              throw Object.assign(Error("Wrong owner or code"), {
                status: 400,
              });
            return { ok: true };
          }
          if (route.startsWith("/api/integrations/"))
            return { configured: true, connected: false };
          throw Error("Fixture backend has no running model");
        };
        const server = createService(cfg, db, { api });
        servers.push(server);
        const gateway = "http://127.0.0.1:" + (await listen(server));
        const file = path.join(dir, id + ".token");
        fs.writeFileSync(file, token, { mode: 0o600 });
        slots[id] = {
          gateway,
          phone,
          token_file: file,
          inviter: "The Kageha team",
        };
        tenants[id] = { db, gateway, toolToken, token, instance };
      }
      const config = path.join(dir, "hub.json");
      fs.writeFileSync(
        config,
        JSON.stringify({
          slots,
          imessage_signin: imessageSignin,
          origin,
          line,
          frontend: path.join(root, "frontend/dist-personal"),
        }),
      );
      const hp = await port(),
        hub = "http://127.0.0.1:" + hp;
      const invites = Object.fromEntries(
        Object.keys(slots).map((id) => [
          id,
          execFileSync(bin, ["invite", config, id], { env, encoding: "utf8" })
            .trim()
            .split("=")[1],
        ]),
      );
      let hubProcess = start(["hub", config], { PERSONAL_HUB_PORT: String(hp) });
      await until(
        async () =>
          (await post(hub + "/api/personal/invite", { invite: invites.one }))
            .ok,
      );
      const chat = randomUUID(),
        chatTwo = randomUUID(),
        d = {
          id: randomUUID(),
          service: "iMessage",
          direction: "inbound",
          sender_handle: { handle: slots.one.phone, is_me: false },
          chat: { id: chat, is_group: false, owner_handle: { handle: line } },
          parts: [
            {
              type: "text",
              value:
                "Book a quiet Italian table for four Friday at 7, with no deposit.",
            },
          ],
        };
      const envelope = {
        event_type: "message.received",
        event_id: randomUUID(),
        webhook_version: "2026-02-03",
        data: d,
      };
      const postgres = async sql => (await promisify(execFile)("psql",
        ["-X", "-A", "-t", "-h", sock, "-U", "personal", "-d", "postgres", "-c", sql])).stdout.trim();
      const queuedInbound = async message => {
        assert.match(message, /^[a-f0-9-]{36}$/);
        const row = await postgres(`SELECT row_to_json(q) FROM (
          SELECT attempts, payload IS NOT NULL AS pending, claim IS NOT NULL AS leased, failed
          FROM personal_linq_inbound WHERE message='${message}') q`);
        return row ? JSON.parse(row) : null;
      };
      async function hook(event, ts = now(), valid = true, waitForIngress = true) {
        const body = JSON.stringify(event),
          id = event.event_id;
        const sig = createHmac("sha256", key)
          .update(id + "." + ts + "." + body)
          .digest("base64");
        const response = await post(hub + "/hooks/linq", event, {
          "webhook-id": id,
          "webhook-timestamp": String(ts),
          "webhook-signature": "v1," + (valid ? sig : "invalid"),
        });
        const source = event.data;
        const sender = source.sender_handle?.handle;
        const selectedChat = sender === slots.one.phone ? chat : sender === slots.two.phone ? chatTwo : null;
        const pairing = imessageSignin && source.parts?.length === 1 &&
          source.parts[0].value?.startsWith("Sign in to my Kageha desk ");
        if (waitForIngress && response.ok && event.event_type === "message.received" &&
            source.service === "iMessage" && source.direction === "inbound" && source.sender_handle?.is_me === false &&
            selectedChat === source.chat.id && source.chat.is_group === false && source.chat.owner_handle?.handle === line &&
            source.parts?.length && !pairing) {
          const ingested = await until(async () => {
            const job = await queuedInbound(source.id);
            return job && !job.pending && job;
          });
          assert.equal(ingested.failed, false);
        }
        return response;
      }
      const cookies = {};
      for (const id of Object.keys(slots)) {
        const call = (op, data) =>
          post(hub + "/api/personal/" + op, data, { origin });
        assert.equal(
          (await (await call("invite", { invite: invites[id] })).json())
            .inviter,
          "The Kageha team",
        );
        const data = await (
          await call("start", { phone: slots[id].phone, invite: invites[id] })
        ).json();
        assert.equal(
          (await call("verify", { ...data, code: "000000" })).status,
          403,
        );
        if (imessageSignin) {
          const pairing = {
            ...envelope,
            event_id: randomUUID(),
            data: {
              ...d,
              id: randomUUID(),
              sender_handle: { handle: slots[id].phone, is_me: false },
              chat: { ...d.chat, id: id === "one" ? chat : chatTwo },
              parts: [{ type: "text", value: data.message }],
            },
          };
          const other = {
            ...pairing,
            data: {
              ...pairing.data,
              sender_handle: { handle: "+16045550199", is_me: false },
            },
          };
          assert.equal((await hook(other)).status, 200);
          assert.equal(
            (await call("verify", { challenge: data.challenge })).status,
            403,
          );
          assert.equal(
            (
              await hook({
                ...pairing,
                data: {
                  ...pairing.data,
                  chat: { ...pairing.data.chat, is_group: true },
                },
              })
            ).status,
            200,
          );
          assert.equal(
            (await call("verify", { challenge: data.challenge })).status,
            403,
          );
          assert.equal((await hook(pairing)).status, 200);
          assert.equal(
            (
              await call("verify", {
                challenge: data.message.split(" ").at(-1),
              })
            ).status,
            403,
          );
        }
        const ok = await call("verify", { ...data, code: "123456" });
        assert.equal(ok.status, 200);
        cookies[id] = ok.headers.get("set-cookie").split(";")[0];
        assert.equal(
          (await call("verify", { ...data, code: "123456" })).status,
          403,
        );
        assert.equal(
          (await call("invite", { invite: invites[id] })).status,
          403,
        );
      }
      const desk = (id, v) =>
        post(hub + "/api/personal/desk", v, { origin, cookie: cookies[id] });
      if (imessageSignin) {
        const nativeToken = randomUUID();
        const tokenFile = path.join(dir, "native.token");
        fs.writeFileSync(tokenFile, nativeToken, {mode: 0o600});
        const signed = createHmac("sha256", nativeToken).update("kageha-webui-session-v1").digest("hex");
        const state = randomUUID();
        let completions = 0;
        const workspaceVisits = [];
        const native = http.createServer((req,res) => {
          if (req.headers.cookie !== "kageha_auth=" + signed || req.headers.authorization) {
            res.writeHead(401).end();
            return;
          }
          if (req.url === "/api/integrations/gmail/connect") {
            res.setHeader("content-type","application/json");
            return res.end(JSON.stringify({ authorization_url: "https://accounts.google.com/o/oauth2/v2/auth?state=" + state }));
          }
          if (req.url.startsWith("/api/integrations/gmail/callback?")) {
            const params = new URL(req.url,"http://localhost").searchParams;
            if (params.get("code") !== "fixture" || params.get("state") !== state) return res.writeHead(400).end();
            completions++;
          }
          res.setHeader("set-cookie","private=internal");
          const url = new URL(req.url,"http://localhost");
          if (url.pathname === "/") workspaceVisits.push(url.search);
          res.end(url.pathname === "/" ? "Native workspace" : "Native API");
        });
        servers.push(native);
        const nativePort = await listen(native);
        const configOne = path.join(dir,"workspace.json");
        const single = JSON.parse(fs.readFileSync(config,"utf8"));
        single.workspace = { owner: "one", backend: "http://127.0.0.1:" + nativePort, token_file: tokenFile };
        fs.writeFileSync(configOne, JSON.stringify(single));
        await assert.rejects(promisify(execFile)(bin, ["pair-workspace",configOne,"one"], {env}));
        single.slots = {one: slots.one};
        fs.writeFileSync(configOne, JSON.stringify(single));
        const portOne = await port();
        const site = "http://127.0.0.1:" + portOne;
        const workspaceHub = start(["hub",configOne], {PERSONAL_HUB_PORT:String(portOne)});
        const headers = {origin,cookie:cookies.one};
        await until(async () => (await fetch(site+"/workspace/",{redirect:"manual"})).status === 303);
        const focus = "session=fixture-chat&turn=fixture-turn&workItem=fixture-question&focus=question";
        const phoneHeaders = {"sec-fetch-site":"cross-site","sec-fetch-mode":"navigate","sec-fetch-dest":"document"};
        const handoffUrl = site+"/workspace/?"+focus;
        const phoneVisit = (url,extra) => new Promise((resolve,reject) => {
          http.get(url,{headers:{...phoneHeaders,...extra}},res=>{
            let body = "";
            res.setEncoding("utf8");
            res.on("data",chunk=>body+=chunk);
            res.on("end",()=>resolve({status:res.statusCode,location:res.headers.location,body}));
            res.on("error",reject);
          }).on("error",reject);
        });
        for (const unpaired of [{}, {cookie:cookies.two}, {cookie:cookies.one}]) {
          const visit = await phoneVisit(handoffUrl,unpaired);
          assert.equal(visit.status,303);
          assert.equal(visit.location,"/personal/#workspace&"+focus);
        }
        assert.equal(workspaceVisits.length,0);
        assert.equal((await fetch(site+"/api/sessions",{headers})).status,403);
        const {stdout} = await promisify(execFile)(bin, ["pair-workspace",configOne,"one"], {env});
        const code = stdout.trim();
        const pair = (h) => post(site+"/api/personal/pair-workspace",{code},h);
        assert.equal((await pair({origin,cookie:cookies.two})).status,403);
        assert.equal((await pair({...headers,origin:"https://other.example"})).status,403);
        assert.equal((await pair(headers)).status,200);
        assert.equal((await pair(headers)).status,403);
        const fromPhone = await phoneVisit(handoffUrl,{cookie:cookies.one});
        assert.equal(fromPhone.body,"Native workspace");
        assert.deepEqual(workspaceVisits,["?"+focus]);
        const forwarded = await phoneVisit(handoffUrl,{cookie:cookies.two});
        assert.equal(forwarded.status,303);
        assert.equal((await phoneVisit(handoffUrl,{cookie:cookies.one,"sec-fetch-dest":"iframe"})).status,403);
        assert.equal((await phoneVisit(site+"/api/sessions",{cookie:cookies.one})).status,403);
        const app = await fetch(site+"/workspace/",{headers});
        assert.equal(await app.text(),"Native workspace");
        assert.equal(app.headers.get("set-cookie"),null);
        assert.equal((await post(site+"/api/sessions",{}, {...headers, origin:"https://other.example"})).status,403);
        assert.equal((await fetch(site+"/api/sessions",{headers:{cookie:cookies.two}})).status,403);
        const data = await post(site+"/api/sessions",{},headers);
        assert.equal(await data.text(),"Native API");
        assert.match(data.headers.get("content-security-policy"),/sandbox/);
        assert.equal((await post(site+"/api/integrations/gmail/connect",{},headers)).status,200);
        const callbackPath = "/api/integrations/gmail/callback?state=" + state + "&code=fixture";
        const returned = await fetch(site + callbackPath,{redirect:"manual"});
        assert.equal(returned.headers.get("location"),"/personal/#workspace");
        await fetch(site + callbackPath,{redirect:"manual"});
        assert.equal(completions,1);
        // Leave one dispatcher running for the carrier restart checks below.
        const workspaceExit = once(workspaceHub,"exit");
        workspaceHub.kill();
        await workspaceExit;
      }
      const capabilityView = await (await desk("one", { op: "capabilities" })).json();
      assert.deepEqual(capabilityView, {
        models: ["one/ready"], current: "one/ready", pinned: false, imageReady: true, line,
      });
      assert.equal((await desk("two", { op: "select_model", model: "one/ready" })).status, 400);
      assert.equal((await desk("one", { op: "select_model", model: "one/locked" })).status, 400);
      assert.equal((await desk("one", { op: "select_model", model: "one/ready" })).status, 200);
      const setupMessage = {
        ...envelope,
        event_id: randomUUID(),
        data: { ...d, id: randomUUID(), parts: [{ type: "text", value: "/setup" }] },
      };
      assert.equal((await hook(setupMessage)).status, 200);
      assert.equal((await hook(setupMessage)).status, 200);
      assert.equal(tenants.one.db.prepare("SELECT count(*) AS n FROM tasks").get().n, 0);
      assert.equal(tenants.one.db.prepare("SELECT count(*) AS n FROM outbox WHERE text LIKE ?")
        .get("%/personal/#settings").n, 1);
      const login = await (
        await desk("one", { op: "connect", connection: "gmail" })
      ).json();
      const state = new URL(login.url).searchParams.get("state");
      const callback = await fetch(
        hub +
          "/api/integrations/gmail/callback?state=" +
          state +
          "&code=test-code",
        { redirect: "manual" },
      );
      assert.equal(callback.status, 303);
      const returned = new URL(callback.headers.get("location"), origin);
      assert.equal(returned.pathname, "/personal/");
      const grant = Object.fromEntries(
        new URLSearchParams(returned.hash.slice(1)),
      );
      const finish = {
        op: "google_callback",
        connection: grant.google,
        code: grant.code,
        state: grant.state,
      };
      assert.equal((await desk("two", finish)).status, 400);
      assert.equal((await desk("one", finish)).status, 200);
      assert.equal(
        (
          await fetch(hub + "/api/integrations/other/callback", {
            redirect: "manual",
          })
        ).status,
        400,
      );
      assert.equal((await hook(envelope, now(), false)).status, 403);
      assert.equal((await hook(envelope, now() - 600)).status, 403);
      assert.equal(
        (
          await hook({
            ...envelope,
            data: { ...d, chat: { ...d.chat, is_group: true } },
          })
        ).status,
        200,
      );
      assert.equal(
        tenants.one.db.prepare("SELECT count(*) n FROM tasks").get().n,
        0,
      );
      assert.equal((await hook(envelope)).status, 200);
      assert.equal((await hook(envelope)).status, 200);
      const { db, gateway, toolToken } = tenants.one;
      assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 1);
      const otherOwnerText = "Find an oil change for Saturday";
      assert.equal(
        (
          await hook({
            ...envelope,
            event_id: randomUUID(),
            data: {
              ...d,
              id: randomUUID(),
              chat: { ...d.chat, id: chatTwo },
              sender_handle: { handle: slots.two.phone, is_me: false },
              parts: [{ type: "text", value: otherOwnerText }],
            },
          })
        ).status,
        200,
      );
      assert.ok(
        tenants.two.db
          .prepare("SELECT 1 FROM tasks WHERE text=?")
          .get(otherOwnerText),
      );
      assert.equal(
        db.prepare("SELECT 1 FROM tasks WHERE text=?").get(otherOwnerText),
        undefined,
      );
      const task = db.prepare("SELECT * FROM tasks LIMIT 1").get(),
        session = "owner-chat";
      const turn = createHash("sha256")
        .update(session + ":" + task.request)
        .digest("hex")
        .slice(0, 32);
      db.prepare(
        "UPDATE tasks SET session=?,turn=?,state='working',retry=? WHERE id=?",
      ).run(session, turn, Date.now() + 60000, task.id);
      const agent = (args, id = randomUUID()) =>
        post(
          gateway + "/internal/action",
          { action: "personal_errand", session, turn, id, arguments: args },
          { authorization: "Bearer " + toolToken },
        );
      const a = await agent({ op: "open", kind: "dinner" });
      assert.equal(a.status, 200, await a.clone().text());
      const record = await a.json();
      assert.deepEqual(
        await (await agent({ op: "open", kind: "dinner" })).json(),
        record,
      );
      const op = {
        op: "submit",
        errand: record.errand,
        revision: 1,
        note: "Request the specified table, no fee.",
      };
      assert.equal((await agent(op)).status, 409);
      const timeReply = {...envelope,event_id:randomUUID(),data:{...d,id:randomUUID(),parts:[{type:"text",value:"7:30 please"}]}};
      assert.equal((await hook(timeReply)).status,200);
      assert.equal((await hook(timeReply)).status,200);
      const updated = (await (await desk("one",{op:"list"})).json()).errands;
      assert.equal(updated.length,1);
      assert.equal(updated[0].session,session);
      assert.equal(updated[0].revision,2);
      assert.equal(updated[0].confirmation,null);
      const timeCommand = db.prepare("SELECT task,kind FROM commands WHERE id=?").get("chat:linq:" + timeReply.data.id);
      assert.deepEqual({...timeCommand},{task:task.id,kind:"booking_time"});
      op.revision = updated[0].revision;
      op.note = "Table for four at Orto this Friday at 7:30 PM Vancouver time, no fee.";
      assert.equal((await agent({...op,op:"decision"})).status,200);
      const tableReceipt = await until(() => db.prepare("SELECT o.receipt FROM hosted_prompts p JOIN outbox o ON o.id=p.outbox WHERE p.errand=? AND o.receipt IS NOT NULL").get(record.errand)?.receipt);
      assert.equal((await hook({...envelope,event_type:"message.delivered",event_id:randomUUID(),data:{...d,id:tableReceipt,direction:"outbound"}})).status,200);
      const plainYes = {...envelope,event_id:randomUUID(),data:{...d,id:randomUUID(),sent_at:new Date().toISOString(),parts:[{type:"text",value:"Yes please"}]}};
      assert.equal((await hook(plainYes)).status,200);
      assert.equal((await hook(plainYes)).status,200);
      op.revision = 4;
      assert.equal((await agent(op)).status, 200);
      assert.equal((await agent(op)).status, 409);
      const confirm = {
        op: "confirm",
        errand: record.errand,
        revision: 5,
        source: "browser-verified",
        quote:
          "Reservation confirmed for four, Friday at 7:30 PM.\n\nReference RES-123.",
        note: "confirmed",
      };
      assert.equal(
        (
          await agent({
            ...confirm,
            quote: "Reservation confirmed for ten at noon.",
          })
        ).status,
        400,
      );
      assert.equal((await agent(confirm)).status, 200);
      assert.equal(
        (await (await desk("one", { op: "list" })).json()).errands[0]
          .confirmation,
        confirm.quote,
      );
      assert.deepEqual(
        (await (await desk("two", { op: "list" })).json()).errands,
        [],
      );
      assert.equal(
        (
          await post(
            hub + "/api/personal/desk",
            { op: "list" },
            { origin: "https://other.example", cookie: cookies.one },
          )
        ).status,
        403,
      );
      if (imessageSignin) {
        const uploadRoute = hub + "/api/personal/reference-upload";
        const reference = { token: "fixture", name: "reference.mov", mime: "video/quicktime", data: "dmlkZW8=" };
        assert.equal((await post(uploadRoute, reference, { origin })).status, 403);
        assert.equal((await post(uploadRoute, reference, {
          origin: "https://other.example", cookie: cookies.one,
        })).status, 403);
        const oversized = "a".repeat(Math.ceil(16 * 1024 * 1024 / 3) * 4 + 4);
        const refused = await post(uploadRoute, { ...reference, data: oversized }, {
          origin, cookie: cookies.one,
        });
        assert.equal(refused.status, 413);
        assert.deepEqual(await refused.json(), { error: "Choose a video up to 16 MiB." });
      }
      const fileID = "1:workspace/outputs/prep.html";
      db.prepare("INSERT INTO result_bytes VALUES(?,?)").run(
        "hash",
        Buffer.from("<p>Private checklist</p>"),
      );
      db.prepare("INSERT INTO result_files VALUES(?,?,?,?,?,NULL)").run(
        fileID,
        1,
        "prep.html",
        "text/html",
        "hash",
      );
      const file = ownerFileLink(fileID, tenants.one.token);
      const download = (id, token) =>
        fetch(hub + "/api/personal/files/" + token, {
          headers: { cookie: cookies[id] || "" },
          redirect: "manual",
        });
      assert.equal(
        await (await download("one", file)).text(),
        "<p>Private checklist</p>",
      );
      assert.equal((await download("two", file)).status, 404);
      assert.equal((await download("signed-out", file)).status, 303);
      assert.equal(
        (
          await download(
            "one",
            ownerFileLink(fileID, tenants.one.token, now() - 2),
          )
        ).status,
        410,
      );
      await until(() =>
        sends.some((x) => x.message.parts[0].value?.includes("RES-123")),
      );
      assert.equal(
        sends.filter((x) => x.message.parts[0].value?.includes("RES-123"))
          .length,
        1,
      );
      assert.equal(
        (
          await desk("one", {
            op: "change",
            errand: record.errand,
            revision: 1,
            key: randomUUID(),
            note: "Friday at 8",
          })
        ).status,
        409,
      );
      assert.equal(
        (
          await desk("one", {
            op: "change",
            errand: record.errand,
            revision: 6,
            key: randomUUID(),
            note: "Make that five",
          })
        ).status,
        200,
      );
      assert.equal(
        (await (await desk("one", { op: "list" })).json()).errands[0]
          .confirmation,
        confirm.quote,
      );
      const action = { op: "remember", note: "Quiet table", key: randomUUID() };
      await desk("one", action);
      await desk("one", action);
      assert.equal(
        (await (await desk("one", { op: "list" })).json()).preferences.length,
        1,
      );
      await desk("one", { op: "monitor", enabled: true });
      await desk("one", { op: "monitor", enabled: false });
      assert.equal(
        (await (await desk("one", { op: "list" })).json()).monitoring,
        false,
      );
      await desk("one", { op: "monitor", enabled: true });
      await desk("two", { op: "monitor", enabled: true });
      const replyText = "Fixture restaurant replied: “Your table is ready.”";
      const monitored = randomUUID();
      monitorNotice(db, monitored, "imessage", replyText, "fixture-safe", Date.now()+60000);
      monitorNotice(db, monitored, "imessage", replyText, "fixture-safe", Date.now()+60000);
      const expiredText = "Fixture monitor result received after deadline";
      monitorNotice(db, randomUUID(), "imessage", expiredText, "fixture-expired", Date.now());
      await until(() => sends.some(row => row.message.parts[0].value === replyText));
      const stopId = randomUUID();
      const stopEvent = {
        ...envelope,
        event_id: randomUUID(),
        data: { ...d, id:stopId, parts:[{type:"text",value:"Please cancel monitoring"}] },
      };
      assert.ok((await hook(stopEvent)).ok);
      assert.ok((await hook({...stopEvent,event_id:randomUUID()})).ok);
      assert.equal((await (await desk("one", { op: "list" })).json()).monitoring, false);
      assert.equal((await (await desk("two", { op: "list" })).json()).monitoring, true);
      assert.deepEqual(db.prepare("SELECT text FROM outbox WHERE id=?").all("ack:linq:" + stopId).map(row => row.text),
        ["I’ve stopped background monitoring."]);
      await until(() => sends.some(row => row.message.parts[0].value === "I’ve stopped background monitoring."));
      assert.equal(sends.filter(row => row.message.parts[0].value === replyText).length, 1);
      assert.equal(sends.filter(row => row.message.parts[0].value === expiredText).length, 0);
      await desk("two", { op: "monitor", enabled: false });
      const img = {
        name: "diagram.png",
        mime: "image/png",
        ref: "workspace/outputs/diagram.png",
        hash: "fixture-diagram",
        bytes: Buffer.from("fixture image bytes"),
      };
      queueResults(
        db,
        task.id,
        "imessage",
        [img, ...[["clip.mov","video/quicktime"],["voice.m4a","audio/mp4"]].map(([name,mime])=>({
          name,mime,ref:"workspace/outputs/"+name,hash:"fixture-"+name,bytes:Buffer.from(name),
        }))],
        "file:" + task.id,
        { hosted: { origin, token: tenants.one.token } },
        notice,
      );
      await until(() =>
        sends.some((x) => x.message.parts[0].attachment_id === mediaId),
      );
      await until(()=>sends.filter(x=>x.message.parts[0].attachment_id===mediaId).length===3);
      assert.deepEqual(uploads, ["fixture image bytes", "clip.mov", "voice.m4a"]);
      assert.equal(
        sends.find((x) => x.message.parts[0].attachment_id === mediaId).message
          .reply_to.message_id,
        d.id,
      );
      const haircut =
        "Book a haircut at Cedar Hair Studio on Friday at 3 PM, under $60";
      const appointment = {
        ...envelope,
        event_id: randomUUID(),
        data: {
          ...d,
          id: randomUUID(),
          parts: [{ type: "text", value: haircut }],
        },
      };
      assert.equal((await hook(appointment)).status, 200);
      const second = db
        .prepare("SELECT * FROM tasks WHERE text=?")
        .get(haircut);
      const session2 = "haircut-session";
      const turn2 = createHash("sha256")
        .update(session2 + ":" + second.request)
        .digest("hex")
        .slice(0, 32);
      db.prepare(
        "UPDATE tasks SET session=?,turn=?,state='working',retry=? WHERE id=?",
      ).run(session2, turn2, Date.now() + 60000, second.id);
      const rpc = (action, args) =>
        post(
          gateway + "/internal/action",
          {
            action,
            arguments: args,
            session: session2,
            turn: turn2,
            id: randomUUID(),
          },
          { authorization: "Bearer " + toolToken },
        );
      const opened = await (
        await rpc("personal_errand", { op: "open", kind: "appointment" })
      ).json();
      assert.equal(
        (
          await rpc("personal_call", {
            errand: opened.errand,
            revision: 1,
            phone: "+16045550135",
            message: "Book an appointment",
          })
        ).status,
        409,
      );
      const firstTerms = bookingScript("appointment",haircut).script;
      await rpc("personal_errand",{op:"decision",errand:opened.errand,revision:1,note:firstTerms});
      const proposalFor = revision => db.prepare("SELECT o.receipt FROM hosted_prompts p JOIN outbox o ON o.id=p.outbox WHERE p.errand=? AND p.revision=? AND o.receipt IS NOT NULL").get(opened.errand,revision)?.receipt;
      const firstReceipt = await until(()=>proposalFor(2));
      assert.equal((await hook({...envelope,event_id:randomUUID(),data:{...d,id:randomUUID(),parts:[{type:"text",value:"yes"}],reply_to:{message_id:firstReceipt}}})).status,200);
      const submission = await (await rpc("personal_errand",{op:"submit",errand:opened.errand,revision:3,note:firstTerms})).json();
      const dial = {
        errand: opened.errand,
        revision: submission.revision,
        phone: "+16045550135",
        source: "vendor-contact",
        use_booking_terms: true,
        message: "untrusted model script",
      };
      assert.equal(
        (await rpc("personal_call", { ...dial, phone: "+16045550136" })).status,
        400,
      );
      const placed = await (await rpc("personal_call", dial)).json();
      assert.equal(placed.status, "authorized");
      const call = db
        .prepare("SELECT message FROM calls WHERE id=?")
        .get(placed.id);
      assert.match(call.message, /less than 60 dollars total/);
      assert.match(call.message, /no deposit, booking fee or cancellation fee/);
      assert.doesNotMatch(call.message, /untrusted model script/);
      assert.equal(
        (await (await rpc("personal_call", dial)).json()).id,
        placed.id,
      );
      const appointmentProof = {
        op: "confirm",
        errand: opened.errand,
        revision: submission.revision,
        note: "Vendor confirmation",
        source: "original-appointment",
        quote:
          "Haircut appointment confirmed for Friday at 3 PM. Reference HAIR-654.",
      };
      assert.equal(
        (await rpc("personal_errand", appointmentProof)).status,
        200,
      );
      const confirmationReceipt = await until(
        () =>
          db
            .prepare(
              "SELECT o.receipt FROM hosted_errand_replies r JOIN outbox o ON o.id=r.outbox WHERE r.errand=? AND r.revision=5 AND o.receipt IS NOT NULL",
            )
            .get(opened.errand)?.receipt,
      );
      const readAppointment = async () =>
        (
          await (
            await desk("one", { op: "list", errand: opened.errand })
          ).json()
        ).errands[0];
      const change = {
        ...envelope,
        event_id: randomUUID(),
        data: {
          ...d,
          id: randomUUID(),
          parts: [{ type: "text", value: "Move it to Friday at 4 PM" }],
        },
      };
      assert.equal((await hook(change)).status, 200);
      assert.equal((await readAppointment()).state, "confirmed");
      const quotedChange = {
        ...change,
        event_id: randomUUID(),
        data: {
          ...change.data,
          id: randomUUID(),
          reply_to: { message_id: confirmationReceipt },
        },
      };
      const changed = await hook(quotedChange);
      assert.equal(changed.status, 200, await changed.text());
      assert.equal((await hook(quotedChange)).status, 200);
      const amending = await readAppointment();
      assert.equal(amending.state, "amending");
      assert.equal(amending.revision, 6);
      assert.equal(amending.confirmation, appointmentProof.quote);
      const proposal =
        "The stylist can move the appointment to Friday at 4 PM. Is that okay?";
      assert.equal(
        (
          await rpc("personal_errand", {
            op: "decision",
            errand: opened.errand,
            revision: amending.revision,
            note: proposal,
          })
        ).status,
        200,
      );
      const proposalReceipt = await until(()=>proposalFor(amending.revision+1));
      assert.equal(
        (
          await hook({
            ...envelope,
            event_id: randomUUID(),
            data: {
              ...d,
              id: randomUUID(),
              parts: [{ type: "text", value: "Yes" }],
              reply_to: { message_id: proposalReceipt },
            },
          })
        ).status,
        200,
      );
      const approved = await readAppointment();
      assert.equal(approved.state, "amending");
      assert.equal(approved.revision, 8);
      const amendment = {
        op: "submit",
        errand: opened.errand,
        revision: approved.revision,
        note: proposal,
      };
      const amended = await rpc("personal_errand", amendment);
      assert.equal(amended.status, 200, await amended.clone().text());
      const { revision } = await amended.json();
      assert.equal((await rpc("personal_errand", amendment)).status, 409);
      assert.equal((await readAppointment()).submission_kind, "reschedule");
      assert.equal(
        (await rpc("personal_errand", { ...appointmentProof, revision }))
          .status,
        400,
      );
      assert.equal(
        (await readAppointment()).confirmation,
        appointmentProof.quote,
      );
      const rescheduleProof = {
        ...appointmentProof,
        revision,
        source: "revised-appointment",
        quote:
          "Haircut appointment rescheduled to Friday at 4 PM. Reference HAIR-654.",
      };
      assert.equal((await rpc("personal_errand", {
        ...rescheduleProof, source: "stale-amendment",
        quote: "Haircut appointment rescheduled to Friday at 3 PM. Reference HAIR-654.",
      })).status, 409);
      assert.equal((await readAppointment()).state, "reconciling");
      assert.equal((await rpc("personal_errand", rescheduleProof)).status, 200);
      assert.equal(
        (await readAppointment()).confirmation,
        rescheduleProof.quote,
      );
      const status = JSON.parse(
        (await promisify(execFile)(bin, ["status", config, "one"], { env }))
          .stdout,
      );
      assert.equal(status.metrics.counts.amending, 1);
      const videoId=randomUUID();
      const camera={...envelope,event_id:randomUUID(),data:{...d,id:videoId,parts:[{type:"media",filename:"camera",mime_type:"video/quicktime",url:"http://127.0.0.1:"+fixture.address().port+"/incoming-test.mov"}]}};
      assert.equal((await hook(camera)).status,200);
      assert.equal((await hook(camera)).status,200);
      const incoming=db.prepare("SELECT name,mime,bytes,task FROM incoming_files WHERE id=?").get("linq:"+videoId);
      assert.equal(incoming.name,"camera.mov");
      assert.equal(incoming.mime,"video/quicktime");
      assert.equal(Buffer.from(incoming.bytes).toString(),"fixture video bytes");
      assert.ok(incoming.task);
      for (const url of [undefined, "http://127.0.0.1:" + fixture.address().port + "/incoming-expired.mov"]) {
        const id = randomUUID();
        const webhook = {...envelope, event_id:randomUUID(), data:{...d, id,
          parts:[{type:"media", id:mediaId, url}],
        }};
        assert.equal((await hook(webhook)).status, 200);
        const file = db.prepare("SELECT name,mime,bytes,task FROM incoming_files WHERE id=?").get("linq:" + id);
        assert.equal(file.name, "recovered.mov");
        assert.equal(file.mime, "video/quicktime");
        assert.equal(Buffer.from(file.bytes).toString(), "recovered video bytes");
        assert.ok(file.task);
      }
      const credential = "Bearer " + env.LINQ_API_TOKEN;
      assert.deepEqual(incomingVideoRequests, [
        ["metadata", credential], ["fresh", undefined],
        ["expired", undefined], ["metadata", credential], ["fresh", undefined],
      ]);
      if (!imessageSignin) {
        // The other branch has a second workspace hub process using this test DB.
        const id = randomUUID();
        const slow = {...envelope, event_id:randomUUID(), data:{...d, id,
          parts:[{type:"text",value:"Use the attached video as a reference."},
            {type:"media",filename:"delayed.mov",mime_type:"video/quicktime",
              url:"http://127.0.0.1:" + providers + "/durable-incoming.mov"}],
        }};
        assert.equal((await hook(slow,now(),false,false)).status,403);
        assert.equal(await queuedInbound(id),null);
        const unboundChat = {...slow,event_id:randomUUID(),data:{...slow.data,
          chat:{...d.chat,id:randomUUID()}}};
        assert.equal((await hook(unboundChat,now(),true,false)).status,200);
        assert.equal(await queuedInbound(id),null);
        const acknowledged = await Promise.race([
          hook(slow,now(),true,false),
          sleep(2000).then(() => assert.fail("Webhook acknowledgment waited for the CDN")),
        ]);
        assert.equal(acknowledged.status,200);
        assert.equal((await hook({...slow,event_id:randomUUID()},now(),true,false)).status,200);
        const job = await until(async () => {
          const row = await queuedInbound(id);
          return durableVideoRequests.length === 1 && row?.leased && row;
        });
        assert.deepEqual(job,{attempts:1,pending:true,leased:true,failed:false});
        assert.equal(db.prepare("SELECT 1 FROM hosted_inbound WHERE id=?").get(id),undefined);
        const nextId = randomUUID();
        const followup = {...envelope,event_id:randomUUID(),data:{...d,id:nextId,
          parts:[{type:"text",value:"Keep the look of that reference."}]}};
        assert.equal((await hook(followup,now(),true,false)).status,200);
        assert.deepEqual(await queuedInbound(nextId),{attempts:0,pending:true,leased:false,failed:false});
        const exit = once(hubProcess,"exit");
        hubProcess.kill("SIGKILL");
        await exit;
        assert.deepEqual(await queuedInbound(id),job);
        // Simulate advancing past the worker lease while the hub is stopped.
        await postgres(`UPDATE personal_linq_inbound SET claimed_until=now()-interval '1 second' WHERE message='${id}'`);
        hubProcess = start(["hub",config],{PERSONAL_HUB_PORT:String(hp)});
        await until(async () =>
          (await post(hub + "/api/personal/desk", {op:"list"}, {origin,cookie:cookies.one})).ok);
        const settled = await until(async () => {
          const row = await queuedInbound(id);
          return row && !row.pending && row;
        });
        assert.deepEqual(settled,{attempts:2,pending:false,leased:false,failed:false});
        assert.equal((await hook({...slow,event_id:randomUUID()},now(),true,false)).status,200);
        await until(async () => {
          const row = await queuedInbound(nextId);
          return row && !row.pending && !row.failed;
        });
        assert.deepEqual(durableVideoRequests,[undefined,undefined]);
        assert.equal(db.prepare("SELECT count(*) AS n FROM hosted_inbound WHERE id=?").get(id).n,1);
        assert.deepEqual(db.prepare("SELECT id FROM hosted_inbound WHERE id IN (?,?) ORDER BY rowid")
          .all(id,nextId).map(row=>row.id),[id,nextId]);
        assert.equal(db.prepare("SELECT count(*) AS n FROM tasks WHERE text LIKE ?").get("Use the attached video as a reference.%").n,1);
        const file = db.prepare("SELECT name,mime,bytes,task FROM incoming_files WHERE id=?").get("linq:" + id);
        assert.equal(file.name,"delayed.mov");
        assert.equal(file.mime,"video/quicktime");
        assert.deepEqual(Buffer.from(file.bytes),durableVideo);
        assert.ok(file.task);
      }
      if (imessageSignin) {
        const reactionCase = async (text,status) => {
          db.prepare("UPDATE tasks SET state=\x27done\x27 WHERE state IN (\x27queued\x27,\x27working\x27,\x27waiting\x27)").run();
          const target = randomUUID();
          const observation = {status,posts:[],checks:0};
          tapbackRequests.set(target,observation);
          const incoming = {...envelope,event_id:randomUUID(),data:{
            ...d,id:target,parts:[{type:"text",value:text}],
          }};
          assert.equal((await hook(incoming)).status,200);
          assert.equal((await hook({...incoming,event_id:randomUUID()})).status,200);
          const task = db.prepare("SELECT t.id FROM hosted_inbound i JOIN tasks t ON t.request=i.request WHERE i.id=?").get(target);
          assert.ok(task,text);
          const ack = "task-ack:" + task.id;
          const row = () => db.prepare("SELECT * FROM outbox WHERE id=?").get(ack);
          const scheduled = row();
          assert.equal(scheduled.state,"scheduled");
          assert.equal(scheduled.retry - scheduled.created,2000);
          await until(() => observation.posts.length);
          assert.ok(observation.firstPostAt >= scheduled.retry,"Tapback was sent before its scheduled time");
          return {target,observation,ack,row,task:task.id};
        };
        const getOutcome = ack => db.prepare("SELECT outcome FROM imessage_tapbacks WHERE ack=?").get(ack)?.outcome;
        const liked = await reactionCase("Draft a short introduction for a neighbourhood newsletter.",200);
        await until(() => getOutcome(liked.ack)==="accepted");
        assert.deepEqual(liked.observation.posts,[{operation:"add",type:"like"}]);
        assert.equal(liked.row().receipt,null);
        const rejected = await reactionCase("I got the job! Help me draft a short thank-you.",422);
        await until(() => rejected.row().receipt);
        assert.equal(getOutcome(rejected.ack),"rejected");
        assert.deepEqual(rejected.observation.posts,[{operation:"add",type:"love"}]);
        const lost = await reactionCase("Research three reliable matcha brewing guides.",503);
        assert.deepEqual(lost.observation.posts,[{operation:"add",type:"custom",custom_emoji:"👀"}]);
        const exit = once(hubProcess,"exit");
        hubProcess.kill();
        await exit;
        assert.equal(getOutcome(lost.ack),"pending");
        assert.equal(lost.row().state,"reacting");
        start(["hub",config],{PERSONAL_HUB_PORT:String(hp)});
        await until(() => getOutcome(lost.ack)==="accepted");
        assert.equal(lost.observation.posts.length,1);
        assert.ok(lost.observation.checks>=1);
        const final = "Here are three matcha guides from the fixture.";
        notice(db,"result:"+lost.task,"imessage",final);
        await until(() => db.prepare("SELECT receipt FROM outbox WHERE id=?").get("result:"+lost.task).receipt);
        const forMessage = msg => sends.filter(s => s.message.reply_to?.message_id===msg)
          .map(s => s.message.parts[0].value);
        assert.deepEqual(forMessage(liked.target),[]);
        assert.deepEqual(forMessage(rejected.target),["I’ll take a look."]);
        assert.deepEqual(forMessage(lost.target),[final]);
      }
      await promisify(execFile)(bin, ["suspend", config, "one"], { env });
      assert.equal((await desk("one", { op: "list" })).status, 403);
      await promisify(execFile)(bin, ["remove", config, "one"], { env });
      assert.deepEqual(deletedMedia, ["/attachments/" + mediaId]);
      assert.equal(
        (await desk("two", { op: "request_deletion", confirm: "DELETE" }))
          .status,
        200,
      );
      assert.equal((await desk("two", { op: "list" })).status, 403);
    },
  );
test("the hosted owner callback verifies the exact task-owned Gmail authorization", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  const origin = "https://desk.example.test";
  const account = "gmail-" + "d".repeat(32);
  const accountPath = "/api/integrations/gmail/accounts/" + account;
  const state = account + "." + "a".repeat(32);
  const authorization = "fixture-authorization-hosted-work-gmail";
  const authorization_url = "https://accounts.google.com/o/oauth2/v2/auth?state=" + state;
  const routes = [];
  let committedState;
  const desk = hostedDesk(db,{hosted:{origin,token:randomUUID(),instance:"http://127.0.0.1:9"}},async (route,body) => {
    routes.push(route.split("?",1)[0]);
    if (route === accountPath+"/connect") return {authorization_url};
    if (route.startsWith("/api/integrations/gmail/callback?")) {
      committedState = new URL(route,origin).searchParams.get("state");
      assert.equal(committedState,state);
      return {ok:true};
    }
    assert.equal(route,accountPath+"/callback-receipt");
    assert.ok(committedState);
    assert.deepEqual(body,{state_hash:createHash("sha256").update(committedState).digest("hex")});
    return {status:"committed",authorization_id:authorization,drive_content:false};
  });
  db.prepare("INSERT INTO tasks(id,request,text,channel,state) VALUES(1,'fixture-work-mail','Find my Work Gmail quote.','imessage','unverified')").run();
  const recovery = connectionRecovery(db,1,"gmail",account).token;
  assert.deepEqual(await desk.owner({op:"connect",connection:"gmail",recovery}),{url:authorization_url});
  const callback = {op:"google_callback",connection:"gmail",state,code:"fixture"};
  assert.deepEqual(await desk.owner(callback),{connected:true,resume_requested:true});
  assert.deepEqual(await desk.owner(callback),{connected:true,resume_requested:false});
  assert.deepEqual(routes,[accountPath+"/connect","/api/integrations/gmail/callback",accountPath+"/callback-receipt"]);
  assert.equal(db.prepare("SELECT authorization FROM personal_connection_oauth_grants WHERE token=?").get(recovery)?.authorization,authorization);
});

test("a disconnected Gmail reply points to the owner's settings", async () => {
  const db = journal(":memory:");
  try {
    const task = { text: "Check my email for my ceremony time" };
    const message =
      "I can't access Gmail. Go to the gear icon. Blocked: review the tool.";
    let connected = false;
    const desk = hostedDesk(
      db,
      {
        hosted: {
          token: randomUUID(),
          origin: "https://desk.example",
          instance: "http://127.0.0.1:1",
        },
      },
      async (route) => {
        assert.equal(route, "/api/integrations/gmail");
        return { configured: true, connected };
      },
    );
    const reply = await desk.completion(task, "turn", message);
    assert.match(reply.text, /https:\/\/desk\.example\/personal\/#settings/);
    assert.doesNotMatch(reply.text, /gear|blocked:/i);
    connected = true;
    assert.equal(await desk.completion(task, "turn", message), null);
  } finally {
    db.close();
  }
});

function playableReferenceVideo() {
  return execFileSync("ffmpeg",["-nostdin","-v","error","-f","lavfi","-i","testsrc2=size=48x48:rate=4:duration=1",
    "-an","-c:v","mpeg4","-pix_fmt","yuv420p","-movflags","frag_keyframe+empty_moov","-f","mp4","pipe:1"]);
}

test("a missing iMessage video resumes the original request from a private upload or a quoted clip", async t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(),"personal-missing-video-"));
  t.after(() => fs.rmSync(dir,{recursive:true,force:true}));
  const clip = playableReferenceVideo();
  const file = {name:"whisking.mp4",mime:"video/mp4",data:clip.toString("base64")};
  const request = "For the matcha carousel, inspect the video I just tried to send and tell me which way the whisk moves in the last second. Check the bowl and the Kageha tin.";
  const originalMissing = "I can’t see the video. Please reattach the clip.";
  const clipAnswer = "In the last second the whisk moves clockwise.";
  const cfg = {ownerPhone:"+16045550100",personalContinuity:"imessage",personalTopicRouting:"imessage",
    hosted:{token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:1",workspaceEnabled:true}};
  for (const method of ["workspace upload","quoted clip","quoted clip with caption","revised request"]) {
    await t.test(method,async t => {
      const filename = path.join(dir,method.replace(/ /g,"-")+".sqlite");
      let server, db, url;
      let nextSession = 0;
      const streams = [], uploaded = [];
      const close = async () => {
        if (server) {
          server.closeAllConnections();
          await new Promise(resolve=>server.close(resolve));
          server = null;
        }
        db?.close();
        db = null;
      };
      t.after(close);
      const api = async (route, body) => {
        if (route === "/api/decide") {
          const label = body.input.message.includes("weather") ? "Weather" : "Matcha carousel";
          return {ok:true,value:{route:"new",work:null,label}};
        }
        if (route === "/api/sessions") return {session_id:"video-session-"+ ++nextSession};
        if (route === "/api/permissions") return {};
        if (route.includes("/requests/")) throw Object.assign(Error("not found"),{status:404});
        if (route.endsWith("/upload")) {
          const original = body.get("file");
          uploaded.push({route,name:original.name,mime:original.type,bytes:Buffer.from(await original.arrayBuffer())});
          return {path:"inputs/whisking.mp4"};
        }
        if (route === "/api/chat/stream") {
          streams.push(body);
          return {turn_id:"video-turn-"+streams.length};
        }
        if (route.includes("/events?")) {
          const turn = Number(new URL("http://fixture"+route).searchParams.get("turn_id")?.split("-").at(-1));
          const prompt = streams[turn-1];
          const message = turn === 1 ? originalMissing : prompt?.attachments?.length ? clipAnswer : "The other request is answered.";
          return {events:[{kind:"done",payload:{message,status:"success"}}],next_after:1};
        }
        assert.fail(route);
      };
      const reopen = async () => {
        await close();
        db = journal(filename);
        server = createService(cfg,db,{api});
        url = "http://127.0.0.1:"+await listen(server);
      };
      const headers = {"x-personal-owner":cfg.ownerPhone,authorization:"Bearer "+cfg.hosted.token};
      const rpc = (route,data,auth=headers) => post(url+"/hosted/"+route,data,auth);
      const ok = async (route,data) => {
        const response = await rpc(route,data);
        const payload = await response.json();
        assert.equal(response.status,200,JSON.stringify(payload));
        return payload;
      };
      const inbound = (id,text,extra={}) => ok("inbox",{id,sender:cfg.ownerPhone,text,...extra});
      const fromTurn = turn => db.prepare("SELECT * FROM tasks WHERE turn=?").get("video-turn-"+turn);
      await reopen();
      await inbound("missing-reference",request);
      const original = await until(() => {
        const task = fromTurn(1);
        return task && db.prepare("SELECT 1 FROM outbox WHERE id=?").get("result:"+task.id) && task;
      });
      const id = "result:"+original.id;
      const receipt = "fixture-original-video-hold";
      const notice = (await ok("outbox",{})).messages.find(message=>message.id===id);
      assert(notice,"The missing-video reply must be deliverable.");
      const matches = [...notice.text.matchAll(/https:\/\/desk\.example\/personal\/#reference=([0-9a-f-]{36})/g)];
      assert.equal(matches.length,1,notice.text);
      assert.equal(original.state,"unverified");
      const token = matches[0][1];
      const status = () => ok("desk",{op:"reference_status",token});
      assert.deepEqual(await status(),{state:"waiting",request});
      await ok("receipt",{id,receipt,state:"sent"});
      await ok("receipt",{receipt,state:"delivered"});

      if (method === "revised request") {
        const revised = "Revise that matcha carousel. Check only the color of the bowl.";
        await inbound("revise-reference",revised,{reply:receipt});
        const replacement = await until(()=>fromTurn(2));
        assert.equal(workRun(db,replacement.id).id,workRun(db,original.id).id);
        assert(workRun(db,replacement.id).run_revision>workRun(db,original.id).run_revision);
        const rejected = await rpc("reference-upload",{token,...file});
        assert([404,409,410].includes(rejected.status),await rejected.text());
        assert.deepEqual(uploaded,[]);
        assert.equal(streams.length,2);
        return;
      }

      await inbound("unrelated","What is the weather this afternoon?");
      const distractor = await until(() => fromTurn(2));
      assert.notEqual(distractor.session,original.session);
      await reopen();
      assert.deepEqual(await status(),{state:"waiting",request});
      await inbound("empty-resend","Send it.",{reply:receipt});
      assert.equal(db.prepare("SELECT count(*) n FROM result_requests").get().n,0);
      assert.equal(streams.length,2);
      if (method === "workspace upload") {
        const rogue = await rpc("reference-upload",{token,...file},{...headers,"x-personal-owner":"+16045550101"});
        assert.equal(rogue.status,403);
        const wrong = await rpc("reference-upload",{token:randomUUID(),...file});
        assert([404,409,410].includes(wrong.status),await wrong.text());
        const invalid = await rpc("reference-upload",{token,...file,data:Buffer.from("not a video").toString("base64")});
        assert([400,415,422].includes(invalid.status),await invalid.text());
        assert.deepEqual(await status(),{state:"waiting",request});
        assert.equal(streams.length,2);
        assert.deepEqual(await ok("reference-upload",{token,...file}),{received:true});
        assert.deepEqual(await ok("reference-upload",{token,...file}),{received:true});
      } else {
        const text = method==="quoted clip with caption" ? "Here it is." : "";
        await inbound("matching-clip",text,{reply:receipt,files:[file]});
        await inbound("matching-clip",text,{reply:receipt,files:[file]});
      }
      const resumed = await until(() => {
        const task = fromTurn(3);
        return task?.state==="success" && task;
      });
      assert.equal(resumed.session,original.session);
      assert.equal(workRun(db,resumed.id).id,workRun(db,original.id).id);
      assert(streams[2].message.includes(request),"The resumed turn must explicitly carry the original owner request.");
      assert.deepEqual(streams[2].attachments,["inputs/whisking.mp4"]);
      assert.deepEqual(uploaded,[{route:"/api/sessions/"+original.session+"/upload",name:file.name,mime:file.mime,bytes:clip}]);
      assert.deepEqual(await status(),{state:"received",request});
      assert.equal(streams.length,3);
      assert.equal(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+resumed.id).text,
        `${clipAnswer}\n\nOpen your private Kageha task:\n` +
        `${cfg.hosted.origin}/workspace/?session=${resumed.session}&turn=${resumed.turn}&workItem=${resumed.turn}&focus=result`);
    });
  }
});

test("a private video upload answers AskHuman in the original native turn", async t => {
  const clip = playableReferenceVideo();
  const request = "Which way does the whisk move in the video of the matcha bowl?";
  const cfg = {ownerPhone:"+16045550100",personalContinuity:"imessage",
    hosted:{token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:1",workspaceEnabled:true}};
  const nativeSession = "matcha-video-session", nativeTurn = "matcha-video-turn";
  const uploadPath = "inputs/whisking.mp4";
  const question = {action:"ask_human",approval_id:"exact-matcha-video-question",question:"Could you upload the video of the whisk moving?"};
  const decisionRoutes = [], streams = [], uploads = [], polled = [];
  const answerText = "The whisk moved clockwise around the rim.";
  const api = async (route,body) => {
    if (route === "/api/sessions") return {session_id:nativeSession};
    if (route === "/api/permissions") return {};
    if (route.includes("/requests/")) throw Object.assign(Error("not found"),{status:404});
    if (route === "/api/chat/stream") {
      streams.push(body);
      return {turn_id:nativeTurn};
    }
    const sessionRoot = "/api/sessions/"+nativeSession;
    if (route === sessionRoot+"/upload") {
      const file = body.get("file");
      uploads.push({name:file.name,mime:file.type,bytes:Buffer.from(await file.arrayBuffer())});
      return {path:uploadPath};
    }
    if (route === sessionRoot+"/questions/"+question.approval_id) {
      decisionRoutes.push({route,answer:body.answer});
      return {answered:true};
    }
    if (route.startsWith(sessionRoot+"/events?")) {
      polled.push(new URLSearchParams(route.split("?")[1]).get("turn_id"));
      return decisionRoutes.length
        ? {events:[{kind:"done",payload:{message:answerText,status:"success"}}],next_after:2}
        : {events:[],next_after:1,live:{pending_approval:question}};
    }
    assert.fail(route);
  };
  const db = journal(":memory:");
  const server = createService(cfg,db,{api});
  t.after(async () => {
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
    db.close();
  });
  const url = "http://127.0.0.1:"+await listen(server)+"/hosted/";
  const headers = {"x-personal-owner":cfg.ownerPhone,authorization:"Bearer "+cfg.hosted.token};
  const rpc = async (route,data) => {
    const response = await post(url+route,data,headers);
    const result = await response.json();
    assert.equal(response.status,200,JSON.stringify(result));
    return result;
  };
  await rpc("inbox",{id:"waiting-for-video",sender:cfg.ownerPhone,text:request});
  const waiting = await until(()=>db.prepare("SELECT * FROM tasks WHERE turn=? AND state='waiting'").get(nativeTurn));
  const decisionId = "decision:"+waiting.id+":"+question.approval_id;
  const notice = (await rpc("outbox",{})).messages.find(message=>message.id===decisionId);
  const token = /#reference=([a-f0-9-]{36})/.exec(notice?.text)?.[1];
  assert(token,notice?.text);
  const status = () => rpc("desk",{op:"reference_status",token});
  assert.deepEqual(await status(),{state:"waiting",request});
  const file = {token,name:"whisking.mp4",mime:"video/mp4",data:clip.toString("base64")};
  assert.deepEqual(await rpc("reference-upload",file),{received:true});
  assert.deepEqual(await rpc("reference-upload",file),{received:true});
  const finished = await until(()=>db.prepare("SELECT * FROM tasks WHERE id=? AND state='success'").get(waiting.id));
  assert.equal(finished.turn,nativeTurn);
  assert.equal(finished.session,nativeSession);
  assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,1);
  assert.equal(streams.length,1);
  assert(streams[0].message.includes(request));
  assert.deepEqual(uploads,[{name:file.name,mime:file.mime,bytes:clip}]);
  assert.deepEqual(decisionRoutes.map(entry=>entry.route),["/api/sessions/"+nativeSession+"/questions/"+question.approval_id]);
  assert.match(decisionRoutes[0].answer,/Attached files:\n- inputs\/whisking\.mp4$/);
  assert.deepEqual(new Set(polled),new Set([nativeTurn]));
  assert.deepEqual(await status(),{state:"received",request});
  assert.equal(db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+waiting.id).text,
    `${answerText}\n\nOpen your private Kageha task:\n` +
    `${cfg.hosted.origin}/workspace/?session=${nativeSession}&turn=${nativeTurn}&workItem=${nativeTurn}&focus=result`);
});

test("appointment planning replies survive while unsupported booking claims are blocked", async () => {
  const db = journal(":memory:");
  const service = http.createServer((_, res) => {
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ errands: [] }));
  });
  const endpoint = "http://127.0.0.1:" + (await listen(service));
  try {
    const desk = hostedDesk(db, {
      hosted: { token: randomUUID(), origin: "https://desk.example", instance: endpoint },
    });
    const art = await desk.completion({text:"Please send a diagram of a confirmed reservation"},"art","Reserved table",[{mime:"image/png"}]);
    assert.equal(art.text,"Here’s your image.");
    const task = { id: 1, text: "Plan an appointment. Do not book it." };
    for (const reply of [
      "Cedar is my recommendation. I haven’t booked either option.",
      "The reminder card uses the updated Pine plan. The appointment is still unbooked.",
      "The appointment has not been confirmed.",
      "I haven’t booked or confirmed anything.",
    ]) assert.equal(await desk.completion(task, "turn", reply), null);
    for (const reply of [
      "I booked Pine for Friday.",
      "I haven’t booked Cedar, but Pine was confirmed for Friday.",
      "I updated your appointment to Friday.",
      "I not only booked it, I paid the fee.",
    ]) assert.match((await desk.completion(task, "turn", reply)).text, /verified vendor confirmation/);

    const recall = {id: 2, text: "Quick check for my calendar. What time should I arrive for our rescheduled medical appointment?"};
    const events = [{turn_id: "recall", kind: "tool_card", tool_card: {name: "memory_search", status: "done",
      result_preview: JSON.stringify({value: [{kind: "note", tombstone: false, body: "Our clinic visit moved to 2:47 p.m."}]})}}];
    const answer = "The medical appointment was moved to **2:47 p.m.**";
    const savedAppointmentTime = rememberedAppointmentTime(events,"recall",recall.text,answer);
    assert.equal(savedAppointmentTime,"2:47 p.m.");
    assert.deepEqual(await desk.completion(recall,"recall",answer,[],{savedAppointmentTime}),
      {text:"Your saved note gives the appointment time as 2:47 p.m."});
    assert.match((await desk.completion(recall,"recall",answer)).text,/verified vendor confirmation/);
    assert.equal(rememberedAppointmentTime(events,"another-turn",recall.text,answer),null);
    assert.equal(rememberedAppointmentTime(events,"recall",recall.text,"I rescheduled your appointment to 2:47 p.m."),null);
    assert.equal(rememberedAppointmentTime(events,"recall",recall.text,"The appointment was moved to 3:47 p.m."),null);
    assert.equal(rememberedAppointmentTime(events,"recall","Please reschedule the appointment to 2:47 p.m.",answer),null);
  } finally {
    service.closeAllConnections();
    await new Promise((resolve) => service.close(resolve));
    db.close();
  }
});
test("vendor dialogue replays a turn and returns a counteroffer to the owner", () => {
  const db = journal(":memory:");
  try {
    createService(
      { backend: "http://127.0.0.1:1", backendToken: "unused" },
      db,
      { api: async () => ({}) },
    ).emit("close");
    db.exec(
      "INSERT INTO tasks(id,request,text,channel,session,state) VALUES(1,'request','Book an appointment','imessage','session','success')",
    );
    const row = {
      id: "P-test",
      task: 1,
      channel: "imessage",
      message: "Book a haircut on Friday at noon.",
    };
    db.prepare(
      "INSERT INTO calls(id,task,channel,phone,message,status) VALUES(?,1,'imessage','+16045550101',?,'submitted')",
    ).run(row.id, row.message);
    const say = (step, speech) =>
      vendorTurn(
        db,
        row,
        step,
        speech,
        { name: "Alex" },
        () => new twilio.twiml.VoiceResponse(),
        (n) => "https://voice.example?step=" + n,
      );
    assert.match(say(0, ""), /automated personal assistant/);
    assert.match(say(1, "What name?"), /Alex/);
    const reply = say(2, "Only available at three instead.");
    assert.match(reply, /Hangup/);
    assert.equal(say(2, "Only available at three instead."), reply);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 2);
  } finally {
    db.close();
  }
});

test("a revised invitation replaces its reminder and conflicting timezone offsets are rejected", async () => {
  const { action, initActions } = await import("./actions.mjs");
  const { runDue } = await import("./assistant.mjs");
  const db = journal(":memory:");
  try {
    initActions(db);
    const session = "event",
      request = "owner-request";
    const turn = createHash("sha256")
      .update(session + ":" + request)
      .digest("hex")
      .slice(0, 32);
    db.prepare(
      "INSERT INTO tasks(request,text,channel,session,turn,state) VALUES(?,'Prepare for the invitation','imessage',?,?,'working')",
    ).run(request, session, turn);
    const source = {
      id: "event-abc",
      revision: 1,
      slot: "prepare",
      timezone: "America/Toronto",
      wording: "Friday at 9 AM local time",
    };
    const schedule = (id, due, src) =>
      action(
        db,
        { hosted: true },
        {
          action: "personal_follow_up",
          id,
          session,
          turn,
          arguments: {
            instruction: "Look at the invitation checklist",
            due,
            source: src,
          },
        },
      );
    const first = schedule("first", "2099-01-12T09:00:00-05:00", source);
    const updated = schedule("revision", "2099-01-13T09:00:00-05:00", {
      ...source,
      revision: 2,
    });
    assert.equal(first.watch_id, updated.watch_id);
    assert.equal(
      schedule("old-copy", "2099-01-12T09:00:00-05:00", source).revision,
      2,
    );
    assert.throws(
      () =>
        schedule("wrong-zone", "2099-01-14T09:00:00-08:00", {
          ...source,
          revision: 3,
        }),
      /timezone disagree/,
    );
    runDue(db, Date.parse(first.due));
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 1);
    runDue(db, Date.parse(updated.due));
    assert.equal(
      db.prepare("SELECT count(*) n FROM tasks WHERE session=?").get(session).n,
      2,
    );
    schedule("same-copy", "2099-01-13T09:00:00-05:00", {
      ...source,
      revision: 2,
    });
    assert.equal(db.prepare("SELECT count(*) n FROM watches").get().n, 0);
  } finally {
    db.close();
  }
});

test("a scoped Gmail watch replaces its pending reminder across a restart", async () => {
  const db = journal(":memory:");
  try {
    initActions(db);
    const cfg = {
      timezone: "UTC",
      hosted: {
        gmailInvitationWatch: {
          sender: "organizer@example.com",
          subject: "Practice meeting",
          uid: "practice-123",
          until: "2099-11-20T11:00:00Z",
        },
      },
    };
    const mail = (id, uid, revision, time) => ({
      id,
      calendar: Buffer.from(
        [
          "BEGIN:VCALENDAR",
          "VERSION:2.0",
          "BEGIN:VEVENT",
          "UID:" + uid,
          "SEQUENCE:" + revision,
          "DTSTART:20991120T" + time + "Z",
          "SUMMARY:Practice",
          "END:VEVENT",
          "END:VCALENDAR",
        ].join("\r\n"),
      ).toString("base64url"),
    });
    const original = mail("gmail-1", "practice-123", 1, "100000");
    const updated = mail("gmail-2", "practice-123", 2, "100500");
    let messages = [original, mail("other", "unrelated", 1, "100000")];
    const seenRequests = [];
    const api = async (route, args) => {
      assert.equal(route, "/api/integrations/gmail/invitation-mail");
      seenRequests.push(args.seen);
      return { messages };
    };
    await gmailInvitationWatch(db, cfg, api)();
    messages = [updated, original, updated];
    await gmailInvitationWatch(db, cfg, api)();
    const [watch] = db.prepare("SELECT due FROM watches").all();
    assert.equal(watch.due, Date.parse("2099-11-20T10:05:00Z"));
    assert.deepEqual(seenRequests, [[], ["gmail-1"]]);
    assert.equal(
      db.prepare("SELECT count(*) n FROM gmail_invitation_receipts").get().n,
      2,
    );
    runDue(db, watch.due - 300000);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n, 0);
    runDue(db, watch.due);
    await gmailInvitationWatch(db, cfg, api)();
    runDue(db, watch.due + 1);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n, 1);
    const priorCalls = seenRequests.length;
    await gmailInvitationWatch(
      db,
      cfg,
      api,
    )(Date.parse(cfg.hosted.gmailInvitationWatch.until));
    assert.equal(seenRequests.length, priorCalls);
  } finally {
    db.close();
  }
});

test("a scoped Gmail cancellation suppresses stale invites across worker restarts", async () => {
  const cfg = { timezone: "UTC", hosted: { gmailInvitationWatch: {
    uid: "meeting-42", sender: "calendar@example.com", subject: "Practice", until: "2099-12-01T00:00:00Z",
  } } };
  const mail = (uid, sequence, method) => ({
    id: uid + sequence + method,
    calendar: Buffer.from(["BEGIN:VCALENDAR", "VERSION:2.0", "METHOD:" + method, "BEGIN:VEVENT",
      "UID:" + uid, "SEQUENCE:" + sequence,
      ...(method === "CANCEL" ? ["STATUS:CANCELLED"] : ["DTSTART:20991120T100000Z"]),
      "END:VEVENT", "END:VCALENDAR"].join("\r\n")).toString("base64url"),
  });
  const original = mail("meeting-42", 1, "REQUEST");
  const cancel = mail("meeting-42", 2, "CANCEL");
  // Gmail can list the newest message first. Each poll creates a fresh worker.
  for (const batches of [[[original], [cancel], [original]], [[cancel, original], [cancel]]]) {
    const db = journal(":memory:");
    try {
      initActions(db);
      for (const messages of batches) {
        await gmailInvitationWatch(db, cfg, async () => ({ messages }))();
      }
      runDue(db, Date.parse("2099-11-20T10:01:00Z"));
      assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n, 0);
      assert.equal(db.prepare("SELECT cancelled FROM source_reminders WHERE source='meeting-42'").get().cancelled, 1);
      // An unrelated cancellation and an older one cannot suppress a newer reinstatement.
      await gmailInvitationWatch(db, cfg, async () => ({ messages: [mail("meeting-42", 3, "REQUEST"), mail("other", 5, "CANCEL"), cancel] }))();
      runDue(db, Date.parse("2099-11-20T10:01:00Z"));
      assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n, 1);
      assert.equal(db.prepare("SELECT count(*) n FROM source_reminders").get().n, 1);
    } finally { db.close(); }
  }
});

test("forwarded calendar revision emits one notification at its revised start", () => {
  const db = journal(":memory:");
  try {
    initActions(db);
    const ask = "Please remind me once at the start.";
    const calendar = (seq, clock) => ({
      name: "appointment.ics",
      mime: "text/calendar",
      bytes: Buffer.from(
        [
          "BEGIN:VCALENDAR",
          "VERSION:2.0",
          "BEGIN:VEVENT",
          "UID:appt-12",
          "SUMMARY:Pilot visit",
          "SEQUENCE:" + seq,
          "DTSTART:20991121T" + clock + "Z",
          "END:VEVENT",
          "END:VCALENDAR",
        ].join("\r\n"),
      ),
    });
    const first = invitationMessage(ask, [calendar(0, "100000")]);
    const revised = invitationMessage(ask, [calendar(1, "103000")]);
    assert.equal(invitationMessage("", [calendar(1, "103000")]), null);
    assert.deepEqual(
      invitationMessage(
        "Revised invitation",
        [calendar(1, "103000")],
        (uid) => uid === first.id,
      ),
      revised,
    );
    assert.equal(
      invitationMessage("Please describe the invitation", [
        calendar(1, "103000"),
      ]),
      null,
    );
    const text = invitationMessage(
      "Revised invitation appt-12 (revision 1). New start 2099-11-21T10:30:00+00:00. Please remind me once at the new start.",
      [],
    );
    assert.equal(text.id, revised.id);
    assert.equal(text.due, revised.due);
    for (const event of [first, revised, first, revised])
      scheduleInvitation(db, event, "UTC");
    runDue(db, first.due);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n, 0);
    runDue(db, revised.due);
    scheduleInvitation(db, revised, "UTC");
    runDue(db, revised.due + 60000);
    assert.deepEqual(
      db
        .prepare("SELECT text FROM outbox")
        .all()
        .map((r) => r.text),
      ["Reminder: Pilot visit starts now."],
    );
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 0);
    const autumn = Date.parse("2026-11-20T05:06:00Z");
    const confirmation = scheduleInvitation(
      db,
      { id: "Pacific", revision: 1, due: autumn, title: "Pacific appointment" },
      "America/Vancouver",
    );
    assert.match(confirmation, /Nov 19, 10:06 PM .*UTC-07:00/);
  } finally {
    db.close();
  }
});

test("an iMessage errand is opened through the real Rust model tool loop", async (t) => {
  const { backend } = await import("./runtime.mjs");
  const { credentialFixture } = await import(
    "../../crates/kageha-loop/tests/credential_fixture.mjs"
  );
  const { isolatedModelFixture } = await import(
    "../../crates/kageha-loop/tests/isolated_model_fixture.mjs"
  );
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-errand-loop-"));
  const db = journal(":memory:"),
    procs = [],
    servers = [];
  t.after(async () => {
    for (const p of procs) {
      if (p.exitCode === null && p.signalCode === null) {
        const done = once(p, "exit");
        p.kill();
        await done;
      }
    }
    for (const s of servers) {
      s.closeAllConnections();
      await new Promise((r) => s.close(r));
    }
    db.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  let issued = false;
  let imessageTools, webTools, seenPersonalContext;
  const modelsUsed = [];
  const background = new Set();
  let releaseBackground;
  const held = new Promise(resolve => { releaseBackground = resolve; });
  t.after(() => releaseBackground());
  const model = http.createServer(async (req, res) => {
    let raw = "";
    for await (const b of req) raw += b;
    const input = JSON.parse(raw);
    const messages = JSON.stringify(input.messages);
    if (messages.includes("fixture haircut in iMessage")) {
      modelsUsed.push(input.model);
      if (messages.includes('Personal task data from the owner')) seenPersonalContext = true;
      if (input.model === "fixture-primary") {
        res.writeHead(401, {"content-type":"application/json"});
        res.end(JSON.stringify({error:{message:"Disposable primary credential rejected"}}));
        return;
      }
    }
    const pending = /fixture background (alpha|beta)/.exec(messages);
    if (pending && input.tools?.length) {
      background.add(pending[1]);
      await held;
    }
    if (input.tools?.length) {
      const names = input.tools.map((t) => t.function.name).sort();
      if (messages.includes("fixture haircut in iMessage")) imessageTools ??= names;
      if (messages.includes("fixture haircut in the WebUI")) webTools ??= names;
    }
    const canOpen = input.tools?.some(
      (t) => t.function.name === "personal_errand",
    );
    const use =
      canOpen &&
      !issued &&
      messages.includes("fixture haircut in iMessage");
    if (use) issued = true;
    res.setHeader("content-type", "application/json");
    res.end(
      JSON.stringify({
        choices: [
          {
            message: use
              ? {
                  role: "assistant",
                  content: null,
                  tool_calls: [
                    {
                      id: "open-haircut",
                      type: "function",
                      function: {
                        name: "personal_errand",
                        arguments: JSON.stringify({
                          op: "open",
                          kind: "appointment",
                          note: "ignored model paraphrase",
                        }),
                      },
                    },
                  ],
                }
              : {
                  role: "assistant",
                  content: input.tools?.length
                    ? messages.includes("capital of France") ? "Paris." : "Which day works for you?"
                    : "{}",
                },
            finish_reason: use ? "tool_calls" : "stop",
          },
        ],
      }),
    );
  });
  servers.push(model);
  const modelPort = await listen(model);
  const modelEnv = isolatedModelFixture(dir);
  fs.writeFileSync(modelEnv.KAGEHA_MODELS_FILE,JSON.stringify({
    providers:{fixture:{protocol:"openai_compat",base_url:"http://127.0.0.1:"+modelPort+"/v1"}},
    models:[
      {id:"fixture-primary",provider:"fixture",model:"fixture-primary",capabilities:["tool_calling"]},
      {id:"fixture-fallback",provider:"fixture",model:"fixture-fallback",capabilities:["tool_calling"]},
    ],
    roles:{default:["fixture-fallback"]},
  }));
  const token = randomUUID(),
    loopToken = randomUUID(),
    toolToken = randomUUID(),
    deskPort = await port();
  const instance = "http://127.0.0.1:" + deskPort;
  procs.push(
    spawn(bin, ["instance"], {
      env: {
        ...process.env,
        PERSONAL_ERRANDS_DB: path.join(dir, "desk.db"),
        PERSONAL_INSTANCE_PORT: String(deskPort),
        PERSONAL_INSTANCE_TOKEN: token,
      },
      stdio: "ignore",
    }),
  );
  await until(
    async () =>
      (
        await post(
          instance + "/desk",
          { op: "list" },
          { authorization: "Bearer " + token },
        )
      ).ok,
  );
  let api;
  const cfg = {
    hosted: { instance, token, origin: "https://desk.example" },
    backendToken: loopToken,
    toolToken,
    bridgeToken: randomUUID(),
    ownerPhone: "+16045550103",
    defaultChannel: "imessage",
    personalContinuity: "imessage",
    channelModels:["fixture-primary","fixture-fallback"],
  };
  const server = createService(cfg, db, { api: (...args) => api(...args) });
  servers.push(server);
  const gateway = "http://127.0.0.1:" + (await listen(server));
  const work = path.join(dir, "workspace");
  fs.mkdirSync(work);
  const loop = spawn(
    process.env.KAGEHA_LOOP_BIN || path.join(root, "target/debug/kageha-loop"),
    ["serve", work, path.join(dir, "state"), "127.0.0.1:0"],
    {
      env: {
        ...process.env,
        ...credentialFixture(dir),
        ...modelEnv,
        KAGEHA_SERVER_TOKEN: loopToken,
        KAGEHA_PERSONAL_GATEWAY: gateway,
        KAGEHA_PERSONAL_ERRANDS: "1",
        KAGEHA_PERSONAL_TOKEN: toolToken,
        KAGEHA_BROWSER_STATE_DIR: path.join(dir, "browser"),
      },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  procs.push(loop);
  let logs = "";
  for (const pipe of [loop.stdout, loop.stderr])
    pipe.on("data", (b) => {
      logs += b;
    });
  api = backend(
    "http://" + (await until(() => logs.match(/listening on ([^\s]+)/)?.[1])),
    loopToken,
  );
  const headers = {
    authorization: "Bearer " + token,
    "x-personal-owner": cfg.ownerPhone,
  };
  const text = "Book a fixture haircut in iMessage near home.";
  assert.equal(
    (
      await post(
        gateway + "/hosted/inbox",
        { id: randomUUID(), sender: cfg.ownerPhone, text, files: [] },
        headers,
      )
    ).status,
    200,
  );
  const record = await until(
    async () =>
      (
        await (
          await post(gateway + "/hosted/desk", { op: "list" }, headers)
        ).json()
      ).errands?.[0],
  );
  assert.equal(issued, true);
  assert.ok(seenPersonalContext);
  assert.ok(modelsUsed.indexOf("fixture-primary") >= 0);
  assert.ok(modelsUsed.indexOf("fixture-fallback") > modelsUsed.indexOf("fixture-primary"));
  assert.equal(record.request, text);
  assert.equal(record.kind, "appointment");
  await until(() =>
    db
      .prepare(
        "SELECT 1 FROM outbox WHERE id LIKE 'result:%' AND channel='imessage'",
      )
      .get(),
  );
  const web = await api("/api/sessions", {});
  await api("/api/permissions", { session_id: web.session_id, profile: "ask" });
  await api("/api/chat/stream", {
    session_id: web.session_id,
    client_request_id: randomUUID(),
    message: "Book a fixture haircut in the WebUI near home.",
    event_stream: "session",
  });
  await until(() => webTools);
  assert.deepEqual(imessageTools, webTools);
  for (const name of [
    "browser_open", "browser_snapshot", "write_file", "list_workspace_files",
    "ask_human", "personal_errand",
  ])
    assert.ok(imessageTools.includes(name), name + " should be available over iMessage");
  async function textOwner(text) {
    const response = await post(gateway+"/hosted/inbox",{id:randomUUID(),sender:cfg.ownerPhone,text,files:[]},headers);
    assert.ok(response.ok);
  }
  try {
    await textOwner("Research fixture background alpha");
    await textOwner("Research fixture background beta");
    await until(() => background.size === 2);
    const question = "What is the capital of France?";
    await textOwner(question);
    const result = await until(() => db.prepare(`SELECT t.session,t.turn,o.text FROM tasks t
      JOIN outbox o ON o.id='result:'||t.id WHERE t.text=? AND o.channel='imessage'`).get(question));
    assert.equal(result.text, "Paris.\n\nOpen your private Kageha task:\n" +
      `${cfg.hosted.origin}/workspace/?session=${result.session}&turn=${result.turn}&workItem=${result.turn}&focus=result`);
    assert.equal(background.size,2);
  } finally {
    releaseBackground();
  }
});

test("a plain iMessage yes resumes the last delivered reservation step once", async () => {
  const db = journal(":memory:");
  try {
    initActions(db);
    const desk = hostedDesk(db, {ownerPhone:"owner", hosted:{token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:1"}}, async () => {});
    for (const task of [47,52]) {
      const decision = JSON.stringify({action:"browser_click", approval_id:"step-" + task});
      db.prepare("INSERT INTO tasks(id,request,text,channel,state,decision) VALUES(?,?,?,'imessage','waiting',?)")
        .run(task, "req-" + task, "Reserve a table", decision);
    }
    const id = "decision:47:step-47";
    notice(db,id,"imessage","Can I open Reservations? Reply yes or no.");
    desk.messageReceipt({id,receipt:"receipt-47",state:"delivered"});
    const answer = {id:"phone-answer",sender:"owner",text:"yes",sentAt:new Date().toISOString()};
    await desk.inbox(answer);
    await desk.inbox(answer);
    assert.deepEqual(db.prepare("SELECT task,kind FROM commands").all().map(r=>({...r})), [{task:47,kind:"approval"}]);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 2);
  } finally { db.close(); }
});

test("a final browser button requires a journaled reservation and cannot retry an uncertain submission", async () => {
  const db = journal(":memory:");
  const record = {id:1,session:"restaurant",state:"needs_decision"};
  const service = http.createServer((_req,res)=>res.end(JSON.stringify({errands:[record]})));
  service.listen(0,"127.0.0.1");
  await once(service,"listening");
  try {
    const desk = hostedDesk(db,{hosted:{token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:"+service.address().port}});
    const task = {session:record.session,text:"Book a table for four"};
    const click = {action:"browser_click",approval_id:"first",detail:"browser_click on https://restaurant.test using observed control Confirm reservation"};
    await assert.rejects(desk.browserSubmission(task,click), /final booking details/);
    Object.assign(record,{state:"reconciling",submission_revision:4});
    await desk.browserSubmission(task,click);
    await assert.rejects(desk.browserSubmission(task,{...click,approval_id:"retry"}), /vendor’s receipt/);
  } finally {
    service.closeAllConnections();
    await new Promise(resolve=>service.close(resolve));
    db.close();
  }
});

test("a failed iMessage image gets one private download link across receipt retries", () => {
  const db = journal(":memory:");
  try {
    const hosted = {token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:1"};
    const desk = hostedDesk(db,{hosted});
    queueResults(db,1,"imessage",[{name:"diagram.png",ref:"diagram.png",mime:"image/png",hash:"test",bytes:Buffer.from("fixture")}],"file:1",{hosted},notice);
    // Delivery webhook can beat the API response containing the outbound ID.
    desk.messageReceipt({receipt:"failed-image",state:"failed"});
    desk.messageReceipt({id:"file:1:diagram.png",receipt:"failed-image",state:"sent"});
    desk.messageReceipt({receipt:"failed-image",state:"failed"});
    const links=db.prepare("SELECT text FROM outbox WHERE id LIKE 'download:%'").all();
    assert.equal(links.length,1);
    assert.match(links[0].text,/diagram\.png.*https:\/\/desk\.example\/api\/personal\/files\//);
  } finally { db.close(); }
});

test("iMessage withholds obsolete attachment fallback links and preserves explicit resends", async t => {
  for (const failureAfterRevision of [false,true]) {
    await t.test(failureAfterRevision ? "a late failure webhook" : "a fallback offered before the correction", async () => {
      const db = journal(":memory:");
      try {
        const hosted = {token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:1"};
        const desk = hostedDesk(db,{hosted},assert.fail);
        configureContinuity(db,"imessage");
        const channel = "imessage";
        receive(db,{id:"linq:carousel",text:"Create holiday carousel slides.",channel,
          topicChoice:{work:null,label:"Holiday carousel",reason:"new"}});
        const task = db.prepare("SELECT id FROM tasks").get().id;
        db.prepare("UPDATE tasks SET state='working',session='carousel',turn='turn' WHERE id=?").run(task);
        const ref = "artifacts/slide-1.png";
        const bytes = Buffer.from("fixture artifact");
        const hash = createHash("sha256").update(bytes).digest("hex");
        const api = async () => ({events:[{kind:"done",payload:{message:"Here are the slide files.",status:"success",artifacts:[ref]}}],next_after:1});
        api.file = async () => bytes;
        await advance(db,db.prepare("SELECT * FROM tasks WHERE id=?").get(task),api,assert.fail,{hosted});
        const inline = "file:"+task+":"+ref, fallback = "download:"+inline;
        desk.messageReceipt({id:inline,receipt:"carrier-receipt",state:"sent"});
        const failed = () => desk.messageReceipt({receipt:"carrier-receipt",state:"failed"});
        if (!failureAfterRevision) failed();
        const wasOffered = desk.outbox().messages.find(row=>row.id===fallback);
        if (!failureAfterRevision) assert.ok(wasOffered && desk.allowDelivery(fallback).allowed);
        receive(db,{id:"linq:correction",text:"Actually, remake the slides with a blue bowl.",channel});
        const revised = db.prepare("SELECT max(id) AS id FROM tasks").get().id;
        assert.equal(workRun(db,revised).revision,2);
        if (failureAfterRevision) {
          failed();
          failed();
          assert.equal(db.prepare("SELECT 1 FROM outbox WHERE id=?").get(fallback),undefined);
        } else {
          assert.equal(desk.allowDelivery(fallback).allowed,false);
          assert.equal(wasOffered.monitored,1);
          assert.equal(db.prepare("SELECT state FROM outbox WHERE id=?").get(fallback).state,"cancelled");
          // Existing databases can still have an earlier fallback marked pending.
          db.prepare("UPDATE outbox SET state='pending' WHERE id=?").run(fallback);
        }
        assert.equal(desk.outbox().messages.some(row=>row.id===fallback),false);
        assert.equal(desk.allowDelivery(fallback).allowed,false);

        const resend = "resend:linq:owner-requested";
        queueResults(db,task,channel,[{name:"slide-1.png",ref,mime:"image/png",hash,bytes}],resend,{hosted},notice);
        desk.messageReceipt({id:resend+":"+ref,state:"failed"});
        const download = "download:"+resend+":"+ref;
        assert.ok(desk.outbox().messages.some(row=>row.id===download));
        assert.equal(desk.allowDelivery(download).allowed,true);
        assert.equal(db.prepare("SELECT hash FROM result_files WHERE id=?").get(task+":"+ref).hash,hash);
      } finally { db.close(); }
    });
  }
});

test("7:30 please changes the same dinner for four once and only vendor evidence confirms it", async () => {
  const db = journal(":memory:");
  initActions(db);
  const original = {id:1, kind:"dinner", session:"orto", task:47, revision:2,
    state:"needs_decision", request:"Book Orto for four tonight."};
  const errands = [original];
  const changes = [];
  const service = http.createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const command = JSON.parse(body);
    if (command.op === "change") {
      changes.push(command);
      original.revision++;
      original.state = "amending";
    }
    res.end(JSON.stringify(command.op === "list" ? {errands} : {state:original.state}));
  });
  const endpoint = "http://127.0.0.1:" + await listen(service);
  try {
    const cfg = { ownerPhone:"owner", personalContinuity:true, personalTopicRouting:true,
      hosted:{ token:randomUUID(), origin:"https://desk.example", instance:endpoint } };
    configureContinuity(db,true);
    const api = async () => assert.fail("A booking correction should use the open errand directly");
    const desk = hostedDesk(db,cfg,api,null,topicReceiver(db,cfg,api,receive));
    for (const [id,session] of [[47,"orto"],[60,"another"]])
      db.prepare("INSERT INTO tasks(id,request,text,channel,state,session,decision) VALUES(?,?,?,'imessage','waiting',?,?)")
        .run(id,"req-"+id,"Book a table",session,JSON.stringify({approval_id:"pending-"+id}));
    const answer = {id:"time-choice",sender:"owner",text:"7:30 please"};
    await desk.inbox(answer);
    await desk.inbox(answer);
    assert.equal(changes.length,1);
    assert.deepEqual([changes[0].errand,changes[0].revision,changes[0].note],[1,2,"Preferred time: 7:30"]);
    const commands = db.prepare("SELECT * FROM commands").all();
    assert.equal(commands.length,1);
    assert.equal(commands[0].kind,"booking_time");
    assert.equal(commands[0].task,47);
    assert.equal(JSON.parse(commands[0].decision).approval_id,"pending-47");
    assert.match(commands[0].text,/Orto for four/);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,2);
    const followup = {id:70,session:"orto",text:"7:30 please"};
    assert.equal(await desk.allowNarrative(followup,"Your table is booked!"), false);
    assert.equal(await desk.allowNarrative({id:90,session:"art",text:"Draw a leaf"},"I confirmed the file size."),true);
    assert.match((await desk.completion(followup,"another-turn","Your table is booked!")).text,/don’t have a verified/);
    errands.push({...original,id:2,session:"second"});
    await desk.inbox({...answer,id:"ambiguous"});
    assert.equal(changes.length,1);
    assert.match(db.prepare("SELECT text FROM outbox WHERE id='choice:linq:ambiguous'").get().text,/Which booking/);
    errands.pop();
    await desk.inbox({...answer,id:"party-size",text:"4 guests"});
    assert.equal(changes.at(-1).note,"Party size: 4 guests");
    const party = db.prepare("SELECT task,kind FROM commands WHERE id='chat:linq:party-size'").get();
    assert.deepEqual({...party},{task:47,kind:"steer"});
    Object.assign(original,{state:"confirmed",confirmation:"Orto confirmed a table for four, 7:30 PM."});
    assert.equal((await desk.completion(followup,"after-confirm","It's booked.")).text,original.confirmation);
    assert.match((await desk.completion({...followup,text:"Make it 8 PM please"},"revised-turn","It's booked.")).text,/don’t have a verified/);
  } finally {
    service.closeAllConnections();
    await new Promise(resolve=>service.close(resolve));
    db.close();
  }
});

test("a preview correction reaches its chat while scoped appointment changes reach the Desk", async t => {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db,true);
  const appointment = {id:1,kind:"appointment",session:"haircut-session",revision:2,
    state:"needs_decision",request:"Find a haircut appointment at Cedar Studio."};
  const dinner = {id:2,kind:"dinner",session:"dinner-session",revision:1,
    state:"needs_decision",request:"Find a table at Pine Kitchen."};
  const errands = [appointment];
  const commands = [];
  const service = http.createServer(async (req,res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    const command = JSON.parse(body);
    commands.push(command);
    const record = errands.find(({id})=>id===command.errand);
    if (command.op === "change") {
      record.revision++;
      record.state = "amending";
    }
    res.end(JSON.stringify(command.op === "list" ? {errands:record?[record]:errands} : {state:record.state}));
  });
  const instance = "http://127.0.0.1:" + await listen(service);
  t.after(() => {
    service.closeAllConnections();
    return new Promise(resolve=>service.close(resolve));
  });
  const cfg = {ownerPhone:"owner",personalContinuity:true,personalTopicRouting:true,
    hosted:{instance,token:randomUUID(),origin:"https://desk.example"}};
  const task = id => db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId("linq:"+id));
  const api = async (route,{input}) => {
    assert.equal(route,"/api/decide");
    assert.equal(input.active,task("preview").id);
    return {ok:true,value:{route:"continue",work:task("preview").id,label:""}};
  };
  const desk = hostedDesk(db,cfg,api,null,topicReceiver(db,cfg,api,receive));
  const send = (id,text,reply) => desk.inbox({id,text,reply,sender:cfg.ownerPhone});
  const retime = "Actually, after 4:30, keep everything else.";
  await send("retime",retime);
  await send("retime",retime);
  assert.equal(appointment.revision,3);
  assert.equal(task("retime"),undefined);
  const afterRetime = commands.length;

  await send("preview","/new Create an illustration preview for a book called The Lantern Cover.");
  const preview = task("preview");
  bindTopicSession(db,preview.id,"preview-session");
  db.prepare("UPDATE tasks SET state='success',session='preview-session',turn='preview-turn' WHERE id=?").run(preview.id);
  notice(db,"result:"+preview.id,"imessage","Here is your cover preview.");
  desk.messageReceipt({id:"result:"+preview.id,receipt:"preview-receipt",state:"delivered"});

  await send("brighter","Actually, make the preview brighter.");
  assert.equal(task("brighter")?.session,"preview-session");
  assert.equal(workRun(db,task("brighter").id).id,preview.id);
  await send("edition","Actually, make it 4.");
  assert.equal(task("edition")?.session,"preview-session");
  await send("date-title","Actually, add a title saying Friday at 4 PM.");
  assert.equal(task("date-title")?.session,"preview-session");
  await send("subtitle","Actually, add a subtitle saying Friday at 4 PM.","preview-receipt");
  assert.equal(task("subtitle")?.session,"preview-session");
  assert.equal(commands.length,afterRetime);

  const constraints = "Actually, before 6 and under CAD 80.";
  await send("unrelated-constraints",constraints);
  assert.equal(task("unrelated-constraints")?.session,"preview-session");
  assert.equal(appointment.revision,3);
  errands.push(dinner);
  await send("unrelated-clock","7:30 please");
  await send("unrelated-party","4 guests");
  assert.equal(dinner.revision,1);
  errands.pop();

  const receipt = "haircut-receipt";
  notice(db,"errand-fixture-result","imessage","The haircut request is on file.");
  desk.messageReceipt({id:"errand-fixture-result",receipt,state:"delivered"});
  db.prepare("INSERT INTO hosted_errand_replies VALUES(?,?,?)").run("errand-fixture-result",appointment.id,appointment.revision);
  await send("quoted","Move it to Friday at 4 PM.",receipt);
  await send("stale-quote","Move it to Friday at 6 PM.",receipt);
  await send("named","Move my haircut to Saturday at 11:30.");
  await send("explicit","Change errand #1: prefer Saturday afternoon.");
  await send("booking","/new Prepare Cedar Haircut appointment options.");
  const booking = task("booking");
  bindTopicSession(db,booking.id,appointment.session);
  db.prepare("UPDATE tasks SET state='success',session=? WHERE id=?").run(appointment.session,booking.id);
  await send("focused-constraints",constraints);
  assert.deepEqual(commands.filter(({op})=>op!=="list").map(({op,errand,revision,note})=>[op,errand,revision,note]),[
    ["change",1,2,retime],
    ["change",1,3,"Move it to Friday at 4 PM."],
    ["change",1,4,"Move my haircut to Saturday at 11:30."],
    ["change",1,5,"Change errand #1: prefer Saturday afternoon."],
    ["change",1,6,constraints],
  ]);
});

test("availability clicks stay on the observed search form and leave submission for the owner", async () => {
  const {isSearchControl} = await import("./booking-search.mjs");
  const url = "https://www.tbdine.com/book/restaurant/orto-artisan-pasta?idApp=68286";
  const click = name=>({action:"browser_click",detail:"browser_click on " + url + " using observed control " + name});
  const form = {url,document_id:"doc",controls:["Find a table","2 guests","7:00 PM","Confirm reservation"].map(name=>({name,document_id:"doc",tag:"BUTTON"}))};
  assert.ok(isSearchControl(click("Find a table"),form));
  assert.ok(isSearchControl(click("2 guests"),form));
  assert.ok(isSearchControl(click("7:00 PM"),form));
  assert.equal(isSearchControl(click("Confirm reservation"),form),false);
  assert.equal(isSearchControl(click("Find a table"),{...form,url:url + "-elsewhere"}),false);
  const item = {ref:"backend=8@doc",tag:"button",visible:true,text:"",ancestor_context:[{tag:"tb-input-range",text:"Adults\n3"}]};
  const inspect = {observation:form,matches:{items:[item]}};
  assert.ok(isSearchControl(click(item.ref),inspect));
  assert.equal(isSearchControl(click("backend=8@other"),inspect),false);
  assert.equal(isSearchControl(click(item.ref),{observation:form,matches:{items:[{...item,ancestor_context:[]}]}}),false);
  assert.equal(isSearchControl({...click("Find a table"),action:"browser_press"},form),false);
  assert.equal(isSearchControl(click("Apply"),{...form,controls:[{name:"Apply",tag:"BUTTON"}]}),false);
  const filtered = item=>({observation:{url,document_id:"doc"},matches:{items:[item]}});
  const apply = {...item,text:"Apply",ancestor_context:[{tag:"div",text:"Adults\n4\nMinors\n0\nApply"}]};
  assert.ok(isSearchControl(click("Apply"),filtered(apply)));
  const slot = {...item,tag:"a",text:"7:30 PM",ancestor_context:[
    {tag:"ul",text:"7:00 PM\n7:15 PM\n7:30 PM"},{tag:"div",text:"Time\n7:00 PM\n7:15 PM\n7:30 PM"}]};
  assert.ok(isSearchControl(click("7:30 PM"),filtered(slot)));
  assert.equal(isSearchControl(click("7:30 PM"),filtered({...slot,ancestor_context:[]})),false);
});

test("the gateway advances an Orto search silently and keeps the final submission separate", async () => {
  const {advance} = await import("./runtime.mjs");
  const db = journal(":memory:");
  const record = {id:1,task:47,kind:"dinner",session:"orto",revision:3,state:"amending"};
  const service = http.createServer((_,res)=>res.end(JSON.stringify({errands:[record]})));
  const endpoint = "http://127.0.0.1:" + await listen(service);
  try {
    db.prepare("INSERT INTO tasks(id,request,text,channel,state,session,turn) VALUES(47,'request','Book a table for four','imessage','working','orto','turn')").run();
    const desk = hostedDesk(db,{hosted:{token:randomUUID(),origin:"https://desk.example",instance:endpoint}});
    const url = "https://www.tbdine.com/book/restaurant/orto-artisan-pasta";
    const task = () => db.prepare("SELECT * FROM tasks WHERE id=47").get();
    const check = async (label,step) => {
      const pending = {action:"browser_click",approval_id:step,detail:"browser_click on " + url + " using observed control " + label};
      const form = {url,document_id:"doc",controls:["4 guests","Find a table","Complete reservation"].map(name=>({name,tag:"BUTTON",document_id:"doc"}))};
      const events = [{kind:"tool_card",tool_card:{name:"browser_snapshot",status:"done",result_preview:JSON.stringify(form)}},
        {kind:"approval_required",payload:{approval_id:step}}];
      const api = async()=>({events,live:{pending_approval:pending},next_after:2});
      await advance(db,task(),api,null,{hosted:{},hostedAvailabilityStep:desk.availabilityStep});
    };
    await check("Find a table","find");
    await check("Find a table","find");
    assert.equal(db.prepare("SELECT count(*) n FROM commands WHERE id='availability:1:3:find'").get().n,1);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id LIKE 'decision:%'").get().n,0);
    await check("Complete reservation","submit");
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,1);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id='decision:47:submit'").get().n,1);
  } finally {
    service.closeAllConnections();
    await new Promise(resolve=>service.close(resolve));
    db.close();
  }
});

test("a second contact bubble steers the original Linq question even during browser work", async () => {
  const db=journal(":memory:");
  try {
    const hosted={token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:1"};
    const desk=hostedDesk(db,{ownerPhone:"owner",hosted});
    const q={approval_id:"contact",action:"ask_human",question:"Which last name, phone and email should I use for the reservation?"};
    db.prepare("INSERT INTO tasks(id,request,text,channel,state,turn,session) VALUES(47,'req','Book a table for four','imessage','working','turn','orto')").run();
    db.prepare("INSERT INTO hosted_inbound VALUES('one','first')").run();
    db.prepare("INSERT INTO commands(id,task,kind,text,decision,state) VALUES('linq:one',47,'answer','Yes, Smith, 5555550000, guest@example.com',?,'done')").run(JSON.stringify(q));
    notice(db,"decision:47:contact","imessage",q.question);
    desk.messageReceipt({id:"decision:47:contact",receipt:"question-receipt",state:"delivered"});
    const msg={sender:"owner",id:"two",text:"Avery"};
    await desk.inbox(msg);await desk.inbox(msg);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,1);
    assert.deepEqual({...db.prepare("SELECT task,kind FROM commands WHERE id='linq:two'").get()},{task:47,kind:"steer"});
  } finally {db.close();}
});

test("checkout authority requires disclosed terms and fresh native review of the exact approved submit", async () => {
  const {checkoutObservation,proposalMatches}=await import("./booking-checkout.mjs");
  const db=journal(":memory:");
  const token=randomUUID(), url="https://www.tbdine.com/book/restaurant/orto-artisan-pasta?people=4&date=2026-11-20&time=19:30";
  const record={id:1,kind:"dinner",session:"orto",revision:3,state:"amending"};
  const terms=["Deposit CAD 70 due today.","For cancellations within 24 hours, the deposit is nonrefundable."];
  const note="Orto Artisan Pasta, November 20, 2026 at 7:30 p.m. Pacific for four guests. Accept TouchBistro consent terms and privacy policy. " + terms.join(" ");
  const history=[{kind:"decision",revision:4,note},{kind:"approve",revision:5,note:"Owner approved: "+note}];
  const changes=[];
  const httpServer=http.createServer(async(req,res)=>{
    const parts=[];for await (const part of req) parts.push(part);
    const v=JSON.parse(Buffer.concat(parts));
    const op=v.op;
    if (op==="checkout_changed") {
      changes.push(v);
      Object.assign(record,{revision:record.revision+1,state:"amending"});
      return res.end(JSON.stringify({errand:record.id,revision:record.revision,state:record.state}));
    }
    res.end(JSON.stringify(op==="history"?{events:history}:{errands:[record]}));
  });
  const port=await listen(httpServer);
  try {
    const desk=hostedDesk(db,{toolToken:token,ownerPhone:"owner",hosted:{token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:"+port}});
    const body={tag:"body",visible:true,text:"Orto Artisan Pasta\nComplete my reservation\nNov 20, 2026 at 7:30 PM for 4 guests",visible_text_sha256:"a".repeat(64),selected_checkboxes:[],checkout_material_terms:terms};
    const consent={id:"house-terms",tag:"input",type:"checkbox",visible:true,required:true,
      associated_labels:["I accept the reservation terms and privacy policy"]};
    const obs={matches:{items:[body,consent]},observation:{url,target_id:"tab",document_id:"doc"}};
    const task={id:47,session:"orto",turn:"turn",text:"Book a table for four"};
    const q={approval_id:"question",action:"ask_human",question:"For the reservation, which last name, email and phone should I use?"};
    db.prepare("INSERT INTO hosted_inbound VALUES('contact','owner-request')").run();
    db.prepare("INSERT INTO tasks(id,request,text,channel,state,turn,session) VALUES(47,'owner-request','Book a table','imessage','working','turn','orto')").run();
    db.prepare("INSERT INTO commands(id,task,kind,text,decision,state) VALUES('linq:contact',47,'answer','Yes, Smith, 5555550000, guest@example.com',?,'done')").run(JSON.stringify(q));
    const stepData=(action,label,payload={})=>{
      const p={action,approval_id:"step",detail:action+" on "+url+" using observed control "+label,...payload};
      const read=async()=>({events:[
        {tool_card:{name:"browser_inspect",status:"done",result_preview:JSON.stringify(obs)}},
        {kind:"approval_required",payload:q},{kind:"approval_required",payload:p}],next_after:0});
      return [task,p,read];
    };
    const step=(...args)=>desk.availabilityStep(...stepData(...args));
    const tag=v=>createHmac("sha256",token).update(JSON.stringify(["turn",url,"Email*",v])).digest("hex");
    assert.ok(await step("browser_fill","Email*",{personal_contact_tag:tag("guest@example.com")}));
    assert.equal(await step("browser_fill","Email*",{personal_contact_tag:tag("other@example.com")}),null);
    assert.equal(await step("browser_click","Complete reservation"),null);
    const form=checkoutObservation(obs);
    assert.ok(proposalMatches(form,note));
    assert.equal(proposalMatches(form,note.replace("four guests","two guests")),false);
    assert.equal(proposalMatches(form,note.replace(terms[0],"")),false);
    assert.equal(proposalMatches(form,note.replace("CAD 70","CAD 95")),false);
    assert.equal(proposalMatches(form,note+" Total CAD 95."),false);
    assert.equal(proposalMatches({...form,terms:null},note),false);
    db.prepare("INSERT INTO hosted_checkout_offers VALUES(1,4,?)").run(JSON.stringify(form));
    record.revision=5;
    assert.ok(await step("browser_check","#house-terms",{checking_on:true}));
    assert.equal(await step("browser_check","#house-terms",{checking_on:false}),null);
    assert.equal(await step("browser_check","#marketing",{checking_on:true}),null);
    Object.assign(record,{revision:6,state:"reconciling",submission_revision:6,submission_kind:"book"});
    body.selected_checkboxes=["house-terms"];
    assert.equal(await step("browser_click","Complete reservation"),null);
    const review={url,tab:"tab",document:"doc",digest:body.visible_text_sha256,checked:["house-terms"]};
    const click=payload=>stepData("browser_click","Complete reservation",payload);
    assert.ok(await desk.availabilityStep(...click({personal_checkout_review:review})));
    assert.equal((await desk.availabilityStep(...click({personal_checkout_review:{...review,checked:["house-terms","offers"]}}),true)).matches,false);
    await assert.rejects(desk.browserSubmission(...click({})), /matching approved proposal/);
    const recordedForm=db.prepare("SELECT form FROM hosted_checkout_offers WHERE errand=1 AND revision=4").get().form;
    db.prepare("DELETE FROM hosted_checkout_offers").run();
    await assert.rejects(desk.browserSubmission(...click({personal_checkout_review:review})), /matching approved proposal/);
    db.prepare("INSERT INTO hosted_checkout_offers VALUES(1,4,?)").run(recordedForm);
    // The previous inspection still shows CAD 70. The native approval saw a newer checkout.
    await assert.rejects(desk.browserSubmission(...click({personal_checkout_review:{...review,digest:"b".repeat(64)}})), /stopped before submitting/);
    assert.equal(db.prepare("SELECT count(*) AS n FROM hosted_browser_submissions").get().n,0);
    assert.equal(changes.length,1);
    assert.equal(changes[0].source,"browser-review:step");
    // The new offer is a separate submission with a new approval.
    Object.assign(record,{revision:10,state:"reconciling",submission_revision:10});
    history.push({kind:"decision",revision:8,note},{kind:"approve",revision:9,note:"Owner approved: "+note});
    db.prepare("INSERT INTO hosted_checkout_offers VALUES(1,8,?)").run(recordedForm);
    db.prepare("INSERT INTO hosted_checkout_consents VALUES(1,8,'house-terms')").run();
    const signature=await desk.browserSubmission(...click({personal_checkout_review:review}));
    const expected=createHmac("sha256",token).update(JSON.stringify(["personal-checkout-v1","step","orto","turn",url,"tab","doc",review.digest,review.checked])).digest("hex");
    assert.equal(signature,expected);
    await assert.rejects(desk.browserSubmission(...click({personal_checkout_review:review})), /vendor’s receipt/);
    const receipt={
      error_code:"personal_checkout_changed",execution_phase:"not_dispatched",
      personal_checkout_approval_id:"step",target_id:"tab",request_id:"browser:checkout-request",
    };
    const failed=fields=>[{kind:"tool_card",tool_card:{name:"browser_click",status:"failed",
      result_preview:"Tool failed: "+JSON.stringify({...receipt,...fields})}}];
    await desk.checkoutResult({...task,turn:"another-turn"},failed());
    await desk.checkoutResult(task,failed({execution_phase:"possibly_dispatched"}));
    await desk.checkoutResult(task,failed({target_id:"another-tab"}));
    assert.equal(changes.length,1);
    await desk.checkoutResult(task,failed());
    await desk.checkoutResult(task,failed());
    assert.equal(changes.length,2);
    assert.equal(changes[1].source,"browser-receipt:browser:checkout-request");
    assert.equal(db.prepare("SELECT count(*) AS n FROM hosted_browser_submissions").get().n,1);
  } finally {
    httpServer.closeAllConnections();await new Promise(resolve=>httpServer.close(resolve));db.close();
  }
});

test("a yes crossing a repeat of the same question records one decision",async()=>{
  const db=journal(":memory:");
  try {
    initActions(db);
    const desk=hostedDesk(db,{ownerPhone:"owner",hosted:{token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:1"}});
    const d={approval_id:"field",action:"browser_fill",detail:"Last name"};
    db.prepare("INSERT INTO tasks(id,request,text,channel,state,decision) VALUES(47,'r','Book a table','imessage','waiting',?)").run(JSON.stringify(d));
    const original="decision:47:field";
    notice(db,original,"imessage","Use the saved surname?");
    desk.messageReceipt({id:original,receipt:"seen",state:"delivered"});
    notice(db,original+":confirm-personal-retry","imessage","Use the saved surname?");
    const first={id:"first",sender:"owner",text:"yes",sentAt:new Date().toISOString()};
    await desk.inbox(first);await desk.inbox({...first,id:"second"});
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,1);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n,2);
  } finally {db.close();}
});

test("WhatsApp changes the iMessage errand and a delivered proposal accepts one ordinary yes",async()=>{
  const db=journal(":memory:");
  initActions(db);
  configureContinuity(db,true);
  const record={id:1,task:47,kind:"dinner",state:"researching",revision:1,session:"orto",request:"Book Orto for four"};
  const updates=[];
  const server=http.createServer(async(req,res)=>{
    const chunks=[];
    for await (const chunk of req) chunks.push(chunk);
    const command=JSON.parse(Buffer.concat(chunks));
    if (command.op === "list") return res.end(JSON.stringify({errands:[record]}));
    updates.push(command);
    record.revision++;
    record.state="amending";
    res.end(JSON.stringify({state:record.state,revision:record.revision}));
  });
  const port=await listen(server);
  try {
    const desk=hostedDesk(db,{ownerPhone:"owner",hosted:{token:randomUUID(),origin:"https://desk.example",instance:"http://127.0.0.1:"+port}});
    db.prepare("INSERT INTO tasks(id,request,text,channel,state,session) VALUES(47,'owner','Book Orto for four','imessage','working','orto')").run();
    const time={id:"wa-self:time",channel:"whatsapp",text:"7:30 please"};
    await desk.whatsappInbox(time);
    await desk.whatsappInbox(time);
    assert.equal(updates.length,1);
    assert.equal(updates[0].note,"Preferred time: 7:30");
    assert.equal(db.prepare("SELECT task FROM commands WHERE kind='booking_time'").get().task,47);
    assert.equal(db.prepare("SELECT channel FROM outbox WHERE id='chat:wa-self:time'").get().channel,"whatsapp");

    Object.assign(record,{state:"needs_decision",revision:3});
    const proposal="Orto at 7:30 PM for four guests, with no fee.";
    db.prepare("INSERT INTO hosted_prompts VALUES('errand-event:3',1,3,?)").run(proposal);
    notice(db,"errand-event:3","whatsapp",proposal);
    db.prepare("UPDATE outbox SET state='delivered',receipt='wa-offer' WHERE id='errand-event:3'").run();
    const input={id:"wa-self:approve",channel:"whatsapp",text:"Yes please",messageTime:Date.now()};
    await desk.whatsappInbox(input);
    await desk.whatsappInbox(input);
    assert.deepEqual(updates.map(call=>call.op),["change","approve"]);
    assert.equal(updates[1].note,"Owner approved: "+proposal);
    assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id LIKE '%wa-self:approve%'").get().n,0);
  } finally {
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
    db.close();
  }
});
