import { credentialFixture } from "./credential_fixture.mjs";
// Python-free catalog/settings + real multi-turn model/tool execution for both wire protocols.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import { spawn } from "node:child_process";
const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-model-catalog-"));
const binary =
  process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const token = "model-catalog-fixture-token-123456789";
const zaiModel = "glm-5.3-flash";
const zaiId = "zai-glm-5.3-flash";
const resources = path.join(root, "resources");
fs.mkdirSync(resources);
fs.copyFileSync(
  new URL("../../../resources/models.yaml", import.meta.url),
  path.join(resources, "models.yaml"),
);
const records = [];
let authStatus = 200, pendingAuth, holdAuth = false;
let lastCatalogState;
let child, base;
const fixture = http.createServer(async (req, res) => {
  if (req.method === "GET") {
    assert(["/v1/models", "/gateway/v1/models"].includes(req.url));
    if (req.url === "/gateway/v1/models")
      assert.equal(req.headers["anthropic-version"], "2023-06-01");
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ data: [{ id: "discovered-model" }] }));
    return;
  }
  let bytes = "";
  for await (const chunk of req) bytes += chunk;
  const body = JSON.parse(bytes);
  records.push({ url: req.url, body, headers: req.headers });
  if (body.model === "credential-probe" && req.url === "/v1/chat/completions") {
    res.setHeader("Content-Type", "application/json");
    if (holdAuth) {
      await new Promise(resolve => { pendingAuth = resolve; });
      pendingAuth = undefined;
    }
    res.statusCode = authStatus;
    res.end(JSON.stringify(authStatus === 200
      ? { choices: [{ message: { role: "assistant", content: "OK" } }] }
      : { error: { code: authStatus === 429 ? "rate_limited" : "invalid_api_key" } }));
    return;
  }
  assert(
    ["fixture-openai", "fixture-anthropic", "ui-override", zaiModel].includes(body.model),
  );
  const anthropic = req.url === "/gateway/v1/messages";
  assert(anthropic || req.url === "/v1/chat/completions");
  if (anthropic) assert.equal(req.headers["anthropic-version"], "2023-06-01");
  const result = anthropic
    ? body.messages.some(
        (m) =>
          Array.isArray(m.content) &&
          m.content.some((v) => v.type === "tool_result"),
      )
    : body.messages.some((m) => m.role === "tool");
  res.setHeader("Content-Type", "application/json");
  const latestUser = body.messages.findLast((message) => message.role === "user")?.content;
  if (body.model === zaiModel) {
    assert.equal(req.headers.authorization, "Bearer zai-fixture-key");
    assert.equal(latestUser, "Reply with OK.");
    res.end(JSON.stringify({ choices: [{ message: { role: "assistant", content: "OK" } }] }));
    return;
  }
  if (!anthropic && ["What is 7+5?", "Search the web for the fixture."].includes(latestUser)) {
    const discover = latestUser !== "What is 7+5?" && !result;
    const message = discover
      ? { role: "assistant", content: null, tool_calls: [{
          id: "discover-one", type: "function",
          function: { name: "discover_capabilities", arguments: '{"query":"write_file","kind":"tool"}' },
        }] }
      : { role: "assistant", content: result ? "Fixture research finished." : "12" };
    res.end(JSON.stringify({
      choices: [{ message }],
      usage: { prompt_tokens: 40, completion_tokens: 6, prompt_tokens_details: { cached_tokens: 0 } },
    }));
    return;
  }
  res.end(
    JSON.stringify(
      anthropic
        ? {
            role: "assistant",
            content: result
              ? [{ type: "text", text: "Read catalog evidence successfully." }]
              : [
                  {
                    type: "tool_use",
                    id: "read-one",
                    name: "read_file",
                    input: { path: "notes.txt" },
                  },
                ],
          }
        : {
            usage: {
              prompt_tokens: 40,
              completion_tokens: 6,
              prompt_tokens_details: { cached_tokens: 0 },
            },
            choices: [
              {
                message: result
                  ? {
                      role: "assistant",
                      content: "Read catalog evidence successfully.",
                    }
                  : {
                      role: "assistant",
                      content: null,
                      tool_calls: [
                        {
                          id: "read-one",
                          type: "function",
                          function: {
                            name: "read_file",
                            arguments: JSON.stringify({ path: "notes.txt" }),
                          },
                        },
                      ],
                    },
              },
            ],
          },
    ),
  );
});
await new Promise((r) => fixture.listen(0, "127.0.0.1", r));
const endpoint = `http://127.0.0.1:${fixture.address().port}`;
const catalog = path.join(root, "models.yaml");
// JSON is also YAML, keeping fixture generation independent of any YAML package.
const data = {
  providers: {
    oa: {
      protocol: "openai_compat",
      base_url: endpoint + "/v1",
    },
    an: {
      protocol: "anthropic_compat",
      base_url: endpoint + "/gateway",
    },
    missing: {
      protocol: "openai_compat",
      base_url: "https://example.invalid/v1",
      api_key_env: "MISSING_KEY",
    },
    unsupported: { protocol: "gemini", base_url: "https://example.invalid" },
  },
  models: [
    {
      id: "oa/model",
      provider: "oa",
      model: "fixture-openai",
      display_name: "Local fixture",
      context_window: 123456,
      capabilities: ["tool_calling", "vision"],
    },
    { id: "an/model", provider: "an", model: "fixture-anthropic" },
    { id: "needs-key", provider: "missing", model: "missing" },
    { id: "unsupported", provider: "unsupported", model: "unsupported" },
  ],
  roles: { default: ["needs-key", "unsupported", "oa/model"] },
};
fs.writeFileSync(catalog, JSON.stringify(data));
fs.mkdirSync(path.join(root, "workspace"));
fs.writeFileSync(
  path.join(root, "workspace/notes.txt"),
  "Catalog fixture evidence",
);
data.providers.fromfile = {
  protocol: "openai_compat",
  base_url: "https://example.invalid/v1",
  api_key_env: "CATALOG_FIXTURE_KEY",
};
data.models.push({
  id: "dotenv-model",
  provider: "fromfile",
  model: "dotenv-model",
});
fs.writeFileSync(catalog, JSON.stringify(data));
fs.writeFileSync(
  path.join(root, "model.env"),
  "CATALOG_FIXTURE_KEY=private-fixture-credential\n",
);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn) {
  const end = Date.now() + 20000;
  while (Date.now() < end) {
    const v = await fn();
    if (v) return v;
    await sleep(40);
  }
  throw Error(
    "Timed out: " +
      fs.readFileSync(path.join(root, "server.log"), "utf8") +
      "\n" +
      JSON.stringify(lastCatalogState),
  );
}
async function start(defaultCatalog = false, contextAssembly = "") {
  const log = path.join(root, "server.log");
  fs.writeFileSync(log, "");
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
        PATH: "",
        ...credentialFixture(root),
        KAGEHA_SERVER_TOKEN: token,
        ...(defaultCatalog ? {} : { KAGEHA_MODELS_FILE: catalog }),
        KAGEHA_MODEL_ENV_FILE: path.join(root, "model.env"),
        KAGEHA_HOME: path.join(root, "home"),
        KAGEHA_RESOURCE_ROOT: resources,
        KAGEHA_CONTEXT_ASSEMBLY: contextAssembly,
      },
      stdio: ["ignore", fs.openSync(log, "a"), fs.openSync(log, "a")],
    },
  );
  base = await until(() => {
    if (child.exitCode !== null) throw Error(fs.readFileSync(log, "utf8"));
    const m = fs
      .readFileSync(log, "utf8")
      .match(/listening on (127\.0\.0\.1:\d+)\n/);
    return m && "http://" + m[1];
  });
}
async function stop() {
  if (child && child.exitCode === null) {
    child.kill("SIGTERM");
    await new Promise((r) => child.once("exit", r));
  }
}
async function api(route, body, expected = 200) {
  const res = await fetch(base + route, {
    method: body ? "POST" : "GET",
    headers: {
      Authorization: "Bearer " + token,
      "Content-Type": "application/json",
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  const value = await res.json();
  assert.equal(res.status, expected, JSON.stringify(value));
  return value;
}
try {
  await start();
  const list = await api("/api/models");
  assert.equal(list.default_model, "oa/model");
  assert.equal(list.all.find((v) => v.id === "dotenv-model").ready, true);
  assert(!JSON.stringify(list).includes("private-fixture-credential"));
  assert(
    !JSON.stringify(await api("/api/provider-setup")).includes(
      "private-fixture-credential",
    ),
  );
  for (const [protocol, base_url] of [
    ["openai_compat", endpoint + "/v1"],
    ["anthropic_compat", endpoint + "/gateway"],
  ])
    assert.equal(
      (await api("/api/provider-setup/discover", { protocol, base_url }))
        .models[0].id,
      "discovered-model",
    );
  const model = list.all.find((v) => v.id === "oa/model");
  assert.equal(model.label, "Local fixture");
  assert.equal(model.context_window, 123456);
  assert(model.capabilities.includes("vision"));
  assert.equal(list.all.find((v) => v.id === "needs-key").ready, false);
  assert.equal(list.all.find((v) => v.id === "unsupported").supported, false);
  await api("/api/models/fallback", {
    enabled: false,
    providers: {},
    models: {},
  });
  for (const model_id of ["oa/model", "an/model"]) {
    const chat = (await api("/api/sessions", {})).session_id;
    await api("/api/chat/send", {
      session_id: chat,
      client_request_id: model_id.replace("/", "-"),
      message: "Read notes.txt and report the evidence",
      model: model_id,
    });
    const state = await until(async () => {
      const state = await api("/api/sessions/" + chat);
      lastCatalogState = {
        model_id,
        status: state.status,
        messages: state.messages,
        turns: state.turns,
        requests: records.length,
      };
      if (
        ["error", "failed", "blocked", "cancelled", "interrupted"].includes(
          state.status,
        )
      ) {
        throw Error(
          "Catalog turn failed: " +
            JSON.stringify({
              model_id,
              status: state.status,
              events: (await api("/api/sessions/" + chat + "/events")).events,
            }),
        );
      }
      return (
        state.messages?.some(
          (m) => m.text === "Read catalog evidence successfully.",
        ) && state
      );
    });
    assert(state.messages.some((m) => m.text.includes("Read notes.txt")));
    const events = (await api("/api/sessions/" + chat + "/events")).events;
    const timings = events.filter((event) => event.kind === "model_first_visible_output");
    assert.equal(timings.length, 1);
    assert.equal(timings[0].payload.model, model_id === "oa/model" ? "fixture-openai" : "fixture-anthropic");
    assert(Number.isSafeInteger(timings[0].payload.elapsed_ms) && timings[0].payload.elapsed_ms >= 0);
    if (model_id === "oa/model") {
      const usage = events.findLast((event) => event.kind === "request_budget").payload;
      assert.equal(usage.used_model_calls, 2);
      assert.equal(usage.reported_input_tokens, 80);
      assert.equal(usage.reported_output_tokens, 12);
      assert.equal(usage.cached_tokens, 0);
      assert.equal(usage.cache_usage_calls, 2);
      assert.equal(usage.reported_fresh_input_tokens, 80);
      assert.equal(usage.fresh_input_usage_calls, 2);
    }
  }
  assert(
    records.some(
      (r) =>
        r.url === "/gateway/v1/messages" &&
        r.body.messages.some((m) =>
          m.content?.some?.(
            (v) =>
              v.type === "tool_result" &&
              v.content.includes("Catalog fixture evidence"),
          ),
        ),
    ),
  );
  await api("/api/provider-setup/connect", {
    provider_name: "oa",
    protocol: "openai_compat",
    base_url: endpoint + "/v1",
    model: "ui-override",
    model_id: "oa/model",
  });
  await stop();
  data.models[0].model = "catalog-new";
  fs.writeFileSync(catalog, JSON.stringify(data));
  await start();
  assert.equal(
    (await api("/api/models")).all.find((v) => v.id === "oa/model").model,
    "ui-override",
  );
  await stop();
  fs.mkdirSync(path.join(root, "home"), { recursive: true });
  fs.mkdirSync(path.join(root, "workspace/.kageha"), { recursive: true });
  fs.writeFileSync(
    path.join(root, "home/models.yaml"),
    JSON.stringify({
      providers: {
        layered: { protocol: "openai_compat", base_url: endpoint + "/v1" },
      },
      models: [
        { id: "layered-fixture", provider: "layered", model: "home-model" },
      ],
    }),
  );
  fs.writeFileSync(
    path.join(root, "workspace/.kageha/models.yaml"),
    JSON.stringify({
      providers: { zai: { base_url: endpoint + "/v1" } },
      models: [
        {
          id: "layered-fixture",
          provider: "layered",
          model: "workspace-model",
          context_window: 54321,
        },
      ],
    }),
  );
  fs.appendFileSync(
    path.join(root, "model.env"),
    "GEMINI_API_KEY=gemini-fixture-key\nEXA_API_KEY=exa-fixture-key\n",
  );
  await start(true);
  const shipped = (await api("/api/models")).all;
  assert(shipped.length > 30);
  for (const retired of ["kiro", "cheapllm", "cloudflare", "reflection"]) {
    assert(!shipped.some((model) => model.provider === retired), `Retired provider ${retired} remained in shipped catalog`);
  }
  assert(!shipped.some((model) => model.id === "commandcode/reflection-beam-free"));
  const zai = shipped.find((model) => model.id === zaiId);
  assert(zai, "Missing Z.AI GLM 5.3 Flash from the shipped catalog");
  assert.equal(zai.provider, "zai");
  assert.equal(zai.label, "GLM 5.3 Flash");
  assert.equal(zai.context_window, 1000000);
  assert.equal(zai.ready, false);
  fs.appendFileSync(path.join(root, "model.env"), "ZAI_API_KEY=zai-env-fixture-key\n");
  const zaiSetup = await api("/api/provider-setup");
  assert.equal(zaiSetup.connections.find((connection) => connection.id === "zai").ready, true);
  assert(!JSON.stringify(zaiSetup).includes("zai-env-fixture-key"));
  await api("/api/provider-setup/key", { provider: "zai", api_key: "zai-fixture-key" });
  assert.equal((await api("/api/provider-setup/test", { model_id: zaiId })).message, "OK");
  for (const provider of [
    "openai",
    "anthropic",
    "commandcode",
    "zai",
    "gemini",
  ])
    assert(shipped.some((v) => v.provider === provider));
  for (const name of ["Hydrogen", "Neon", "Argon", "Carbon"]) {
    const suffix = name.toLowerCase();
    const model = shipped.find((v) => v.id === `gemini-${suffix}`);
    assert(model, `Missing Gemini 4 ${name} from the shipped catalog`);
    assert.equal(model.provider, "gemini");
    assert.equal(model.model, `gemini-4-${suffix}`);
    assert.equal(model.label, `Gemini 4 ${name}`);
    assert.equal(model.protocol, "openai_compat");
    assert.equal(model.supported, true);
    assert.equal(model.ready, true);
    assert.equal(model.native_search, "gemini");
    assert.equal(model.context_window, 1048576);
    assert(model.capabilities.includes("tool_calling"));
  }
  const search = (await api("/api/provider-setup/search")).search;
  assert.equal(search.options.find((option) => option.id === "exa").ready, true);
  assert.equal(search.options.find((option) => option.id === "brave").ready, false);
  assert.equal((await api("/api/provider-setup/search", {backend: "ddg"})).search.configured, "ddg");
  assert.equal((await api("/api/provider-setup/search")).search.configured, "ddg");
  assert.equal(
    shipped.find((v) => v.id === "layered-fixture").model,
    "workspace-model",
  );
  await stop();
  await start(false, "stable");
  const runHarness = async (id, message, harness_mode) => {
    const chat = (await api("/api/sessions", {})).session_id;
    return api("/api/chat/send", {
      session_id: chat, client_request_id: id, message,
      model: "oa/model", harness_mode, capability_preferences: { web_search: "auto" },
    });
  };
  const toolNames = (record) => (record.body.tools || []).map((tool) => tool.function.name);
  const measureHarness = async (mode) => {
    const checkpoint = records.length;
    assert.equal((await runHarness("measure-" + mode, "What is 7+5?", mode)).message, "12");
    const initial = records[checkpoint];
    return {
      tools: toolNames(initial),
      system_bytes: Buffer.byteLength(JSON.stringify(initial.body.messages.filter((message) => message.role === "system"))),
    };
  };
  const lean = await measureHarness("lean");
  const guided = await measureHarness("guided");
  assert(lean.tools.length < guided.tools.length, "lean mode should expose fewer tools than guided");
  assert(lean.system_bytes < guided.system_bytes, "lean mode should have a smaller system prompt than guided");
  assert(lean.tools.includes("discover_capabilities"));

  const register = (id) => api("/api/provider-setup/connect", {
    provider: "probe-provider", base_url: endpoint + "/v1", model_id: id,
    model: "credential-probe", api_key: "first-probe-key",
  });
  await register("credential-probe-primary");
  await register("credential-probe-other");
  const testModel = (expected = 200) => api("/api/provider-setup/test", { model_id: "credential-probe-primary" }, expected);
  const readProbe = async (path = "/api/models", id = "credential-probe-primary") => {
    const value = await api(path);
    return (path === "/api/models" ? value.all : value.models).find(model => model.id === id);
  };
  authStatus = 429;
  await testModel(502);
  assert.equal((await readProbe()).ready, true, "rate limits should not invalidate the credential");
  authStatus = 401;
  await testModel(502);
  assert.equal((await readProbe()).ready, false);
  assert.equal((await readProbe("/api/provider-setup")).connection_issue, "authentication");
  assert.equal((await readProbe("/api/models", "credential-probe-other")).ready, true);

  async function verifyOrderedChain(head, request) {
    const session = (await api("/api/sessions", {})).session_id;
    const { turn_id: turn } = await api("/api/chat/stream", {
      session_id: session, client_request_id: request, message: "What is 7+5?", event_stream: "session",
      model: head, model_roles: { executor: [head, "oa/model"] },
    });
    const events = await until(async () => {
      const page = await api(`/api/sessions/${session}/events?turn_id=${turn}`);
      return page.events.some(event => event.kind === "done") && page.events;
    });
    const fallback = events.find(event => event.kind === "model_fallback" && event.payload.from === head);
    assert.equal(fallback?.payload.cause, "unavailable");
    assert.equal(fallback?.payload.to, "ui-override");
    const saved = await api(`/api/sessions/${session}/turns/${turn}`);
    assert.equal(saved.status, "completed");
    assert.equal(saved.response, "12");
  }
  const requestsBeforeChain = records.length;
  await verifyOrderedChain("credential-probe-primary", "rejected-head-chain");
  assert(records.slice(requestsBeforeChain).every(record => record.body.model !== "credential-probe"));
  await verifyOrderedChain("needs-key", "missing-key-head-chain");
  const blockedSession = (await api("/api/sessions", {})).session_id;
  const blocked = await api("/api/chat/stream", {
    session_id:blockedSession, client_request_id:"no-available-chain", message:"Do not start an unavailable chain.",
    model:"credential-probe-primary", model_roles:{executor:["credential-probe-primary","needs-key"]}, event_stream:"session",
  }, 400);
  assert.match(blocked.error, /rejected this model’s credentials/);

  await stop();
  await start();
  assert.equal((await readProbe()).connection_issue, "authentication", "retain the same credential rejection across restart");
  authStatus = 200;
  await testModel();
  assert.equal((await readProbe()).ready, true);
  authStatus = 403;
  holdAuth = true;
  const stale = testModel(502);
  try {
    await until(() => pendingAuth);
    await api("/api/provider-setup/key", { provider: "probe-provider", api_key: "replacement-probe-key" });
  } finally {
    holdAuth = false;
    pendingAuth?.();
  }
  await stale;
  const replaced = await readProbe();
  assert.equal(replaced.ready, true, "a delayed rejection must not mark the replacement key unavailable");
  assert.equal(replaced.connection_issue, undefined);
  assert(!JSON.stringify(await api("/api/provider-setup")).includes("replacement-probe-key"));
  console.log(
    JSON.stringify({
      ok: true,
      protocols: 2,
      python: false,
      catalog: true,
      override_preserved: true,
      credential_checks: true,
      ordered_models_reach_the_available_provider: true,
      requests: records.length,
      research_baseline: { system_bytes: baseline.system_bytes, tools: baseline.tools.length },
      research_prompt_only: { system_bytes: promptOnly.system_bytes, tools: promptOnly.tools.length },
      research_tools_only: { system_bytes: toolsOnly.system_bytes, tools: toolsOnly.tools.length },
    }),
  );
} finally {
  await stop();
  await new Promise((r) => fixture.close(r));
  fs.rmSync(root, { recursive: true, force: true });
}
