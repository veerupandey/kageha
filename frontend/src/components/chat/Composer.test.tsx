import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { Composer } from "./Composer";
import { useAppStore } from "../../store/appStore";
import type { SessionRun } from "../../lib/types";

const streamingRun = (overrides: Partial<SessionRun> = {}): SessionRun => ({
  sessionId: "s1", status: "streaming", turnId: "t1", cursor: 0,
  liveText: "", liveThinking: "", activityLabel: null, tools: {}, toolOrder: [],
  workers: [], pendingApproval: null, browserHandoff: null, taskPlan: null, error: null,
  ...overrides,
});

describe("Composer", () => {
  const sendMessage = vi.fn().mockResolvedValue(true);
  const cancelTurn = vi.fn().mockResolvedValue(undefined);
  const steerMessage = vi.fn().mockResolvedValue(undefined);
  const answerQuestion = vi.fn().mockResolvedValue(undefined);
  const openStageTab = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
    useAppStore.setState({
      activeSessionId: "s1", composerDrafts: {}, runsById: {}, selectedPersonaId: "main",
      slashCatalog: { commands: [
        { id: "plan", label: "/plan", description: "Plan before editing" },
        { id: "browser", label: "/browser", description: "Open browser" },
      ] },
      models: { models: ["m1"], all: [{ id: "m1", display_name: "GPT-5", ready: true }], default: "m1" },
      selectedModel: "m1", agents: [{ id: "main", name: "Kageha" }],
      sendMessage, cancelTurn, steerMessage, answerQuestion, openStageTab,
    });
  });

  it("shows slash autocomplete and sends ordinary messages on Enter", async () => {
    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "/pl" } });
    expect(screen.getByText("/plan")).toBeTruthy();
    fireEvent.change(input, { target: { value: "Hello Kageha" } });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(sendMessage).toHaveBeenCalledWith("Hello Kageha", { attachments: [], mode: null, sessionId: "s1", clientRequestId: expect.any(String), textRevision: expect.any(Number) });
    expect((input as HTMLTextAreaElement).value).toBe("");
  });

  it("keeps attach, model and autonomy controls in a quiet footer", () => {
    render(<Composer />);
    expect(screen.getByRole("button", { name: "Attach files" })).toBeTruthy();
    expect(screen.getByRole("button", { name: /GPT-5/i }).querySelector(".bg-\\[var\\(--success\\)\\]")).toBeNull();
    expect(screen.queryByRole("button", { name: "Persona" })).toBeNull();
    const send = screen.getByRole("button", { name: "Send message" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    expect(screen.getByRole("button", { name: /Autonomy mode/i }).parentElement).toBe(send.parentElement);
  });

  it("keeps exactly one Stop available before, during and after sending a steer", async () => {
    let finishSteer!: () => void;
    steerMessage.mockImplementationOnce(() => new Promise<void>((resolve) => { finishSteer = resolve; }));
    useAppStore.setState({ runsById: { s1: streamingRun({
      activityLabel: "Thinking…",
      taskPlan: { turn_id: "t1", revision: 1, done: 0, total: 1, steps: [{ id: "a", label: "Inspect files", status: "in_progress" }] },
    }) } });
    render(<Composer />);
    const input = screen.getByPlaceholderText("Steer the agent…");
    expect(screen.queryByText(/Agent working|Type a note to steer|Inspect files|Thinking…/)).toBeNull();
    expect(screen.getAllByRole("button", { name: /Stop/ })).toHaveLength(1);
    fireEvent.change(input, { target: { value: "Focus on tests" } });
    fireEvent.click(screen.getByRole("button", { name: "Send steer" }));
    expect(steerMessage).toHaveBeenCalledWith("Focus on tests");
    expect((screen.getByRole("button", { name: "Send steer" }) as HTMLButtonElement).disabled).toBe(true);
    const stop = screen.getByRole("button", { name: "Stop generation" }) as HTMLButtonElement;
    expect(stop.disabled).toBe(false);
    fireEvent.click(stop);
    expect(cancelTurn).toHaveBeenCalledOnce();
    await act(async () => { finishSteer(); });
    expect(screen.queryByRole("button", { name: "Send steer" })).toBeNull();
    expect(screen.getAllByRole("button", { name: /Stop/ })).toHaveLength(1);
  });

  it("answers the blocking question in the composer and preserves Stop", async () => {
    useAppStore.setState({ runsById: { s1: streamingRun({ status: "waiting_approval", pendingApprovals: [
      { approval_id: "background", action: "ask_human", detail: "Later?", nonblocking: true },
      { approval_id: "q1", action: "ask_human", detail: "Choose style" },
    ] }) } });
    render(<Composer />);
    const input = screen.getByPlaceholderText("Reply to question…");
    expect(screen.getByText("Replying to: Choose style").id).toBe(input.getAttribute("aria-describedby"));
    fireEvent.change(input, { target: { value: "Use a quiet dark theme" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Send answer" })); });
    expect(answerQuestion).toHaveBeenCalledWith("s1", "q1", { custom_answer: "Use a quiet dark theme" });
    expect(sendMessage).not.toHaveBeenCalled();
    expect(steerMessage).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Stop generation" })).toBeTruthy();
  });

  it("preserves a draft while waiting for permission", () => {
    useAppStore.setState({ runsById: { s1: streamingRun({ status: "waiting_approval", pendingApproval: { approval_id: "a1", action: "shell", detail: "Run command" } }) } });
    render(<Composer />);
    const input = screen.getByPlaceholderText("Draft your next message…");
    fireEvent.change(input, { target: { value: "Keep this draft" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(sendMessage).not.toHaveBeenCalled();
    expect(steerMessage).not.toHaveBeenCalled();
    expect((input as HTMLTextAreaElement).value).toBe("Keep this draft");
    expect(screen.getByRole("button", { name: "Stop generation" })).toBeTruthy();
  });

  it.each(["autocomplete", "submit"])("opens the browser stage via %s", async (path) => {
    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "/browser" } });
    await act(async () => {
      if (path === "autocomplete") fireEvent.keyDown(input, { key: "Enter" });
      else fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    });
    expect(openStageTab).toHaveBeenCalledWith("browser");
    expect(sendMessage).not.toHaveBeenCalled();
    expect((input as HTMLTextAreaElement).value).toBe("");
  });

  it("keeps models searchable by account and preserves account selection", async () => {
    const setSessionModel = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ setSessionModel, models: { models: [], default: "m1", all: [
      { id: "m1", provider: "openai", display_name: "GPT-5", ready: true, connection_id: "personal", connection_label: "Personal" },
      { id: "m2", provider: "openai", display_name: "GPT-5", ready: true, connection_id: "work", connection_label: "Work", health: { status: "rate_limited", http_status: 429, detail: "Rate limit" } },
    ] } });
    render(<Composer />);
    fireEvent.click(screen.getByRole("button", { name: /GPT-5 · Personal/ }));
    expect(screen.getByText("Personal")).toBeTruthy();
    expect(screen.getByText("Work")).toBeTruthy();
    expect(screen.getByText("429 Limit")).toBeTruthy();
    fireEvent.change(screen.getByRole("textbox", { name: "Search models" }), { target: { value: "Work" } });
    expect(screen.queryByText("Personal")).toBeNull();
    await act(async () => { fireEvent.click(screen.getByRole("option", { name: "GPT-5 · Work" })); });
    expect(setSessionModel).toHaveBeenCalledWith("m2");
  });

  it("supports provider filter chips, keyboard navigation, Auto default hint, and flagship-first ordering", async () => {
    const setSessionModel = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      setSessionModel,
      selectedModel: null,
      models: {
        models: [],
        default: "gpt-6.2-astra",
        all: [
          { id: "zai-glm-5.3-flash", provider: "zai", display_name: "GLM 5.3 Flash", ready: true, context_window: 1000000 },
          { id: "gpt-5.4-mini", provider: "openai", display_name: "GPT-5.4 Mini", ready: true, context_window: 400000 },
          { id: "gpt-6.2-astra", provider: "openai", display_name: "GPT-6.2 Astra", ready: true, context_window: 1050000 },
          { id: "gpt-codex-6.2-sol", provider: "openai-codex-app", display_name: "GPT-6.2 Sol", ready: true, context_window: 500000 },
        ],
      },
    });
    render(<Composer />);
    fireEvent.click(screen.getByRole("button", { name: /^Auto$/ }));
    expect(screen.getByRole("option", { name: /Auto · GPT-6\.2 Astra/ })).toBeTruthy();

    const options = screen.getAllByRole("option");
    expect(options.map((o) => o.textContent)).toEqual([
      expect.stringContaining("Auto"),
      expect.stringContaining("GPT-6.2 Sol"),
      expect.stringContaining("GPT-6.2 Astra"),
      expect.stringContaining("GPT-5.4 Mini"),
      expect.stringContaining("GLM 5.3 Flash"),
    ]);

    fireEvent.click(screen.getByRole("button", { name: "Z.ai" }));
    expect(screen.queryByRole("option", { name: /GPT-5\.4 Mini/ })).toBeNull();
    expect(screen.getByRole("option", { name: /GLM 5\.3 Flash/ })).toBeTruthy();

    const search = screen.getByRole("textbox", { name: "Search models" });
    fireEvent.keyDown(search, { key: "ArrowDown" });
    await act(async () => {
      fireEvent.keyDown(search, { key: "Enter" });
    });
    expect(setSessionModel).toHaveBeenCalledWith("zai-glm-5.3-flash");
  });

  it("moves persona selection into the plus menu when several personas exist", () => {
    const setSelectedPersona = vi.fn();
    useAppStore.setState({ setSelectedPersona, agents: [{ id: "main", name: "Kageha" }, { id: "writer", name: "Writer" }] });
    render(<Composer />);
    expect(screen.queryByText("Writer")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Add files or persona" }));
    expect(screen.getByRole("button", { name: "Attach files" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Writer" }));
    expect(setSelectedPersona).toHaveBeenCalledWith("writer");
  });

  it("shows reasoning effort picker only for models that advertise efforts and saves selection", async () => {
    const setSessionReasoningEffort = vi.fn().mockResolvedValue(undefined);
    const codexId = "connection/0123456789abcdef0123456789abcdef/openai-codex-app/gpt-6.1-terra";
    useAppStore.setState({
      setSessionReasoningEffort,
      selectedModel: "commandcode/xiaomi-mimo-v2-6-flash",
      selectedReasoningEffort: null,
      models: {
        models: [],
        default: "gpt-6.1-terra",
        all: [
          { id: "commandcode/xiaomi-mimo-v2-6-flash", provider: "commandcode", display_name: "MiMo Flash", ready: true },
          {
            id: codexId,
            provider: "openai-codex-app",
            display_name: "GPT-6.1 Terra",
            connection_label: "mapleveda.ca",
            ready: true,
            request_capabilities: { reasoning_efforts: ["low", "medium", "high", "xhigh"] },
          },
          {
            id: "zai-glm-5.3-flash",
            provider: "zai",
            display_name: "GLM 5.3 Flash",
            ready: true,
            request_capabilities: { reasoning_efforts: ["low", "high", "max"] },
          },
        ],
      },
    });
    const { rerender } = render(<Composer />);
    // Non-reasoning model hides the effort pill.
    expect(screen.queryByRole("button", { name: /Reasoning effort/ })).toBeNull();

    // Named Codex connection (mapleveda.ca) shows its advertised effort tiers.
    await act(async () => {
      useAppStore.setState({ selectedModel: codexId });
    });
    rerender(<Composer />);
    const trigger = screen.getByRole("button", { name: "Reasoning effort: Default" });
    fireEvent.click(trigger);
    expect(screen.getByRole("button", { name: /^Default/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: /^Extra high/ })).toBeTruthy();

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /^Extra high/ }));
    });
    expect(setSessionReasoningEffort).toHaveBeenCalledWith("xhigh");

    // Switching to Z.ai shows its strict [low, high, max] tiers instead.
    await act(async () => {
      useAppStore.setState({ selectedModel: "zai-glm-5.3-flash", selectedReasoningEffort: "max" });
    });
    rerender(<Composer />);
    const zaiTrigger = screen.getByRole("button", { name: "Reasoning effort: Max" });
    fireEvent.click(zaiTrigger);
    expect(screen.getByRole("button", { name: /^Max/ })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Extra high/ })).toBeNull();
  });
});
