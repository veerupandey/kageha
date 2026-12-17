import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { SessionRun } from "../../lib/types";
import { MessageList } from "./MessageList";
import { useAppStore } from "../../store/appStore";

vi.mock("@tanstack/react-virtual", () => ({
  useVirtualizer: ({ count, getItemKey }: { count: number; getItemKey?: (index: number) => string | number }) => ({
    getTotalSize: () => count * 100,
    getVirtualItems: () => Array.from({ length: count }, (_, index) => ({
      index,
      key: getItemKey ? getItemKey(index) : index,
      start: index * 100,
    })),
    measureElement: () => {},
  }),
}));

const idleRun: SessionRun = {
  sessionId: "s1", status: "idle", turnId: "t1", cursor: 0, liveText: "", liveThinking: "",
  activityLabel: null, tools: {}, toolOrder: [], workers: [], taskPlan: null, browserHandoff: null, error: null, pendingApproval: null,
};

it("keeps question form state tied to both session and approval ID", () => {
  const run: SessionRun = {
    ...idleRun, status: "waiting_approval",
    pendingApproval: { approval_id: "q1", action: "ask_human", detail: "First question", fields: [{ id: "answer", type: "text", label: "Answer" }] },
  };
  const { rerender } = render(<MessageList sessionId="s1" messages={[]} run={run} />);
  const answer = () => screen.getByRole<HTMLInputElement>("textbox");
  fireEvent.change(answer(), { target: { value: "Unsaved answer" } });

  rerender(<MessageList sessionId="s1" messages={[]} run={{ ...run, pendingApproval: null, status: "idle" }} />);
  rerender(<MessageList sessionId="s1" messages={[]} run={run} />);
  expect(answer().value).toBe("Unsaved answer");

  const next: SessionRun = { ...run, pendingApproval: { approval_id: "q2", action: "ask_human", detail: "Second question", fields: [{ id: "answer", type: "text", label: "Answer" }] } };
  rerender(<MessageList sessionId="s1" messages={[]} run={next} />);
  expect(answer().value).toBe("");
  fireEvent.change(answer(), { target: { value: "Another answer" } });
  rerender(<MessageList sessionId="s2" messages={[]} run={{ ...next, sessionId: "s2" }} />);
  expect(answer().value).toBe("");
});

it("keeps worker reports inside the single work disclosure", () => {
  const { container } = render(<MessageList sessionId="s1" messages={[
    { role: "assistant", speaker: { name: "Research worker" }, job_reply_id: "job-1", text: "### Research details\n\n**Evidence**" },
    { role: "assistant", text: "Here is the answer.", turn_id: "t1", result_status: "completed" },
  ]} />);
  const work = screen.getByRole("button", { name: "Worked" });
  expect(work.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByText("Evidence")).toBeNull();
  expect(container.querySelectorAll("article")).toHaveLength(1);
  expect(screen.getByText("Here is the answer.")).toBeTruthy();
  fireEvent.click(work);
  expect(screen.getByText("Evidence").tagName).toBe("STRONG");
  expect(screen.getByText("Research worker")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
  fireEvent.click(work);
  expect(screen.queryByText("Evidence")).toBeNull();
});

it("keeps the exact same article and markdown DOM nodes when streaming transitions to finalized", () => {
  const streamingRun: SessionRun = {
    ...idleRun,
    status: "streaming",
    turnId: "turn-smooth",
    startedAt: Date.now() - 2000,
    liveText: "Hello **Kageha** smooth stream.",
    activityLabel: "Responding",
  };
  const userMessage = { role: "user" as const, text: "Hi", turn_id: "turn-smooth" };

  const { container, rerender } = render(
    <MessageList sessionId="s1" messages={[userMessage]} run={streamingRun} />,
  );

  const streamingArticle = container.querySelector("article");
  const streamingProse = container.querySelector(".kageha-prose");
  expect(streamingArticle).toBeTruthy();
  expect(streamingProse?.textContent).toContain("Hello Kageha smooth stream.");

  // Simulate atomic onDone commit: liveText moves into messages with same turn_id
  rerender(
    <MessageList
      sessionId="s1"
      messages={[
        userMessage,
        {
          role: "assistant",
          turn_id: "turn-smooth",
          text: "Hello **Kageha** smooth stream.",
          result_status: "completed",
        },
      ]}
      run={{
        ...streamingRun,
        status: "idle",
        liveText: "",
        startedAt: undefined,
        activityLabel: null,
      }}
    />,
  );

  expect(container.querySelector("article")).toBe(streamingArticle);
  expect(container.querySelector(".kageha-prose")).toBe(streamingProse);
});

it("renders assistant messages flush-left without redundant Kageha headers and renders interrupted prose cleanly without an amber alert box", () => {
  const { container } = render(
    <MessageList
      sessionId="s1"
      messages={[
        {
          role: "assistant",
          turn_id: "t1",
          text: "First completed answer.",
          speaker: { name: "Kageha" },
          result_status: "completed",
        },
        {
          role: "user",
          turn_id: "t2",
          text: "Continue please",
        },
        {
          role: "assistant",
          turn_id: "t2",
          text: "Partial answer before interruption.",
          result_status: "cancelled",
        },
      ]}
    />,
  );

  // No redundant "Kageha" header repetition and no pl-7 indent
  expect(screen.queryByText("Kageha")).toBeNull();
  expect(container.querySelector(".pl-7")).toBeNull();

  // Interrupted prose renders directly in .kageha-prose without an amber alert box
  expect(screen.getByText("Partial answer before interruption.")).toBeTruthy();
  expect(container.querySelector("[class*='border-l-[var(--warning)]']")).toBeNull();
  expect(screen.getByText("Cancelled")).toBeTruthy();

  const retry = screen.getByRole("button", { name: "Review prompt" });
  expect(retry.className).toContain("rounded-md");
  expect(retry.className).not.toContain("bg-[var(--accent)]");
});

it("shows custom speaker names and a concise failure with retry", () => {
  render(
    <MessageList
      sessionId="s1"
      messages={[
        {
          role: "assistant",
          turn_id: "t1",
          speaker: { name: "Systems Architect" },
          text: "",
          result_status: "error",
        },
      ]}
    />,
  );

  expect(screen.getByText("Systems Architect")).toBeTruthy();
  expect(screen.getByText("Couldn’t finish this turn.")).toBeTruthy();
});

it("clamps very long user prompts and expands them on click", () => {
  const longPrompt = Array.from({ length: 10 }, (_, i) => `Line ${i + 1}: detailed context for the prompt`).join("\n");
  const { container } = render(
    <MessageList
      sessionId="s1"
      messages={[{ role: "user", turn_id: "u1", text: longPrompt }]}
    />,
  );

  const clampedEl = container.querySelector("[data-clamped='true']");
  expect(clampedEl).toBeTruthy();
  expect(clampedEl?.className).toContain("max-h-[140px]");

  const toggle = screen.getByRole("button", { name: "Show more" });
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(clampedEl!);

  expect(container.querySelector("[data-clamped='true']")).toBeNull();
  expect(screen.getByRole("button", { name: "Show less" }).getAttribute("aria-expanded")).toBe("true");
});

it("offers no Continue on successful answers and keeps copy controls on hover or focus", () => {
  render(<MessageList sessionId="s1" messages={[{ role: "assistant", text: "All done.", result_status: "completed" }]} />);
  expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
  const footer = screen.getByRole("button", { name: "Copy" }).parentElement!;
  expect(footer.className).toContain("opacity-0");
  expect(footer.className).toContain("group-focus-within:opacity-100");
});

it("loads the original prompt with attachments for review without submitting and preserves an existing draft", () => {
  const sendMessage = vi.fn().mockResolvedValue(undefined);
  useAppStore.setState({ activeSessionId: "s1", composerDrafts: {}, sendMessage });
  render(<MessageList sessionId="s1" messages={[
    { role: "user", text: "Check the build", attachments: ["uploads/build.log"] },
    { role: "user", text: "Keep changes minimal", steering: "applied" },
    { role: "user", text: "Continuing after your input" },
    { role: "assistant", text: 'Something went wrong. Please say "continue" to resume.', result_status: "error" },
    { role: "user", text: "Continue" },
    { role: "assistant", text: 'Something went wrong. Please say "continue" to resume.', result_status: "error" },
  ]} />);
  expect(screen.queryByText(/say "continue"/)).toBeNull();
  expect(screen.queryByText("Continue")).toBeNull();
  expect(screen.getAllByText("Couldn’t finish this turn.")).toHaveLength(2);
  fireEvent.click(screen.getByRole("button", { name: "Review prompt" }));
  expect(sendMessage).not.toHaveBeenCalled();
  expect(useAppStore.getState().composerDrafts.s1?.text).toBe("Check the build");
  expect(useAppStore.getState().composerDrafts.s1?.attachments).toEqual([{ path: "uploads/build.log", filename: "build.log" }]);

  // Refuses to overwrite an existing draft.
  useAppStore.getState().updateComposerDraft("s1", (d) => ({ ...d, text: "Unsent draft" }));
  fireEvent.click(screen.getByRole("button", { name: "Review prompt" }));
  expect(useAppStore.getState().composerDrafts.s1?.text).toBe("Unsent draft");
  expect(sendMessage).not.toHaveBeenCalled();
});

it("contains canvas actions and routine notices inside work", () => {
  render(<MessageList sessionId="s1" messages={[
    { role: "user", text: 'User clicked "Approve plan" (action "approve") in canvas block "review" (board version 1)' },
    { role: "system", text: "Browser connected" },
    { role: "assistant", text: "Approved.", result_status: "completed" },
  ]} />);
  expect(screen.getAllByTestId("work-progress-block")).toHaveLength(1);
  expect(screen.queryByText("Approve plan")).toBeNull();
  expect(screen.queryByText("Browser connected")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Worked" }));
  expect(screen.getByText("Approve plan")).toBeTruthy();
  expect(screen.getByText("Browser connected")).toBeTruthy();
});

it("shows Review prompt for a failed live request and preserves partial answer text", () => {
  const run: SessionRun = {
    ...idleRun, status: "error", liveText: "Partial answer.", liveThinking: "Checking **evidence**", error: "Provider unavailable",
  };
  const { container } = render(<MessageList sessionId="s1" messages={[{ role: "user", text: "Check sources" }]} run={run} />);
  expect(screen.getByText("Partial answer.")).toBeTruthy();
  expect(screen.getByText("Provider/auth · Provider unavailable")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Review prompt" })).toBeTruthy();
  expect(container.querySelectorAll("article")).toHaveLength(1);
  expect(screen.getByRole("button", { name: "Worked" }).getAttribute("aria-expanded")).toBe("false");
});

it.each(["Found the source.", 'Found the source.\n\nSomething went wrong. Say "continue" to resume.'])("keeps partial progress and names the failed step: %s", (text) => {
  render(<MessageList sessionId="s1" messages={[
    { role: "user", text: "Run cargo check" },
    { role: "assistant", text, result_status: "failed", tools: [
      { id: "t", name: "shell", status: "error", args_preview: '{"command":"cargo check"}', error_preview: "Command failed" },
    ] },
  ]} />);
  expect(screen.getByText("Found the source.")).toBeTruthy();
  expect(screen.getByText("Tool · Step failed · Ran command · cargo check")).toBeTruthy();
  expect(screen.getAllByRole("button", { name: "Review prompt" })).toHaveLength(1);
});

it("collapses browser screenshots by default while keeping regular image attachments visible", () => {
  render(
    <MessageList
      sessionId="s1"
      messages={[
        {
          role: "assistant",
          text: "Captured requested pages.",
          attachments: [
            "artifacts/browser/shot-1796827530969.jpg",
            "artifacts/browser/shot-1796827530970.png",
            "outputs/chart.png",
          ],
          result_status: "completed",
        },
      ]}
    />,
  );
  expect(screen.getByAltText("chart.png")).toBeTruthy();
  expect(screen.queryByAltText("shot-1796827530969.jpg")).toBeNull();

  const toggle = screen.getByRole("button", { name: "Browser captures · 2 screenshots" });
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(toggle);
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  expect(screen.getByAltText("shot-1796827530969.jpg")).toBeTruthy();
  expect(screen.getByAltText("shot-1796827530970.png")).toBeTruthy();
});

it("bounds huge image/player sets, dedups attachments & markdown images, promotes captures, and falls back on broken embedded images", () => {
  const many = ["", "../secret", "/api/sessions/other/files/x.png", "api/sessions/other/files/y.png", { path: "", url: "javascript:alert(1)" }, "workspace/frame-0.jpg", { path: "workspace/frame-0.jpg", filename: "frame-0.jpg" }, ...Array.from({ length: 29 }, (_, i) => `workspace/frame-${i + 1}.jpg`)];
  const { unmount } = render(
    <MessageList
      sessionId="s1"
      messages={[{ role: "assistant", text: "Done.", attachments: [...many, "a.mp4", "b.mp4", "c.mp4", "d.mp4", "e.mp4"], result_status: "completed" }]}
    />,
  );
  expect(screen.getAllByRole("img")).toHaveLength(4);
  fireEvent.click(screen.getByRole("button", { name: "+26 more images" }));
  expect(screen.getAllByRole("img")).toHaveLength(16);
  fireEvent.click(screen.getByRole("button", { name: "Show fewer images" }));
  expect(screen.getAllByRole("img")).toHaveLength(4);
  fireEvent.click(screen.getByRole("button", { name: "+4 more recordings" }));
  expect(document.querySelectorAll("video")).toHaveLength(4);
  expect(document.querySelectorAll("video")[1]?.getAttribute("preload")).toBe("none");
  unmount();

  const openFile = vi.fn();
  useAppStore.setState({ openFileInInspector: openFile });
  const { container } = render(
    <MessageList
      sessionId="s1"
      messages={[{
        role: "assistant",
        text: "![Cover](outputs/cover.jpg?v=1#top)\n[![Thumb](outputs/thumb.png)](outputs/spec.pdf#page=2)\nSee `workspace/artifacts/browser/panel-1.png`.\n![Other](/api/sessions/other/files/outputs/local.png)\n![BadPdf](outputs/spec.pdf)",
        attachments: [
          "workspace/outputs/cover.jpg",
          "workspace/outputs/thumb.png",
          "workspace/outputs/local.png",
          "workspace/outputs/film.mp4",
          "workspace/artifacts/browser/panel-1.png",
          "workspace/outputs/spec.pdf",
          "workspace/outputs/01.pdf", "workspace/outputs/02.pdf", "workspace/outputs/03.pdf", "workspace/outputs/04.pdf",
        ],
        result_status: "completed",
      }]}
    />,
  );
  expect(container.querySelectorAll("video")).toHaveLength(1);
  // Promoted browser capture + local.png (not suppressed by foreign session link) are ImageCards; cover & thumb are embedded.
  expect(screen.queryByRole("button", { name: /Browser capture/ })).toBeNull();
  expect(screen.getByAltText("panel-1.png")).toBeTruthy();
  expect(screen.getByAltText("local.png")).toBeTruthy();
  expect(screen.getAllByAltText("Cover")).toHaveLength(1);
  // All 5 PDFs (spec + 01..04) keep 1-click download chips; clicking linked thumbnail opens spec.pdf (not lightbox).
  expect(screen.getByTitle("workspace/outputs/spec.pdf")).toBeTruthy();
  fireEvent.click(screen.getByAltText("Thumb"));
  expect(openFile).toHaveBeenCalledWith("outputs/spec.pdf");
  // Broken embedded Markdown image swaps in-place to a clickable fallback link (even without attachments).
  fireEvent.error(screen.getByAltText("Cover"));
  expect(screen.getByTitle("outputs/cover.jpg")).toBeTruthy();
});

it("renders an interactive browser handoff card in chat so the user can hand control back directly", async () => {
  const { api } = await import("../../lib/api");
  const browserCommand = vi.spyOn(api, "browserCommand").mockResolvedValue({ ok: true });
  const run: SessionRun = {
    ...idleRun,
    status: "streaming",
    turnId: "t-handoff",
    browserHandoff: { id: "h-42", state: "taken", reason: "Complete verification in Chrome, then hand back control." },
  };
  useAppStore.setState({ runsById: { s1: run } });

  render(<MessageList sessionId="s1" messages={[{ role: "user", turn_id: "t-handoff", text: "submit it" }]} run={run} />);
  expect(screen.getByTestId("browser-handoff-card")).toBeTruthy();
  expect(screen.getByText("Complete verification in Chrome, then hand back control.")).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "I've released control — continue" }));
  await vi.waitFor(() => {
    expect(browserCommand).toHaveBeenCalledWith("s1", "lease", { action: "return", handoffId: "h-42" });
  });
  expect(useAppStore.getState().runsById.s1?.browserHandoff).toBeNull();
});

it("resyncs and dismisses a stale browser handoff card when the server reports Browser handoff changed", async () => {
  const { api } = await import("../../lib/api");
  vi.spyOn(api, "browserCommand").mockRejectedValueOnce(new Error("Browser handoff changed"));
  const getSessionState = vi.spyOn(api, "getSessionState").mockResolvedValueOnce({ open_handoffs: [] });
  const run: SessionRun = {
    ...idleRun,
    status: "streaming",
    turnId: "t-new",
    browserHandoff: { id: "h-stale", state: "waiting", reason: "Old Netlify login handoff" },
  };
  useAppStore.setState({ activeSessionId: "s1", runsById: { s1: run } });

  render(<MessageList sessionId="s1" messages={[{ role: "user", turn_id: "t-new", text: "edit video" }]} />);
  expect(screen.getByTestId("browser-handoff-card")).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "I've released control — continue" }));
  await vi.waitFor(() => {
    expect(getSessionState).toHaveBeenCalledWith("s1");
    expect(useAppStore.getState().runsById.s1?.browserHandoff).toBeNull();
  });
  expect(screen.queryByTestId("browser-handoff-card")).toBeNull();
});

it("renders an inline computer handoff card after an idle paused turn and hands back control + resumes in one click", async () => {
  const { api } = await import("../../lib/api");
  const computerOp = vi.spyOn(api, "computerOp").mockResolvedValue({ ok: true });
  const sendMessage = vi.fn().mockResolvedValue(true);
  const run: SessionRun = {
    ...idleRun,
    status: "idle",
    turnId: "t-comp",
    computerHandoff: { state: "waiting", reason: "Physical mouse activity paused desktop control." },
  };
  useAppStore.setState({ runsById: { s1: run }, sendMessage });

  render(
    <MessageList
      sessionId="s1"
      messages={[
        { role: "user", turn_id: "t-comp", text: "donbe" },
        { role: "assistant", turn_id: "t-comp", text: "Please return control in the Computer panel.", result_status: "completed" },
      ]}
      run={run}
    />,
  );

  expect(screen.getByTestId("computer-handoff-card")).toBeTruthy();
  expect(screen.getByText("Physical mouse activity paused desktop control.")).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "Hand back control & continue" }));
  await vi.waitFor(() => {
    expect(computerOp).toHaveBeenCalledWith("s1", "lease", { action: "return" }, undefined);
  });
  expect(useAppStore.getState().runsById.s1?.computerHandoff).toBeNull();
  expect(sendMessage).toHaveBeenCalledWith("Computer control returned — please continue.", { sessionId: "s1" });
});

it("renders direct macOS permission dialog buttons when computer permissions are missing", async () => {
  const { api } = await import("../../lib/api");
  const computerOp = vi.spyOn(api, "computerOp").mockResolvedValue({
    ok: true,
    input_monitoring: true,
    accessibility: false,
    screen_recording: false,
  });
  const run: SessionRun = {
    ...idleRun,
    status: "idle",
    turnId: "t-perm",
    computerHandoff: {
      state: "waiting",
      kind: "permissions",
      missing_permissions: ["input_monitoring", "accessibility", "screen_recording"],
      reason: "Kageha Computer needs macOS permissions.",
    },
  };
  useAppStore.setState({ runsById: { s1: run } });

  render(
    <MessageList
      sessionId="s1"
      messages={[{ role: "assistant", turn_id: "t-perm", text: "Enable permissions in System Settings.", result_status: "completed" }]}
      run={run}
    />,
  );

  fireEvent.click(screen.getByRole("button", { name: "Allow Input Monitoring" }));
  await vi.waitFor(() => {
    expect(computerOp).toHaveBeenCalledWith("s1", "permission", { kind: "input_monitoring", open_settings: true });
  });
  await screen.findByRole("button", { name: "Input Monitoring enabled" });

  // Clicking a still-denied permission displays the macOS stale-TCC remove/re-add tip.
  fireEvent.click(screen.getByRole("button", { name: "Allow Accessibility" }));
  await screen.findByText(/Already switched on in System Settings/i);
});

it("renders AnsweredQuestionsCard inline above TaskPlanCard and persists without chat bubbles", () => {
  const summary = { id: "q1", turn_id: "t1", items: [{ question: "Squash?", answer: "(Recommended) After plan" }, { question: "Push?", answer: "Force", write_in: true }] };
  const tools = [{ id: "c1", name: "shell", status: "done", args_preview: '{"command":"git log"}' }, { id: "c2", name: "ask_human", status: "done" }];
  const userMessage = { role: "user" as const, text: "squash commits", turn_id: "t1" };
  const liveRun: SessionRun = {
    ...idleRun, status: "streaming", turnId: "t1", startedAt: Date.now() - 4000, answeredQuestions: [summary],
    taskPlan: { turn_id: "t1", revision: 1, done: 0, total: 1, steps: [{ id: "s1", label: "Squash", status: "in_progress" }] },
    tools: { c1: tools[0], c2: tools[1] }, toolOrder: ["c1", "c2"],
  };
  const { container, rerender } = render(<MessageList sessionId="s1" messages={[userMessage]} run={liveRun} />);
  expect(screen.getByTestId("answered-questions-card").compareDocumentPosition(screen.getByTestId("task-plan-card")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(screen.getByText("(write-in)")).toBeTruthy();

  rerender(<MessageList sessionId="s1" messages={[userMessage, { role: "assistant", turn_id: "t1", text: "Done.", result_status: "completed", answered_questions: [summary], tools }]} run={{ ...idleRun, turnId: "t1", answeredQuestions: [] }} />);
  expect(screen.getAllByTestId("answered-questions-card")).toHaveLength(1);
  expect(container.querySelectorAll("article")).toHaveLength(1);
  expect(screen.getByRole("button", { name: "Ran command" })).toBeTruthy();
});

it("shows incomplete task plan inline and a 1-click Continue from step 6 button on interrupted turns", () => {
  const resumeTurn = vi.fn().mockResolvedValue(true);
  const plan = {
    turn_id: "t-int",
    revision: 5,
    done: 5,
    total: 7,
    steps: [1, 2, 3, 4, 5, 6, 7].map((n) => ({
      id: `s${n}`,
      label: `Task ${n}`,
      status: n <= 5 ? "done" as const : "pending" as const,
    })),
  };
  useAppStore.setState({
    activeSessionId: "s1",
    resumeTurn,
    detailsById: { s1: { session_id: "s1", updated_at: 1, messages: [], task_plan: plan } },
    runsById: { s1: { ...idleRun, turnId: "t-int", taskPlan: plan } },
  });

  render(
    <MessageList
      sessionId="s1"
      messages={[
        { role: "user", turn_id: "t-int", text: "Draw architecture diagram" },
        {
          role: "assistant",
          turn_id: "t-int",
          text: "Kageha restarted while working on this request, so it stopped before finishing. Reply again to retry.",
          result_status: "interrupted",
          failure_code: "runtime_disconnected",
          resume: { allowed: true, reason: null },
        },
      ]}
      run={{ ...idleRun, turnId: "t-int", taskPlan: plan }}
    />,
  );

  expect(screen.getByTestId("task-plan-card")).toBeTruthy();
  expect(screen.getByText("Task 5")).toBeTruthy();
  expect(screen.getByText("Task 6")).toBeTruthy();
  const btn = screen.getByRole("button", { name: "Continue from step 6" });
  fireEvent.click(btn);
  expect(resumeTurn).toHaveBeenCalledWith("s1", "t-int", { label: "Continue from step 6", taskPlan: plan });
});

it("shows a past runtime interruption without a network alarm or empty work disclosure", () => {
  render(<MessageList sessionId="s1" messages={[
    { role: "assistant", turn_id: "old", text: "Kageha restarted while working.", result_status: "interrupted", failure_code: "runtime_disconnected" },
    { role: "user", turn_id: "next", text: "What happened?" },
  ]} />);
  expect(screen.getByText("Interrupted before finishing.")).toBeTruthy();
  expect(screen.queryByText(/Connection lost/)).toBeNull();
  expect(screen.queryByText("Worked")).toBeNull();
});
