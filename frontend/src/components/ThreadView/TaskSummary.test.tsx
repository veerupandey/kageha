import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { TruthSnapshot } from "../../lib/sessionTruth";
import type { AppState } from "../../store/types";
import type { DurableJob } from "../DurableJobs";
import { TaskSummary } from "./TaskSummary";

const fixture = vi.hoisted(() => ({
  state: {} as Pick<AppState, "sessionId" | "messages" | "runStatus" | "statusLabel" | "pendingApproval" | "todoBoard" | "canvasItems" | "error" | "resumeLastTask" | "resumingSessionId" | "setRevisionDraft" | "showToast">,
  jobs: [] as DurableJob[],
}));
vi.mock("../../store", () => ({ useAppStore: (selector: (s: typeof fixture.state) => unknown) => selector(fixture.state) }));
vi.mock("../DurableJobs", () => ({ useDurableJobs: () => ({ jobs: fixture.jobs }) }));

beforeEach(() => {
  fixture.jobs = [];
  fixture.state = {
    sessionId: "task", messages: [], runStatus: "idle", statusLabel: "Ready",
    pendingApproval: null, todoBoard: null, canvasItems: [], error: null,
    resumeLastTask: vi.fn(async () => {}), resumingSessionId: null, setRevisionDraft: vi.fn(), showToast: vi.fn(),
  };
  HTMLElement.prototype.scrollIntoView = vi.fn();
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("keeps the main response and its registered file ahead of later specialist replies", () => {
  fixture.state.runStatus = "success";
  fixture.state.statusLabel = "Done";
  fixture.state.messages = [
    { id: "request", role: "user", text: "Compare the tools" },
    { id: "answer", role: "assistant", text: "**The shortlist is ready.**", attachments: ["artifacts/shortlist.md", "artifacts/missing.md"] },
    { id: "job:alpha:result", role: "assistant", text: "Alpha finished a separate check" },
  ];
  fixture.state.canvasItems = [{ path: "artifacts/shortlist.md", caption: "Shortlist", url: "/shortlist", kind: "markdown" }];
  fixture.jobs = [{ id: "beta", label: "Check sources", kind: "agent", state: "running", session_id: "child" } as DurableJob];
  const openFile = vi.fn();
  const toggleSpecialists = vi.fn();
  render(<>
    <TaskSummary onOpenFile={openFile} specialistsExpanded={false} onToggleSpecialists={toggleSpecialists} />
    <article data-thread-message="answer" tabIndex={-1}>Answer in conversation</article>
  </>);

  const summary = within(screen.getByRole("region", { name: "Task summary" }));
  expect(summary.getByRole("heading", { name: "Result ready" })).toBeVisible();
  expect(summary.getByText("The shortlist is ready.")).toBeVisible();
  expect(summary.queryByText(/Alpha finished|missing.md/)).toBeNull();
  expect(summary.getByText("1 specialist still active")).toBeVisible();
  fireEvent.click(summary.getByRole("button", { name: "shortlist.md" }));
  expect(openFile).toHaveBeenCalledWith("artifacts/shortlist.md");
  fireEvent.click(summary.getByRole("button", { name: "Specialists" }));
  expect(toggleSpecialists).toHaveBeenCalledOnce();
  fireEvent.click(summary.getByRole("button", { name: "Read response" }));
  expect(screen.getByRole("article")).toHaveFocus();
});

it("surfaces the current approval and focuses its existing controls", () => {
  fixture.state.runStatus = "waiting_approval";
  fixture.state.pendingApproval = { approval_id: "fixture-approval", action: "approve_plan", risk_class: "plan" };
  render(<>
    <TaskSummary onOpenFile={vi.fn()} />
    <div id="thread-approval" tabIndex={-1}><button type="button">Build</button></div>
  </>);
  expect(screen.getByRole("heading", { name: "Awaiting Build" })).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Review request" }));
  expect(screen.getByRole("button", { name: "Build" }).parentElement).toHaveFocus();
});

it("does not promote an earlier answer during a new or failed turn", () => {
  fixture.state.messages = [
    { id: "old-answer", role: "assistant", text: "Earlier result" },
    { id: "now", role: "user", text: "New task" },
  ];
  fixture.state.runStatus = "running";
  fixture.state.statusLabel = "Reconnecting…";
  const view = render(<TaskSummary onOpenFile={vi.fn()} />);
  expect(screen.getByText("Reconnecting…")).toBeVisible();
  expect(screen.queryByText("Earlier result")).toBeNull();

  fixture.state.runStatus = "error";
  fixture.state.error = "The model provider is unavailable.";
  view.rerender(<TaskSummary onOpenFile={vi.fn()} />);
  expect(screen.getByRole("heading", { name: "Task failed" })).toBeVisible();
  expect(screen.getByText("The model provider is unavailable.")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Read response" })).toBeNull();

  fixture.state.error = null;
  fixture.state.statusLabel = "Error";
  fixture.state.messages.push({ id: "failure", role: "assistant", text: "Review the recorded activity before resuming." });
  view.rerender(<TaskSummary onOpenFile={vi.fn()} />);
  expect(screen.getByText("Review the recorded activity before resuming.")).toBeVisible();
});

it("uses plan progress only for the current turn", () => {
  fixture.state.messages = [{ id: "answer", role: "assistant", text: "", streaming: true, turnId: "current" }];
  fixture.state.runStatus = "running";
  fixture.state.todoBoard = {
    turn_id: "current", done: 1, total: 2, current_stage_id: "review",
    items: [{ id: "review", text: "Review the shortlist", done: false, status: "active" }],
  };
  const view = render(<TaskSummary onOpenFile={vi.fn()} />);
  expect(screen.getByRole("progressbar", { name: "Plan progress" })).toHaveAttribute("value", "1");
  expect(screen.getByText("Review the shortlist")).toBeVisible();

  fixture.state.todoBoard = { ...fixture.state.todoBoard, turn_id: "old" };
  view.rerender(<TaskSummary onOpenFile={vi.fn()} />);
  expect(screen.queryByRole("progressbar")).toBeNull();
});

function taskTruth(id: string, turn: Partial<NonNullable<NonNullable<TruthSnapshot["data"]>["turn"]>>, status: TruthSnapshot["status"] = "current"): TruthSnapshot {
  return { checkedAt: 0, status, data: {
    schema_version: 1, session_id: "task", observed_at: 0, revision: 1, selected_target: null, target_conflict: false,
    turn: { id, status: "running", phase: "executing", steps_done: 0, steps_total: 0, failed_calls: 0,
      updated_at: 0, actual_target: null, actual_target_source: null, ...turn },
  } };
}

it("uses last recorded activity during a disconnected status feed", () => {
  fixture.state.runStatus = "running";
  const turn = "a".repeat(32);
  fixture.state.messages = [{ id: "a", role: "assistant", turnId: turn, text: "", streaming: true }];
  const truth = taskTruth(turn, { activity: { sequence: 8, name: "web_fetch", status: "running" } }, "stale");
  render(<TaskSummary truth={truth} onOpenFile={vi.fn()} />);
  expect(screen.getByRole("heading", { name: "Reconnecting" })).toBeVisible();
  expect(screen.getByText(/Last recorded activity.*web research/)).toBeVisible();
  expect(fixture.state.resumeLastTask).not.toHaveBeenCalled();
});

it("requires confirmation and targets the exact stopped turn even without a response", async () => {
  const turn = "a".repeat(32);
  const truth = taskTruth(turn, { status: "interrupted", phase: "interrupted",
    failure: { cause: "Lost the model connection", code: "runtime_disconnected" }, resume: { allowed: true, reason: null } });
  vi.stubGlobal("fetch", vi.fn(async () => Response.json({
    session_id: "task", turn_id: turn, status: "interrupted", files: [], sources: [], response: null,
  })));
  const view = render(<TaskSummary truth={truth} onOpenFile={vi.fn()} />);
  expect(screen.getByText("Lost the model connection")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Continue from saved progress" }));
  expect(fixture.state.resumeLastTask).not.toHaveBeenCalled();
  const next = taskTruth("b".repeat(32), { phase: "executing" });
  view.rerender(<TaskSummary truth={next} onOpenFile={vi.fn()} />);
  expect(screen.queryByRole("button", { name: "Confirm continuation" })).toBeNull();
  view.rerender(<TaskSummary truth={truth} onOpenFile={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "Confirm continuation" }));
  expect(fixture.state.resumeLastTask).toHaveBeenCalledExactlyOnceWith(undefined, turn);
});

it("reviews an exact historical result and keeps delivery inspection read-only", async () => {
  const turn = "a".repeat(32);
  const newer = "b".repeat(32);
  fixture.state.runStatus = "success";
  fixture.state.messages = [
    { id: "new-request", role: "user", text: "A newer request", turnId: newer },
    { id: "new-answer", role: "assistant", text: "A newer answer", turnId: newer },
  ];
  const read = vi.fn(async () => Response.json({
    session_id: "task", turn_id: turn, status: "completed", objective: "Weekly briefing",
    response: "Original research answer",
    files: [{ path: "artifacts/report.pdf", sha256: "f".repeat(64) }, { path: "artifacts/older.md", sha256: null }],
    sources: [{ title: "Recorded source", url: "https://example.com/evidence" }],
    scheduled_email: { state: "uncertain", reason: "No provider receipt was recorded" },
  }));
  vi.stubGlobal("fetch", read);
  render(<TaskSummary truth={taskTruth(newer, { status: "success", phase: "completed" })}
    resultTurn={turn} onOpenFile={vi.fn()} />);
  expect(await screen.findByText("Original research answer")).toBeVisible();
  expect(screen.queryByText("A newer answer")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Check delivery" }));
  expect(screen.getByRole("link", { name: "report.pdf" })).toHaveAttribute("href", expect.stringContaining("?sha256="));
  expect(screen.getByText("Version unavailable")).toBeVisible();
  expect(screen.getByRole("link", { name: "Recorded source" })).toBeVisible();
  expect(screen.getByText("No provider receipt was recorded")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Request revision" }));
  expect(fixture.state.setRevisionDraft).toHaveBeenCalledExactlyOnceWith("task", { turnId: turn, title: "Weekly briefing" });
  await waitFor(() => expect(read).toHaveBeenCalledTimes(2));
  for (const [path, options] of read.mock.calls as unknown as Array<[string,RequestInit]>) {
    expect(path).toBe(`/api/sessions/task/turns/${turn}`);
    expect(options.method).toBeUndefined();
  }
  expect(fixture.state.resumeLastTask).not.toHaveBeenCalled();
});
