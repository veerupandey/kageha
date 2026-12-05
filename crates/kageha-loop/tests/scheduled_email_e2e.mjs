// Exercises the backend and Personal entry point against disposable local Gmail and model fixtures.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";
import { journal } from "../../../integrations/personal/assistant.mjs";
import { backend } from "../../../integrations/personal/runtime.mjs";
import { createService } from "../../../integrations/personal/server.mjs";

const require = createRequire(new URL("../../../integrations/personal/package.json", import.meta.url));
const sharp = require("sharp");
const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-scheduled-email-"));
const binary = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const owner = "owner@example.test";
const outside = "reader@example.test";
const phone = "+15555550100";
const token = "scheduled-email-owner-disposable-token";
const toolToken = "scheduled-email-personal-tool-disposable-token";
const bridgeToken = "scheduled-email-imessage-disposable-token";
const timing = {cadence:"daily", timezone:"UTC", time:"08:00"};
const gmail = "/api/integrations/gmail";
const mail = [];
const providerMail = new Map();
const workers = [];
const videoReport = {name:"Brief with video", instruction:"Make the fixture video briefing.",
  delivery:"email", inline_report:true, media_followup:true, timing};
const storyboard = {title:"How the box moves", scenes:[
  {title:"Move the box", caption:"A package moves between two stations.", movement:{from:"Intake",to:"Packing"}},
  {title:"Seal the package", caption:"The packing station seals and labels the box."},
]};
const renderGate = path.join(root,"allow-render");
const renderStarted = path.join(root,"render-started");
let ffmpeg;
try { ffmpeg = execFileSync("which", ["ffmpeg"], {encoding:"utf8",stdio:["ignore","pipe","ignore"]}).trim(); }
catch {}
const portableChrome = [process.env.KAGEHA_REPORT_CHROMIUM, process.env.CHROMIUM_BIN,
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/Applications/Chromium.app/Contents/MacOS/Chromium", "/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser"]
  .find(file => file && path.isAbsolute(file) && fs.existsSync(file));
const primaryFormat = portableChrome ? "pdf" : "html";
const report = {name:"Team briefing", instruction:"Write the consolidated scheduled team brief", team_id:"briefers", delivery:"email", inline_report:true, timing};
const teamBody = `Consolidated briefing from the specialists.

\`\`\`report-figure
{"kind":"comparison","title":"Two packing runs","source":"https://example.test/report","panels":[{"label":"First run","detail":"Box sealed."},{"label":"Repeat run","detail":"Label peeled slowly."}]}
\`\`\``;
const oneOff = {name:"One-off team brief", instruction:"Coordinate and compile the one-off team brief",
  team_id:"coordinators", delivery:"email"};
const requiredBrief = {name:"Dated vocabulary brief", instruction:"Write both formats of the dated vocabulary brief.",
  delivery:"email", required_attachments:["vocab-{date}.html", "vocab-{date}.pdf"]};
const incompleteBrief = {...requiredBrief, name:"Incomplete vocabulary brief",
  instruction:"Write only the HTML of the dated vocabulary brief."};
let app, base, provider, gateway, personalDb, providerError, modelError;
let omitSendReceipt = false;
let omitClipReceipt = false;
let waitForReadyVideo = false;

const log = path.join(root, "backend.log");
const collect = async req => {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  return Buffer.concat(chunks).toString();
};
const toolCall = (name, args) => ({role:"assistant", content:null, tool_calls:[
  {id:"fixture-" + name, type:"function", function:{name, arguments:JSON.stringify(args)}}
]});
const model = http.createServer(async (req, res) => {
  try {
    const input = JSON.parse(await collect(req));
    const user = input.messages.filter(message => message.role === "user").at(-1)?.content;
    const tools = input.tools?.map(tool => tool.function.name) ?? [];
    let message = {role:"assistant", content:"Fixture report body."};
    if (["Prepare the lost-receipt inbox report.", "Revise the inbox report in place."].includes(user)) {
      const results = input.messages.slice(input.messages.findLastIndex(message => message.role === "user") + 1);
      const reportText = user.startsWith("Revise") ? "Replacement report." : "Verified result for the fixture.";
      message = results.some(message => message.role === "tool")
        ? {role:"assistant", content:"The inbox report is ready."}
        : toolCall("write_file",{path:"outputs/inbox-report.html", format:"markdown-report",
          content:"# Inbox report\n\n" + reportText});
    } else if (user === "Investigate one section of the one-off brief." ||
        typeof user === "string" && user.includes("Investigate the user's task as a member")) {
      workers.push(user);
      assert(!tools.some(name => ["scheduled_jobs","gmail_prepare_send","shell","agent_spawn","write_file"].includes(name)));
      message = {role:"assistant", content:"Independent specialist findings."};
    } else if (user === oneOff.instruction) {
      const results = input.messages.filter(message => message.role === "tool");
      assert(tools.includes("agent_spawn"));
      if (!results.length) {
        message = toolCall("agent_spawn", {agent_id:"research", objective:"Investigate one section of the one-off brief."});
      } else if (results.length === 1) {
        message = toolCall("agent_wait_any", {job_ids:[JSON.parse(results[0].content).id], timeout_ms:30000});
      } else {
        assert(results[1].content.includes("Independent specialist findings."));
        message = {role:"assistant", content:"One-off brief coordinated by Kageha."};
      }
    } else if ([requiredBrief.instruction, incompleteBrief.instruction].includes(user)) {
      const scheduleContext = input.messages.find(({role, content}) => role === "system" &&
        typeof content === "string" && content.includes("Its scheduled local time is"));
      const date = scheduleContext.content.match(/scheduled local time is (\d{4}-\d{2}-\d{2})/)[1];
      const results = input.messages.filter(message => message.role === "tool");
      const format = results.length === 0 ? "html" :
        results.length === 1 && user === requiredBrief.instruction ? "pdf" : null;
      if (format) {
        message = toolCall("write_file", {path:`outputs/vocab-${date}.${format}`,
          format:"markdown-report", content:"# vocabulary words\n\nWord list and citations."});
        message.tool_calls[0].id += `-${format}`;
      } else if (results.length === 2 && user === requiredBrief.instruction) {
        message = toolCall("read_file", {path:JSON.parse(results[1].content).artifact_path});
        message.tool_calls[0].id += "-pdf-readback";
      } else {
        if (user === requiredBrief.instruction) assert.match(results[2].content,/Word list and citations/);
        message = {role:"assistant", content:"Words: abate, accrue, allay, curtail, elicit, glean, impede, mitigate, rebut, stem"};
      }
    } else if (user === videoReport.instruction) {
      assert(tools.includes("queue_report_video"));
      assert(input.messages.some(message => message.role==="system" && message.content?.includes("enabled optional video")));
      const results = input.messages.filter(message => message.role === "tool");
      if (!results.length) message = toolCall("queue_report_video", storyboard);
      else if (results.length === 1) {
        assert.equal(JSON.parse(results[0].content).status,"queued");
        if (waitForReadyVideo) await until(() => {
          const db = new DatabaseSync(path.join(root,"state","native-chats.sqlite"), {readOnly:true});
          try { return Boolean(db.prepare("SELECT 1 FROM ui_media_jobs WHERE state='ready'").get()); }
          finally { db.close(); }
        }, "an early clip waiting for its report");
        message = toolCall("write_file", {path:"outputs/video-brief."+primaryFormat,
          format:"markdown-report", inline_email:true, content:"# The complete video briefing\n\nThe written briefing is ready."});
      } else {
        assert.match(results[1].content,/artifact_path/);
        message = {role:"assistant", content:"The briefing is ready."};
      }
    } else if (typeof user === "string" && user.includes("schedule a fixture video briefing") &&
               !input.messages.some(message => message.role === "tool")) {
      assert(tools.includes("scheduled_jobs"));
      message = toolCall("scheduled_jobs", {op:"create", job:videoReport});
    } else if (typeof user === "string" && user.includes(report.instruction)) {
      assert(input.messages.some(message =>
        typeof message.content === "string" && message.content.includes("Independent specialist findings")));
      message = input.messages.some(message => message.role === "tool")
        ? {role:"assistant", content:"The report file is ready."}
        : toolCall("write_file", {path:"outputs/brief.html", format:"markdown-report", inline_email:true, content:teamBody});
    } else if (typeof user === "string" && user.includes("schedule a fixture team briefing") &&
               !input.messages.some(message => message.role === "tool")) {
      assert(tools.includes("scheduled_jobs"));
      message = toolCall("scheduled_jobs", {op:"create", job:report});
    } else if (user === "Have the Coordinators team email me one brief now." &&
               !input.messages.some(message => message.role === "tool")) {
      assert(tools.includes("scheduled_jobs"));
      message = toolCall("scheduled_jobs", {op:"run_now", job:oneOff});
    }
    res.end(JSON.stringify({choices:[{message}]}));
  } catch (error) {
    modelError = error;
    res.writeHead(500).end();
  }
});

async function until(check, label, timeout = 28000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    if (providerError) throw providerError;
    if (modelError) throw modelError;
    const result = await check();
    if (result) return result;
    await delay(100);
  }
  throw Error("Timed out waiting for " + label);
}

async function listen(server, protocol = "http", host = "127.0.0.1") {
  server.listen(0, host);
  await once(server, "listening");
  return protocol + "://" + host + ":" + server.address().port;
}

async function request(host, route, body, {auth = token, method = body === undefined ? "GET" : "POST", status = 200, headers = {}} = {}) {
  const res = await fetch(host + route, {method,
    headers:{Authorization:"Bearer " + auth, "Content-Type":"application/json", ...headers},
    body:body === undefined ? undefined : JSON.stringify(body), signal:AbortSignal.timeout(12000),
  });
  const response = await res.json();
  assert.equal(res.status, status, JSON.stringify(response));
  return response;
}

const api = (...args) => request(base, ...args);
const schedule = (op, args) => api("/api/schedules", {op, ...args});
const run = async id => (await schedule("status", {id})).runs[0];
function forceDue(id, secondsAgo = 1) {
  const db = new DatabaseSync(path.join(root, "state", "native-chats.sqlite"));
  try {
    db.exec("PRAGMA busy_timeout=3000");
    assert.equal(db.prepare("UPDATE ui_schedules SET next=? WHERE id=?")
      .run(Math.floor(Date.now()/1000) - secondsAgo, id).changes, 1);
  } finally { db.close(); }
}

async function authorize(code) {
  const link = new URL((await api(gmail + "/connect", {enable_send:true})).authorization_url);
  assert.match(link.searchParams.get("scope"), /gmail\.send/);
  await api(gmail + "/callback?" + new URLSearchParams({code, state:link.searchParams.get("state")}));
  await api(gmail + "/access", {agents:["main"], write_agents:["main"]}, {method:"PUT"});
  assert.equal((await api(gmail)).send_enabled, true);
}

try {
  fs.mkdirSync(path.join(root, "workspace"));
  const key = path.join(root, "key.pem");
  const cert = path.join(root, "cert.pem");
  execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
    "-addext", "basicConstraints=critical,CA:FALSE", "-keyout", key, "-out", cert], {stdio:"ignore"});
  provider = https.createServer({key:fs.readFileSync(key), cert:fs.readFileSync(cert)}, async (req, res) => {
    try {
      let value;
      if (req.url === "/token") {
        const code = new URLSearchParams(await collect(req)).get("code");
        assert(["first-grant", "replacement-grant"].includes(code));
        value = {access_token:code, refresh_token:"fixture-refresh", expires_in:3600,
          scope:"https://www.googleapis.com/auth/gmail.readonly https://www.googleapis.com/auth/gmail.send openid"};
      } else {
        assert.match(req.headers.authorization, /^Bearer (first-grant|replacement-grant)$/);
        if (req.url === "/identity") value = {sub:"fixture-owner", email:owner, email_verified:true};
        else if (req.url === "/profile") value = {emailAddress:owner};
        else if (req.method === "GET" && req.url.startsWith("/messages?")) {
          const search = new URL(req.url,"https://localhost").searchParams;
          assert.equal(search.get("labelIds"),"SENT");
          value = {messages:[...providerMail].filter(([,sent]) => search.get("q") === "rfc822msgid:"+sent.rfc)
            .map(([id,sent])=>({id,threadId:sent.threadId}))};
        }
        else if (req.method === "GET" && req.url.startsWith("/messages/")) {
          const id = req.url.split(/[/?]/)[2];
          const sent = providerMail.get(id);
          assert(sent, id);
          value = {id, threadId:sent.threadId, labelIds:["SENT"], payload:{headers:[{name:"Message-ID",value:sent.rfc}]}};
        }
        else {
          assert.equal(req.url, "/messages/send");
          assert.equal(req.method, "POST");
          const payload = JSON.parse(await collect(req));
          const mime = Buffer.from(payload.raw, "base64url").toString();
          mail.push(mime);
          const id = "fixture-email-" + mail.length;
          const threadId = payload.threadId || "fixture-thread-" + mail.length;
          const clipReply = Boolean(payload.threadId) && mime.includes('filename="brief-explainer.mp4"');
          providerMail.set(id, {threadId, rfc:clipReply ? mime.match(/^Message-ID: (.*)\r$/m)[1] : "<"+id+"@mail.gmail.com>",
            parent:payload.threadId});
          value = omitSendReceipt || clipReply && omitClipReceipt ? {} : {id, threadId};
        }
      }
      res.writeHead(200, {"content-type":"application/json"}).end(JSON.stringify(value));
    } catch (error) { providerError = error; res.writeHead(500).end(); }
  });
  const gmailOrigin = await listen(provider, "https");
  const modelOrigin = await listen(model);
  personalDb = journal(path.join(root, "personal.sqlite"));
  gateway = createService({toolToken, bridgeToken, macOwner:phone, ownerPhone:phone}, personalDb, {
    api:(...args) => backend(base, token)(...args),
  });
  const gatewayOrigin = await listen(gateway);
  const mediaEnvironment = portableChrome ? { KAGEHA_REPORT_CHROMIUM: portableChrome } : {};
  if (ffmpeg) {
    const quote = value => "'" + value.replaceAll("'", "'\\''") + "'";
    const wrapper = path.join(root,"ffmpeg");
    fs.writeFileSync(wrapper, "#!/bin/sh\n: > " + quote(renderStarted) + "\n" +
      "while [ ! -f " + quote(renderGate) + " ]; do [ -f " + quote(path.join(root,"state/native-chats.sqlite")) +
      " ] || exit 1; /bin/sleep 1; done\nexec " + quote(ffmpeg) + ' "$@"\n', {mode:0o700});
    mediaEnvironment.KAGEHA_REPORT_FFMPEG = wrapper;
  }
  const fd = fs.openSync(log, "a", 0o600);
  try {
    app = spawn(binary, ["serve", path.join(root,"workspace"), path.join(root,"state"), "127.0.0.1:0"], {
      env:{...credentialFixture(root), ...mediaEnvironment, KAGEHA_SERVER_TOKEN:token, KAGEHA_LEGACY_SESSIONS_DIR:path.join(root,"empty"),
        KAGEHA_PROVIDER_URL:modelOrigin + "/v1/chat/completions", KAGEHA_MODEL:"email-fixture",
        KAGEHA_CA_BUNDLE:cert, KAGEHA_OAUTH_GMAIL_AUTHORIZE_URL:gmailOrigin + "/authorize",
        KAGEHA_OAUTH_GMAIL_TOKEN_URL:gmailOrigin + "/token", KAGEHA_OAUTH_GMAIL_PROFILE_URL:gmailOrigin + "/profile",
        KAGEHA_OAUTH_GMAIL_API_URL:gmailOrigin, KAGEHA_GMAIL_IDENTITY_URL:gmailOrigin + "/identity",
        KAGEHA_PERSONAL_GATEWAY:gatewayOrigin, KAGEHA_PERSONAL_TOKEN:toolToken},
      stdio:["ignore", fd, fd],
    });
  } finally { fs.closeSync(fd); }
  base = await until(() => {
    const output = fs.readFileSync(log, "utf8");
    if (app.exitCode !== null) throw Error(output);
    const address = output.match(/listening on (\S+)/)?.[1];
    return address && "http://" + address;
  }, "backend");
  await api("/api/schedules", {op:"create", job:{...report, team_id:null}}, {status:403});
  await api(gmail + "/setup", {client_id:"fixture-client", redirect_uri:base + gmail + "/callback"}, {method:"PUT"});
  await authorize("first-grant");
  await api("/api/agents", {id:"research", name:"Research specialist", system_prompt:"Research in the fixture.",
    tool_policy:{allow:["read_file","web_fetch"]}});
  await api("/api/teams", {id:"briefers", name:"Briefers", agents:["research","main"], mode:"parallel"});
  const permissionMessage = /first team member needs permission to dispatch the team/;
  const invalidSchedule = await api("/api/schedules", {op:"create", job:report}, {status:403});
  assert.match(invalidSchedule.error, permissionMessage);
  await api("/api/teams/briefers", {agents:["main","research"]}, {method:"PUT"});
  assert.equal((await schedule("teams", {})).teams[0].id, "briefers");
  await request(gatewayOrigin, "/bridge/receive", {id:"team-email", sender:phone,
    text:"Please schedule a fixture team briefing and email it to me."}, {auth:bridgeToken});
  const team = await until(async () => (await api("/api/schedules")).jobs.find(job => job.name === report.name),
    "iMessage-created team email schedule");
  await api("/api/teams/briefers", {agents:["research","main"]}, {method:"PUT"});
  const invalidUpdate = await api("/api/schedules", {op:"update", id:team.id,
    expected_revision:team.revision, job:{name:"Renamed team briefing"}}, {status:403});
  assert.match(invalidUpdate.error, permissionMessage);
  forceDue(team.id);
  const blocked = await until(async () => {
    const result = await run(team.id);
    return permissionMessage.test(result?.reason ?? "") && result;
  }, "scheduled run waiting for an authorized coordinator");
  assert.equal(blocked.state,"waiting");
  assert.equal(blocked.session_id,null);
  assert.equal(workers.length,0);
  assert.equal(mail.length,0);

  await api("/api/teams/briefers", {agents:["main","research"]}, {method:"PUT"});
  // Admission is retried on the scheduler's 15-second backoff before the team
  // runs and a separate delivery worker obtains the Gmail receipt.
  const recovered = await until(async () => {
    const result = await run(team.id);
    return result?.state === "completed" && result.delivery_state === "sent" && result;
  }, "team email receipt after coordinator recovery", 60_000);
  assert.equal(recovered.scheduled_for,blocked.scheduled_for);
  assert.equal(recovered.reason,null);
  assert.equal((await schedule("status",{id:team.id})).runs.length,1);
  assert.equal(workers.length, 2);
  assert.equal(mail.length, 1);
  assert.match(mail[0], /To: owner@example\.test\r\n/);
  assert.match(mail[0], /filename="brief\.html"/);
  const decode = type => Buffer.from(mail[0].split(`Content-Type: text/${type}; charset=utf-8`)[1]
    .split("\r\n\r\n")[1].split("\r\n--")[0], "base64").toString();
  assert.match(decode("plain"), /Consolidated briefing from the specialists\./);
  assert.match(decode("plain"), /Repeat run - Label peeled slowly\./);
  assert.match(decode("html"), /class="report-figure"[^]*Two packing runs/);
  assert.doesNotMatch(decode("plain"), /report-figure|Open the attached|The report file is ready/);
  const delivered = (await api("/api/work-inbox")).results.filter(item => item.session === recovered.session_id);
  assert.equal(delivered.length, 1);
  assert.equal(delivered[0].channel, "email");
  assert.equal(delivered[0].delivery, "sent");

  const appId = "com.fixture.Codex";
  const device = await api("/api/capture-devices", {op:"enroll", label:"Fixture Mac", apps:[{id:appId,name:"Codex"}]});
  const capture = {app_id:appId, devices:[device.id]};
  const screenshot = (await schedule("create", {job:{name:"Codex window", timing, delivery:"email", capture}})).job;
  forceDue(screenshot.id);
  const deviceCall = (route, body) => request(base, "/api/capture-device/" + route, body,
    {auth:device.secret, headers:{"X-Kageha-Capture-Device":device.id}});
  const lease = await until(async () => (await deviceCall("claim",{})).capture, "capture claim");
  const jpeg = await sharp({create:{width:28,height:20,channels:3,background:"#145089"}}).jpeg().toBuffer();
  await deviceCall("complete", {...lease, jpeg:jpeg.toString("base64"), captured_at:Math.floor(Date.now()/1000)});
  await until(async () => (await run(screenshot.id))?.delivery_state === "sent", "screenshot email receipt");
  assert.equal(mail.length, 2);
  assert.match(mail[1], /Content-Type: image\/jpeg/);
  assert.match(mail[1], /filename="scheduled-screenshot\.jpg"/);
  const jpegBody = mail[1].split("filename=\"scheduled-screenshot.jpg\"")[1].split("\r\n\r\n")[1].split("\r\n--")[0];
  assert.equal((await sharp(Buffer.from(jpegBody, "base64")).metadata()).width, 28);

  const external = (await schedule("create", {job:{name:"Shared brief", instruction:"Prepare a report.",
    timing, delivery:"email", email:{to:outside}}})).job;
  forceDue(external.id, 5);
  const first = await until(async () => {
    const result = await run(external.id);
    return result?.email_review_id && result;
  }, "first approval");
  const review = await api(gmail + "/outbox");
  const draft = review.messages.find(message => message.id === first.email_review_id);
  assert.equal(draft.message.to, outside);
  assert.equal(draft.message.body, "Fixture report body.");
  assert.equal(mail.length, 2);
  const approve = id => api(gmail + "/outbox/" + id, {});
  assert.equal((await approve(draft.id)).status, "sent");
  await api(gmail + "/outbox/" + draft.id, {}, {status:409});
  assert.equal(mail.length, 3);
  assert.match(mail[2], /To: reader@example\.test\r\n/);
  forceDue(external.id, 1);
  await until(async () => {
    const result = await run(external.id);
    return result?.email_review_id && result.email_review_id !== draft.id;
  }, "new approval for the next occurrence");
  assert.equal(mail.length, 3);

  const old = (await schedule("create", {job:{name:"Pinned old grant", instruction:"Prepare a report.",
    timing, delivery:"email"}})).job;
  await authorize("replacement-grant");
  forceDue(old.id);
  await until(async () => (await run(old.id))?.delivery_state === "failed", "rotated grant blocked");
  assert.equal(mail.length, 3);

  await api("/api/teams", {id:"coordinators", name:"Coordinators", agents:["main","research"], mode:"coordinate"});
  const {session_id} = await api("/api/sessions", {});
  await api("/api/chat/send", {session_id, client_request_id:"ask-one-off-team",
    message:"Have the Coordinators team email me one brief now."});
  const immediate = await until(async () => (await api("/api/schedules")).jobs.find(job => job.name === oneOff.name),
    "one-off job requested in Kageha chat");
  await until(async () => (await run(immediate.id))?.delivery_state === "sent", "one-off team email");
  assert.equal(workers.length, 3);
  assert.equal(mail.length, 4);
  const completed = await schedule("status", {id:immediate.id});
  assert.equal(completed.job.next_run, null);
  assert.equal(completed.runs.length, 1);
  assert.deepEqual(completed.job.email_destination, {account:"gmail", approval_required:false, to:owner});

  omitSendReceipt = true;
  const uncertain = (await schedule("run_now", {job:{name:"Unverified send",
    instruction:"Prepare the lost-receipt inbox report.", delivery:"email"}})).job;
  const uncertainRun = await until(async () => {
    const value = await run(uncertain.id);
    return value?.delivery_state === "uncertain" && value;
  }, "delivery without a provider receipt");
  const inbox = (await api("/api/work-inbox")).results.filter(item => item.session === uncertainRun.session_id);
  assert.equal(inbox.length, 1);
  assert.equal(inbox[0].delivery, "uncertain");
  const reportFile = inbox[0].files.find(file => file.path === "workspace/outputs/inbox-report.html");
  assert.match(reportFile.sha256, /^[0-9a-f]{64}$/);
  const resultFile = await fetch(base + "/api/sessions/" + uncertainRun.session_id + "/files/" +
    reportFile.path + "?sha256=" + reportFile.sha256, {headers:{Authorization:"Bearer " + token}});
  assert.equal(resultFile.status, 200);
  assert.match(await resultFile.text(), /Verified result for the fixture/);
  const staleReport = await fetch(base + "/api/sessions/" + uncertainRun.session_id + "/files/" +
    reportFile.path + "?sha256=" + "0".repeat(64), {headers:{Authorization:"Bearer " + token}});
  assert.equal(staleReport.status, 409);
  const uncertainDraft = (await api(gmail + "/outbox")).messages.find(item => item.message.subject === "Unverified send");
  assert.equal(uncertainDraft.status, "unverified");
  await api(gmail + "/outbox/" + uncertainDraft.id, {}, {status:409});
  await api("/api/chat/send", {session_id:uncertainRun.session_id, client_request_id:"revise-inbox-report",
    message:"Revise the inbox report in place."});
  const overwritten = (await api("/api/work-inbox")).results.find(item => item.id === inbox[0].id);
  assert.deepEqual(overwritten.files.find(file => file.path === reportFile.path), {path:reportFile.path, sha256:null});
  const savedVersion = await fetch(base + "/api/sessions/" + uncertainRun.session_id + "/files/" +
    reportFile.path + "?sha256=" + reportFile.sha256, {headers:{Authorization:"Bearer " + token}});
  assert.equal(savedVersion.status, 409);
  assert.equal(mail.length, 5);
  omitSendReceipt = false;
  await api("/api/schedules", {op:"create",job:{...videoReport,email:{to:outside}}}, {status:400});
  if (ffmpeg) {
    const current = mail.length;
    await request(gatewayOrigin, "/bridge/receive", {id:"fixture-video-brief",sender:phone,
      text:"Please schedule a fixture video briefing and email it to me."}, {auth:bridgeToken});
    const job = await until(async () => (await api("/api/schedules")).jobs.find(job => job.name === videoReport.name),
      "Personal video schedule");
    assert.equal(job.media_followup,true);
    forceDue(job.id);
    const primary = await until(async () => {
      const result = await run(job.id);
      return result?.delivery_state === "sent" && result;
    }, "the written email while its video is blocked");
    await until(() => fs.existsSync(renderStarted), "video worker process");
    assert.equal(primary.media.state,"rendering");
    assert.equal(mail.length,current+1);
    assert.match(mail[current], new RegExp('filename="video-brief\\.'+primaryFormat+'"'));
    assert.doesNotMatch(mail[current], /video\/mp4/);
    omitClipReceipt = true;
    fs.writeFileSync(renderGate,"");
    await until(async () => (await run(job.id))?.media?.state === "uncertain","a clip accepted without a receipt");
    await until(async () => (await run(job.id))?.media?.state === "sent","the same clip confirmed in Gmail Sent",45000);
    omitClipReceipt = false;
    assert.equal(mail.length,current+2);
    const clip = mail[current+1];
    assert.match(clip, /Content-Type: video\/mp4/);
    const providerId = "fixture-email-"+(current+1);
    assert.ok(clip.includes("In-Reply-To: <"+providerId+"@mail.gmail.com>"));
    assert.ok(clip.includes("References: <"+providerId+"@mail.gmail.com>"));
    assert.equal(providerMail.get("fixture-email-"+(current+2)).parent,providerMail.get(providerId).threadId);
    const encoded = clip.split('filename="brief-explainer.mp4"')[1].split("\r\n\r\n")[1].split("\r\n--")[0];
    const bytes = Buffer.from(encoded,"base64");
    assert.equal(bytes.subarray(4,8).toString(),"ftyp");
    const clipFile = path.join(root,"verified-clip.mp4");
    fs.writeFileSync(clipFile,bytes);
    const probe = path.join(path.dirname(ffmpeg),"ffprobe");
    if (fs.existsSync(probe)) {
      const video = JSON.parse(execFileSync(probe,["-v","error","-show_format","-show_streams","-of","json",clipFile],{encoding:"utf8"}));
      assert.equal(video.streams[0].codec_name,"h264");
      assert.equal(Number(video.format.duration),8);
    }
    await delay(2500);
    assert.equal(mail.length,current+2);
    waitForReadyVideo = true;
    forceDue(job.id);
    await until(async () => {
      const result = await schedule("status",{id:job.id});
      return result.runs.length === 2 && result.runs[0]?.media?.state === "sent";
    },"an early video packaged with the written report");
    assert.equal(mail.length,current+3);
    assert.match(mail[current+2], new RegExp('filename="video-brief\\.'+primaryFormat+'"'));
    assert.match(mail[current+2], /filename="brief-explainer\.mp4"/);
    assert.doesNotMatch(mail[current+2], /In-Reply-To:/);
    console.log("Verified Personal scheduling, on-time written delivery, late Gmail threading, and early MP4 bundling.");
  }
  const countBeforeIncomplete = mail.length;
  const incomplete = (await schedule("run_now", {job:incompleteBrief})).job;
  const failedReport = await until(async () => {
    const result = await run(incomplete.id);
    return result?.delivery_state === "failed" && result;
  }, "missing PDF reported as blocked");
  assert.match(failedReport.reason, /Missing required attachments: vocab-\d{4}-\d{2}-\d{2}\.pdf/);
  assert.equal(mail.length, countBeforeIncomplete + 1);
  const subject = mail.at(-1).match(/Subject: (.*(?:\r\n .*)*)\r\n/)[1];
  assert.equal(Array.from(subject.matchAll(/=\?UTF-8\?B\?([^?]+)\?=/g),
    ([, encoded]) => Buffer.from(encoded, "base64").toString()).join(""), "Incomplete vocabulary brief is incomplete");
  assert.doesNotMatch(mail.at(-1), /filename=/);
  const failedState = await api(`/api/sessions/${failedReport.session_id}/state`);
  assert.deepEqual(failedState.turn.scheduled_email, {state:"failed", reason:failedReport.reason});

  if (portableChrome) {
    const complete = (await schedule("run_now", {job:requiredBrief})).job;
    const sentReport = await until(async () => {
      const result = await run(complete.id);
      return result?.delivery_state === "sent" && result;
    }, "verified HTML and PDF sent together");
    const date = sentReport.scheduled_for.slice(0, 10);
    assert.equal(mail.length, countBeforeIncomplete + 2);
    assert.ok(mail.at(-1).includes(`filename="vocab-${date}.html"`));
    assert.ok(mail.at(-1).includes(`filename="vocab-${date}.pdf"`));
    const sentState = await api(`/api/sessions/${sentReport.session_id}/state`);
    assert.deepEqual(sentState.turn.scheduled_email, {state:"sent", reason:null});
  }
  console.log("Verified one-off and recurring team briefs, Personal and chat entry points, required attachments, per-occurrence approval, grant pinning, and ambiguous sends.");
} catch (error) {
  if (fs.existsSync(log)) console.error(fs.readFileSync(log, "utf8").slice(-6000));
  throw error;
} finally {
  if (app?.exitCode === null && app.signalCode === null) { app.kill(); await once(app,"exit"); }
  for (const server of [provider, model, gateway]) if (server?.listening) {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
  personalDb?.close();
  fs.rmSync(root, {recursive:true, force:true});
}
