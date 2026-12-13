import { credentialFixture } from "./credential_fixture.mjs";
// Native provider, document, OAuth, media, SSH and channel contracts without Python.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import https from "node:https";
import { spawn, execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
const crate = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const binary =
  process.env.KAGEHA_LOOP_BIN ||
  path.resolve(crate, "../../target/release/kageha-loop");
const root = fs.mkdtempSync("/tmp/kageha-native-adapters-");
const token = "native-adapters-test-authentication-token";
const children = [];
const realSshImage = process.env.KAGEHA_REAL_SSH_IMAGE;
let sshContainer;
const records = [];
let base, child;
let sent = [];
let updates = [];
const gatewayUpdates = new Map();
const gatewayDeliveries = [];
let holdGatewayInbox = false, gatewayInboxUnavailable = false, releaseGatewayInbox;
let cloneReference;
let releaseToken;
let primaryGmailReadStatus, primaryGmailServiceDisabled = false, holdGmailRejection = false, releaseGmailRejection;
let rejectSecondaryGmailProfile = false;
let heldLinkedInProfile;
let devicePolls = 0;
let deviceStarts = 0;
let releaseDevicePoll;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn) {
  const end = Date.now() + 20000;
  while (Date.now() < end) {
    const v = await fn();
    if (v) return v;
    await sleep(50);
  }
  throw Error("Timed out");
}
const wav = Buffer.alloc(44 + 16000);
wav.write("RIFF");
wav.writeUInt32LE(wav.length - 8, 4);
wav.write("WAVEfmt ", 8);
wav.writeUInt32LE(16, 16);
wav.writeUInt16LE(1, 20);
wav.writeUInt16LE(1, 22);
wav.writeUInt32LE(8000, 24);
wav.writeUInt32LE(16000, 28);
wav.writeUInt16LE(2, 32);
wav.writeUInt16LE(16, 34);
wav.write("data", 36);
wav.writeUInt32LE(16000, 40);
const png = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGOQuNvxHwAFCwJ9fAOvYgAAAABJRU5ErkJggg==",
  "base64",
);
fs.mkdirSync(path.join(root, "bin"));
fs.mkdirSync(path.join(root, "workspace"));
fs.writeFileSync(path.join(root, "isolated.env"), "", { mode: 0o600 });
fs.writeFileSync(
  path.join(root, "workspace/notes.txt"),
  "Native adapter evidence",
);
// HTTP adapters run through pooled Rust transport; curl is absent from backend PATH.
// Fast fixture by default; opt-in Docker coverage uses the real OpenSSH client.
if (realSshImage) fs.symlinkSync("/usr/bin/ssh", path.join(root, "bin/ssh"));
else
  fs.writeFileSync(
    path.join(root, "bin/ssh"),
    `#!${process.execPath}\nimport fs from 'node:fs';import {spawnSync} from 'node:child_process';const input=fs.readFileSync(0);const result=spawnSync('/bin/sh',['-c','uname() { printf "Linux\\\\n"; }; '+process.argv.at(-1)],{input,env:{PATH:'/usr/bin:/bin'}});process.stdout.write(result.stdout||'');process.exit(result.status??1);`,
    { mode: 0o700 },
  );
execFileSync(
  "/usr/bin/openssl",
  [
    "req",
    "-x509",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-days",
    "1",
    "-subj",
    "/CN=127.0.0.1",
    "-addext",
    "subjectAltName=IP:127.0.0.1",
    "-addext",
    "basicConstraints=critical,CA:FALSE",
    "-keyout",
    path.join(root, "key.pem"),
    "-out",
    path.join(root, "cert.pem"),
  ],
  { stdio: "ignore" },
);
const fixture = https.createServer(
  {
    key: fs.readFileSync(path.join(root, "key.pem")),
    cert: fs.readFileSync(path.join(root, "cert.pem")),
  },
  async (req, res) => {
    try {
      let chunks = [];
      for await (const c of req) chunks.push(c);
      const bytes = Buffer.concat(chunks);
      const raw = bytes.toString();
      let body;
      try {
        body = JSON.parse(raw);
      } catch {
        body = { raw };
      }
      records.push({ url: req.url, body, headers: req.headers });
      res.setHeader("Content-Type", "application/json");
      if (req.url === "/config-import-mcp") {
        assert.equal(req.headers.authorization, "Bearer imported-fixture-header");
        if (body.id === undefined) return res.writeHead(202).end();
        const result = body.method === "initialize"
          ? { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "fixture", version: "1" } }
          : { tools: [{ name: "read", inputSchema: { type: "object" } }] };
        return res.end(JSON.stringify({ jsonrpc: "2.0", id: body.id, result }));
      }
      if (req.url?.startsWith("/gateway/")) {
        assert.equal(req.headers.authorization, "Bearer gateway-token");
        res.end(
          JSON.stringify(
            req.url.endsWith("/qr")
              ? { qr: "native-whatsapp-fixture", phase: "qr" }
              : req.url.endsWith("/updates")
                ? { updates: [] }
                : { ok: true },
          ),
        );
        return;
      }
      if (req.url?.startsWith("/gateway-a/") || req.url?.startsWith("/gateway-b/")) {
        assert.equal(req.headers.authorization, "Bearer gateway-token");
        const [, gateway, action] = req.url.split("/");
        if (action === "updates") {
          if (gateway === "gateway-a" && holdGatewayInbox) {
            await new Promise(resolve => {
              const release = () => {
                if (releaseGatewayInbox === release) releaseGatewayInbox = undefined;
                resolve();
              };
              releaseGatewayInbox = release;
              res.once("close", release);
            });
          }
          if (gateway === "gateway-a" && gatewayInboxUnavailable) {
            return res.writeHead(503).end(JSON.stringify({ok:false}));
          }
          const updates = (gatewayUpdates.get(gateway) ?? []).filter(update => update.update_id >= body.offset);
          return res.end(JSON.stringify({ updates }));
        }
        if (action === "health") return res.end(JSON.stringify({ok:true}));
        assert.equal(action, "send");
        gatewayDeliveries.push({ gateway, ...body });
        return res.end(JSON.stringify({ ok: true }));
      }
      if (req.url === "/github-device") {
        const second = ++deviceStarts > 1;
        res.end(
          JSON.stringify({
            device_code: second ? "private-work-device-code" : "private-device-code",
            user_code: second ? `WORK-${deviceStarts}` : "SHOW-CODE",
            verification_uri: provider + "/verify",
            expires_in: 600,
            interval: 1,
          }),
        );
        return;
      }
      if (req.url === "/github-token") {
        const form = new URLSearchParams(raw);
        if (form.get("device_code") === "private-work-device-code") {
          res.end(JSON.stringify({ access_token: "github-work-access-token", expires_in: 3600 }));
          return;
        }
        assert.equal(form.get("device_code"), "private-device-code");
        const poll = ++devicePolls;
        if (poll === 1) await new Promise(resolve => { releaseDevicePoll = resolve; });
        res.end(
          JSON.stringify(
            poll === 1
              ? { error: "authorization_pending" }
              : { access_token: "fixture-access-token", expires_in: 3600 },
          ),
        );
        return;
      }
      if (req.url === "/linkedin-token") {
        const form = new URLSearchParams(raw);
        assert.equal(form.get("client_id"), "linkedin-fixture-client");
        assert.equal(form.get("client_secret"), "linkedin-fixture-secret");
        assert.equal(form.get("code"), "linkedin-fixture-code");
        assert.equal(form.get("code_verifier").length, 43);
        res.end(JSON.stringify({access_token:"fixture-linkedin-access",expires_in:3600,scope:"openid profile email"}));
        return;
      }
      if (req.url === "/linkedin/userinfo") {
        assert.equal(req.headers.authorization, "Bearer fixture-linkedin-access");
        if (heldLinkedInProfile) await heldLinkedInProfile;
        res.end(JSON.stringify({sub:"fixture-linkedin-subject",name:"Fixture LinkedIn Profile",email:"linkedin@example.test"}));
        return;
      }
      if (req.url === "/oauth/token") {
        const form = new URLSearchParams(raw);
        assert.equal(form.get("client_secret"), "oauth-client-secret");
        if (form.get("grant_type") === "authorization_code") {
          assert(["fixture-code", "delayed-code", "second-code"].includes(form.get("code")));
          if (form.get("code") === "delayed-code")
            await new Promise((r) => (releaseToken = r));
          assert.equal(form.get("code_verifier").length, 43);
        }
        const second = form.get("code") === "second-code";
        res.end(
          JSON.stringify({
            access_token: second ? "second-access-token" : "fixture-access-token",
            refresh_token: second ? "second-refresh-token" : "fixture-refresh-token",
            expires_in:
              !second && form.get("grant_type") === "authorization_code" ? 0 : 3600,
          }),
        );
        return;
      }
      if (req.url.startsWith("/messages?") && req.url.includes("maxResults=10")) {
        const query = new URL(req.url, provider).searchParams;
        if (query.get("q") === "multi-account fixture") {
          const work = req.headers.authorization === "Bearer second-access-token";
          if (!work) assert.equal(req.headers.authorization, "Bearer fixture-access-token");
          if (!work && primaryGmailReadStatus) {
            res.statusCode = primaryGmailReadStatus;
            if (holdGmailRejection) await new Promise(resolve => { releaseGmailRejection = resolve; });
            const details = primaryGmailServiceDisabled ? [{reason:"SERVICE_DISABLED"}] : [];
            res.end(JSON.stringify({error:{message:"private-gmail-error-fixture",details}}));
            return;
          }
          res.end(JSON.stringify({messages:[{id:work ? "work-message-id" : "personal-message-id"}]}));
          return;
        }
      }
      if (req.url === "/profile?fields=historyId") {
        res.end(JSON.stringify({historyId:"123456"}));
        return;
      }
      if (req.url === "/profile") {
        if (req.headers.authorization === "Bearer github-work-access-token" || req.headers.authorization === "Bearer github-pat-access-token") {
          const work = req.headers.authorization.includes("work");
          res.end(JSON.stringify({ id: work ? 42 : 43, login: work ? "work-user" : "pat-user" }));
          return;
        }
        const second = req.headers.authorization === "Bearer second-access-token";
        if (!second) assert.equal(req.headers.authorization, "Bearer fixture-access-token");
        if (second && rejectSecondaryGmailProfile) {
          res.statusCode = 401;
          res.end(JSON.stringify({error:{message:"private-gmail-error-fixture"}}));
          return;
        }
        res.end(
          JSON.stringify({
            emailAddress: second ? "second@example.test" : "fixture@example.test",
            id: second ? "second-account" : "fixture-account",
            login: second ? "second-user" : "fixture-user",
          }),
        );
        return;
      }
      if (req.url.startsWith("/user/repos?")) {
        const owner = req.headers.authorization === "Bearer github-work-access-token" ? "work-user" : "fixture-user";
        res.end(JSON.stringify([{ full_name: `${owner}/sample`, private: true }]));
        return;
      }
      if (req.url === "/repos/work-user/sample/issues") {
        assert.equal(req.headers.authorization, "Bearer github-work-access-token");
        res.end(JSON.stringify([{ title: "Work repository issue" }]));
        return;
      }
      if (req.url === "/v1/models") {
        assert.equal(req.headers["x-api-key"], "anthropic-secret");
        res.end(JSON.stringify({ data: [{ id: "fixture-anthropic" }] }));
        return;
      }
      if (req.url === "/v1/messages") {
        assert.equal(req.headers["x-api-key"], "anthropic-secret");
        assert.equal(req.headers["anthropic-version"], "2023-06-01");
        const last = body.messages.at(-1);
        if (last.content.some((v) => v.type === "tool_result")) {
          assert(last.content.some((v) => v.tool_use_id === "anthropic-read"));
          res.end(
            JSON.stringify({
              role: "assistant",
              content: [
                { type: "text", text: "Anthropic native tools verified" },
              ],
            }),
          );
        } else
          res.end(
            JSON.stringify({
              role: "assistant",
              content: [
                {
                  type: "tool_use",
                  id: "anthropic-read",
                  name: "read_file",
                  input: { path: "notes.txt" },
                },
              ],
            }),
          );
        return;
      }
      if (req.url === "/v1/audio/speech" || req.url === "/v1/tts") {
        cloneReference = body.voice_profile;
        res.setHeader("Content-Type", "audio/wav");
        res.end(wav);
        return;
      }
      if (req.url === "/v1/audio/transcriptions") {
        assert(bytes.includes(wav));
        assert(!bytes.includes(Buffer.from('name="language"')));
        res.end(JSON.stringify({ text: "Native transcription verified" }));
        return;
      }
      if (req.url === "/v1/images/generations") {
        res.end(
          JSON.stringify({ data: [{ b64_json: png.toString("base64") }] }),
        );
        return;
      }
      if (req.url === "/v1/images/edits") {
        assert.match(req.headers["content-type"], /^multipart\/form-data; boundary=/);
        for (const field of ['name="image[]"', "Content-Type: image/png", "Keep the same woman and bowl"]) {
          assert(bytes.includes(Buffer.from(field)));
        }
        assert(bytes.includes(png), "the edit must receive the exact saved preview bytes");
        res.end(JSON.stringify({ data: [{ b64_json: png.toString("base64") }] }));
        return;
      }
      if (req.url?.includes("/botfixture-bot/")) {
        if (req.url.endsWith("/getMe"))
          res.end(
            JSON.stringify({
              ok: true,
              result: { username: "native-fixture" },
            }),
          );
        else if (req.url.endsWith("/getUpdates"))
          res.end(
            JSON.stringify({
              ok: true,
              result: updates.filter((u) => u.update_id >= body.offset),
            }),
          );
        else if (req.url.endsWith("/sendMessage")) {
          sent.push(body);
          res.end(JSON.stringify({ ok: true, result: { message_id: 88 } }));
        } else if (req.url.endsWith("/sendChatAction")) {
          res.end(JSON.stringify({ ok: true, result: true }));
        } else throw Error(req.url);
        return;
      }
      if (req.url === "/v1/chat/completions") {
        assert(body.messages.every((m) => m.is_error === undefined));
        const last = body.messages.at(-1);
        const user = body.messages.findLast((m) => m.role === "user");
        const text =
          typeof user?.content === "string"
            ? user.content
            : user?.content?.find((b) => b.type === "text")?.text || "";
        let message = { role: "assistant", content: "Native fixture complete" };
        const call = (name, args, id = "native-action") => ({
          role: "assistant",
          content: null,
          tool_calls: [
            {
              id,
              type: "function",
              function: { name, arguments: JSON.stringify(args) },
            },
          ],
        });
        if (text === "discover workspace file") {
          if (last.role !== "tool") message = call("list_workspace_files", {});
          else {
            const listing = JSON.parse(last.content);
            assert(listing.entries.some(([name, kind]) => name === "notes.txt" && kind === "file"));
            assert(!listing.entries.some(([name]) => name === ".private-note" || name === "outside-link"));
            message.content = "Workspace listing verified";
          }
        } else if (text === "discover installed skill") {
          assert.match(JSON.stringify(body.messages), /skills\/routing-proof\/SKILL.md/);
          if (last.role !== "tool") {
            assert.doesNotMatch(JSON.stringify(body.messages), /Use the routing fixture exactly/);
            const tool = body.tools.find(tool => tool.function.name === "skill_read");
            assert.equal(tool.function.parameters.properties.name.type, "string");
            message = call("skill_read", { name: "routing-proof" });
          } else message.content = last.content;
        } else if (text === "read connected Gmail profile") {
          const spec = body.tools.find(tool => tool.function.name === "integration_read");
          assert.deepEqual(spec.function.parameters.properties.integration.enum, ["gmail"]);
          for (const operation of ["status", "search", "message", "thread", "attachments"]) {
            assert.ok(spec.function.parameters.properties.operation.enum.includes(operation));
          }
          if (last.role !== "tool") message = call("integration_read", { integration: "gmail", path: "profile" });
          else message.content = last.content;
        } else if (text === "Read the LinkedIn fixture profile") {
          if (last.role !== "tool") message = call("integration_read", { integration:"linkedin", path:"userinfo" });
          else message.content = last.content;
        } else if (text.startsWith("Read Gmail account ")) {
          if (last.role !== "tool") message = call("integration_read", { integration: "gmail", path: "profile", account: text.split(" ").at(-1) });
          else message.content = last.content;
        } else if (text === "Search Gmail accounts" || text.startsWith("Search Gmail account ")) {
          const account = text === "Search Gmail accounts" ? {} : { account: text.split(" ").at(-1) };
          if (last.role !== "tool") message = call("integration_read", { integration: "gmail", operation: "search", query: "multi-account fixture", ...account });
          else message.content = last.content;
        } else if (text === "Discover Zoho account servers") {
          if (last.role !== "tool") message = call("discover_capabilities", { query: "Zoho Mail", kind: "integration" });
          else message.content = last.content;
        } else if (text.startsWith("GitHub fixture ")) {
          if (last.role !== "tool") message = call("integration_read", { integration: "github", ...JSON.parse(text.slice("GitHub fixture ".length)) });
          else message.content = last.content;
        } else if (text === "Check Gmail for the Seequent interview and prepare system design questions") {
          assert(body.tools.some(tool => tool.function.name === "integration_read"));
          if (last.role !== "tool") message = call("integration_read", { integration: "gmail", operation: "search", query: "Seequent interview" });
          else {
            assert.equal(JSON.parse(last.content).connector_outcome.state, "disconnected");
            message.content = "Please connect Gmail or share the interview invitation. For prep, practice designing a retrieval system and explaining its evaluation plan.";
          }
        } else if (text.startsWith("extract ")) {
          if (last.role !== "tool")
            message = call("read_file", { path: text.slice(8).split("\n")[0] });
          else message.content = last.content;
        } else if (text.startsWith("remote upload ")) {
          if (last.role !== "tool")
            message = call("remote_upload", {
              path: text.slice("remote upload ".length),
              destination: "received/evidence.docx",
            });
          else message.content = last.content;
        } else if (
          text === "remote operation" ||
          text === "failed remote operation" ||
          text === "denied remote mutation"
        ) {
          if (last.role !== "tool")
            message = call("remote_exec", {
              command:
                text === "denied remote mutation"
                  ? "printf forbidden > denied-marker"
                  : text === "failed remote operation"
                    ? "exit 7"
                    : "printf native-remote",
              timeout_s: 5,
            });
          else message.content = last.content;
        } else if (text.startsWith("draw an image")) {
          if (last.role !== "tool")
            message = call("generate_image", { prompt: "fixture" });
          else message.content = last.content;
        } else if (text.startsWith("Keep the same woman and bowl from ")) {
          const prefix = "Keep the same woman and bowl from ";
          if (last.role !== "tool") {
            const tool = body.tools.find(tool => tool.function.name === "generate_image");
            assert.equal(tool.function.parameters.properties.reference_paths.type, "array");
            message = call("generate_image", {
              prompt: "Keep the same woman and bowl",
              provider: "native-media",
              reference_paths: [text.slice(prefix.length)],
            });
          } else message.content = last.content;
        } else if (Array.isArray(user?.content)) {
          assert.equal(user.content[1].type, "image_url");
          assert(
            user.content[1].image_url.url.startsWith("data:image/png;base64,"),
          );
          message.content = "Image bytes received";
        } else if (text === "allowed incoming message")
          message.content = "Native channel reply";
        if (text === "channel followup") {
          assert(
            body.messages.some((m) => m.content === "allowed incoming message"),
          );
          assert(
            body.messages.some((m) => m.content === "Native channel reply"),
          );
          message.content = "Channel history preserved";
        } else if (text === "markdown test") {
          message.content = "**Status:** *live* & [docs](https://example.com) 🚀";
        }
        res.end(JSON.stringify({ choices: [{ message }] }));
        return;
      }
      throw Error("Unknown fixture route " + req.url);
    } catch (e) {
      res.statusCode = 500;
      res.end(JSON.stringify({ error: String(e) }));
    }
  },
);
await new Promise((r) => fixture.listen(0, "127.0.0.1", r));
const provider = `https://127.0.0.1:${fixture.address().port}`;
fs.writeFileSync(path.join(root, "isolated-models.yaml"), JSON.stringify({
  models: [{
    id: "fixture-vision", provider: "native-fixture", model: "fixture",
    base_url: provider + "/v1", protocol: "openai_compat", vision: true,
  }],
  roles: {},
}), { mode: 0o600 });
async function api(url, body, method = body ? "POST" : "GET") {
  const response = await fetch(base + url, {
    method,
    headers: {
      Authorization: `Bearer ${token}`,
      ...(body ? { "Content-Type": "application/json" } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  return { status: response.status, data: await response.json() };
}
async function ok(url, body, method) {
  const r = await api(url, body, method);
  assert.equal(r.status, 200, JSON.stringify(r));
  return r.data;
}
async function disconnectIntegration(url) {
  const { credential_revision: revision } = await ok(url);
  assert(Number.isSafeInteger(revision));
  return ok(url, { expected_revision: revision }, "DELETE");
}
async function start() {
  const offset = fs.existsSync(path.join(root, "backend.log"))
    ? fs.statSync(path.join(root, "backend.log")).size
    : 0;
  const log = fs.openSync(path.join(root, "backend.log"), "a");
  child = spawn(
    binary,
    [
      "serve",
      path.join(root, "workspace"),
      path.join(root, "state"),
      "127.0.0.1:0",
    ],
    {
      env: {
        PATH: path.join(root, "bin"),
        KAGEHA_MODEL: "fixture",
        KAGEHA_MODELS_FILE: path.join(root, "isolated-models.yaml"),
        KAGEHA_MODEL_ENV_FILE: path.join(root, "isolated.env"),
        KAGEHA_PROVIDER_URL: provider + "/v1/chat/completions",
        ...credentialFixture(root),
        KAGEHA_SERVER_TOKEN: token,
        CURL_CA_BUNDLE: path.join(root, "cert.pem"),
        KAGEHA_OAUTH_MODEL_PROVIDERS: JSON.stringify(["native-login"]),
        KAGEHA_OAUTH_PROVIDER_NATIVE_LOGIN_CLIENT_ID:
          "registered-native-client",
        KAGEHA_OAUTH_PROVIDER_NATIVE_LOGIN_CLIENT_SECRET: "oauth-client-secret",
        KAGEHA_OAUTH_PROVIDER_NATIVE_LOGIN_REDIRECT_URI:
          "http://127.0.0.1:9000/api/integrations/provider-native-login/callback",
        KAGEHA_OAUTH_PROVIDER_NATIVE_LOGIN_AUTHORIZE_URL:
          provider + "/authorize",
        KAGEHA_OAUTH_PROVIDER_NATIVE_LOGIN_TOKEN_URL: provider + "/oauth/token",
        KAGEHA_OAUTH_PROVIDER_NATIVE_LOGIN_MODEL_BASE_URL: provider + "/v1",
        KAGEHA_OAUTH_PROVIDER_NATIVE_LOGIN_MODEL: "fixture-oauth",
        KAGEHA_OAUTH_GITHUB_CLIENT_ID: "registered-github-client",
        KAGEHA_LINKEDIN_CLIENT_ID: "retired-linkedin-client",
        KAGEHA_OAUTH_GITHUB_DEVICE_URL: provider + "/github-device",
        KAGEHA_OAUTH_GITHUB_TOKEN_URL: provider + "/github-token",
        KAGEHA_OAUTH_GITHUB_PROFILE_URL: provider + "/profile",
        KAGEHA_OAUTH_GITHUB_API_URL: provider,
        KAGEHA_OAUTH_LINKEDIN_AUTHORIZE_URL: provider + "/authorize",
        KAGEHA_OAUTH_LINKEDIN_TOKEN_URL: provider + "/linkedin-token",
        KAGEHA_OAUTH_LINKEDIN_PROFILE_URL: provider + "/linkedin/userinfo",
        KAGEHA_OAUTH_LINKEDIN_API_URL: provider + "/linkedin",
        KAGEHA_OAUTH_GMAIL_AUTHORIZE_URL: provider + "/authorize",
        KAGEHA_OAUTH_GMAIL_TOKEN_URL: provider + "/oauth/token",
        KAGEHA_OAUTH_GMAIL_PROFILE_URL: provider + "/profile",
        KAGEHA_OAUTH_GMAIL_API_URL: provider,
      },
      stdio: ["ignore", log, log],
    },
  );
  fs.closeSync(log);
  children.push(child);
  base = await until(() =>
    fs
      .readFileSync(path.join(root, "backend.log"), "utf8")
      .slice(offset)
      .match(/127[.]0[.]0[.]1:[0-9]+/g)
      ?.at(-1),
  );
  base = "http://" + base;
  await until(async () => {
    try {
      return (
        await fetch(base + "/health", {
          headers: { Authorization: `Bearer ${token}` },
        })
      ).ok;
    } catch {
      return false;
    }
  });
}
async function chat() {
  return (await ok("/api/sessions", {})).session_id;
}
async function turn(chat, id, message, extra = {}) {
  return ok("/api/chat/send", {
    session_id: chat,
    client_request_id: id,
    message,
    ...extra,
  });
}
async function upload(chat, name, bytes) {
  const data = new FormData();
  data.append("file", new Blob([bytes]), name);
  const r = await fetch(base + `/api/sessions/${chat}/upload`, {
    method: "POST",
    headers: { Authorization: `Bearer ${token}` },
    body: data,
  });
  assert.equal(r.status, 200);
  return r.json();
}
try {
  await start();
  const session = await chat();
  const discovered = await ok("/api/provider-setup/discover", {
    base_url: provider + "/v1",
    protocol: "anthropic_compat",
    api_key: "anthropic-secret",
  });
  assert.equal(discovered.models[0].id, "fixture-anthropic");
  await ok("/api/provider-setup/connect", {
    provider_name: "anthropic",
    base_url: provider + "/v1",
    protocol: "anthropic_compat",
    api_key: "anthropic-secret",
    models: ["fixture-anthropic"],
  });
  assert(
    (
      await turn(session, "anthropic", "test native tools", {
        model: "anthropic/fixture-anthropic",
      })
    ).message.includes("verified"),
  );
  // Office extraction uses native ZIP/XML, not unzip, Python, Office or a document server.
  fs.mkdirSync(path.join(root, "office/word"), { recursive: true });
  fs.writeFileSync(
    path.join(root, "office/word/document.xml"),
    '<w:document xmlns:w="urn:w"><w:p><w:r><w:t>Office native evidence</w:t></w:r></w:p></w:document>',
  );
  execFileSync(
    "/usr/bin/zip",
    ["-q", "-r", path.join(root, "reference.docx"), "word"],
    { cwd: path.join(root, "office") },
  );
  const doc = await upload(
    session,
    "reference.docx",
    fs.readFileSync(path.join(root, "reference.docx")),
  );
  assert(
    (await turn(session, "docx", "extract " + doc.path)).message.includes(
      "Office native evidence",
    ),
  );
  const pdfObjects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  const stream = "BT /F1 12 Tf 72 720 Td (Native PDF evidence) Tj ET";
  pdfObjects.push(
    `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
  );
  let pdf = "%PDF-1.4\n";
  const positions = [0];
  for (const [at, obj] of pdfObjects.entries()) {
    positions.push(Buffer.byteLength(pdf));
    pdf += `${at + 1} 0 obj\n${obj}\nendobj\n`;
  }
  const xref = Buffer.byteLength(pdf);
  pdf +=
    `xref\n0 ${positions.length}\n0000000000 65535 f \n` +
    positions
      .slice(1)
      .map((v) => `${String(v).padStart(10, "0")} 00000 n \n`)
      .join("") +
    `trailer\n<< /Size ${positions.length} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  const pdfUpload = await upload(session, "evidence.pdf", Buffer.from(pdf));
  assert(
    (await turn(session, "pdf", "extract " + pdfUpload.path)).message.includes(
      "Native PDF evidence",
    ),
  );
  const prose = await upload(
    session,
    "prose.txt",
    Buffer.from("Tool failed: this is reference text"),
  );
  assert.equal(
    (await turn(session, "literal-error-text", "extract " + prose.path))
      .message,
    "Tool failed: this is reference text",
  );
  assert.equal(
    (await ok(`/api/sessions/${session}/state`)).turn.failed_calls,
    0,
  );
  const image = await upload(session, "pixel.png", png);
  assert.equal(
    (
      await turn(session, "vision", "inspect image", {
        model: "fixture-vision",
        attachments: [image.path],
      })
    ).message,
    "Image bytes received",
  );
  await ok("/api/media-providers", {
    id: "native-media",
    protocol: "openai_compat",
    base_url: provider + "/v1",
    models: { tts: "speech", stt: "transcription", image: "gpt-image-1" },
  });
  const tts = await fetch(base + `/api/sessions/${session}/tts`, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ text: "hello", provider: "native-media" }),
  });
  assert.equal(tts.status, 200);
  assert.deepEqual(Buffer.from(await tts.arrayBuffer()), wav);
  const voice = await ok("/api/voice-profiles", {
    name: "Native voice",
    transcript: "hello",
    audio_base64: wav.toString("base64"),
  });
  assert.equal(voice.profile.duration_seconds, 1);
  assert(
    !JSON.stringify(await ok("/api/voice-profiles")).includes(
      wav.toString("base64"),
    ),
  );
  await ok("/api/media-providers", {
    id: "cloning",
    protocol: "audio8_http",
    base_url: provider + "/v1",
    models: { tts: "clone" },
  });
  const preview = await fetch(base + "/api/voice-preview", {
    method: "POST",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ provider: "cloning", voice: voice.profile.id }),
  });
  assert.equal(preview.status, 200);
  assert.equal(cloneReference.audio_base64, wav.toString("base64"));
  const mic = new FormData();
  mic.append("language", "en");
  mic.append("file", new Blob([wav]), "clip.wav");
  const stt = await fetch(base + `/api/sessions/${session}/stt`, {
    method: "POST",
    headers: { Authorization: `Bearer ${token}` },
    body: mic,
  });
  assert.equal(stt.status, 200, await stt.clone().text());
  assert.equal((await stt.json()).text, "Native transcription verified");
  const drawn = await turn(session, "image", "draw an image");
  const artifact = JSON.parse(drawn.message);
  assert(drawn.turn_artifacts.includes(artifact.path));
  assert(
    (await ok("/api/sessions/" + session)).messages.some(
      (m) => m.role === "assistant" && m.attachments?.includes(artifact.path),
    ),
  );
  const imageFile = await fetch(
    base + `/api/sessions/${session}/files/${artifact.path}`,
    { headers: { Authorization: `Bearer ${token}` } },
  );
  assert.deepEqual(Buffer.from(await imageFile.arrayBuffer()), png);
  const revise = "Keep the same woman and bowl from " + artifact.path;
  const edited = await turn(session, "reference-image-edit", revise);
  const newArtifact = JSON.parse(edited.message);
  assert.notEqual(newArtifact.path, artifact.path);
  assert(edited.turn_artifacts.includes(newArtifact.path));
  const editedFile = await fetch(base + `/api/sessions/${session}/files/${newArtifact.path}`, {
    headers: { Authorization: `Bearer ${token}` },
  });
  assert.equal(editedFile.status, 200);
  assert.deepEqual(Buffer.from(await editedFile.arrayBuffer()), png);
  assert.equal(records.filter(r => r.url === "/v1/images/edits").length, 1);
  const deniedEdit = await turn(await chat(), "foreign-image-edit", revise);
  assert.match(deniedEdit.message, /owned by this chat/i);
  assert.deepEqual(deniedEdit.turn_artifacts ?? [], []);
  assert.equal(records.filter(r => r.url === "/v1/images/edits").length, 1);
  assert.equal(records.filter(r => r.url === "/v1/images/generations").length, 1);
  const linkedIn = "/api/integrations/linkedin";
  const oldLinkedIn = await ok(linkedIn + "/setup");
  assert.equal(oldLinkedIn.client_id, "");
  const linkedinSetup = {client_id:"linkedin-fixture-client", client_secret:"linkedin-fixture-secret",
    redirect_uri:base + linkedIn + "/callback", expected_revision:oldLinkedIn.revision, expected_source:oldLinkedIn.source};
  await ok(linkedIn + "/setup", linkedinSetup, "PUT");
  const previousLinkedIn = await ok(linkedIn + "/connect", {});
  const linkedInAttempt = await ok(linkedIn + "/connect", {});
  const linkedinAuth = new URL(linkedInAttempt.authorization_url);
  const linkedinLink = linkedIn + "/sign-in?attempt=";
  assert.equal(linkedinAuth.searchParams.get("scope"), "openid profile email");
  assert.notEqual(linkedInAttempt.sign_in_attempt, previousLinkedIn.sign_in_attempt);
  assert.equal((await fetch(base + linkedinLink + linkedInAttempt.sign_in_attempt, {redirect:"manual"})).status,401);
  assert.equal((await api(linkedIn + "/cancel", {})).status,400);
  assert.equal((await api(linkedIn + "/cancel", {attempt:previousLinkedIn.sign_in_attempt})).status,409);
  assert.equal((await api(linkedinLink + previousLinkedIn.sign_in_attempt)).status,409);
  const linkedInResume = await fetch(base + linkedinLink + linkedInAttempt.sign_in_attempt, {
    redirect:"manual",headers:{Authorization:`Bearer ${token}`},
  });
  assert.equal(linkedInResume.status,303);
  assert.equal(linkedInResume.headers.get("location"),linkedInAttempt.authorization_url);
  assert.equal(linkedInResume.headers.get("cache-control"),"no-store");
  assert.equal(linkedInResume.headers.get("referrer-policy"),"no-referrer");
  assert(!JSON.stringify(await ok(linkedIn)).includes(linkedinAuth.searchParams.get("state")));
  let releaseLinkedInProfile;
  heldLinkedInProfile = new Promise(resolve => { releaseLinkedInProfile = resolve; });
  const linkedinCallback = ok(linkedIn + "/callback?" + new URLSearchParams({state:linkedinAuth.searchParams.get("state"),code:"linkedin-fixture-code"}));
  try {
    await until(() => records.some(record => record.url === "/linkedin/userinfo"));
    const verifying = await ok(linkedIn);
    assert.equal(verifying.pending, true);
    assert.equal(verifying.connected, false);
    assert.equal(verifying.sign_in_can_resume, false);
    assert.equal((await api(linkedinLink + linkedInAttempt.sign_in_attempt)).status,409);
  } finally {
    releaseLinkedInProfile();
    heldLinkedInProfile = undefined;
    await linkedinCallback;
  }
  assert.equal((await ok(linkedIn)).pending, false);
  const linkedinStatus = await ok(linkedIn + "/check", {});
  assert.equal(linkedinStatus.name, "Fixture LinkedIn Profile");
  assert.equal(linkedinStatus.read_only, true);
  await ok(linkedIn + "/access", {agents:["main"],expected_agents:linkedinStatus.agents}, "PUT");
  assert.equal((await api(linkedIn + "/setup", {...linkedinSetup, client_id:"stale-linkedin-client"}, "PUT")).status,409);
  assert.match((await turn(await chat(), "linkedin-profile", "Read the LinkedIn fixture profile")).message,/Fixture LinkedIn Profile/);
  assert.equal((await api(linkedIn + "/actions")).status, 404);
  assert.equal((await disconnectIntegration(linkedIn)).connected, false);

  const setup = {
    client_id: "fixture-client.apps.googleusercontent.com",
    client_secret: "oauth-client-secret",
    redirect_uri: base + "/api/integrations/gmail/callback",
  };
  await ok("/api/integrations/gmail/setup", setup, "PUT");
  const oauth = await ok("/api/integrations/gmail/connect", {});
  const auth = new URL(oauth.authorization_url);
  assert.equal(auth.searchParams.get("code_challenge_method"), "S256");
  assert(!oauth.authorization_url.includes("oauth-client-secret"));
  const state = auth.searchParams.get("state");
  assert.equal(
    (await api("/api/integrations/gmail/callback?state=bad&code=fixture-code"))
      .status,
    400,
  );
  await ok(
    "/api/integrations/gmail/callback?state=" + state + "&code=fixture-code",
  );
  assert.equal(
    (
      await api(
        "/api/integrations/gmail/callback?state=" +
          state +
          "&code=fixture-code",
      )
    ).status,
    400,
  );
  assert.equal(
    (await ok("/api/integrations/gmail/check", {})).email,
    "fixture@example.test",
  );
  assert(
    !JSON.stringify(await ok("/api/integrations/gmail")).includes(
      "fixture-access-token",
    ),
  );
  assert((await ok("/api/integrations/gmail")).agents.includes("main"));
  // Saving a specialist assignment retains main, and stale saves cannot erase it.
  await ok("/api/integrations/gmail/access", { agents: ["research"], expected_agents: ["main"] }, "PUT");
  assert.equal((await api("/api/integrations/gmail/access", { agents: [], expected_agents: ["main"] }, "PUT")).status, 409);
  assert.deepEqual((await ok("/api/integrations/gmail")).agents.sort(), ["main", "research"]);
  const routingChat = await chat();
  await turn(routingChat, "integration-routing", "read connected Gmail profile");
  const routingCards = async () => (await ok(`/api/sessions/${routingChat}/events`)).events
    .map(event => event.tool_card).filter(card => card?.result_preview);
  fs.writeFileSync(path.join(root, "workspace", ".private-note"), "hidden fixture");
  fs.symlinkSync(path.join(root, "cert.pem"), path.join(root, "workspace", "outside-link"));
  assert.equal((await turn(routingChat, "file-discovery", "discover workspace file")).message, "Workspace listing verified");
  assert.match((await routingCards()).find(card => card.name === "integration_read")?.result_preview || "", /fixture@example.test/);
  const skillFolder = path.join(root, "routing-proof");
  fs.mkdirSync(skillFolder);
  fs.writeFileSync(path.join(skillFolder, "SKILL.md"),
    "---\nname: routing-proof\ndescription: Discover the routing fixture\n---\nUse the routing fixture exactly.\n");
  await ok("/api/skills/install", { source: skillFolder });
  await turn(routingChat, "skill-routing", "discover installed skill");
  assert.match((await routingCards()).find(card => card.name === "skill_read")?.result_preview || "", /Use the routing fixture exactly/);
  assert(
    records.some(
      (r) =>
        r.url === "/oauth/token" &&
        r.body.raw.includes("grant_type=refresh_token"),
    ),
  );
  const gmailPath = "/api/integrations/gmail";
  const { credential_revision: beforeReconnect } = await ok(gmailPath);
  const delayed = await ok(gmailPath+"/connect", {});
  const delayedState = new URL(delayed.authorization_url).searchParams.get(
    "state",
  );
  const callback = api(
    "/api/integrations/gmail/callback?state=" +
      delayedState +
      "&code=delayed-code",
  );
  await until(() => releaseToken);
  assert.equal((await api(gmailPath, { expected_revision: beforeReconnect }, "DELETE")).status, 409);
  assert.equal((await api(gmailPath, undefined, "DELETE")).status, 409);
  assert.equal((await ok(gmailPath)).pending, true);
  await disconnectIntegration(gmailPath);
  releaseToken();
  assert.equal((await callback).status, 409);
  assert.equal((await ok("/api/integrations/gmail")).connected, false);
  const disconnected = await turn(routingChat, "gmail-disconnected-interview",
    "Check Gmail for the Seequent interview and prepare system design questions");
  assert.match(disconnected.message, /connect Gmail.*practice designing a retrieval system/);
  const reconnect = await ok("/api/integrations/gmail/connect", {});
  await ok(
    "/api/integrations/gmail/callback?state=" +
      new URL(reconnect.authorization_url).searchParams.get("state") +
      "&code=fixture-code",
  );
  assert((await ok("/api/integrations/gmail")).agents.includes("main"));
  assert.match((await turn(routingChat, "gmail-reconnected", "read connected Gmail profile")).message, /fixture@example.test/);
  const secondary = await ok("/api/integrations/gmail/accounts", {});
  const secondaryPath = `/api/integrations/gmail/accounts/${secondary.account}`;
  const finishGmail = (flow, code) => "/api/integrations/gmail/callback?" + new URLSearchParams({
    state: new URL(flow.authorization_url).searchParams.get("state"), code,
  });
  assert.match(new URL(secondary.authorization_url).searchParams.get("prompt"), /select_account/);
  assert.equal((await ok(secondaryPath)).pending, true);
  await ok(finishGmail(secondary, "second-code"));
  const inventory = await ok("/api/integrations/gmail");
  assert.equal(inventory.email, "fixture@example.test");
  assert.deepEqual(inventory.accounts.map(row => row.email), ["second@example.test"]);
  assert.equal(inventory.accounts[0].pending, false);
  assert(!JSON.stringify(inventory).includes("second-access-token"));
  assert.equal((await ok("/api/integrations/gmail/label", { label: "Personal" }, "PUT")).label, "Personal");
  assert.equal((await ok(secondaryPath + "/label", { label: " Work " }, "PUT")).label, "Work");
  assert.equal((await api(secondaryPath + "/label", { label: "personal" }, "PUT")).status, 409);
  await ok(secondaryPath + "/access", { agents: ["secondary-reader"] }, "PUT");
  assert.deepEqual((await ok("/api/integrations/gmail")).agents, ["main"]);
  assert.match((await turn(routingChat, "gmail-secondary-read", `Read Gmail account ${secondary.account}`)).message, /second@example.test/);
  const gmailSearch = JSON.parse((await turn(routingChat, "gmail-all-search", "Search Gmail accounts")).message);
  assert.deepEqual(gmailSearch.accounts.map(row => [row.email, row.data.messages[0].id]), [
    ["fixture@example.test", "personal-message-id"], ["second@example.test", "work-message-id"],
  ]);
  assert.deepEqual(gmailSearch.accounts.map(row => row.label), ["Personal", "Work"]);
  const gmailWork = JSON.parse((await turn(routingChat, "gmail-work-search", "Search Gmail account work")).message);
  assert.equal(gmailWork.account, secondary.account);
  assert.deepEqual(gmailWork.data.messages, [{ id: "work-message-id" }]);
  async function gmailReadCard(id, message) {
    await turn(routingChat, id, message);
    const session = await ok(`/api/sessions/${routingChat}`);
    const reply = session.messages.findLast(row => row.role === "assistant");
    const feed = await ok(`/api/sessions/${routingChat}/events?turn_id=${reply.turn_id}`);
    const card = feed.events.find(event => event.tool_card?.name === "integration_read" && event.tool_card?.result_preview)?.tool_card;
    assert.ok(card);
    assert.doesNotMatch(card.result_preview, /private-gmail-error-fixture|access-token/);
    return card;
  }
  function expectGmailRecovery(card, account, operation) {
    assert.equal(card.status, "blocked");
    assert.equal(card.connectorOutcome?.connector, "gmail");
    assert.equal(card.connectorOutcome.account, account);
    assert.equal(card.connectorOutcome.operation, operation);
    assert.equal(card.connectorOutcome.state, "needs_verification");
    assert.equal(card.connectorOutcome.recovery, "manage_access");
  }
  rejectSecondaryGmailProfile = true;
  expectGmailRecovery(await gmailReadCard("gmail-secondary-provider-401", `Read Gmail account ${secondary.account}`), secondary.account, "read");
  rejectSecondaryGmailProfile = false;
  const measuredInventory = await ok("/api/integrations/gmail");
  assert.equal(measuredInventory.read_access, undefined);
  assert.equal(measuredInventory.accounts[0].read_access.state, "reconnect");
  primaryGmailReadStatus = 403;
  const forbidden = await gmailReadCard("gmail-primary-provider-403", "Search Gmail account gmail");
  assert.equal(forbidden.status, "failed");
  assert.equal(forbidden.connectorOutcome, undefined);
  assert.equal((await ok("/api/integrations/gmail")).read_access, undefined);
  assert.equal((await ok("/api/integrations/gmail/check-access", {})).state, "ready");
  primaryGmailServiceDisabled = true;
  await gmailReadCard("gmail-primary-service-disabled", "Search Gmail account gmail");
  const afterDisabled = await ok("/api/integrations/gmail");
  assert.equal(afterDisabled.read_access.state, "provider_disabled");
  assert.equal(afterDisabled.accounts[0].read_access.state, "reconnect");
  primaryGmailServiceDisabled = false;
  assert.equal((await ok("/api/integrations/gmail/check-access", {})).state, "ready");
  primaryGmailReadStatus = 401;
  expectGmailRecovery(await gmailReadCard("gmail-primary-provider-401", "Search Gmail account gmail"), "gmail", "search");
  const mixedGmail = await gmailReadCard("gmail-mixed-provider-401", "Search Gmail accounts");
  expectGmailRecovery(mixedGmail, "gmail", "search");
  assert.equal(mixedGmail.connectorOutcome.partial, true);
  assert.equal(JSON.parse(mixedGmail.result_preview).accounts.find(row => row.id === secondary.account).data.messages[0].id, "work-message-id");
  const providerRequests = records.length;
  assert.equal((await ok("/api/integrations/gmail")).read_access.state, "reconnect");
  assert.equal(records.length, providerRequests);

  holdGmailRejection = true;
  const oldGmailRead = gmailReadCard("gmail-old-grant-provider-401", "Search Gmail account gmail");
  try {
    await until(() => releaseGmailRejection);
    await ok(finishGmail(await ok("/api/integrations/gmail/connect", {}), "fixture-code"));
  } finally {
    holdGmailRejection = false;
    primaryGmailReadStatus = undefined;
    releaseGmailRejection?.();
  }
  const rejectedPriorGrant = await oldGmailRead;
  assert.equal(rejectedPriorGrant.connectorOutcome, undefined);
  assert.equal((await ok("/api/integrations/gmail")).read_access, undefined);
  const wrongAccount = await ok(secondaryPath + "/connect", {});
  assert.equal((await api(finishGmail(wrongAccount, "fixture-code"))).status, 409);
  assert.equal((await ok(secondaryPath)).email, "second@example.test");
  const duplicate = await ok("/api/integrations/gmail/accounts", {});
  assert.equal((await api(finishGmail(duplicate, "second-code"))).status, 409);
  await ok(`/api/integrations/gmail/accounts/${duplicate.account}/cancel`, { attempt: duplicate.sign_in_attempt });

  const zohoPath = "/api/extensions/settings/zoho-mail";
  const missingZoho = await ok(zohoPath);
  assert.equal(missingZoho.status, "not_installed");
  assert.equal(missingZoho.enabled, false);
  assert.equal((await api(zohoPath + "/test", {})).status, 404);
  const zohoScript = path.join(root, "zoho-mail-mcp", "src", "server.js");
  const deniedZoho = path.join(root, "zoho-mail-access-denied");
  fs.mkdirSync(path.dirname(zohoScript), { recursive: true });
  fs.writeFileSync(zohoScript, `
    const fs = require('node:fs');
    const readline = require('node:readline');
    readline.createInterface({ input: process.stdin }).on('line', line => {
      const { id, method } = JSON.parse(line);
      if (!id) return;
      const second = process.env.ZOHO_REFRESH_TOKEN === 'second-zoho-token';
      const issue = fs.existsSync(${JSON.stringify(deniedZoho)}) ? fs.readFileSync(${JSON.stringify(deniedZoho)}, 'utf8') : '';
      const result = method === 'initialize' ? { protocolVersion: '2024-11-05' }
        : method === 'tools/list' ? { tools: ['zoho_status','zoho_search_messages'].map(name => ({ name, inputSchema: { type: 'object' } })) }
        : issue ? { structuredContent: { ok: false, error: { verificationCode: issue === 'outage' ? 'provider' : 'token' } } }
        : { structuredContent: { ok: true, data: { configured: true, connected: true, accountCount: 1,
          mailboxes: [{ id: second ? '202' : '101', label: second ? 'second@zoho.test' : 'primary@zoho.test' }] } } };
      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, result }) + '\\n');
    });
  `);
  await ok("/api/mcp", { name: "zoho-mail", transport: "stdio", command: "/usr/bin/env",
    args: ["KAGEHA_ZOHO_READ_ONLY=1", process.execPath, zohoScript], enabled: true,
    env: { ZOHO_CLIENT_ID: "primary-zoho-client", ZOHO_CLIENT_SECRET: "primary-zoho-secret", ZOHO_REFRESH_TOKEN: "primary-zoho-token" },
    read_only_tools: ["zoho_status", "zoho_search_messages"],
  });
  const zohoSettings = await ok(zohoPath);
  const disabledZoho = await ok(zohoPath, { revision:zohoSettings.revision,enabled:false,values:{} }, "PUT");
  assert.equal(disabledZoho.enabled,false);
  assert.equal(disabledZoho.mailbox,undefined);
  fs.writeFileSync(deniedZoho,"fixture token revoked");
  try {
    const rejected = await api(zohoPath,{revision:disabledZoho.revision,enabled:true,values:{}},"PUT");
    assert.equal(rejected.status,422);
    assert.match(rejected.data.error,/Zoho rejected the refresh token/);
    assert.equal((await api("/api/mcp",{name:"zoho-mail",enabled:true,expected_revision:disabledZoho.revision})).status,422);
    const retained = await ok(zohoPath);
    assert.equal(retained.enabled,false);
    assert.equal(retained.revision,disabledZoho.revision);
  } finally {
    fs.unlinkSync(deniedZoho);
  }
  const enabledZoho = await ok(zohoPath,{revision:disabledZoho.revision,enabled:true,values:{}},"PUT");
  assert.equal(enabledZoho.enabled,true);
  assert.equal(enabledZoho.mailbox.connected,true);
  assert.equal(enabledZoho.mailbox.mailboxes[0].id,"101");
  assert.equal((await ok(zohoPath)).verification.state,"verified");
  fs.writeFileSync(deniedZoho,"outage");
  assert.equal((await api(zohoPath + "/test", {})).status,502);
  assert.equal((await ok(zohoPath)).verification.state,"unavailable");
  fs.writeFileSync(deniedZoho,"fixture token revoked");
  try {
    const denied = await ok(zohoPath + "/test", {});
    assert.equal(denied.connected,false);
    const latest = await ok(zohoPath);
    assert.equal(latest.enabled,true);
    assert.equal(latest.revision,enabledZoho.revision);
    assert.equal(latest.verification.state,"failed");
    assert.deepEqual(Object.keys(latest.verification).sort(),["checkedAt","state"]);
    await ok(zohoPath + "/label",{label:"Primary Zoho"},"PUT");
    assert.equal((await ok(zohoPath)).verification.state,"failed");
    fs.writeFileSync(deniedZoho,"outage");
    assert.equal((await api(zohoPath + "/test", {})).status,502);
    assert.deepEqual((await ok(zohoPath)).verification,latest.verification);
    await ok(zohoPath + "/label",{label:latest.label ?? ""},"PUT");
  } finally {
    fs.unlinkSync(deniedZoho);
  }
  assert.equal((await ok(zohoPath + "/test", {})).connected,true);
  assert.equal((await ok(zohoPath)).verification.state,"verified");
  const addedZoho = await ok(zohoPath + "/accounts", { values: {
    region: "ca", client_id: "second-zoho-client", client_secret: "second-zoho-secret", refresh_token: "second-zoho-token",
  } });
  assert.equal(addedZoho.account_label, "second@zoho.test");
  assert(!JSON.stringify(addedZoho).includes("second-zoho-token"));
  const secondaryZohoPath = `/api/extensions/settings/${addedZoho.id}`;
  assert.equal((await ok(secondaryZohoPath + "/label", { label: "Work" }, "PUT")).label, "Work");
  assert.equal((await ok(secondaryZohoPath + "/test", {})).mailboxes[0].id, "202");
  assert.equal((await ok(zohoPath + "/test", {})).mailboxes[0].id, "101");
  assert.deepEqual((await ok(zohoPath)).accounts.map(row => row.label), ["second@zoho.test"]);
  const movedZohoScript = zohoScript + ".moved";
  fs.renameSync(zohoScript, movedZohoScript);
  try {
    const unavailableZoho = await ok(zohoPath);
    assert.equal(unavailableZoho.status, "connector_missing");
    assert.equal(unavailableZoho.enabled, true);
    assert.equal(unavailableZoho.accounts[0].id, addedZoho.id);
    assert.equal((await api(zohoPath + "/test", {})).status, 409);
    const unconsumed = await api(zohoPath + "/accounts", { values: {
      region:"us", client_id:"unused", client_secret:"unused", code:"must-not-be-exchanged",
    } });
    assert.equal(unconsumed.status, 409);
    assert.match(unconsumed.data.error, /connector files are missing/);
  } finally {
    fs.renameSync(movedZohoScript, zohoScript);
  }
  assert.equal((await ok(zohoPath)).status, "configured");
  assert.equal((await ok(zohoPath + "/test", {})).connected, true);
  const zohoDiscovery = JSON.parse((await turn(routingChat, "zoho-all-discovery", "Discover Zoho account servers")).message);
  assert.deepEqual(zohoDiscovery.results.find(result=>result.id==="integration:zoho-mail").accounts, ["zoho-mail", addedZoho.id]);
  assert.deepEqual(zohoDiscovery.results.find(result=>result.id==="integration:zoho-mail").account_labels, { [addedZoho.id]: "Work" });

  const localMcp = path.join(root, "imported-mcp.mjs");
  const localStarted = path.join(root, "imported-mcp-started");
  fs.writeFileSync(localMcp, `import fs from "node:fs";
    import readline from "node:readline";
    if (process.env.FIXTURE_TOKEN !== "imported-fixture-env") process.exit(41);
    fs.writeFileSync(process.argv[2], "started", { mode: 0o600 });
    for await (const line of readline.createInterface({ input: process.stdin })) {
      const message = JSON.parse(line);
      if (message.id === undefined) continue;
      const result = message.method === "initialize"
        ? { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "fixture", version: "1" } }
        : { tools: [{ name: "read", inputSchema: { type: "object" } }] };
      console.log(JSON.stringify({ jsonrpc: "2.0", id: message.id, result }));
    }
  `);
  const stage = mcpServers => ({ json: JSON.stringify({ mcpServers }) });
  const local = { command: process.execPath, args: [localMcp, localStarted], env: { FIXTURE_TOKEN: "imported-fixture-env" } };
  const remote = { type: "streamable_http", url: provider + "/config-import-mcp", headers: { Authorization: "Bearer imported-fixture-header" } };
  const configuredOAuth = { type: "http", url: provider + "/config-import-oauth", oauth: {
    client_id: "fixture-client", client_secret: "imported-fixture-client-secret", callback_url: "http://127.0.0.1:12799/callback",
  } };
  assert.equal((await api("/api/mcp", stage({ draft: local, unsupported: { type: "sse", url: remote.url } }))).status, 400);
  assert.equal((await api("/api/mcp/draft")).status, 404);
  const imported = await ok("/api/mcp", stage({ "imported-local": local, "imported-remote": remote, "imported-oauth": configuredOAuth }));
  const importedRows = imported.servers.filter(server => server.name.startsWith("imported-"));
  assert.equal(importedRows.length, 3);
  assert(importedRows.every(server => !server.enabled && !server.connected && server.tools.length === 0));
  for (const secret of ["imported-fixture-env", "imported-fixture-header", "imported-fixture-client-secret"]) {
    assert(!JSON.stringify(imported).includes(secret));
  }
  assert.equal(importedRows.find(server => server.name === "imported-oauth").oauth.client_secret_required, true);
  assert.equal((await api("/api/mcp", stage({ "imported-local": local, "will-not-appear": local }))).status, 409);
  assert.equal((await api("/api/mcp/will-not-appear")).status, 404);
  const guarded = { name: "oauth-draft", transport: "http", url: provider + "/oauth-draft", require_oauth: true };
  await ok("/api/mcp", guarded);
  const savedOauth = await ok("/api/mcp/oauth-draft");
  assert.equal(savedOauth.enabled, false);
  assert.equal(savedOauth.oauth.dynamic_registration, true);
  assert.equal((await api("/api/mcp", { ...guarded, name: "oauth-over-http", url: "http://127.0.0.1:9/mcp" })).status, 400);
  assert.equal((await api("/api/mcp", { ...guarded, name: "oauth-with-query", url: guarded.url + "?source=fixture" })).status, 400);
  assert.equal((await api("/api/mcp", { ...guarded, name: "imported-remote" })).status, 409);
  assert(!fs.existsSync(localStarted));
  assert(!records.some(record => /^\/(config-import|oauth-draft)/.test(record.url)));
  await ok("/api/mcp", { name: "imported-local", enabled: true });
  assert(fs.existsSync(localStarted));
  const remoteTest = await ok("/api/mcp/test", { saved_name: "imported-remote" });
  assert.equal(remoteTest.servers[0].tools, 1);
  assert.equal((await ok("/api/mcp/imported-remote")).enabled, false);

  const device = await ok("/api/integrations/github/device", {});
  assert.equal(device.user_code, "SHOW-CODE");
  assert(!JSON.stringify(device).includes("private-device-code"));
  const resumed = await ok("/api/integrations/github/device");
  assert.equal(resumed.flow, device.flow);
  assert.equal(resumed.user_code, device.user_code);
  assert.equal(resumed.verification_uri, device.verification_uri);
  assert(resumed.expires_in > 0 && resumed.expires_in <= device.expires_in);
  assert(!JSON.stringify(resumed).includes("private-device-code"));
  assert.equal((await api("/api/integrations/github/device/poll", {})).status, 400);
  assert.equal((await api("/api/integrations/github/cancel", {})).status, 400);
  assert.equal(devicePolls,0);
  assert.equal((await ok("/api/integrations/github/device")).flow, device.flow);
  const pendingPoll = ok("/api/integrations/github/device/poll", { flow: device.flow });
  const release = await until(() => releaseDevicePoll);
  await sleep(1100);
  assert.equal(
    (await ok("/api/integrations/github/device/poll", { flow: device.flow })).pending,
    true,
  );
  assert.equal(devicePolls, 1);
  release();
  assert.equal((await pendingPoll).pending, true);
  assert.equal(
    (await ok("/api/integrations/github/device/poll", { flow: device.flow })).connected,
    true,
  );
  const githubPath = "/api/integrations/github";
  const githubDevice = await ok(githubPath + "/accounts", { device: true });
  const githubWorkPath = `${githubPath}/accounts/${githubDevice.account}`;
  await ok(githubWorkPath + "/device/poll", { flow: githubDevice.flow });
  const githubPat = await ok(githubPath + "/accounts", { token: "github-pat-access-token" });
  assert.equal(githubPat.login, "pat-user");
  assert.equal((await ok(githubPath)).login, "fixture-user");
  const wrongGithubAccount = await ok(githubPath + "/device", {});
  assert.equal((await api(githubPath + "/device/poll", { flow: wrongGithubAccount.flow })).status, 409);
  assert.equal((await api(githubPath + "/device")).status, 404);
  assert.equal((await ok(githubPath)).login, "fixture-user");
  assert.equal((await ok(githubWorkPath + "/repositories")).repositories[0].full_name, "work-user/sample");
  await ok(githubWorkPath + "/access", { repositories: ["work-user/sample"] }, "PUT");
  await ok(githubPath + "/access", { repositories: ["fixture-user/sample"] }, "PUT");
  const githubRead = (id, args) => turn(routingChat, id, "GitHub fixture " + JSON.stringify(args));
  const githubStatus = (await githubRead("github-discover", { operation: "status" })).message;
  assert.match(githubStatus, /work-user\/sample/);
  assert.match(githubStatus, /fixture-user\/sample/);
  assert.doesNotMatch(githubStatus, /pat-user/);
  const issues = "repos/work-user/sample/issues";
  assert.match((await githubRead("github-work", { account: githubDevice.account, path: issues })).message, /Work repository issue/);
  const githubUnscoped = JSON.parse((await githubRead("github-all", { path: issues })).message);
  assert.deepEqual(githubUnscoped.accounts.map(row=>row.id), [githubDevice.account]);
  assert.equal(githubUnscoped.accounts[0].data[0].title, "Work repository issue");
  assert.doesNotMatch((await githubRead("github-primary-refuses", { account: "github", path: issues })).message, /Work repository issue/);
  await disconnectIntegration(`${githubPath}/accounts/${githubPat.account}`);
  assert.equal((await ok(githubWorkPath)).connected, true);
  const modelLogin = await ok("/api/provider-setup/oauth", {
    provider: "native-login",
  });
  const modelState = new URL(modelLogin.authorization_url).searchParams.get(
    "state",
  );
  const modelCallback = "/api/integrations/provider-native-login/callback?state=" + modelState + "&code=fixture-code";
  await ok(modelCallback);
  const oldModelCallback = await api(modelCallback);
  assert.equal(oldModelCallback.status,400);
  assert.equal(oldModelCallback.data.error,"OAuth flow missing or already consumed");
  await turn(session, "oauth-model", "use oauth model", {
    model: "native-login/fixture-oauth",
  });
  assert(
    records.some(
      (r) =>
        r.url === "/v1/chat/completions" &&
        r.body.model === "fixture-oauth" &&
        r.headers.authorization === "Bearer fixture-access-token",
    ),
  );
  assert.equal(
    (await ok("/api/provider-setup")).connections.filter(
      (c) => c.id === "native-login",
    ).length,
    1,
  );
  await disconnectIntegration("/api/integrations/provider-native-login");
  assert.equal(
    (await ok("/api/models")).all.find(
      (m) => m.id === "native-login/fixture-oauth",
    ).ready,
    false,
  );
  const remoteDir = path.join(root, "remote");
  fs.mkdirSync(remoteDir);
  let sshOptions = { host: "fixture.example" };
  if (realSshImage) {
    const identity = path.join(root, "ssh-fixture-key");
    execFileSync("/usr/bin/ssh-keygen", [
      "-q",
      "-t",
      "ed25519",
      "-N",
      "",
      "-f",
      identity,
    ]);
    sshContainer = `kageha-ssh-${path.basename(root).toLowerCase()}`;
    execFileSync(
      "docker",
      [
        "run",
        "-d",
        "--name",
        sshContainer,
        "-p",
        "127.0.0.1::22",
        "--mount",
        `type=bind,source=${remoteDir},target=${remoteDir}`,
        "--mount",
        `type=bind,source=${identity}.pub,target=/fixture-authorized-key,readonly`,
        realSshImage,
        "sh",
        "-ec",
        "ssh-keygen -A; exec /usr/sbin/sshd -D -e -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no -o PermitRootLogin=prohibit-password -o AuthorizedKeysFile=/fixture-authorized-key -o StrictModes=no",
      ],
      { stdio: "pipe" },
    );
    const mapped = execFileSync("docker", ["port", sshContainer, "22/tcp"], {
      encoding: "utf8",
    }).trim();
    sshOptions = {
      host: "127.0.0.1",
      port: Number(mapped.split(":").at(-1)),
      user: "root",
      identity,
      host_public_key: await until(async () => {
        try {
          return execFileSync("docker", ["exec", sshContainer, "cat", "/etc/ssh/ssh_host_ed25519_key.pub"], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
        } catch { return false; }
      }),
    };
  }
  await ok("/api/remote/hosts", {
    id: "fixture-host",
    name: "Native SSH",
    ...sshOptions,
    workdir: remoteDir,
  });
  await until(
    async () => (await ok("/api/remote/test", { host_id: "fixture-host" })).ok,
  );
  if (realSshImage) {
    // Testing a different trusted key must fail without changing the saved pin.
    const other = path.join(root, "wrong-host-key");
    execFileSync("/usr/bin/ssh-keygen", [
      "-q",
      "-t",
      "ed25519",
      "-N",
      "",
      "-f",
      other,
    ]);
    assert.equal(
      (await ok("/api/remote/test", { ...sshOptions, workdir: remoteDir, host_public_key: fs.readFileSync(other + ".pub", "utf8").trim() })).ok,
      false,
    );
    assert.equal((await ok("/api/remote/test", { host_id: "fixture-host" })).ok, true);
  }
  await ok("/api/remote/activate", {
    session_id: session,
    host_id: "fixture-host",
    active: true,
  });
  await ok("/api/permissions", { session_id: session, profile: "ask" });
  const action = turn(session, "remote", "remote operation");
  const pending = await until(async () => {
    const p = (await ok("/api/sessions/" + session)).pending_approval;
    return p?.action === "remote_exec" && p;
  });
  assert.equal(
    (await api("/api/remote/activate", { session_id: session, active: false }))
      .status,
    409,
  );
  await ok("/api/approvals", {
    approval_id: pending.approval_id,
    approved: true,
  });
  assert.equal(JSON.parse((await action).message).stdout, "native-remote");
  const executionReceipts = (
    await ok(`/api/remote/receipts?session_id=${session}`)
  ).receipts;
  assert.equal(executionReceipts.length, 1);
  assert.equal(executionReceipts[0].state, "completed");
  assert.equal(executionReceipts[0].result.is_error, false);
  assert(!JSON.stringify(executionReceipts).includes("native-remote"));
  assert.deepEqual(
    (await ok("/api/remote/receipts?session_id=unrelated-chat")).receipts,
    [],
  );
  const executionAck = `/api/remote/receipts/${executionReceipts[0].receipt}/acknowledge`;
  assert.equal(
    (
      await api(executionAck, {
        target: executionReceipts[0].target,
        allow_continuation_without_replay: false,
      })
    ).status,
    403,
  );
  assert.equal(
    (
      await api(executionAck, {
        target: executionReceipts[0].target,
        allow_continuation_without_replay: true,
      })
    ).status,
    409,
  );
  if (realSshImage) {
    const denied = turn(session, "denied-remote", "denied remote mutation");
    const permission = await until(async () => {
      const p = (await ok("/api/sessions/" + session)).pending_approval;
      return p?.action === "remote_exec" && p;
    });
    await ok("/api/approvals", {
      approval_id: permission.approval_id,
      approved: false,
    });
    await denied;
    assert.equal(fs.existsSync(path.join(remoteDir, "denied-marker")), false);
  }
  const failing = turn(session, "failed-command", "failed remote operation");
  const failingApproval = await until(async () => {
    const p = (await ok("/api/sessions/" + session)).pending_approval;
    return p?.action === "remote_exec" && p;
  });
  await ok("/api/approvals", {
    approval_id: failingApproval.approval_id,
    approved: true,
  });
  assert(
    (await failing).message.includes("Remote command exited with code"),
  );
  assert.equal(
    (await ok(`/api/sessions/${session}/state`)).turn.failed_calls,
    1,
  );
  const transfer = turn(session, "transfer", "remote upload " + doc.path);
  const transferApproval = await until(async () => {
    const p = (await ok("/api/sessions/" + session)).pending_approval;
    return p?.action === "remote_upload" && p;
  });
  await ok("/api/approvals", {
    approval_id: transferApproval.approval_id,
    approved: true,
  });
  assert.equal(JSON.parse((await transfer).message).ok, true);
  assert.deepEqual(
    fs.readFileSync(path.join(remoteDir, "received/evidence.docx")),
    fs.readFileSync(path.join(root, "reference.docx")),
  );
  await ok("/api/remote/activate", { session_id: session, active: false });
  await ok(
    "/api/channels/whatsapp_qr",
    {
      base_url: provider + "/gateway",
      token: "gateway-token",
      allowed_users: "123",
      enabled: true,
    },
    "PUT",
  );
  const gatewayPairing = await ok("/api/channels/whatsapp_qr/qr");
  assert.equal(gatewayPairing.status, "qr");
  assert.equal(Object.hasOwn(gatewayPairing, "qr"), false);
  assert.match(gatewayPairing.qr_version, /^[a-f0-9]{64}$/);
  const qr = await fetch(base + "/api/channels/whatsapp_qr/qr.svg?v=" + gatewayPairing.qr_version, {
    headers: { Authorization: `Bearer ${token}` },
  });
  assert.equal(qr.status, 200);
  assert((await qr.text()).includes("<svg"));
  await ok("/api/channels/whatsapp_qr", undefined, "DELETE");
  const gatewayChannel = "/api/channels/imessage";
  const gatewayMessage = (update_id, text) => ({ update_id, sender: "123", destination: "private-fixture", text });
  gatewayUpdates.set("gateway-a", [gatewayMessage(100, "First fixture gateway message")]);
  await ok(gatewayChannel, {
    base_url: provider + "/gateway-a",
    token: "gateway-token",
    allowed_users: "123",
    enabled: true,
  }, "PUT");
  await until(() => gatewayDeliveries.length === 1);
  await ok(gatewayChannel, { base_url: provider + "/gateway-a/", allowed_users: "123,456" }, "PUT");
  gatewayUpdates.get("gateway-a").push(gatewayMessage(101, "Continue the first fixture gateway"));
  await until(() => gatewayDeliveries.length === 2);
  await until(() => records.some(record => record.url === "/gateway-a/updates" && record.body.offset === 102));

  holdGatewayInbox = true;
  await until(() => releaseGatewayInbox);
  const phoneGateway = "/api/channels/phone";
  try {
    await ok(phoneGateway, { base_url: provider + "/gateway-b", token: "gateway-token", allowed_users: "123" }, "PUT");
    await until(async () => {
      assert(releaseGatewayInbox, "The iMessage inbox must still be stalled while Phone connects");
      return (await ok(phoneGateway)).connected;
    });
    assert(releaseGatewayInbox);
    gatewayInboxUnavailable = true;
  } finally {
    holdGatewayInbox = false;
    releaseGatewayInbox?.();
  }
  try {
    await until(async () => (await ok(gatewayChannel)).live_status === "error");
    const check = await ok(gatewayChannel + "/check", {});
    assert.equal(check.ok, true);
    assert.equal(check.detail, "Gateway reached. The inbox check is failing.");
    assert.equal(check.status.connected, false);
    assert.match(check.status.error, /could not read the channel gateway’s inbox/);
    assert.equal((await ok(phoneGateway)).connected, true);
  } finally {
    gatewayInboxUnavailable = false;
    await ok(phoneGateway, undefined, "DELETE");
  }
  await until(async () => (await ok(gatewayChannel)).connected);
  assert.equal((await ok(gatewayChannel + "/check", {})).detail, "Gateway reached and inbox connected.");

  gatewayUpdates.set("gateway-b", [gatewayMessage(1, "New fixture gateway message")]);
  await ok(gatewayChannel, { base_url: provider + "/gateway-b", allowed_users: "123" }, "PUT");
  await until(() => gatewayDeliveries.length === 3);
  assert.deepEqual(gatewayDeliveries.map(({gateway, to}) => [gateway, to]), [
    ["gateway-a", "private-fixture"], ["gateway-a", "private-fixture"], ["gateway-b", "private-fixture"],
  ]);
  const sentToModel = text => records.find(record => record.url === "/v1/chat/completions"
    && record.body.messages.some(message => message.role === "user" && message.content === text))?.body.messages;
  assert(sentToModel("Continue the first fixture gateway").some(message => message.content === "First fixture gateway message"));
  assert(!sentToModel("New fixture gateway message").some(message => message.content === "First fixture gateway message"));
  await ok(gatewayChannel, undefined, "DELETE");
  updates = [
    {
      update_id: 1,
      message: { from: { id: 999 }, chat: { id: 999 }, text: "unknown sender" },
    },
    {
      update_id: 2,
      message: {
        from: { id: 123 },
        chat: { id: 123 },
        text: "allowed incoming message",
      },
    },
  ];
  await ok(
    "/api/channels/telegram",
    {
      bot_token: "fixture-bot",
      base_url: provider,
      allowed_users: "123",
      enabled: true,
    },
    "PUT",
  );
  await until(() => sent.length === 1);
  assert.equal(sent[0].chat_id, "123");
  assert.equal(sent[0].text, "Native channel reply");
  await sleep(2300);
  assert.equal(sent.length, 1);
  updates.push({
    update_id: 3,
    message: { from: { id: 123 }, chat: { id: 123 }, text: "channel followup" },
  });
  await until(() => sent.length === 2);
  assert.equal(sent[1].text, "Channel history preserved");
  updates.push({
    update_id: 4,
    message: { from: { id: 123 }, chat: { id: 123 }, text: "markdown test" },
  });
  await until(() => sent.length === 3);
  assert.equal(sent[2].parse_mode, "HTML");
  assert.equal(sent[2].text, '<b>Status:</b> <i>live</i> &amp; <a href="https://example.com">docs</a> 🚀');
  assert.equal((await ok("/api/channels/telegram")).connected, true);
  assert(!JSON.stringify(await ok("/api/channels")).includes("fixture-bot"));
  await ok(
    "/api/channels/telegram",
    { enabled: false, allowed_users: "123" },
    "PUT",
  );
  const oldGithubDevice = await ok(githubWorkPath + "/device", {});
  const pendingGithubDevice = await ok(githubWorkPath + "/device", {});
  assert.notEqual(pendingGithubDevice.flow, oldGithubDevice.flow);
  assert.equal((await api(githubWorkPath + "/cancel", { flow: oldGithubDevice.flow })).status, 409);
  assert.equal((await api(githubWorkPath + "/device/poll", { flow: oldGithubDevice.flow })).status, 409);
  const calendar = "/api/integrations/google-calendar";
  const drive = "/api/integrations/google-drive";
  const driveFlow = await ok(drive + "/accounts", { enable_drive_content: true });
  const pendingGoogle = [
    [secondaryPath, await ok(secondaryPath + "/connect", {})],
    [calendar, await ok(calendar + "/connect", {})],
    [`${drive}/accounts/${driveFlow.account}`, driveFlow],
  ];
  child.kill("SIGKILL");
  await new Promise((r) => child.once("exit", r));
  await start();
  for (const [endpoint, flow] of pendingGoogle) {
    const unscoped = endpoint + "/sign-in";
    const resume = unscoped + "?attempt=" + flow.sign_in_attempt;
    assert.ok(Number.isSafeInteger(flow.sign_in_attempt) && flow.sign_in_attempt > 0);
    assert.equal((await fetch(base + resume, { redirect: "manual" })).status, 401);
    const open = route => fetch(base + route, { redirect: "manual", headers: { Authorization: `Bearer ${token}` } });
    assert.equal((await open(unscoped)).status, 409);
    const reopen = await open(resume);
    assert.equal(reopen.status, 303);
    assert.equal(reopen.headers.get("location"), flow.authorization_url);
    assert.equal(reopen.headers.get("cache-control"), "no-store");
    assert.equal(reopen.headers.get("referrer-policy"), "no-referrer");
    const pending = await ok(endpoint);
    assert.equal(pending.sign_in_attempt, flow.sign_in_attempt);
    assert.equal(pending.sign_in_can_resume, true);
    assert(!JSON.stringify(pending).includes(flow.authorization_url));
    assert.equal((await api(endpoint + "/cancel", {})).status, 400);
    const replacement = await ok(endpoint + "/connect", {});
    assert.notEqual(replacement.sign_in_attempt, flow.sign_in_attempt);
    assert.equal((await open(resume)).status, 409);
    assert.equal((await api(endpoint + "/cancel", {attempt:flow.sign_in_attempt})).status, 409);
    const latest = unscoped + "?attempt=" + replacement.sign_in_attempt;
    const current = await open(latest);
    assert.equal(current.status, 303);
    assert.equal(current.headers.get("location"), replacement.authorization_url);
    await ok(endpoint + "/cancel", {attempt:replacement.sign_in_attempt});
    const cancelled = await open(latest);
    assert.equal(cancelled.status, endpoint.includes("/google-drive/accounts/") ? 404 : 409);
    assert.equal(cancelled.headers.get("location"), null);
  }
  const persistedGmail = await ok(secondaryPath + "/check", {});
  assert.equal(persistedGmail.email, "second@example.test");
  assert.equal(persistedGmail.label, "Work");
  assert.equal((await ok(secondaryPath)).connected, true);
  assert.equal((await api(`/api/sessions/${routingChat}/gmail-access?account=${secondary.account}`)).status, 404);
  assert.deepEqual(await api("/api/parallelism"), { status: 404, data: { error: "API endpoint not found" } });
  assert.equal((await ok(secondaryZohoPath)).label, "Work");
  assert.equal((await ok(secondaryZohoPath)).verification.state, "verified");
  assert.equal((await ok(secondaryZohoPath + "/test", {})).mailboxes[0].id, "202");
  assert.equal((await ok(githubWorkPath)).login, "work-user");
  assert.equal((await ok("/api/mcp/oauth-draft")).enabled, false);
  assert.equal((await ok("/api/mcp/test", { saved_name: "imported-remote" })).servers[0].tools, 1);
  for (const name of ["imported-local", "imported-remote", "imported-oauth", "oauth-draft"]) {
    await ok("/api/mcp/" + name, undefined, "DELETE");
  }
  const restartDevice = await ok(githubWorkPath + "/device");
  assert.equal(restartDevice.flow, pendingGithubDevice.flow);
  assert.equal(restartDevice.user_code, pendingGithubDevice.user_code);
  assert(!JSON.stringify(restartDevice).includes("private-work-device-code"));
  assert.equal((await ok(githubWorkPath + "/device/poll", { flow: restartDevice.flow })).login, "work-user");
  assert.equal((await api(githubWorkPath + "/device")).status, 404);
  assert.deepEqual((await ok(githubWorkPath)).repositories, ["work-user/sample"]);
  await disconnectIntegration(secondaryPath);
  const zohoRevision = (await ok(secondaryZohoPath)).revision;
  assert(Number.isSafeInteger(zohoRevision) && zohoRevision > 0);
  assert.equal((await api(secondaryZohoPath, { expected_revision: zohoRevision - 1 }, "DELETE")).status, 409);
  assert.equal((await ok(secondaryZohoPath)).revision, zohoRevision);
  await ok(secondaryZohoPath, { expected_revision: zohoRevision }, "DELETE");
  assert.deepEqual((await ok("/api/integrations/gmail")).accounts, []);
  assert.deepEqual((await ok(zohoPath)).accounts, []);
  assert.equal((await ok("/api/integrations/gmail")).connected, true);
  assert.equal((await ok(zohoPath + "/test", {})).mailboxes[0].id, "101");
  assert.equal((await ok("/api/voice-profiles")).profiles.length, 1);
  assert(
    (await ok("/api/sessions/" + session)).messages.some((m) =>
      m.text.includes("Office native evidence"),
    ),
  );
  const gmailEndpoint = "/api/integrations/gmail";
  const originalGmail = await ok(gmailEndpoint);
  const gmailSetup = await ok(gmailEndpoint + "/setup");
  const shared = await ok(calendar + "/setup");
  assert.equal(shared.source,"shared_google_client");
  const separateCalendar = {client_id:shared.client_id, redirect_uri:base+calendar+"/callback",
    expected_revision:shared.revision, expected_source:shared.source};
  assert.equal((await api(calendar + "/setup", separateCalendar, "PUT")).status,400);
  assert.deepEqual(await ok(calendar + "/setup"),shared);
  const dedicated = await ok(calendar + "/setup", {...separateCalendar, client_secret:"dedicated-calendar-secret"}, "PUT");
  assert.equal(dedicated.revision,shared.revision);
  assert.equal(dedicated.source,"native");
  assert.equal((await api(calendar + "/setup", {...separateCalendar, client_secret:"stale-calendar-secret"}, "PUT")).status,409);
  assert.deepEqual(await ok(calendar + "/setup"),dedicated);
  const proposedGmail = {
    client_id: "replacement-fixture-client", client_secret: "replacement-fixture-secret", redirect_uri: gmailSetup.redirect_uri,
    expected_source:gmailSetup.source, expected_revision:gmailSetup.revision,
  };
  assert.equal((await api(gmailEndpoint + "/setup", {...proposedGmail, expected_revision:gmailSetup.revision-1}, "PUT")).status,409);
  assert.equal((await ok(gmailEndpoint)).connected,true);
  await ok(gmailEndpoint + "/setup", proposedGmail, "PUT");
  const savedGmail = await ok(gmailEndpoint);
  assert.equal(savedGmail.email, originalGmail.email);
  assert.equal(savedGmail.connected, false);
  assert.equal(savedGmail.needs_reconnect, true);
  assert.equal((await ok(gmailEndpoint + "/check-access", {})).state, "reconnect");
  await disconnectIntegration(gmailEndpoint);
  assert.equal((await ok(gmailEndpoint)).needs_reconnect, false);
  assert.equal((await ok(gmailEndpoint + "/check-access", {})).state, "disconnected");
  console.log(
    JSON.stringify({
      status: "passed",
      checks: [
        "Anthropic discovery and tool calls",
        "DOCX and PDF extraction",
        "multimodal images",
        "WAV speech",
        "voice profile integrity and cloning",
        "multipart transcription",
        "image artifacts",
        "reference image edits and chat isolation",
        "OAuth PKCE, refresh, replay rejection, disconnect races, device polling and model login",
        "LinkedIn OAuth recovery, exact-attempt cancellation, and read access through the assigned agent",
        "Gmail and Zoho account selection, isolated credentials and independent disconnect",
        "Zoho mailbox verification before enabling through Settings or the MCP API",
        "Zoho Settings distinguishes an unregistered connector, missing files, and a verified mailbox",
        "Zoho Settings remembers a failed saved mailbox check and clears it after verification",
        "Persistent account labels and case-insensitive Gmail routing",
        "OAuth setup rejects stale revisions and shared-client edits after switching to a dedicated setup",
        "Google OAuth client replacement retains the saved account and reports reconnection",
        "Google sign-in reopens the exact saved attempt after restart and rejects stale cancellation",
        "An ordinary Gmail read records a disabled API without affecting a different grant",
        "GitHub device sign-in recovery and concurrent polling, token accounts, and scoped repository grants",
        "MCP JSON import with atomic validation, protected secrets and explicit activation, plus standalone OAuth staging",
        realSshImage
          ? "real loopback OpenSSH, approval, failed-command status and hash-verified upload"
          : "SSH protocol fixture, approval, failed-command status and hash-verified upload",
        ...(realSshImage
          ? [
              "changed SSH host key rejected",
              "denied remote mutation never dispatched",
            ]
          : []),
        "target switching fenced during run",
        "Telegram allowlist, multi-turn history, one-time replies and gateway QR rendering",
        "Independent HTTP gateway polling, inbox failure reporting, and conversation isolation across endpoint changes",
        "restart persistence",
        "no Python or curl on backend PATH",
      ],
    }),
  );
} catch (error) {
  console.error(fs.readFileSync(path.join(root, "backend.log"), "utf8"));
  throw error;
} finally {
  releaseDevicePoll?.();
  if (sshContainer) {
    try {
      execFileSync("docker", ["rm", "-f", sshContainer], { stdio: "ignore" });
    } catch {
      /* container creation may itself have failed */
    }
  }
  for (const c of children) {
    if (c.exitCode === null) {
      c.kill("SIGTERM");
      await Promise.race([new Promise((r) => c.once("exit", r)), sleep(1000)]);
    }
  }
  fixture.closeAllConnections();
  await new Promise((r) => fixture.close(r));
  if (!process.env.KEEP_NATIVE_ADAPTER_FIXTURE)
    fs.rmSync(root, { recursive: true, force: true });
}
