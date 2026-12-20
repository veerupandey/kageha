import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { Composer } from "./Composer";
import { ThreadView } from "./ThreadView";
import { useAppStore } from "../../store/appStore";
import type { SessionRun } from "../../lib/types";
import { makeRun } from "../../testHelpers";

const streamingRun = (overrides: Partial<SessionRun> = {}): SessionRun => makeRun({ status: "streaming", turnId: "t1", ...overrides });

describe("Composer", () => {
  const sendMessage = vi.fn().mockResolvedValue(true);
  const cancelTurn = vi.fn().mockResolvedValue(undefined);
  const steerMessage = vi.fn().mockResolvedValue(undefined);
  const answerQuestion = vi.fn().mockResolvedValue(undefined);
  const openStageTab = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
    useAppStore.setState({
      activeSessionId: "s1", executionMode: "auto", composerDrafts: {}, runsById: {}, selectedPersonaId: "main",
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

  it("can override the execution budget and return to automatic selection", () => {
    render(<Composer />);
    for (const mode of ["persistent", "standard", "auto"]) {
      fireEvent.click(screen.getByRole("button", { name: /Execution mode:/ }));
      fireEvent.click(screen.getByText(mode));
      expect(useAppStore.getState().executionMode).toBe(mode);
      expect(screen.getByRole("button", { name: "Execution mode: " + mode })).toBeTruthy();
    }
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
    expect(steerMessage).toHaveBeenCalledWith("Focus on tests", expect.objectContaining({ attachments: [], messageId: expect.any(String) }));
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
            connection_label: "work.example",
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

    // Named Codex connection (work.example) shows its advertised effort tiers.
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

function stubLiveEnv(audioOpts?: { sampleRate?: number; state?: string; currentTime?: number }) {
  localStorage.removeItem("kageha.livePrefs.v1");
  const urls: string[] = [];
  const port = { onmessage: (_event: { data: Float32Array }) => {} };
  const send = vi.fn(), resume = vi.fn(), startSource = vi.fn(), stopSource = vi.fn();
  class Socket {
    static OPEN = 1;
    readyState = 1;
    bufferedAmount = 0;
    send = send;
    close = vi.fn();
    onmessage!: (event: { data: string }) => void;
    onclose!: (event: { code: number; reason: string }) => void;
    static current: Socket;
    constructor(url: string) { urls.push(url); Socket.current = this; }
  }
  vi.stubGlobal("WebSocket", Socket);
  vi.stubGlobal("navigator", { mediaDevices: { getUserMedia: async () => ({ active: true, getTracks: () => [] }) } });
  vi.stubGlobal("AudioContext", class {
    sampleRate = audioOpts?.sampleRate;
    state = audioOpts?.state ?? "running";
    currentTime = audioOpts?.currentTime ?? 0;
    destination = {};
    resume = resume; close = vi.fn();
    audioWorklet = { addModule: vi.fn() };
    createMediaStreamSource = () => ({ connect: vi.fn() });
    createGain = () => ({ gain: { value: 1 }, connect: vi.fn() });
    createBuffer = (_ch: number, len: number, sr: number) => ({ duration: len / sr, copyToChannel: vi.fn() });
    createBufferSource = () => ({ buffer: null, connect: vi.fn(), start: startSource, stop: stopSource, onended: null });
  });
  vi.stubGlobal("AudioWorkletNode", class { port = port; connect = vi.fn(); });
  useAppStore.setState({ activeSessionId: "s1", detailsById: {}, runsById: {}, meta: { brand: "Kageha", runtime: "rust", features: { live: true } } });
  return {
    urls, port, send, resume, startSource, stopSource, Socket,
    emit: (event: object) => act(() => Socket.current.onmessage({ data: JSON.stringify(event) })),
    cleanup: () => { localStorage.removeItem("kageha.livePrefs.v1"); vi.unstubAllGlobals(); },
  };
}

it("keeps live chat through the first message, stays muted on resume and reports unexpected closes", async () => {
  const { port, send, Socket, emit, cleanup } = stubLiveEnv();
  try {
    render(<ThreadView />);
    expect(document.querySelectorAll("select")).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Live settings" }));
    fireEvent.click(screen.getByRole("button", { name: /Start muted \/ Mic mute/ }));
    for (const buttonName of ["Start live session", "Resume live session"]) {
      await act(async () => { fireEvent.click(screen.getByRole("button", { name: buttonName })); });
      emit({ state: "working", role: "assistant", transcript: "Previous" });
      expect(screen.getByText("Agent · Previous")).toBeTruthy();
      send.mockClear();
      for (let i = 0; i < 900; i++) port.onmessage({ data: new Float32Array(480).fill(1) });
      expect(send).not.toHaveBeenCalled();
      act(() => useAppStore.setState({ detailsById: { s1: { session_id: "s1", updated_at: 1, title: "Draw", messages: [{ role: "user", text: "Draw" }] } } }));
      expect(Socket.current.close).not.toHaveBeenCalled();
      const input = screen.getByPlaceholderText("Speak or type to steer live session…") as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "Next" } });
      await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
      expect(send).toHaveBeenCalledWith(JSON.stringify({ text: "Next" }));
      expect(input.value).toBe("");
      emit({ role: "assistant", transcript: "Late" });
      expect(screen.queryByText(/^Agent ·/)).toBeNull();
      emit({ role: "user", typed: true, transcript: "Next" });
      expect(screen.getByText("You · Next")).toBeTruthy();
      if (buttonName === "Resume live session") {
        fireEvent.click(screen.getByRole("button", { name: "Unmute microphone" }));
        port.onmessage({ data: new Float32Array([1, -1]) });
        expect(send).toHaveBeenCalledWith(JSON.stringify({ barge: true }));
        expect(send).toHaveBeenLastCalledWith(new Int16Array([32767, -32767]));
      } else emit({ state: "paused" });
      act(() => Socket.current.onclose({ code: 1001, reason: "Going away" }));
    }
    expect(screen.getByText(/Live connection closed \(1001\) Going away/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss live error" }));
    expect(screen.queryByText(/Live connection closed/)).toBeNull();
  } finally { cleanup(); }
});

it("live settings popover persists provider/system audio flags, shows yielding/reconnecting states, and OpenAI WebRTC toggle", async () => {
  const { urls, emit, cleanup } = stubLiveEnv();
  try {
    render(<ThreadView />);
    fireEvent.click(screen.getByRole("button", { name: "Live settings" }));
    fireEvent.click(screen.getByRole("button", { name: /System audio/ }));
    expect(screen.getByRole("button", { name: /System audio/ }).getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "OpenAI Realtime" }));
    expect(screen.getByRole("button", { name: /WebRTC direct audio/ })).toBeTruthy();
    expect(JSON.parse(localStorage.getItem("kageha.livePrefs.v1") || "{}")).toMatchObject({ provider: "openai", systemAudio: true });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start live session" })); });
    expect(urls[0]).toContain("system_audio=1");
    expect(urls[0]).toContain("provider=openai");
    emit({ state: "yielding", flush: true });
    expect(screen.getByText("Yielding…")).toBeTruthy();
    emit({ state: "reconnecting", flush: true });
    expect(screen.getByText("Reconnecting…")).toBeTruthy();
    emit({ state: "listening", flush: false });
    expect(screen.getByText("Listening")).toBeTruthy();
  } finally { cleanup(); }
});

it("does not locally barge-in on Gemini Live playback, resamples non-24kHz mic input, and resumes suspended audio", async () => {
  const { port, send, resume, startSource, stopSource, emit, cleanup } = stubLiveEnv({ sampleRate: 48000, state: "suspended", currentTime: 1.0 });
  try {
    render(<ThreadView />);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start live session" })); });
    emit({ state: "listening", flush: false });
    resume.mockClear();
    emit({ audio: btoa("\x00\x10\x00\x20") });
    expect(resume).toHaveBeenCalledTimes(1);
    expect(startSource).toHaveBeenCalledWith(1.025);
    expect(screen.getByText("Speaking")).toBeTruthy();
    send.mockClear();
    port.onmessage({ data: new Float32Array([0.5, -0.5, 0.5, -0.5, 0.5, -0.5, 0.5, -0.5]) });
    expect(send).not.toHaveBeenCalledWith(JSON.stringify({ barge: true }));
    expect(stopSource).not.toHaveBeenCalled();
    expect(send).toHaveBeenCalledTimes(1);
    expect((send.mock.calls[0][0] as Int16Array).length).toBe(4);
    emit({ flush: true });
    expect(screen.getByText("Listening")).toBeTruthy();
  } finally { cleanup(); }
});

it("syncs pointed canvas block to Live WS and reflects dual-brain visual updates", async () => {
  const { send, emit, cleanup } = stubLiveEnv();
  try {
    useAppStore.setState({ selectedCanvasCardId: null, artifactVersion: 1, inspectorOpen: false, inspectorTab: "files" });
    render(<ThreadView />);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start live session" })); });
    emit({ state: "listening", flush: false });
    send.mockClear();

    act(() => useAppStore.setState({ selectedCanvasCardId: "revenue_chart" }));
    expect(send).toHaveBeenCalledWith(JSON.stringify({ select_block: { block_id: "revenue_chart" } }));
    expect(screen.getByText("#revenue_chart")).toBeTruthy();

    emit({ visual: "updating", generation: 1 });
    expect(screen.getByText("Updating canvas")).toBeTruthy();

    emit({ visual: "ready", generation: 1, version: 2, changed: ["revenue_chart"] });
    expect(screen.queryByText("Updating canvas")).toBeNull();
    expect(useAppStore.getState().artifactVersion).toBe(2);
    expect(useAppStore.getState().inspectorOpen).toBe(true);
    expect(useAppStore.getState().inspectorTab).toBe("canvas");
    expect(useAppStore.getState().changedCanvasCardIds).toEqual(["revenue_chart"]);
  } finally { cleanup(); }
});
