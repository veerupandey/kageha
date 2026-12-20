import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { cleanup, render } from "@testing-library/react";
import { MeterChip } from "../components/chat/MeterChip";
import { useAppStore } from "./appStore";
import { api, ApiError } from "../lib/api";
import type { SessionDetail } from "../lib/types";
import { deferred } from "../testHelpers";

const detail = (session_id: string, model_override: string | null = null, turn?: string): SessionDetail => ({
  session_id, model_override, persona_id: `persona-${session_id}`, updated_at: 0, messages: [],
  active_turn: turn ? { turn_id: turn } : null,
});


async function openStream(session: SessionDetail) {
  vi.spyOn(api, "getSession").mockResolvedValue(session);
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(new ReadableStream<Uint8Array>({ start: (sink) => { controller = sink; } }))));
  const frame = (type: string, payload: unknown) => controller.enqueue(new TextEncoder().encode(`event: ${type}\ndata: ${JSON.stringify(payload)}\n\n`));
  await useAppStore.getState().openSession(session.session_id);
  frame("snapshot", { sequence: 4, live: session, workers: [] });
  return async (events: Array<Record<string, unknown> & { sequence: number }>) => {
    frame("update", { events });
    await vi.waitFor(() => expect(useAppStore.getState().runsById[session.session_id]?.cursor).toBe(events.at(-1)?.sequence));
  };
}

describe("appStore", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    localStorage.clear();
    vi.spyOn(api, "getSessionPreview").mockResolvedValue({ preview: null });
    vi.spyOn(api, "getSessionEvents").mockResolvedValue({ events: [] });
    vi.spyOn(api, "getSessionState").mockResolvedValue({});
    vi.spyOn(api, "getPermissions").mockResolvedValue({ profile: "ask", scope: "ask", mode: "ask", auto_approve: false });
    useAppStore.setState({
      booted: false, bootError: null,
      sessionsById: {}, sessionOrder: [], detailsById: {},
      runsById: {}, meterBySession: {}, uiCommandSeqBySession: {}, previewBySession: {},
      stageTabs: [], inspectorOpen: false, selectedFilePath: null, selectedFileLine: null,
      activeSessionId: null, toasts: [],
    });
  });

  afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

  it("refreshes the closed session and sidebar after lifecycle completion", async () => {
    const emit = await openStream(detail("closed"));
    const closed = { ...detail("closed"), lifecycle_status: "closed", archived: true };
    vi.mocked(api.getSession).mockResolvedValue(closed);
    vi.spyOn(api, "listSessions").mockResolvedValue({ sessions: [closed] });
    await emit([{ sequence: 5, kind: "session_close_finished", turn_id: "close-turn", payload: {} }]);
    await vi.waitFor(() => {
      expect(useAppStore.getState().detailsById.closed.lifecycle_status).toBe("closed");
      expect(useAppStore.getState().sessionsById.closed.archived).toBe(true);
    });
  });

  it.each(["done", "error"])("keeps %s failure evidence through optimistic reconciliation", async (kind) => {
    const emit = await openStream(detail("failure", null, "failed-turn"));
    vi.mocked(api.getSession).mockResolvedValue({ ...detail("failure"), messages: [
      { role: "assistant", turn_id: "failed-turn", text: "", result_status: "failed" },
    ] });
    await emit([{ sequence: 5, kind, turn_id: "failed-turn", payload: {
      status: "failed", failure_code: "provider_throttled", failure_detail: "Rate limit reached",
    } }]);
    await vi.waitFor(() => expect(useAppStore.getState().detailsById.failure.messages[0]).toMatchObject({
      failure_code: "provider_throttled", failure_detail: "Rate limit reached", result_status: "failed",
    }));
    expect(useAppStore.getState().runsById.failure.status).toBe("idle");
  });

  it("refetches cached previews on stream snapshots and preview commands, including removal", async () => {
    const old = { token: "old", mode: "static", url: "/p/old/" };
    const latest = { token: "new", mode: "static", url: "/p/new/" };
    useAppStore.setState({ previewBySession: { preview: old } });
    vi.mocked(api.getSessionPreview).mockResolvedValue({ preview: latest });
    const emit = await openStream(detail("preview", null, "turn"));
    await vi.waitFor(() => expect(useAppStore.getState().previewBySession.preview).toEqual(latest));
    const calls = vi.mocked(api.getSessionPreview).mock.calls.length;
    await emit([{ sequence: 5, kind: "ui_command", turn_id: "turn", payload: { action: "open", surface: "preview", preview: old } }]);
    await vi.waitFor(() => expect(useAppStore.getState().previewBySession.preview).toEqual(latest));
    expect(api.getSessionPreview).toHaveBeenCalledTimes(calls + 1);
    vi.mocked(api.getSessionPreview).mockResolvedValue({ preview: null });
    await useAppStore.getState().loadSessionPreview("preview");
    expect(useAppStore.getState().previewBySession.preview).toBeNull();
  });

  it("boots via a single /api/bootstrap request and restores server panel history", async () => {
    vi.mocked(api.getSessionEvents).mockResolvedValue({ events: [
      { sequence: 1, kind: "canvas_card", payload: {} },
      { sequence: 2, kind: "ui_command", payload: { action: "open", path: "README.md", line: 10 } },
    ] });
    const bootSpy = vi.spyOn(api, "bootstrap").mockResolvedValue({
      event_seq: 12,
      meta: { brand: "Kageha", runtime: "rust" },
      slash_catalog: { commands: [{ id: "plan", label: "/plan" }] },
      permissions: { mode: "auto", scope: "full", profile: "full", auto_approve: true },
      models: { models: ["m1"], all: [{ id: "m1", ready: true }], default: "m1" },
      agents: [{ id: "main", name: "Kageha" }],
      teams: [],
      projects: [],
      sessions: { sessions: [{ session_id: "s1", title: "Alpha", updated_at: 1700000000 }] },
      notifications: [],
      work_inbox: { attention: [], recent: [] },
      active_session: {
        ...detail("s1"), title: "Alpha",
        messages: [
          { role: "user", text: "Hi" },
          { role: "assistant", text: "Worker results", job_reply_id: "job-1" },
        ],
      },
    });
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new DOMException("abort", "AbortError")));

    await useAppStore.getState().boot();

    expect(bootSpy).toHaveBeenCalledTimes(1);
    const state = useAppStore.getState();
    expect(state).toMatchObject({ booted: true, activeSessionId: "s1", sessionOrder: ["s1"], selectedModel: null });
    expect(state.detailsById.s1.messages[1].job_reply_id).toBe("job-1");
    expect(state).toMatchObject({ stageTabs: ["canvas", "files"], inspectorTab: "files", selectedFileLine: 10, toasts: [] });
  });

  it("discards a late session open and a late admission after navigation", async () => {
    const slow = deferred<SessionDetail>();
    const admission = deferred<{ session_id: string; turn_id: string; after_sequence: number }>();
    const getSession = vi.spyOn(api, "getSession").mockImplementation(async (sid) =>
      sid === "slow" ? slow.promise : detail(sid, `model-${sid}`));
    const startTurn = vi.spyOn(api, "startTurn").mockReturnValue(admission.promise);
    const fetch = vi.fn().mockRejectedValue(new DOMException("abort", "AbortError"));
    vi.stubGlobal("fetch", fetch);

    const store = useAppStore.getState();
    const opening = store.openSession("slow");
    await vi.waitFor(() => expect(getSession).toHaveBeenCalledWith("slow"));
    await store.openSession("a");
    slow.resolve(detail("slow", "old-model"));
    await opening;
    expect(useAppStore.getState().selectedModel).toBe("model-a");
    expect(useAppStore.getState().selectedPersonaId).toBe("persona-a");

    const sending = store.sendMessage("Send from A");
    await vi.waitFor(() => expect(startTurn).toHaveBeenCalled());
    await store.openSession("b");
    admission.resolve({ session_id: "a", turn_id: "late-turn", after_sequence: 10 });
    expect(await sending).toBe(true);
    expect(useAppStore.getState()).toMatchObject({ activeSessionId: "b", selectedModel: "model-b", selectedPersonaId: "persona-b" });
    expect(fetch.mock.calls.map(([url]) => url)).toEqual([
      expect.stringContaining("/sessions/a/live/stream"),
      expect.stringContaining("/sessions/b/live/stream"),
    ]);
  });

  it("keeps Canvas closed through a rejected tool call and focuses it on an update", async () => {
    useAppStore.setState({ inspectorOpen: false, inspectorTab: "files", stageTabs: [] });
    const emit = await openStream(detail("replay", null, "new-turn"));
    await emit([
      { sequence: 5, kind: "tool_card", turn_id: "new-turn", payload: { id: "canvas-call", name: "canvas", status: "running" } },
    ]);
    expect(useAppStore.getState()).toMatchObject({ inspectorOpen: false, inspectorTab: "files", stageTabs: [] });
    await emit([
      { sequence: 6, kind: "tool_card", turn_id: "new-turn", payload: { id: "canvas-call", name: "canvas", status: "error" } },
    ]);
    expect(useAppStore.getState()).toMatchObject({ inspectorOpen: false, inspectorTab: "files", stageTabs: [] });
    await emit([
      { sequence: 7, kind: "stream_item", turn_id: "new-turn", payload: { channel: "text", state: "delta", text: "New turn output" } },
      { sequence: 8, kind: "done", turn_id: "old-turn", payload: { status: "success" } },
      { sequence: 9, kind: "canvas_card", turn_id: "new-turn", payload: { focus: "chart", changed: ["chart", "table"] } },
    ]);
    await vi.waitFor(() => expect(useAppStore.getState().runsById.replay?.liveText).toBe("New turn output"));
    expect(useAppStore.getState()).toMatchObject({
      inspectorOpen: true, inspectorTab: "canvas", selectedCanvasCardId: "chart",
      changedCanvasCardIds: ["chart", "table"],
      runsById: { replay: { turnId: "new-turn", status: "streaming" } },
    });
    expect(api.getSession).toHaveBeenCalledOnce();
    const tool = (sequence: number, turn_id = "new-turn") => ({ sequence, turn_id, kind: "tool_card", payload: { id: `browser-${sequence}`, name: "browser", status: "running" } });
    const store = useAppStore.getState();
    store.applyUiCommand({ action: "open", surface: "files", path: "README.md" }, "new-turn");
    await emit([tool(10)]);
    expect(useAppStore.getState().inspectorTab).toBe("files");
    store.openStageTab("canvas");
    await emit([tool(11)]);
    expect(useAppStore.getState().inspectorTab).toBe("canvas");
    store.applyUiCommand({ action: "focus", surface: "files" }, "new-turn");
    await emit([tool(12)]);
    expect(useAppStore.getState().inspectorTab).toBe("files");
    useAppStore.setState((s) => ({ runsById: { ...s.runsById, replay: { ...s.runsById.replay, status: "idle", turnId: null } } }));
    await emit([tool(13, "next-turn")]);
    expect(useAppStore.getState().inspectorTab).toBe("live");
    vi.mocked(api.getSessionState).mockResolvedValue({ open_handoffs: [{ id: "handoff", state: "waiting" }] });
    await emit([
      { sequence: 14, kind: "request_budget", turn_id: "next-turn", payload: { used_model_calls: 2, reported_input_tokens: 1200 } },
      { sequence: 15, kind: "browser_manual_handoff", turn_id: "next-turn", payload: { kind: "login" } },
      { sequence: 16, kind: "disk_low", turn_id: "next-turn", payload: { detail: "Storage nearly full" } },
      { sequence: 17, kind: "disk_low", turn_id: "next-turn", payload: {} },
      { sequence: 18, kind: "ui_command", turn_id: "next-turn", payload: { action: "focus", surface: "files", path: "README.md", line: 5 } },
    ]);
    expect(useAppStore.getState().uiCommandSeqBySession.replay).toBe(18);
    expect(useAppStore.getState()).toMatchObject({ inspectorTab: "files", selectedFileLine: 5, meterBySession: { replay: { modelCalls: 2, inputTokens: 1200 } }, runsById: { replay: { browserHandoff: { id: "handoff" } } } });
    expect(useAppStore.getState().toasts.filter((toast) => toast.title === "Disk space low")).toHaveLength(1);
  });

  it("restores per-session tabs, file line, preview, width and UI cursor without reopening a closed panel", async () => {
    vi.spyOn(api, "getSession").mockResolvedValue(detail("saved"));
    vi.mocked(api.getSessionState).mockResolvedValue({ live_surface: "docker" });
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new DOMException("abort", "AbortError")));
    const store = useAppStore.getState();
    await store.openSession("saved");
    store.applyUiCommand({ action: "open", surface: "canvas" });
    const preview = { token: "p", mode: "static", url: "/preview/p" };
    vi.mocked(api.getSessionPreview).mockResolvedValue({ preview });
    store.applyUiCommand({ action: "open", surface: "preview", preview });
    store.openFileInInspector("README.md", 42);
    store.setInspectorWidth(680);
    store.setInspectorOpen(false);
    useAppStore.setState({ uiCommandSeqBySession: { saved: 17 } });
    const saved = localStorage.getItem("kageha.panel.v1:saved");
    expect(saved).toBeTruthy();
    useAppStore.setState({ activeSessionId: null, stageTabs: [], selectedFilePath: null, selectedFileLine: null, previewBySession: {}, uiCommandSeqBySession: {}, inspectorWidth: 440 });
    await store.openSession("saved");
    expect(useAppStore.getState()).toMatchObject({ inspectorOpen: false, inspectorTab: "files", inspectorWidth: 680, stageTabs: ["canvas", "preview", "files"], selectedFilePath: "README.md", selectedFileLine: 42, previewBySession: { saved: preview }, uiCommandSeqBySession: { saved: 17 } });
    store.setInspectorOpen(true);
    expect(useAppStore.getState().inspectorTab).toBe("files");
    store.applyUiCommand({ action: "toast", message: "Ready", sidebar: "open", panel_size: "compact" });
    expect(useAppStore.getState()).toMatchObject({ sidebarOpen: true, inspectorWidth: 380, inspectorMode: "default" });
    store.applyUiCommand({ action: "close", surface: "preview", panel_size: "wide" });
    expect(useAppStore.getState()).toMatchObject({ agentActiveSurface: null, inspectorMode: "wide" });
  });

  it.each([[undefined, undefined], [0, "$0.00"], [0.001, "<$0.01"], [0.12, "$0.12"], [Number.NaN, undefined], [Number.POSITIVE_INFINITY, undefined]] as const)("hydrates the meter from budget-only history with cost %s", async (cost, label) => {
    const history = deferred<Awaited<ReturnType<typeof api.getSessionEvents>>>();
    vi.spyOn(api, "getSessionEvents").mockReturnValue(history.promise);
    const loading = useAppStore.getState().loadSessionTraces("meter-history");
    history.resolve({ events: [{ sequence: 10, kind: "request_budget", turn_id: "t", payload: { used_model_calls: 6, max_model_calls: 20, reported_input_tokens: 120000, reported_output_tokens: 3100, cached_tokens: 9000, last_call_input_tokens: 42000, cost_usd: cost, active_duration_ms: 5000 } }] });
    await loading;
    expect(useAppStore.getState().meterBySession["meter-history"]).toMatchObject({ turnId: "t", modelCalls: 6, maxModelCalls: 20, inputTokens: 120000, outputTokens: 3100, cachedTokens: 9000, contextTokens: 42000, costUsd: Number.isFinite(cost) ? cost : undefined, activeMs: 5000 });
    const chip = render(createElement(MeterChip, { sessionId: "meter-history" })).container.firstElementChild;
    if (label) {
      expect(chip?.getAttribute("title")).toContain(`Cost: ${label}`);
      expect(chip?.textContent).toContain(label);
    } else expect(chip?.getAttribute("title")).not.toContain("Cost:");
  });

  it.each([undefined, "panel", "files", "canvas", "late-canvas"])("restores clean-client history with a final %s close and no toast replay", async (close) => {
    const preview = { token: "p", mode: "static", url: "/preview/p" };
    vi.mocked(api.getSessionPreview).mockResolvedValue({ preview });
    const events = [
      ...(close === "late-canvas" ? [] : [{ sequence: 1, kind: "canvas_card", turn_id: "older", payload: { focus: "chart" } }]),
      { sequence: 2, kind: "ui_command", turn_id: "older", payload: { action: "open", preview } },
      { sequence: 3, kind: "ui_command", turn_id: "older", payload: { action: "close", surface: "preview" } },
      { sequence: 4, kind: "ui_command", turn_id: "file-turn", payload: { action: "focus", path: "README.md", line: 10 } },
      ...(close === "late-canvas" ? [{ sequence: 5, kind: "canvas_card", turn_id: "file-turn", payload: { focus: "chart" } }] : []),
      { sequence: 6, kind: "ui_command", turn_id: "file-turn", payload: { action: "toast", message: "Done" } },
      ...((close && close !== "late-canvas") ? [{ sequence: 7, kind: "ui_command", turn_id: "file-turn", payload: { action: "close", ...(close !== "panel" ? { surface: close } : {}) } }] : []),
      ...(close === "canvas" ? [{ sequence: 8, kind: "canvas_card", turn_id: "later", payload: { focus: "closed" } }] : []),
    ];
    vi.mocked(api.getSessionEvents).mockResolvedValueOnce({ events: events.slice(0, 2), has_more: true, next_after: 2 }).mockResolvedValue({ events: events.slice(2) });
    const emit = await openStream({ ...detail("clean"), turns: ["older", "file-turn", "chat-only"].map((turn_id) => ({ turn_id, status: "completed" })) });
    await emit(events);
    expect(useAppStore.getState()).toMatchObject({
      stageTabs: close === "canvas" ? ["files"] : close === "files" ? ["canvas"] : close === "late-canvas" ? ["files", "canvas"] : ["canvas", "files"], inspectorOpen: close !== "panel",
      inspectorTab: close === "files" ? "canvas" : "files", selectedFilePath: "README.md", selectedFileLine: 10,
      selectedCanvasCardId: "chart", previewBySession: { clean: preview }, toasts: [],
    });
    expect(api.getSessionEvents).toHaveBeenNthCalledWith(2, "clean", 2, 500);
  });

  it("keeps a local close made while server history is loading", async () => {
    const history = deferred<Awaited<ReturnType<typeof api.getSessionEvents>>>();
    vi.mocked(api.getSessionEvents).mockReturnValue(history.promise);
    vi.spyOn(api, "getSession").mockImplementation(async (sid) => detail(sid));
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new DOMException("abort", "AbortError")));
    const store = useAppStore.getState();
    const opening = store.openSession("local-close");
    await vi.waitFor(() => expect(api.getSessionEvents).toHaveBeenCalled());
    store.openFileInInspector("local.md");
    store.closeStageTab("files");
    history.resolve({ events: [{ sequence: 1, kind: "ui_command", payload: { action: "open", surface: "canvas" } }] });
    await opening;
    expect(useAppStore.getState()).toMatchObject({ stageTabs: [], inspectorOpen: false, selectedFilePath: "local.md", toasts: [] });
    await store.openSession("elsewhere");
    await store.openSession("local-close");
    expect(useAppStore.getState()).toMatchObject({ stageTabs: [], inspectorOpen: false, selectedFilePath: "local.md" });
  });

  it("toggles dark/light theme and updates document attribute", () => {
    useAppStore.getState().setTheme("dark");
    expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
    useAppStore.getState().toggleTheme();
    expect(useAppStore.getState().theme).toBe("light");
    expect(document.documentElement.getAttribute("data-theme")).toBe("light");
  });

  it("persists reasoning effort optimistically, clears incompatible effort on model switch, and sends it on startTurn", async () => {
    const setEffortSpy = vi.spyOn(api, "setSessionReasoningEffort").mockResolvedValue({
      model_override: "claude-opus",
      reasoning_effort: "max",
    });
    const setModelSpy = vi.spyOn(api, "setSessionModel").mockResolvedValue({
      model_override: "gpt-6.1-terra",
      reasoning_effort: null,
    });
    const startTurnSpy = vi.spyOn(api, "startTurn").mockResolvedValue({
      session_id: "s-eff",
      turn_id: "t-1",
    });
    useAppStore.setState({
      activeSessionId: "s-eff",
      selectedModel: "claude-opus",
      selectedReasoningEffort: null,
      sessionsById: { "s-eff": { session_id: "s-eff", updated_at: 1, model_override: "claude-opus", reasoning_effort: null } },
      detailsById: { "s-eff": { ...detail("s-eff"), model_override: "claude-opus", reasoning_effort: null } },
      models: {
        models: [],
        default: "claude-opus",
        all: [
          { id: "claude-opus", provider: "anthropic", request_capabilities: { reasoning_efforts: ["low", "medium", "high", "max"] } },
          { id: "gpt-6.1-terra", provider: "openai", request_capabilities: { reasoning_efforts: ["none", "low", "medium", "high", "xhigh"] } },
        ],
      },
    });

    await useAppStore.getState().setSessionReasoningEffort("max");
    expect(setEffortSpy).toHaveBeenCalledWith("s-eff", "max");
    expect(useAppStore.getState().selectedReasoningEffort).toBe("max");
    expect(useAppStore.getState().detailsById["s-eff"].reasoning_effort).toBe("max");

    // Sending a turn forwards the selected reasoning effort.
    await useAppStore.getState().sendMessage("solve this", { sessionId: "s-eff" });
    expect(startTurnSpy).toHaveBeenCalledWith(expect.objectContaining({
      session_id: "s-eff",
      model: "claude-opus",
      reasoning_effort: "max",
    }));

    // Switching to OpenAI (which does not support "max") clears effort to null.
    await useAppStore.getState().setSessionModel("gpt-6.1-terra");
    expect(setModelSpy).toHaveBeenCalledWith("s-eff", "gpt-6.1-terra");
    expect(useAppStore.getState().selectedModel).toBe("gpt-6.1-terra");
    expect(useAppStore.getState().selectedReasoningEffort).toBeNull();
  });

  it("archives pre-tool narration into timeline without stacking liveText, preserves computerHandoff across done, and reconstructs timeline on reload", async () => {
    const emit = await openStream(detail("timeline-s", null, "t-multi"));
    await emit([
      { sequence: 5, kind: "stream_item", turn_id: "t-multi", payload: { item_id: "i1", channel: "text", state: "delta", offset: 0, text: "Mounting failed. Trying extraction." } },
      { sequence: 6, kind: "assistant_progress", turn_id: "t-multi", label: "Working…", payload: { origin: "model", step: 1, text: "Mounting failed. Trying extraction." } },
      { sequence: 7, kind: "tool_card", turn_id: "t-multi", payload: { id: "call-1", name: "shell", status: "done", args_preview: '{"command":"7z x app.dmg"}' } },
      { sequence: 8, kind: "stream_item", turn_id: "t-multi", payload: { item_id: "i2", channel: "text", state: "delta", offset: 0, text: "Launching app on desktop." } },
      { sequence: 9, kind: "tool_card", turn_id: "t-multi", payload: { id: "call-2", name: "computer_launch_app", status: "failed", result_preview: '{"error_code":"computer_control_paused","message":"User holds control"}' } },
      { sequence: 10, kind: "computer_manual_handoff", turn_id: "t-multi", payload: { state: "waiting", reason: "User holds control" } },
      { sequence: 11, kind: "stream_item", turn_id: "t-multi", payload: { item_id: "i3", channel: "text", state: "delta", offset: 0, text: "Please hand back control." } },
    ]);

    const liveRun = useAppStore.getState().runsById["timeline-s"];
    expect(liveRun?.liveText).toBe("Please hand back control.");
    expect(liveRun?.timeline).toEqual([
      { kind: "note", id: "note-0-1", text: "Mounting failed. Trying extraction.", step: 1 },
      { kind: "tool", id: "call-1" },
      { kind: "note", id: "note-2-live", text: "Launching app on desktop.", step: undefined },
      { kind: "tool", id: "call-2" },
    ]);
    expect(liveRun?.computerHandoff).toMatchObject({ state: "waiting", reason: "User holds control" });

    vi.mocked(api.getSession).mockResolvedValue({
      ...detail("timeline-s"),
      messages: [{ role: "assistant", turn_id: "t-multi", text: "Please hand back control.", result_status: "completed" }],
    });
    await emit([
      { sequence: 12, kind: "done", turn_id: "t-multi", payload: { status: "completed", message: "Please hand back control." } },
    ]);

    const committed = useAppStore.getState().tracesBySession["timeline-s"]?.["t-multi"];
    expect(committed?.timeline).toHaveLength(4);
    // Computer handoff stays visible after done so the user can click Hand back & continue.
    expect(useAppStore.getState().runsById["timeline-s"]?.computerHandoff).toMatchObject({ state: "waiting" });

    // Reconstructing traces from persisted events preserves interleaved note + tool order.
    vi.mocked(api.getSessionEvents).mockResolvedValue({
      events: [
        { sequence: 1, kind: "assistant_progress", turn_id: "t-hist", payload: { origin: "model", step: 1, text: "Step one note." } },
        { sequence: 2, kind: "tool_card", turn_id: "t-hist", payload: { id: "c-hist", name: "shell", status: "done" } },
        { sequence: 3, kind: "assistant_progress", turn_id: "t-hist", payload: { origin: "local", text: "👀" } },
      ],
    });
    await useAppStore.getState().loadSessionTraces("hist-s");
    expect(useAppStore.getState().tracesBySession["hist-s"]?.["t-hist"]?.timeline).toEqual([
      { kind: "note", id: "note-0-1", text: "Step one note.", step: 1 },
      { kind: "tool", id: "c-hist" },
    ]);
  });

  it("separates consecutive OpenAI-compatible reasoning items cleanly instead of gluing sentences", async () => {
    const emit = await openStream(detail("reason-s", null, "t-reason"));
    await emit([
      { sequence: 2, kind: "stream_item", turn_id: "t-reason", payload: { item_id: "r-1", channel: "reasoning", state: "delta", offset: 0, text: "Inspecting outputs." } },
      { sequence: 3, kind: "stream_item", turn_id: "t-reason", payload: { item_id: "r-1", channel: "reasoning", state: "completed", text: "Inspecting outputs." } },
      { sequence: 4, kind: "stream_item", turn_id: "t-reason", payload: { item_id: "r-2", channel: "reasoning", state: "delta", offset: 0, text: "Writing summary report." } },
    ]);
    expect(useAppStore.getState().runsById["reason-s"]?.liveThinking).toBe("Inspecting outputs.\n\nWriting summary report.");
  });

  it("uses the whole turn budget across history pages instead of the checklist tool interval", async () => {
    vi.mocked(api.getSessionEvents).mockResolvedValueOnce({ events: [
      { sequence: 1, kind: "request_budget", turn_id: "t", payload: { active_duration_ms: 2716 } },
      { sequence: 2, kind: "tool_card", turn_id: "t", payload: { id: "plan", name: "task_plan", status: "done", started_at: 10, finished_at: 15 } },
    ], has_more: true, next_after: 2 }).mockResolvedValueOnce({ events: [
      { sequence: 3, kind: "request_budget", turn_id: "t", payload: { active_duration_ms: 21693 } },
      { sequence: 4, kind: "request_budget", turn_id: "other", payload: { active_duration_ms: 700 } },
    ] });
    await useAppStore.getState().loadSessionTraces("timer");
    expect(useAppStore.getState().tracesBySession.timer.t.durationSec).toBe(21.693);
  });

  it("records AnsweredQuestionGroup without injecting synthetic chat bubbles", async () => {
    const summary = { id: "q1", turn_id: "t-q", items: [{ question: "Release?", answer: "After checks", write_in: false }] };
    const emit = await openStream({ ...detail("q-sess", null, "t-q"), messages: [{ role: "user", text: "Release", turn_id: "t-q" }] });
    await emit([{ sequence: 5, kind: "approval_required", turn_id: "t-q", payload: { approval_id: "q1", action: "ask_human", detail: "Options", nonblocking: false } }]);
    vi.spyOn(api, "answerQuestion").mockResolvedValueOnce({ ok: true, resumed_live: true, turn_id: "t-q", summary });
    await useAppStore.getState().answerQuestion("q-sess", "q1", { answers: { when: "after" } });
    expect(useAppStore.getState().detailsById["q-sess"]?.messages.map((m) => m.role)).toEqual(["user"]);
    expect(useAppStore.getState().runsById["q-sess"]?.answeredQuestions).toEqual([summary]);
    await emit([{ sequence: 6, kind: "approval_resolved", turn_id: "t-q", payload: { approval_id: "q1", action: "ask_human", summary } }]);
    expect(useAppStore.getState().runsById["q-sess"]?.answeredQuestions).toEqual([summary]);
    vi.mocked(api.getSession).mockResolvedValue({ ...detail("q-sess"), messages: [{ role: "user", text: "Release", turn_id: "t-q" }, { role: "assistant", text: "Ready.", turn_id: "t-q", result_status: "completed", answered_questions: [summary] }], answered_questions: { "t-q": [summary] } });
    await emit([{ sequence: 7, kind: "done", turn_id: "t-q", payload: { status: "completed", message: "Ready." } }]);
    expect(useAppStore.getState().detailsById["q-sess"]?.messages.find((m) => m.role === "assistant")?.answered_questions).toEqual([summary]);
  });

  it("clears previous browserHandoff on new message, ignores stale in-flight environment syncs, and clears on cancel", async () => {
    const emit = await openStream({ ...detail("handoff-s", null, "t-old"), messages: [{ role: "user", text: "deploy", turn_id: "t-old" }] });
    vi.mocked(api.getSessionState).mockResolvedValueOnce({
      open_handoffs: [{ id: "h-old", turn_id: "t-old", state: "waiting", reason: "Sign in to Netlify" }],
    });
    await emit([{ sequence: 5, kind: "browser_manual_handoff", turn_id: "t-old", payload: { kind: "session" } }]);
    await vi.waitFor(() => expect(useAppStore.getState().runsById["handoff-s"]?.browserHandoff).toMatchObject({ id: "h-old" }));

    // Cancelled turn clears the active browser handoff.
    vi.mocked(api.getSession).mockResolvedValueOnce({ ...detail("handoff-s"), messages: [{ role: "user", text: "deploy", turn_id: "t-old" }] });
    vi.mocked(api.getSessionState).mockResolvedValueOnce({ open_handoffs: [] });
    await emit([{ sequence: 6, kind: "done", turn_id: "t-old", payload: { status: "cancelled", message: "" } }]);
    expect(useAppStore.getState().runsById["handoff-s"]?.browserHandoff).toBeNull();

    // Even if a prior handoff is still present when idle (e.g. parked session handoff) and an earlier
    // syncSessionEnvironment resolves late, sending a new message clears browserHandoff and keeps it cleared.
    useAppStore.setState((s) => ({
      runsById: {
        ...s.runsById,
        "handoff-s": {
          ...(s.runsById["handoff-s"] ?? { sessionId: "handoff-s", status: "idle", turnId: "t-old", cursor: 6, liveText: "", liveThinking: "", activityLabel: null, tools: {}, toolOrder: [], workers: [], pendingApproval: null, browserHandoff: null, taskPlan: null, error: null }),
          status: "idle",
          turnId: "t-old",
          browserHandoff: { id: "h-old", turn_id: "t-old", state: "waiting", reason: "Sign in to Netlify" },
        },
      },
    }));
    let resolveStaleEnv!: (value: Record<string, unknown>) => void;
    vi.mocked(api.getSessionState).mockImplementationOnce(() => new Promise((r) => { resolveStaleEnv = r; }));
    const staleSync = useAppStore.getState().syncSessionEnvironment("handoff-s");
    vi.spyOn(api, "startTurn").mockResolvedValueOnce({ ok: true, session_id: "handoff-s", turn_id: "t-new", after_sequence: 6 });

    const sent = await useAppStore.getState().sendMessage("Edit the video to 1.5x", { sessionId: "handoff-s" });
    expect(sent).toBe(true);
    expect(useAppStore.getState().runsById["handoff-s"]?.turnId).toBe("t-new");
    expect(useAppStore.getState().runsById["handoff-s"]?.browserHandoff).toBeNull();

    resolveStaleEnv({ open_handoffs: [{ id: "h-old", turn_id: "t-old", state: "waiting", reason: "Sign in to Netlify" }] });
    await staleSync;
    expect(useAppStore.getState().runsById["handoff-s"]?.browserHandoff).toBeNull();
  });

  it("clears stale nonblocking questions on done, new turn, authoritative detail, and 409/404 responses", async () => {
    const emit = await openStream(detail("q-stale", null, "t1"));
    const staleQ = { approval_id: "q-nb", action: "ask_human", detail: "Signed in?", nonblocking: true };
    await emit([{ sequence: 5, kind: "approval_required", turn_id: "t1", payload: staleQ }]);
    vi.mocked(api.getSession).mockResolvedValueOnce({ ...detail("q-stale"), pending_approval: null });
    await emit([{ sequence: 6, kind: "done", turn_id: "t1", payload: { status: "success", message: "Done." } }]);
    expect(useAppStore.getState().runsById["q-stale"]?.pendingApprovals).toEqual([]);

    const parked = { approval_id: "q-park", action: "ask_human", detail: "Pick one", nonblocking: false, turn_id: "t1" };
    await emit([{ sequence: 7, kind: "approval_required", turn_id: "t1", payload: parked }]);
    useAppStore.setState((s) => ({ runsById: { ...s.runsById, "q-stale": { ...s.runsById["q-stale"], turnId: "t1" } } }));
    vi.mocked(api.getSession).mockResolvedValueOnce({ ...detail("q-stale"), pending_approval: parked });
    await emit([{ sequence: 8, kind: "done", turn_id: "t1", payload: { status: "waiting_input", message: "Waiting." } }]);
    expect(useAppStore.getState().runsById["q-stale"]?.pendingApproval?.approval_id).toBe("q-park");

    await emit([{ sequence: 9, kind: "approval_required", turn_id: "t1", payload: { approval_id: "q-409-skip", action: "ask_human", detail: "Expired?", nonblocking: true } }]);
    vi.spyOn(api, "answerQuestion").mockRejectedValueOnce(new ApiError(409, "This question is no longer waiting for a response"));
    await expect(useAppStore.getState().answerQuestion("q-stale", "q-409-skip", { skip: true })).resolves.toBeUndefined();
    expect(useAppStore.getState().runsById["q-stale"]?.pendingApprovals?.some((a) => a.approval_id === "q-409-skip")).toBe(false);

    await emit([{ sequence: 10, kind: "approval_required", turn_id: "t1", payload: { approval_id: "q-409-ans", action: "ask_human", detail: "Expired?", nonblocking: true } }]);
    vi.spyOn(api, "answerQuestion").mockRejectedValueOnce(new ApiError(409, "This question is no longer waiting for a response"));
    await expect(useAppStore.getState().answerQuestion("q-stale", "q-409-ans", { answer: "Yes" })).rejects.toThrow("no longer waiting");
    expect(useAppStore.getState().runsById["q-stale"]?.pendingApprovals?.some((a) => a.approval_id === "q-409-ans")).toBe(false);

    useAppStore.setState({ activeSessionId: "q-stale" });
    await emit([{ sequence: 11, kind: "approval_required", turn_id: "t1", payload: { approval_id: "ap-409", action: "shell", detail: "Run" } }]);
    vi.spyOn(api, "decideApproval").mockRejectedValueOnce(new ApiError(409, "Approval already resolved"));
    await expect(useAppStore.getState().decideApproval("ap-409", true)).resolves.toBeUndefined();
    expect(useAppStore.getState().runsById["q-stale"]?.pendingApprovals?.some((a) => a.approval_id === "ap-409")).toBe(false);

    useAppStore.setState((s) => ({ runsById: { ...s.runsById, "q-stale": { ...s.runsById["q-stale"], status: "idle", pendingApproval: staleQ, pendingApprovals: [staleQ] } } }));
    vi.spyOn(api, "startTurn").mockResolvedValueOnce({ ok: true, session_id: "q-stale", turn_id: "t2", after_sequence: 11 });
    expect(await useAppStore.getState().sendMessage("Actually skip that", { sessionId: "q-stale" })).toBe(true);
    expect(useAppStore.getState().runsById["q-stale"]?.pendingApprovals).toEqual([]);
  });
});
