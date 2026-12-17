import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { SettingsDialog } from "../SettingsDialog";
import { ModelsTab } from "./ModelsTab";
import { PermissionsTab } from "./PermissionsTab";
import { McpIntegrationsTab } from "./McpIntegrationsTab";
import { RemoteHostsTab } from "./RemoteHostsTab";
import { RemoteTargetChip } from "../../chat/RemoteTargetChip";
import { ExtensionsTab } from "./ExtensionsTab";
import { useAppStore } from "../../../store/appStore";

const catalog = {
  models: ["provider/ready"], default: "provider/ready", credentials_locked: true,
  all: [{ id: "provider/ready", display_name: "Ready model", ready: true },
    { id: "provider/offline", display_name: "Offline model", ready: false }],
};
const fetchMock = vi.fn<typeof fetch>();
let calls: { path: string; body: Record<string, unknown> }[];

beforeEach(() => {
  calls = [];
  useAppStore.setState({ models: catalog, activeSessionId: "thread", selectedPersonaId: "main" });
  vi.stubGlobal("fetch", fetchMock);
  fetchMock.mockReset();
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input);
    const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
    if (init?.method && init.method !== "GET") calls.push({ path, body });
    let data: unknown = {};
    if (path === "/api/models") data = catalog;
    if (path === "/api/provider-setup") data = { connections: [{ id: "provider", ready: true }] };
    if (path.startsWith("/api/permissions")) data = { mode: "ask", scope: "ask", profile: "ask", auto_approve: false };
    if (path === "/api/mcp") data = { servers: [{ name: "server", enabled: false, revision: 2 }] };
    if (path.startsWith("/api/integrations/")) data = { connected: path.includes("calendar"), email: "user@example.com" };
    if (path === "/api/channels") data = { channels: [{ id: "telegram", name: "Telegram", status: { configured: true, connected: false } }] };
    if (path === "/api/extensions/skills") data = { skills: [{ name: "review", description: "Review work", revision: 3, archived: false }] };
    if (path === "/api/plugins") data = { plugins: [{ name: "fixture", description: "Package helpers", status: "installed", hooks: [{ event: "Stop" }], hooks_enabled: false }] };
    if (path === "/api/hooks") data = { hooks: [] };
    if (path === "/api/agents") data = { agents: [{ id: "main", name: "Kageha" }, { id: "research", name: "Researcher", description: "Search the literature" }] };
    return new Response(JSON.stringify(data), { headers: { "content-type": "application/json" } });
  });
});

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

describe("Settings dialog", () => {
  it("supports keyboard navigation, accessible tab panels, and Escape dismissal", async () => {
    const close = vi.fn();
    render(<SettingsDialog onClose={close} />);
    expect(screen.getByRole("dialog", { name: "Settings" })).toBeTruthy();
    const models = screen.getByRole("tab", { name: "Models" });
    fireEvent.keyDown(models, { key: "ArrowDown" });
    expect(screen.getByRole("tabpanel", { name: "Permissions" })).toBeTruthy();
    fireEvent.keyDown(screen.getByRole("tab", { name: "Permissions" }), { key: "End" });
    expect(screen.getByRole("tabpanel", { name: "Extensions" })).toBeTruthy();
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(close).toHaveBeenCalledOnce());
  });

  it("scopes provider loading without disabling the loaded model catalog", async () => {
    const originalFetch = fetchMock.getMockImplementation()!;
    let finishSetup!: (response: Response) => void;
    fetchMock.mockImplementation((input, init) => String(input) === "/api/provider-setup"
      ? new Promise<Response>((resolve) => { finishSetup = resolve; }) : originalFetch(input, init));
    render(<ModelsTab />);
    await waitFor(() => expect((screen.getByRole("combobox", { name: "Model" }) as HTMLButtonElement).disabled).toBe(false));
    expect(screen.getByText("Loading provider connections…")).toBeTruthy();
    expect(screen.queryByText("Loading models…")).toBeNull();
    finishSetup(new Response(JSON.stringify({ connections: [] }), { headers: { "content-type": "application/json" } }));
    await waitFor(() => expect(screen.queryByText("Loading provider connections…")).toBeNull());
  });

  it("saves the default role without changing a thread model override", async () => {
    render(<ModelsTab />);
    const combobox = await screen.findByRole("combobox", { name: "Model" });
    await waitFor(() => expect((combobox as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(combobox);
    expect((screen.getByRole("option", { name: /Offline model/ }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole("option", { name: /Ready model/ }));
    await screen.findByText("Default model saved. Applies to new runs.");
    expect(calls).toContainEqual({ path: "/api/provider-setup/roles", body: { default: "provider/ready" } });
    expect(calls.some((call) => call.path.includes("/sessions/"))).toBe(false);
  });

  it("clears saved API keys and refreshes Keychain and Codex status", async () => {
    render(<ModelsTab />);
    await screen.findByText("provider");
    fireEvent.change(screen.getByLabelText("Provider ID"), { target: { value: "provider" } });
    fireEvent.change(screen.getByLabelText("API key"), { target: { value: "test-secret" } });
    fireEvent.click(screen.getByRole("button", { name: "Save API key" }));
    await screen.findByText("API key saved.");
    expect((screen.getByLabelText("API key") as HTMLInputElement).value).toBe("");
    expect(calls).toContainEqual({ path: "/api/provider-setup/key", body: { provider: "provider", api_key: "test-secret" } });
    fireEvent.click(screen.getByRole("button", { name: "Unlock Keychain" }));
    await screen.findByText("Keychain unlock requested. Credential status refreshed.");
    fireEvent.click(screen.getByRole("button", { name: "Refresh Codex" }));
    await screen.findByText("Codex inventory refreshed.");
    expect(calls.map((call) => call.path)).toContain("/api/provider-setup/unlock");
    expect(calls.map((call) => call.path)).toContain("/api/provider-setup/codex/refresh");
  });

  it("discovers models and submits generic endpoint capabilities", async () => {
    const orig = fetchMock.getMockImplementation()!;
    fetchMock.mockImplementation(async (input, init) => String(input) === "/api/provider-setup/discover"
      ? (calls.push({ path: "/api/provider-setup/discover", body: JSON.parse(String(init?.body || "{}")) }),
        new Response(JSON.stringify({ ok: true, models: [{ id: "custom-1" }] }), { headers: { "content-type": "application/json" } }))
      : orig(input, init));
    render(<ModelsTab />);
    await screen.findByText("provider");
    fireEvent.click(screen.getByText("Add provider connection"));
    fireEvent.change(screen.getByLabelText("Provider ID"), { target: { value: "my-gw" } });
    fireEvent.change(screen.getByLabelText("API key"), { target: { value: "gw-key" } });
    fireEvent.click(screen.getByLabelText("Add a model endpoint"));
    fireEvent.change(screen.getByLabelText("Base URL"), { target: { value: "https://api.example.test/v1" } });
    fireEvent.click(screen.getByRole("button", { name: "Discover" }));
    await waitFor(() => expect((screen.getByLabelText("Model ID") as HTMLInputElement).value).toBe("custom-1"));
    fireEvent.change(screen.getByLabelText("Display name (optional)"), { target: { value: "Custom 1" } });
    fireEvent.change(screen.getByLabelText("Context window (optional)"), { target: { value: "1048576" } });
    fireEvent.click(screen.getByLabelText("Supports image input (vision)"));
    for (const tier of ["none", "low", "high", "xhigh"]) fireEvent.click(screen.getByRole("button", { name: tier }));
    fireEvent.click(screen.getByRole("button", { name: "Save connection" }));
    await screen.findByText("Provider connection saved.");
    expect(calls).toContainEqual({ path: "/api/provider-setup/discover", body: { base_url: "https://api.example.test/v1", protocol: "openai_compat", api_key: "gw-key" } });
    expect(calls).toContainEqual({
      path: "/api/provider-setup/connect",
      body: {
        provider: "my-gw", base_url: "https://api.example.test/v1", model: "custom-1", protocol: "openai_compat",
        vision: true, display_name: "Custom 1", context_window: 1048576, reasoning_efforts: ["none", "low", "high", "xhigh"], api_key: "gw-key",
      },
    });
  });

  it("requires a second explicit action for Full and uses the supported session mode", async () => {
    render(<PermissionsTab />);
    const full = screen.getByRole("button", { name: "Full" });
    await waitFor(() => expect((full as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(full);
    expect(calls).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Enable Full access" }));
    await screen.findByText("Autonomy settings saved.");
    expect(calls).toContainEqual({ path: "/api/permissions", body: { mode: "full" } });
    fireEvent.click(screen.getByRole("button", { name: "Session Routine" }));
    await waitFor(() => expect(calls).toContainEqual({ path: "/api/permissions", body: { mode: "session" } }));
    await screen.findByText("Autonomy settings saved.");
    cleanup();
    render(<SettingsDialog onClose={() => {}} />);
    fireEvent.click(screen.getByRole("tab", { name: "General" }));
    fireEvent.click(screen.getByRole("button", { name: "Light" }));
    expect(document.documentElement.getAttribute("data-theme")).toBe("light");
  });

  it("preserves MCP revisions on toggle and creates disabled servers", async () => {
    render(<McpIntegrationsTab />);
    fireEvent.click(await screen.findByRole("switch", { name: "Enable server" }));
    await screen.findByText("server enabled.");
    expect(calls).toContainEqual({ path: "/api/mcp", body: { name: "server", enabled: true, expected_revision: 2 } });
    fireEvent.click(screen.getByRole("button", { name: "Add MCP server" }));
    fireEvent.change(screen.getByLabelText("Server name"), { target: { value: "new-server" } });
    fireEvent.change(screen.getByLabelText("Server URL"), { target: { value: "https://example.com/mcp" } });
    fireEvent.click(screen.getByRole("button", { name: "Add server" }));
    await screen.findByText(/MCP server added/);
    expect(calls).toContainEqual({ path: "/api/mcp", body: { name: "new-server", transport: "http", enabled: false, url: "https://example.com/mcp" } });
    expect(screen.getByText("Configured · offline")).toBeTruthy();
  });

  it("archives skills, toggles plugin hooks, and selects a persona", async () => {
    render(<ExtensionsTab />);
    await screen.findByRole("switch", { name: "Enable skill review" });
    const filter = screen.getByRole("searchbox", { name: "Filter extensions" });
    for (const [query, visible, hidden] of [["REVIEW", "review", "Researcher"], ["helpers", "fixture", "review"], ["literature", "Researcher", "fixture"]]) {
      fireEvent.change(filter, { target: { value: query } });
      expect(screen.getByText(visible)).toBeTruthy();
      expect(screen.queryByText(hidden)).toBeNull();
    }
    fireEvent.change(filter, { target: { value: "" } });
    expect(screen.getByText("Review work").getAttribute("title")).toBe("Review work");
    fireEvent.click(screen.getByRole("switch", { name: "Enable skill review" }));
    await screen.findByText("Skill archived.");
    expect(calls).toContainEqual({ path: "/api/extensions/skills", body: { name: "review", action: "archive", expected_revision: 3 } });
    fireEvent.click(screen.getByRole("switch", { name: "Enable hooks for fixture" }));
    await screen.findByText("Plugin hooks updated.");
    expect(calls).toContainEqual({ path: "/api/plugins/hooks", body: { name: "fixture", enabled: true } });
    fireEvent.click(screen.getByRole("button", { name: "Use for next thread" }));
    expect(useAppStore.getState().selectedPersonaId).toBe("research");
  });

  it("keeps service sections usable when MCP loading fails and provides retry", async () => {
    fetchMock.mockImplementationOnce(async () => new Response(JSON.stringify({ error: "MCP unavailable" }), { status: 503, headers: { "content-type": "application/json" } }));
    render(<McpIntegrationsTab />);
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(await screen.findByText("Telegram")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("switch", { name: "Enable server" })).toBeTruthy();
  });

  it("creates a skill with its manifest and creates a persona", async () => {
    render(<ExtensionsTab />);
    await screen.findByRole("switch", { name: "Enable skill review" });
    fireEvent.click(screen.getByRole("button", { name: "Create skill" }));
    fireEvent.change(screen.getByLabelText("Skill name"), { target: { value: "weekly-review" } });
    fireEvent.change(screen.getByLabelText("When to use it"), { target: { value: "Review the week" } });
    fireEvent.change(screen.getByLabelText("Instructions"), { target: { value: "Summarize completed work." } });
    fireEvent.submit(screen.getByLabelText("Skill name").closest("form")!);
    await screen.findByText("Skill created.");
    expect(calls).toContainEqual({ path: "/api/extensions/skills", body: {
      name: "weekly-review", action: "save", expected_revision: 0,
      content: '---\nname: weekly-review\ndescription: "Review the week"\n---\n\nSummarize completed work.\n',
    } });
    fireEvent.click(screen.getByRole("button", { name: "Create persona" }));
    fireEvent.change(screen.getByLabelText("Persona ID"), { target: { value: "writer" } });
    fireEvent.change(screen.getByLabelText("Display name"), { target: { value: "Writer" } });
    fireEvent.change(screen.getByLabelText("System instructions"), { target: { value: "Write clearly." } });
    fireEvent.submit(screen.getByLabelText("Persona ID").closest("form")!);
    await screen.findByText("Persona created.");
    expect(calls).toContainEqual({ path: "/api/agents", body: { id: "writer", name: "Writer", system_prompt: "Write clearly." } });
  });

  it("installs only the explicitly reviewed plugin snapshot", async () => {
    const preview = { preview_id: "snapshot", name: "package", commit: "1234567890abcdef", source: "openai/plugins", installable: true, skills: [], hooks: [] };
    const defaultFetch = fetchMock.getMockImplementation()!;
    fetchMock.mockImplementation(async (input, init) => {
      if (String(input) === "/api/plugins/preview") {
        calls.push({ path: String(input), body: JSON.parse(String(init?.body)) as Record<string, unknown> });
        return new Response(JSON.stringify(preview), { headers: { "content-type": "application/json" } });
      }
      return defaultFetch(input, init);
    });
    render(<ExtensionsTab />);
    fireEvent.change(screen.getByLabelText("Official plugin name"), { target: { value: "package" } });
    fireEvent.click(screen.getByRole("button", { name: "Preview plugin" }));
    await screen.findByText("Review package");
    expect(calls.some((call) => call.path === "/api/plugins/install")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Install reviewed package" }));
    await screen.findByText(/Plugin installed/);
    expect(calls).toContainEqual({ path: "/api/plugins/install", body: { preview_id: "snapshot", approved_summary: preview } });
  });

  it("tests providers in batch and surfaces failure diagnostics plus multi-account creation", async () => {
    fetchMock.mockImplementation(async (input, init) => {
      const path = String(input);
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      if (init?.method && init.method !== "GET") calls.push({ path, body });
      if (path === "/api/models") {
        return new Response(
          JSON.stringify({
            models: ["openai-codex-app/gpt-6.1-sol", "zai/glm-5.3"],
            default: "openai-codex-app/gpt-6.1-sol",
            all: [
              { id: "openai-codex-app/gpt-6.1-sol", provider: "openai-codex-app", display_name: "GPT-6.1-Sol", ready: true },
              { id: "zai/glm-5.3", provider: "zai", display_name: "GLM 5.3", ready: true },
            ],
          }),
          { headers: { "content-type": "application/json" } },
        );
      }
      if (path === "/api/provider-setup") {
        return new Response(
          JSON.stringify({ connections: [{ id: "openai-codex-app", ready: true }, { id: "zai", ready: true }], named_connections: [] }),
          { headers: { "content-type": "application/json" } },
        );
      }
      if (path === "/api/provider-setup/test-providers") {
        return new Response(
          JSON.stringify({
            ok: true,
            results: [
              { ok: true, model_id: "openai-codex-app/gpt-6.1-sol", status: "ok", http_status: 200, latency_ms: 410 },
              { ok: false, model_id: "zai/glm-5.3", status: "billing_error", http_status: 402, latency_ms: 210, error: "Exhausted balance", raw_detail: "prepaid_balance_exhausted" },
            ],
          }),
          { headers: { "content-type": "application/json" } },
        );
      }
      if (path === "/api/provider-setup/connections") {
        return new Response(JSON.stringify({ ok: true, id: "newconn123" }), { headers: { "content-type": "application/json" } });
      }
      if (path === "/api/provider-setup/connections/newconn123/codex/login") {
        return new Response(JSON.stringify({ ok: true, authorization_url: "https://auth.openai.com/demo" }), { headers: { "content-type": "application/json" } });
      }
      return new Response(JSON.stringify({ ok: true }), { headers: { "content-type": "application/json" } });
    });

    render(<ModelsTab />);
    const testAll = await screen.findByRole("button", { name: /Test all providers/i });
    fireEvent.click(testAll);
    await screen.findByText("OK · 410ms");
    await screen.findByText("402 Balance");
    expect(screen.getAllByText("Exhausted balance").length).toBeGreaterThan(0);

    // Expand Codex and create a second Codex account
    fireEvent.click(screen.getAllByRole("button", { name: /Account/i })[0]);
    fireEvent.change(screen.getByLabelText("Account label"), { target: { value: "Codex Personal" } });
    fireEvent.click(screen.getByRole("button", { name: "Create & sign in" }));
    await screen.findByText(/Open sign-in/i);
    expect(calls).toContainEqual({
      path: "/api/provider-setup/connections",
      body: { provider: "openai-codex-app", label: "Codex Personal" },
    });
  });

  it("renders Image model selector for Auto, Gemini, OpenAI, and Codex and saves provider and per-provider model choices", async () => {
    const original = fetchMock.getMockImplementation()!;
    let imageGenState = {
      selected: "auto",
      models: { gemini: "gemini-nano-banana-3", "openai-images": "gpt-image-2.5-flare" },
      options: [
        { id: "auto", label: "Auto", description: "Matches active thread model.", ready: true, models: [] },
        {
          id: "gemini",
          label: "Gemini Image",
          description: "Google Nano Banana 3.0 & Gemini image models.",
          ready: true,
          model: "gemini-nano-banana-3",
          models: [
            { id: "gemini-nano-banana-3", label: "Gemini Nano Banana 3.0" },
            { id: "gemini-3.1-flash-image", label: "Gemini 3.1 Flash Image (Nano Banana 2)" },
            { id: "gemini-3-pro-image", label: "Gemini 3 Pro Image (Nano Banana Pro)" },
          ],
        },
        {
          id: "openai-images",
          label: "OpenAI Image",
          description: "OpenAI GPT Image models.",
          ready: true,
          model: "gpt-image-2.5-flare",
          models: [
            { id: "gpt-image-2.6-sunburst", label: "GPT Image 2.6 Sunburst" },
            { id: "gpt-image-2.6-flare", label: "GPT Image 2.6 Flare" },
            { id: "gpt-image-2.5-sunburst", label: "GPT Image 2.5 Sunburst" },
            { id: "gpt-image-2.5-flare", label: "GPT Image 2.5 Flare" },
            { id: "gpt-image-1", label: "GPT Image 1" },
          ],
        },
        { id: "codex-images", label: "Codex Image", description: "Codex built-in image generation.", ready: true, model: "codex-image-generation", models: [] },
      ],
    };
    fetchMock.mockImplementation(async (input, init) => {
      const path = String(input);
      const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
      if (init?.method && init.method !== "GET") calls.push({ path, body });
      if (path === "/api/provider-setup") {
        return new Response(JSON.stringify({ connections: [{ id: "provider", ready: true }], image_generation: imageGenState }), {
          headers: { "content-type": "application/json" },
        });
      }
      if (path === "/api/provider-setup/image-generation" && init?.method === "POST") {
        if (typeof body.provider === "string") imageGenState = { ...imageGenState, selected: body.provider };
        return new Response(JSON.stringify({ ok: true, image_generation: imageGenState }), {
          headers: { "content-type": "application/json" },
        });
      }
      return original(input, init);
    });

    render(<ModelsTab />);
    const codexRadio = await screen.findByRole("radio", { name: /Codex Image/ });
    expect(screen.getByRole("radio", { name: /^Auto/ }).getAttribute("aria-checked")).toBe("true");
    fireEvent.click(codexRadio);
    await waitFor(() => expect(calls).toContainEqual({ path: "/api/provider-setup/image-generation", body: { provider: "codex-images" } }));

    fireEvent.change(screen.getByLabelText("Gemini Image model"), { target: { value: "gemini-3-pro-image" } });
    await waitFor(() => expect(calls).toContainEqual({
      path: "/api/provider-setup/image-generation",
      body: { models: { gemini: "gemini-3-pro-image" } },
    }));

    fireEvent.change(screen.getByLabelText("OpenAI Image model"), { target: { value: "gpt-image-2.6-sunburst" } });
    await waitFor(() => expect(calls).toContainEqual({
      path: "/api/provider-setup/image-generation",
      body: { models: { "openai-images": "gpt-image-2.6-sunburst" } },
    }));
  });
});

it.each([[400, "Check the model ID"], [401, "Update its API key"], [403, "Check its model permissions"], [429, "Wait before testing"], [503, "Retry after its service"]])("explains HTTP %s with a remedy", async (code, remedy) => {
  const original = fetchMock.getMockImplementation()!;
  fetchMock.mockImplementation((input, init) => String(input) === "/api/models"
    ? Promise.resolve(new Response(JSON.stringify({ ...catalog, all: [{ id: "provider/ready", provider: "provider", ready: true, health: { status: "unavailable", http_status: code, detail: `HTTP ${code}` } }] }), { headers: { "content-type": "application/json" } }))
    : original(input, init));
  render(<ModelsTab />);
  await screen.findByText("Error");
  fireEvent.click(screen.getByRole("button", { name: /ready/ }));
  expect(await screen.findByText(new RegExp(String(remedy)))).toBeTruthy();
});

it("adds, fetches key, tests a remote VM, and switches chat target via RemoteTargetChip", async () => {
  const hosts: Array<Record<string, unknown>> = [];
  let activated: Record<string, unknown> | null = null;
  fetchMock.mockImplementation(async (input, init) => {
    const [url, method, body] = [String(input), init?.method || "GET", typeof init?.body === "string" ? JSON.parse(init.body) : {}];
    const ok = (v: unknown) => new Response(JSON.stringify(v), { headers: { "content-type": "application/json" } });
    if (url.startsWith("/api/remote") && method === "GET") return ok({ ok: true, hosts });
    if (url === "/api/remote/scan-key") return ok({ ok: true, host_public_key: "ssh-ed25519 AAAA", host_fingerprint: "SHA256:abc123" });
    if (url === "/api/remote/hosts" && method === "POST") { hosts.push({ id: "vm1", host_fingerprint: "SHA256:abc123", ...body }); return ok({ ok: true, hosts }); }
    if (url === "/api/remote/test") return ok({ ok: true, report: { ok: true, uname: "Linux", hostname: "u24", jobs: "available", browser: "available", desktop: "available" } });
    if (url === "/api/remote/activate") { activated = body; return ok({ ok: true, ...body }); }
    return ok({});
  });
  render(<RemoteHostsTab />);
  fireEvent.click(await screen.findByRole("button", { name: "Add remote VM" }));
  fireEvent.change(screen.getByLabelText("Name (optional)"), { target: { value: "GCP U24" } });
  fireEvent.change(screen.getByLabelText("Host or IP"), { target: { value: "10.0.0.5" } });
  fireEvent.change(screen.getByLabelText("SSH user"), { target: { value: "rakesh" } });
  fireEvent.click(screen.getByRole("button", { name: "Fetch key" }));
  expect(await screen.findByText(/SHA256:abc123/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Save VM" }));
  expect(await screen.findByText("GCP U24")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Test" }));
  expect(await screen.findByText(/Linux · u24/)).toBeTruthy();
  render(<RemoteTargetChip sessionId="s1" />);
  fireEvent.click(await screen.findByRole("button", { name: "Execution target" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: /GCP U24/ }));
  await waitFor(() => expect(activated).toEqual({ session_id: "s1", active: true, host_id: "vm1" }));
});

it("manages multiple OAuth accounts per provider (e.g. 2 Gmails), labels them, and adds another", async () => {
  const original = fetchMock.getMockImplementation()!;
  vi.stubGlobal("open", vi.fn());
  fetchMock.mockImplementation(async (input, init) => {
    const path = String(input);
    const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
    if (init?.method && init.method !== "GET") calls.push({ path, body });
    if (path === "/api/integrations/gmail" && (!init?.method || init.method === "GET")) {
      return new Response(JSON.stringify({
        connected: true, email: "personal@gmail.com", label: "Personal", revision: 4,
        accounts: [{ id: "gmail-11112222333344445555666677778888", connected: true, email: "work@company.com", revision: 7 }],
      }), { headers: { "content-type": "application/json" } });
    }
    if (path === "/api/integrations/gmail/accounts" && init?.method === "POST") {
      return new Response(JSON.stringify({ sign_in_url: "https://accounts.google.com/o/oauth2/auth", account: "gmail-new" }), { headers: { "content-type": "application/json" } });
    }
    if (path.endsWith("/label") || init?.method === "DELETE") {
      return new Response(JSON.stringify({ ok: true }), { headers: { "content-type": "application/json" } });
    }
    return original(input, init);
  });
  render(<McpIntegrationsTab />);
  expect(await screen.findByText(/2 accounts connected/)).toBeTruthy();
  expect(screen.getByText("personal@gmail.com")).toBeTruthy();
  expect(screen.getByText("work@company.com")).toBeTruthy();

  const gmailRow = screen.getByText("work@company.com").closest("div.rounded-lg") as HTMLElement;
  fireEvent.click(gmailRow.querySelector("button:nth-of-type(2)")!);
  fireEvent.change(screen.getByLabelText("Label for work@company.com"), { target: { value: "Work" } });
  fireEvent.click(screen.getByRole("button", { name: "Save label" }));
  await waitFor(() => expect(calls).toContainEqual({
    path: "/api/integrations/gmail/accounts/gmail-11112222333344445555666677778888/label",
    body: { label: "Work" },
  }));

  fireEvent.click(screen.getByRole("button", { name: /Add another Gmail account/ }));
  await waitFor(() => expect(calls).toContainEqual({ path: "/api/integrations/gmail/accounts", body: {} }));
});
