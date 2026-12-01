import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { once } from "node:events";
import { setTimeout as pause } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";

const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-carousel-e2e-"));
const workspace = path.join(root, "workspace");
const state = path.join(root, "state");
const token = randomUUID();
fs.mkdirSync(workspace);
fs.mkdirSync(state);
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGOQuNvxHwAFCwJ9fAOvYgAAAABJRU5ErkJggg==", "base64");
const manifest = {
  concept: "A first bowl of matcha",
  caption: "Sift the matcha. Add warm water.",
  sources: ["https://example.test/brewing-guide"],
  slides: [
    { number: 1, layout: "cover", label: "First bowl", headline: "Make your first bowl.", body: "Start with sifted matcha.", alt_text: "An uncropped photograph with the first-bowl introduction.", asset: "original" },
    { number: 2, layout: "step", label: "02 / Pour", headline: "Add the water.", body: "Pour 2 oz of water at 175°F (80°C).", alt_text: "A green card with the exact water measurements." },
  ],
};
const manifestPath = "workspace/outputs/production.json";
let photoPath, exportReceipt, modelError, backend;
const model = http.createServer(async (req, res) => {
  try {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const request = JSON.parse(raw);
    const prompts = ["Prepare the carousel manifest", "Verify private photo isolation", "Run the named carousel team"];
    const users = request.messages.filter(message => message.role === "user");
    const intent = users.map(message => message.content).filter(content => typeof content === "string")
      .findLast(content => prompts.includes(content));
    const results = request.messages.filter(message => message.role === "tool");
    const find = id => results.find(result => result.tool_call_id === id)?.content;
    const value = id => JSON.parse(find(id));
    const send = message => {
      res.setHeader("Content-Type", "application/json");
      res.end(JSON.stringify({ choices: [{ message }] }));
    };
    const reply = content => send({ role: "assistant", content });
    const call = (id, name, args) => send({ role: "assistant", content: null, tool_calls: [
      { id, type: "function", function: { name, arguments: JSON.stringify(args) } },
    ] });
    if (request.messages[0].content.startsWith("You review the journal")) {
      return reply('{"lessons":[]}');
    }
    if (intent === "Prepare the carousel manifest") {
      if (!find("manifest")) return call("manifest", "write_file", {
        path: "outputs/production.json", content: JSON.stringify(manifest),
      });
      return reply("Manifest written.");
    }
    if (intent === "Verify private photo isolation") {
      if (!find("cross-manifest")) return call("cross-manifest", "write_file", {
        path: "outputs/production.json", content: JSON.stringify(manifest),
      });
      if (!find("cross-render")) return call("cross-render", "render_carousel", {
        manifest_path: manifestPath, photos: [{ name: "original", path: photoPath }],
      });
      assert.match(find("cross-render"), /not owned by this chat/i);
      return reply("Private photo rejected.");
    }
    assert.equal(intent, "Run the named carousel team");
    if (!find("spawn")) return call("spawn", "agent_spawn", {
      agent_id: "fixture-imagineer", objective: "Prepare the carousel manifest", title: "Create the manifest",
    });
    const job = value("spawn");
    if (!find("wait")) return call("wait", "agent_wait_all", { job_ids: [job.id] });
    assert.equal(value("wait").jobs[0].state, "succeeded");
    if (!find("preview")) return call("preview", "agent_handoff_preview", {
      job_id: job.id, target: "workspace", files: [{ source: "outputs/production.json", destination: "outputs/production.json" }],
    });
    const preview = value("preview");
    assert.equal(preview.status, "preview");
    if (!find("apply")) return call("apply", "agent_handoff_apply", { preview_id: preview.preview_id });
    assert.equal(value("apply").status, "applied");
    if (!find("render")) return call("render", "render_carousel", {
      manifest_path: manifestPath, photos: [{ name: "original", path: photoPath }],
    });
    exportReceipt = value("render");
    return reply("The finished carousel is available.");
  } catch (error) {
    modelError ??= error;
    res.writeHead(500).end(JSON.stringify({ error: String(error) }));
  }
});

try {
  model.listen(0, "127.0.0.1");
  await once(model, "listening");
  const bin = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
  backend = spawn(bin, ["serve", workspace, state, "127.0.0.1:0"], {
    env: {
      HOME: root, PATH: "/usr/bin:/bin", KAGEHA_HOME: root, KAGEHA_SERVER_TOKEN: token,
      ...credentialFixture(root), KAGEHA_MODEL: "fixture",
      KAGEHA_PROVIDER_URL: `http://127.0.0.1:${model.address().port}/v1/chat/completions`,
      KAGEHA_LEGACY_SESSIONS_DIR: path.join(root, "empty"),
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let logs = "";
  backend.stderr.on("data", chunk => { logs += chunk; });
  let host;
  for (let until = Date.now() + 10_000; Date.now() < until && !host; ) {
    assert.equal(backend.exitCode, null, logs);
    host = logs.match(/listening on ([^\s]+)/)?.[1];
    if (!host) await pause(30);
  }
  assert(host, logs);
  async function request(route, body, allowed = 200) {
    const multipart = body instanceof FormData;
    const response = await fetch(`http://${host}${route}`, {
      method: body === undefined ? "GET" : "POST",
      headers: { Authorization: `Bearer ${token}`, ...(!multipart && { "Content-Type": "application/json" }) },
      body: multipart ? body : JSON.stringify(body), signal: AbortSignal.timeout(40_000),
    });
    if (modelError) throw modelError;
    if (response.status !== allowed) assert.fail(`${route}: ${response.status} ${await response.text()}`);
    return response;
  }
  const api = async (route, body) => (await request(route, body)).json();
  const recipient = "fixture-studio";
  await api("/api/agents", { id: "fixture-imagineer", name: "Imagineer", system_prompt: "Write the manifest.", tool_policy: { allow: ["write_file"] } });
  await api("/api/agents", { id: recipient, name: "Coordinator", system_prompt: "Coordinate carousel delivery.", tool_policy: {
    allow: ["agent_spawn", "agent_wait_all", "agent_handoff_preview", "agent_handoff_apply", "read_file", "write_file", "render_carousel"],
  } });
  await api("/api/teams", { id: "fixture-carousel", name: "Carousel team", agents: [recipient, "fixture-imagineer"], mode: "coordinate" });
  const { session_id: chat } = await api("/api/sessions", { persona_id: recipient });
  const input = new FormData();
  input.append("file", new Blob([png], { type: "image/png" }), "original.png");
  photoPath = (await api(`/api/sessions/${chat}/upload`, input)).path;
  assert(photoPath);
  const delivery = await api("/api/chat/send", {
    session_id: chat, recipient_id: recipient, team_id: "fixture-carousel", client_request_id: "deliver",
    message: "Run the named carousel team",
  });
  assert.equal(delivery.status, "success", JSON.stringify(delivery));
  assert.equal(exportReceipt.manifest_sha256, sha(JSON.stringify(manifest)));
  assert.equal(exportReceipt.slides.length, 2);
  const fetchFile = async (artifact, owner = chat) => {
    const response = await request(`/api/sessions/${owner}/files/${artifact.path}`);
    const bytes = Buffer.from(await response.arrayBuffer());
    assert.equal(sha(bytes), artifact.sha256);
    return bytes;
  };
  for (const [index, slide] of exportReceipt.slides.entries()) {
    const image = await fetchFile(slide);
    assert.equal(slide.number, index + 1);
    assert.equal(slide.content_type, "image/png");
    assert.equal(image.subarray(1, 4).toString(), "PNG");
    assert.deepEqual([image.readUInt32BE(16), image.readUInt32BE(20)], [1080, 1350]);
  }
  const proof = exportReceipt.slides[0].photo;
  assert.equal(proof.source_sha256, sha(png));
  assert.equal(proof.fit, "contain");
  assert.equal(proof.box[2], proof.box[3]);
  assert.equal(exportReceipt.slides[1].photo, null);
  const companion = (await fetchFile(exportReceipt.caption_file)).toString();
  assert(companion.includes(manifest.caption));
  for (const slide of manifest.slides) assert(companion.includes(slide.alt_text));
  assert(companion.includes(manifest.sources[0]));

  const { session_id: other } = await api("/api/sessions", { persona_id: recipient });
  const denied = await api("/api/chat/send", { session_id: other, recipient_id: recipient,
    client_request_id: "cross", message: "Verify private photo isolation" });
  assert.equal(denied.message, "Private photo rejected.");
  await request(`/api/sessions/${other}/files/${exportReceipt.slides[0].path}`, undefined, 404);
  console.log("Carousel team handoff, PNG dimensions, manifests, source digests, caption, and photo isolation passed.");
} finally {
  if (backend && backend.exitCode === null && backend.signalCode === null && backend.pid) {
    const exited = once(backend, "exit");
    backend.kill();
    await exited;
  }
  if (model.listening) await new Promise(resolve => model.close(resolve));
  fs.rmSync(root, { recursive: true, force: true });
}
