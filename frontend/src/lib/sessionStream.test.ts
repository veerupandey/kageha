import { afterEach, expect, it, vi } from "vitest";
import { SessionStream } from "./sessionStream";

const frame = (type: string, data: unknown) => `event: ${type}\ndata: ${JSON.stringify(data)}\n\n`;
const event = (sequence: number, kind: string, payload: unknown, turn_id = "new") => ({ sequence, kind, payload, turn_id });
function makeSseResponse(chunks: string[]): Response {
  return new Response(new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(new TextEncoder().encode(chunk));
      controller.close();
    },
  }), { headers: { "Content-Type": "text/event-stream" } });
}
function untilDone(callbacks: ConstructorParameters<typeof SessionStream>[2], after = 0, renderedTurns: string[] = []) {
  return new Promise<void>((resolve) => {
    const stream = new SessionStream("s1", after, { ...callbacks, onDone: (payload, turnId) => { callbacks.onDone?.(payload, turnId); stream.stop(); resolve(); } }, after, renderedTurns);
    stream.start();
  });
}
afterEach(() => vi.unstubAllGlobals());

it("parses snapshot, coalesced deltas, tool cards, and done", async () => {
  const events: string[] = [];
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([
    frame("snapshot", { sequence: 5, workers: [] }),
    frame("update", { events: [event(6, "stream_item", { channel: "text", state: "delta", text: "Hello " }), event(7, "stream_item", { channel: "text", state: "delta", text: "world" }), event(8, "tool_card", { id: "c1", name: "shell", status: "done" })] }),
    frame("update", { events: [event(9, "done", {})] }),
  ])));
  await untilDone({
    onSnapshot: ({ sequence }) => events.push(`snapshot:${sequence}`), onTextDelta: (chunk) => events.push(`text:${chunk}`),
    onToolCard: (card) => events.push(`tool:${card.name}:${card.status}`), onDone: () => events.push("done"),
  });
  expect(events).toEqual(["snapshot:5", "text:Hello world", "tool:shell:done", "done"]);
});

it("normalizes worker jobs and activity, and deduplicates replay independently of the snapshot", async () => {
  const approval = { approval_id: "q1", detail: "Check this" };
  const activity = { kind: "status", payload: { label: "Reading results" } };
  const onSnapshot = vi.fn(), onCursor = vi.fn(), onWorkers = vi.fn(), onApprovalResolved = vi.fn();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([
    frame("snapshot", { sequence: 5, workers: [{ id: "root", session_id: "parent", question: null }] }),
    frame("update", { events: [
      { sequence: 5, kind: "worker_activity", job_id: "w1", activity, source_session_id: "child" },
      { sequence: 6, kind: "worker", job_id: "w1", job: { id: "w1", session_id: "child", parent_session: "parent", parent_job_id: "root", question: approval } },
      { sequence: 6, kind: "worker", job_id: "duplicate", job: { state: "running" } },
      event(7, "approval_resolved", { approval_id: "q1" }), event(8, "done", {}),
    ] }),
  ])));
  await untilDone({ onSnapshot, onCursor, onWorkers, onApprovalResolved }, 4);
  expect(vi.mocked(fetch).mock.calls[0][0]).toContain("after_sequence=4");
  expect(onSnapshot).toHaveBeenCalledWith(expect.objectContaining({ workers: [expect.objectContaining({ id: "root", child_chat: "parent", pending_approval: null })] }));
  expect(onCursor.mock.calls.flat()).toEqual([5, 6, 7, 8]);
  expect(onApprovalResolved).toHaveBeenCalledWith("q1");
  expect(onWorkers.mock.calls).toEqual([
    [[expect.objectContaining({ id: "w1", child_chat: "child", activity })], true, true],
    [[expect.objectContaining({ id: "w1", child_chat: "child", parent_chat: "parent", parent_job_id: "root", pending_approval: expect.objectContaining(approval) })], true, false],
  ]);
});

it.each([0, 4])("applies unseen UI commands after cursor %i without replaying old toasts or canvas updates", async (after) => {
  const onUiCommand = vi.fn(), onArtifactChanged = vi.fn();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([
    frame("snapshot", { sequence: 8 }),
    frame("update", { events: [
      event(1, "ui_command", { action: "open", surface: "computer" }, "older"), event(2, "canvas_card", {}, "older"),
      event(5, "ui_command", { action: "open", surface: "canvas" }, "missed-completed-turn"), event(5, "ui_command", { action: "close" }),
      event(6, "ui_command", { action: "toast", message: "Old toast", sidebar: "collapse" }),
      event(7, "ui_command", { action: "focus", surface: "files", path: "README.md", line: 12 }), event(8, "ui_command", { action: "layout", panel_size: "wide" }),
      event(9, "ui_command", { action: "toast", message: "New toast" }), event(10, "canvas_card", {}), event(11, "done", {}),
    ] }),
  ])));
  await untilDone({ onUiCommand, onArtifactChanged }, after, ["older"]);
  expect(onUiCommand.mock.calls.map(([command]) => command)).toEqual([
    { action: "open", surface: "canvas" }, { action: "toast", message: undefined, sidebar: "collapse" },
    { action: "focus", surface: "files", path: "README.md", line: 12 }, { action: "layout", panel_size: "wide" }, { action: "toast", message: "New toast" },
  ]);
  expect(onArtifactChanged).toHaveBeenCalledExactlyOnceWith({}, "new");
  expect(vi.mocked(fetch).mock.calls[0][0]).toContain(`after_sequence=${after}`);
});

it("resumes UI commands committed during a disconnect and suppresses ones already applied", async () => {
  vi.useFakeTimers();
  const onUiCommand = vi.fn();
  const fetchMock = vi.fn()
    .mockResolvedValueOnce(makeSseResponse([frame("snapshot", { sequence: 4 }), frame("update", { events: [event(5, "ui_command", { action: "open", surface: "canvas" })] })]))
    .mockResolvedValueOnce(makeSseResponse([frame("snapshot", { sequence: 7 }), frame("update", { events: [event(5, "ui_command", { action: "close" }), event(6, "ui_command", { action: "open", surface: "files" }), event(8, "done", {})] })]));
  vi.stubGlobal("fetch", fetchMock);
  const stream = new SessionStream("reconnect", 4, { onUiCommand, onDone: () => stream.stop() });
  try {
    stream.start();
    await vi.advanceTimersByTimeAsync(1);
    expect(onUiCommand).toHaveBeenCalledOnce();
    await vi.advanceTimersByTimeAsync(800);
    expect(fetchMock.mock.calls[1][0]).toContain("after_sequence=5");
    expect(onUiCommand.mock.calls.map(([command]) => command.surface)).toEqual(["canvas", "files"]);
  } finally { stream.stop(); vi.useRealTimers(); }
});

it("hydrates budget replay, refreshes manual handoffs, and warns once per kind per turn", async () => {
  const onBudget = vi.fn(), onWarning = vi.fn(), onBrowserHandoff = vi.fn(), onTextDelta = vi.fn();
  const budget = { used_model_calls: 6, reported_input_tokens: 120000 };
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([
    frame("snapshot", { sequence: 2 }), frame("update", { events: [
      event(1, "request_budget", budget), event(2, "disk_low", {}), event(3, "disk_low", {}), event(4, "disk_low", {}), event(5, "component_degraded", {}),
      event(6, "component_degraded", {}), event(7, "disk_low", {}, "next"), event(8, "browser_manual_handoff", { kind: "login" }),
      event(9, "assistant_narrative", { text: "Stored message" }), event(10, "done", {}),
    ] }),
  ])));
  await untilDone({ onBudget, onWarning, onBrowserHandoff, onTextDelta });
  expect(onBudget).toHaveBeenCalledWith(budget, "new", 1);
  expect(onWarning.mock.calls.map(([kind]) => kind)).toEqual(["disk_low", "component_degraded", "disk_low"]);
  expect(onBrowserHandoff).toHaveBeenCalledWith({ state: "waiting" });
  expect(onTextDelta).toHaveBeenCalledWith("Stored message", "new");
});

it("routes close completion and retains structured error evidence", async () => {
  const onSessionCloseFinished = vi.fn(), onDone = vi.fn();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([
    frame("update", { events: [
      event(1, "session_close_finished", {}),
      event(2, "error", { failure_code: "authorization_required", failure_detail: "Credentials expired" }),
    ] }),
  ])));
  await untilDone({ onSessionCloseFinished, onDone });
  expect(onSessionCloseFinished).toHaveBeenCalledOnce();
  expect(onDone).toHaveBeenCalledWith({ status: "error", failure_code: "authorization_required", failure_detail: "Credentials expired" }, "new");
});

it("inserts paragraph breaks between separate streamed text items in the same turn", async () => {
  const chunks: string[] = [];
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([
    frame("update", { events: [
      event(1, "stream_item", { item_id: "step-1", channel: "text", state: "delta", offset: 0, text: "First step update." }),
      event(2, "stream_item", { item_id: "step-2", channel: "text", state: "delta", offset: 0, text: "Second step update." }),
      event(3, "done", {}),
    ] }),
  ])));
  await untilDone({ onTextDelta: (text) => chunks.push(text) });
  expect(chunks.join("")).toBe("First step update.\n\nSecond step update.");
});

it("routes model progress notes, deduplicates status labels, and forwards computer handoffs", async () => {
  const onProgressNote = vi.fn(), onActivity = vi.fn(), onComputerHandoff = vi.fn();
  const chunks: string[] = [];
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([
    frame("update", { events: [
      event(1, "status", { label: "Thinking…", detail: "Thinking…" }),
      event(2, "stream_item", { item_id: "s1", channel: "text", state: "delta", offset: 0, text: "Trying direct extraction." }),
      event(3, "assistant_progress", { origin: "local", text: "👀" }),
      { sequence: 4, kind: "assistant_progress", label: "Working…", turn_id: "new", payload: { origin: "model", step: 2, text: "Trying direct extraction." } },
      event(5, "tool_card", { id: "c1", name: "computer_click", status: "failed" }),
      event(6, "computer_manual_handoff", { state: "waiting", reason: "Desktop control is paused." }),
      event(7, "stream_item", { item_id: "s2", channel: "text", state: "delta", offset: 0, text: "Final answer." }),
      event(8, "done", {}),
    ] }),
  ])));
  await untilDone({
    onTextDelta: (text) => chunks.push(text),
    onProgressNote,
    onActivity,
    onComputerHandoff,
  });
  expect(onActivity).toHaveBeenCalledWith("Thinking…", "new");
  expect(onProgressNote).toHaveBeenCalledTimes(1);
  expect(onProgressNote).toHaveBeenCalledWith("Trying direct extraction.", 2, "new");
  expect(onComputerHandoff).toHaveBeenCalledWith({ state: "waiting", reason: "Desktop control is paused.", turn_id: "new" });
  expect(chunks).toEqual(["Trying direct extraction.", "Final answer."]);
});

it("ignores historical or cleared approvals during replay while preserving concurrent active-turn approvals", async () => {
  const onApprovalsReplayed = vi.fn();
  const [q1, q2, ap] = [
    { approval_id: "q-old", action: "ask_human", detail: "Old?", nonblocking: true },
    { approval_id: "q-cur", action: "ask_human", detail: "Cur?", nonblocking: true },
    { approval_id: "ap-cur", action: "shell", detail: "Run" },
  ];
  const snap = (pending_approval: unknown) => frame("snapshot", { sequence: 5, live: { session_id: "s1", updated_at: 0, messages: [], active_turn: { turn_id: "t2" }, pending_approval } });
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([snap(null), frame("update", { events: [event(1, "approval_required", q1, "t1"), event(2, "approval_required", q2, "t2"), event(6, "done", {}, "t2")] })])));
  await untilDone({ onApprovalsReplayed });
  expect(onApprovalsReplayed).not.toHaveBeenCalled();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([snap(ap), frame("update", { events: [event(1, "approval_required", q1, "t1"), event(2, "approval_required", q2, "t2"), event(3, "approval_required", ap, "t2"), event(6, "done", {}, "t2")] })])));
  await untilDone({ onApprovalsReplayed });
  const replayed = onApprovalsReplayed.mock.calls[0][0] as ReadonlyMap<string, unknown>;
  expect(replayed.has("q-old")).toBe(false);
  expect([replayed.get("q-cur"), replayed.get("ap-cur")]).toEqual([expect.objectContaining({ approval_id: "q-cur", turn_id: "t2" }), expect.objectContaining({ approval_id: "ap-cur", turn_id: "t2" })]);
});

it("forwards attachment-only user_inject events with attachment paths", async () => {
  const onUserInject = vi.fn();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(makeSseResponse([
    frame("update", { events: [event(1, "user_inject", { message: "", message_id: "m1", attachments: ["inputs/a.png"] }, "t1"), event(2, "done", {}, "t1")] }),
  ])));
  await untilDone({ onUserInject });
  expect(onUserInject).toHaveBeenCalledWith("", "m1", "t1", ["inputs/a.png"]);
});
