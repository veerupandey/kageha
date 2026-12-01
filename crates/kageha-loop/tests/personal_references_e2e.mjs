// Real native chat, uploads, approvals, and file reads with a scripted model.
// KAGEHA_TEST_LIVE_PUBLIC_REFERENCE=1 adds an independent public storefront.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";

const binary = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
fs.accessSync(binary, fs.constants.X_OK);
const useLiveStorefront = process.env.KAGEHA_TEST_LIVE_PUBLIC_REFERENCE === "1";
const root = fs.mkdtempSync("/tmp/kageha-personal-references-");
const token = randomUUID();
const photo = "Matcha Bowl and Whisk Holder Set, 2 Piece (Matte White)";
const storefrontListing = "https://onceuponateatime.co.uk/product-category/matcha-bowl-sets-accessories/";
const storefront = "https://onceuponateatime.co.uk/product/matte-matcha-bowl-whisk-holder-set-2-piece-matte-white/";
const declaredImage = "https://onceuponateatime.co.uk/wp-content/uploads/MB-B2-S5-BWL-HDR-WHT.jpg";
const [previewBytes, oldPreviewBytes, tinBytes, whiskBytes] = [
  "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGO4fXYLEDFAKABCuglx9S1g/QAAAABJRU5ErkJggg==",
  "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGPYF2ELRAwQCgAnJgVNnZqB8AAAAABJRU5ErkJggg==",
  "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGNI7YkGIgYIBQAkhgUxxuWGGQAAAABJRU5ErkJggg==",
  "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGNoap8IRAwQCgAsqgZpmO7sTAAAAABJRU5ErkJggg==",
].map((value) => Buffer.from(value, "base64"));
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const useCurrent = "Go";
const useEarlier = "Use the two approved campaign references from earlier";
const useStorefront = "Get the exact official matte white set photo";
let backend, base, preview, currentLookup, batchResult, publicResult, fixtureError, selectedReferences;
let boot = 0;
let modelCalls = 0;
let continuedCopy = false;

function call(name, args) {
  return {
    role: "assistant", content: null,
    tool_calls: [{ id: "fixture-" + name, type: "function", function: { name, arguments: JSON.stringify(args) } }],
  };
}

function scriptedModel({ messages, tools }) {
  modelCalls += 1;
  const userText = (message) => Array.isArray(message.content)
    ? message.content.find((item) => item.type === "text")?.text
    : message.content;
  const userMessages = messages.filter((message) => message.role === "user").map(userText);
  const lastUser = userMessages.at(-1);
  const resumed = lastUser?.startsWith("The server restarted while the last tool batch was running.");
  const request = resumed ? userMessages.findLast((message) => message === useEarlier) : lastUser;
  const tool = messages.at(-1);
  const hasTool = (name) => tools.some((item) => item.function.name === name);
  switch (request) {
    case useCurrent:
      if (tool.role !== "tool") {
        const prompt = messages.filter((item) => item.role === "system").map(userText).join(" ");
        assert(prompt.includes("Use same-topic history before searching other conversations"));
        assert(prompt.includes(preview.path) && prompt.includes(preview.sha256));
        assert(hasTool("find_past_files"));
        return call("find_past_files", { query: "ivory bowl", kind: "image" });
      }
      currentLookup = JSON.parse(tool.content);
      break;
    case useEarlier:
      if (resumed) {
        assert.equal(userMessages.filter((message) => message === useEarlier).length, 1);
        const context = messages.filter((message) => message.role === "system").map(userText).join(" ");
        assert(context.includes(preview.path) && context.includes(preview.sha256));
        const copied = messages.filter((message) => message.role === "tool"
          && message.tool_call_id === "fixture-attach_past_files");
        assert.equal(copied.length, 1);
        batchResult = JSON.parse(copied[0].content);
        continuedCopy = true;
        break;
      }
      if (tool.role !== "tool") {
        assert(hasTool("find_past_files") && hasTool("attach_past_files"));
        return call("find_past_files", { query: "campaign reference", kind: "image" });
      }
      if (tool.tool_call_id === "fixture-find_past_files") {
        const { files } = JSON.parse(tool.content);
        assert.deepEqual(files.map((file) => file.filename).sort(), [
          "campaign-reference-tin.png", "campaign-reference-whisk.png",
        ]);
        assert(files.every((file) => file.scope === "past" && !file.path));
        selectedReferences = files.map(({ filename, version }) => ({ filename, version }));
        return call("ask_human", {
          question: `I found both exact references: ${files[0].filename} from “Campaign previews” and ${files[1].filename} from “Campaign previews”. May I bring both into this chat now in one approval?`,
          options: ["Yes, bring both in", "No, leave both out"],
        });
      }
      if (tool.tool_call_id === "fixture-ask_human") {
        const redirect = JSON.parse(tool.content);
        assert.equal(redirect.status, "reference_copy_requires_native_approval");
        assert.deepEqual(redirect.files, selectedReferences);
        return call("attach_past_files", { files: redirect.files });
      }
      batchResult = JSON.parse(tool.content);
      break;
    case useStorefront:
      if (tool.role !== "tool") {
        assert(hasTool("retrieve_storefront_image"));
        return call("retrieve_storefront_image", { product_url: storefrontListing, expected_product: photo });
      }
      publicResult = JSON.parse(tool.content);
      break;
  }
  return { role: "assistant", content: "Reference checks finished." };
}

const model = http.createServer(async (request, response) => {
  try {
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const message = scriptedModel(JSON.parse(raw));
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ choices: [{ message }] }));
  } catch (error) {
    fixtureError = error;
    response.writeHead(500).end(JSON.stringify({ error: String(error) }));
  }
});
async function until(check, timeout = 20000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    if (fixtureError) throw fixtureError;
    const value = await check();
    if (value) return value;
    await sleep(25);
  }
  throw Error("Timed out waiting for reference fixture");
}

function request(route, options = {}) {
  return fetch(base + route, {
    ...options, headers: { Authorization: `Bearer ${token}`, ...options.headers },
    signal: AbortSignal.timeout(5000),
  });
}

async function api(route, payload) {
  const response = await request(route, payload === undefined ? {} : {
    method: "POST", body: JSON.stringify(payload), headers: { "content-type": "application/json" },
  });
  const body = await response.text();
  assert.equal(response.status, 200, body);
  return JSON.parse(body);
}

async function upload(chat, name, bytes) {
  const data = new FormData();
  data.append("file", new Blob([bytes], { type: "image/png" }), name);
  const sha256 = digest(bytes);
  const response = await request(`/api/sessions/${chat}/upload?sha256=${sha256}`, { method: "POST", body: data });
  assert.equal(response.status, 200);
  const artifact = await response.json();
  assert.equal(artifact.filename, name);
  assert.equal(artifact.bytes, bytes.length);
  return { ...artifact, sha256 };
}

async function assertBytes(chat, file, bytes) {
  const response = await request(`/api/sessions/${chat}/files/${file}`);
  assert.equal(response.status, 200);
  assert.deepEqual(Buffer.from(await response.arrayBuffer()), bytes);
}

async function turn(chat, message, context, onApproval) {
  const { turn_id: id } = await api("/api/chat/stream", {
    session_id: chat, message, event_stream: "session", max_steps: 8,
    client_request_id: "personal-" + randomUUID(), personal_context: context,
  });
  assert(id);
  const approvals = new Set();
  const { done, events } = await until(async () => {
    const state = await api(`/api/sessions/${chat}`);
    const approval = state.pending_approval;
    if (approval && !approvals.has(approval.approval_id)) {
      assert(onApproval, "Unexpected owner interruption");
      await onApproval(approval, id);
      approvals.add(approval.approval_id);
      await api("/api/approvals", { approval_id: approval.approval_id, approved: true });
    }
    const feed = await api(`/api/sessions/${chat}/events?turn_id=${id}`);
    const terminal = feed.events.find((event) => event.kind === "done");
    return terminal && { done: terminal, events: feed.events };
  }, useLiveStorefront ? 43000 : undefined);
  assert.equal(done.payload.status, "success");
  assert.deepEqual(events.filter((event) => event.kind === "approval_required")
    .map((event) => event.payload.approval_id), [...approvals]);
  if (message === useEarlier) {
    assert(!events.some((event) => event.kind === "approval_required" && event.payload.action === "ask_human"));
  }
  return approvals.size;
}

async function startBackend() {
  const log = path.join(root, `backend-${++boot}.log`);
  const output = fs.openSync(log, "wx", 0o600);
  backend = spawn(binary, ["serve", root + "/workspace", root + "/state", "127.0.0.1:0"], {
    env: {
      HOME: root, PATH: "/usr/bin:/bin", KAGEHA_HOME: root + "/home", ...credentialFixture(root),
      KAGEHA_SERVER_TOKEN: token, KAGEHA_MODEL: "fixture",
      KAGEHA_PROVIDER_URL: `http://127.0.0.1:${model.address().port}/v1/chat/completions`,
      KAGEHA_LEGACY_SESSIONS_DIR: root + "/empty",
    },
    stdio: ["ignore", output, output],
  });
  fs.closeSync(output);
  base = await until(() => {
    const lines = fs.readFileSync(log, "utf8");
    if (backend.exitCode !== null) throw Error(lines);
    const address = lines.match(/^Rust chat service listening on (127\.0\.0\.1:\d+)$/m)?.[1];
    return address && "http://" + address;
  });
}

async function stopBackend(signal = "SIGTERM") {
  if (backend && backend.exitCode === null && backend.signalCode === null) {
    const stopped = once(backend, "exit");
    backend.kill(signal);
    await stopped;
  }
}

try {
  await new Promise((resolve) => model.listen(0, "127.0.0.1", resolve));
  fs.mkdirSync(path.join(root, "workspace"));
  await startBackend();

  const current = (await api("/api/sessions", {})).session_id;
  const earlier = (await api("/api/sessions", {})).session_id;
  preview = await upload(current, "preview.png", previewBytes);
  const oldPreview = await upload(earlier, "ivory-bowl.png", oldPreviewBytes);
  const tin = await upload(earlier, "campaign-reference-tin.png", tinBytes);
  const whisk = await upload(earlier, "campaign-reference-whisk.png", whiskBytes);
  await api("/api/permissions", { session_id: current, profile: "ask" });
  await api("/api/chat/send", {
    session_id: current, message: "This is the approved ivory bowl preview. Keep this framing.",
    client_request_id: "personal-" + randomUUID(), attachments: [preview.path],
  });

  const context = { topic: "matcha slides", objective: "Keep the approved preview and matte bowl", revision: 2,
    files: [{ path: preview.path, sha256: preview.sha256, mime: "image/png", kind: "preview" }] };
  assert.equal(await turn(current, useCurrent, context), 0);
  assert.deepEqual(currentLookup.files.map((file) => [file.scope, file.version]), [
    ["current", preview.sha256], ["past", oldPreview.sha256],
  ]);
  assert.equal(currentLookup.files[0].match, "attachment_message");
  assert.equal(currentLookup.files[1].match, "filename");
  assert.equal(currentLookup.files[0].path, preview.path);
  assert.equal(currentLookup.files[1].path, undefined);
  await assertBytes(current, currentLookup.files[0].path, previewBytes);

  assert.equal(await turn(current, useEarlier, context, async (approval, turnId) => {
    assert.equal(boot, 1, "Restart requested another approval for the same copy");
    assert.equal(approval.action, "attach_past_files");
    const turnEvents = `/api/sessions/${current}/events?turn_id=${turnId}`;
    await until(async () => (await api(turnEvents)).events.some((event) =>
      event.kind === "approval_required" && event.payload.approval_id === approval.approval_id));
    for (const file of [tin, whisk]) {
      assert(approval.detail.includes(file.filename));
      assert.equal((await request(`/api/sessions/${current}/files/${file.path}`)).status, 404);
    }
    const callsBeforeRestart = modelCalls;
    await stopBackend("SIGKILL");
    await startBackend();
    const recovered = await until(async () => {
      const state = await api(`/api/sessions/${current}`);
      const feed = await api(turnEvents);
      assert(!feed.events.some((event) => event.kind === "done"), "Restart ended the turn waiting for approval");
      return state.pending_approval;
    });
    assert.equal(recovered.approval_id, approval.approval_id);
    assert.equal(recovered.turn_id, turnId);
    assert.equal(recovered.detail, approval.detail);
    assert.equal(modelCalls, callsBeforeRestart);
    for (const file of [tin, whisk]) {
      assert.equal((await request(`/api/sessions/${current}/files/${file.path}`)).status, 404);
    }
    await assertBytes(current, preview.path, previewBytes);
  }), 1);
  assert(continuedCopy, "The model did not continue the original copy turn");
  assert.equal(batchResult.files.length, 2);
  for (const [original, bytes] of [[tin, tinBytes], [whisk, whiskBytes]]) {
    const copied = batchResult.files.find((file) => file.filename === original.filename);
    await assertBytes(current, copied.path, bytes);
  }
  await assertBytes(current, preview.path, previewBytes);

  if (useLiveStorefront) {
    assert.equal(await turn(current, useStorefront, context), 0);
    assert(publicResult?.provenance, JSON.stringify(publicResult));
    assert.equal(publicResult.provenance.product_name, photo);
    assert.equal(publicResult.provenance.product_page, storefront);
    assert.equal(publicResult.provenance.discovered_from, storefrontListing);
    assert.equal(publicResult.provenance.observed_image_url, declaredImage);
    assert.equal(publicResult.provenance.match, "schema_org_product_image");
    const response = await fetch(declaredImage, { signal: AbortSignal.timeout(15000) });
    assert.equal(response.status, 200);
    const bytes = Buffer.from(await response.arrayBuffer());
    assert.equal(publicResult.sha256, digest(bytes));
    await assertBytes(current, publicResult.path, bytes);
  }
  console.log(JSON.stringify({ current_preview: true, exact_batch: true, approvals: 1,
    approval_survived_restart: continuedCopy, live_storefront: useLiveStorefront }));
} finally {
  await stopBackend();
  model.closeAllConnections();
  model.close();
  fs.rmSync(root, { recursive: true, force: true });
}
