import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { TaskPlanCard } from "./TaskPlanCard";
import { AnsweredQuestionsCard, QuestionCard } from "./QuestionCard";
import { PreviewInspector } from "../inspector/PreviewInspector";
import { ApiError } from "../../lib/api";
import { useAppStore } from "../../store/appStore";

describe("TaskPlanCard", () => {
  it("renders plain done, active and pending rows without a focus footer", () => {
    render(
      <TaskPlanCard
        streaming
        plan={{
          revision: 2,
          done: 1,
          total: 3,
          steps: [
            { id: "a", label: "Audit backend control APIs", status: "done" },
            { id: "b", label: "Wire agent-driven right panel", status: "in_progress" },
            { id: "c", label: "Test and verify end-to-end live", status: "pending" },
          ],
          focus: "Wiring agent-driven right panel state in appStore",
        }}
      />,
    );
    expect(screen.getByText("Audit backend control APIs")).toBeTruthy();
    expect(screen.getByText("Wire agent-driven right panel")).toBeTruthy();
    expect(screen.getByText("Test and verify end-to-end live")).toBeTruthy();
    expect(
      screen.queryByText("Wiring agent-driven right panel state in appStore"),
    ).toBeNull();
    expect(screen.getByLabelText("Done")).toBeTruthy();
    expect(screen.getByLabelText("In progress")).toBeTruthy();
    expect(screen.getByLabelText("Pending")).toBeTruthy();
  });
});

describe("QuestionCard", () => {
  it("submits structured answers, guards empty submit, and supports blocking/nonblocking custom text", async () => {
    const answerQuestion = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ answerQuestion });
    const { rerender } = render(
      <QuestionCard
        sessionId="s1"
        question={{
          approval_id: "q1", action: "ask_human", detail: "Deploy", nonblocking: true,
          fields: [
            { id: "env", type: "radio", label: "Environment", required: true, options: [{ value: "staging", label: "Staging" }, { value: "prod", label: "Prod" }] },
            { id: "formats", type: "checkbox", label: "Outputs", options: [{ value: "pdf", label: "PDF" }, { value: "zip", label: "ZIP" }] },
            { id: "note", type: "text", label: "Release note" },
            { id: "notify", type: "confirm", label: "Notify team?", required: true },
          ],
        }}
      />,
    );
    fireEvent.click(screen.getByLabelText("Staging"));
    fireEvent.click(screen.getByLabelText("PDF"));
    fireEvent.click(screen.getByLabelText("ZIP"));
    fireEvent.change(screen.getByLabelText("Release note"), { target: { value: "v1.2" } });
    fireEvent.click(screen.getByRole("button", { name: "Yes" }));
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Submit" })); });
    expect(answerQuestion).toHaveBeenCalledWith("s1", "q1", { answers: { env: "staging", formats: ["pdf", "zip"], note: "v1.2", notify: true } });

    // Nonblocking free-text custom answer
    fireEvent.change(screen.getByLabelText("Or specify a custom response in text"), { target: { value: "Quiet dark theme" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Send text" })); });
    expect(answerQuestion).toHaveBeenLastCalledWith("s1", "q1", { custom_answer: "Quiet dark theme" });

    // Blocking form leaves free-text to composer and rejects empty {} submit
    rerender(<QuestionCard sessionId="s1" question={{
      approval_id: "q2", action: "ask_human", detail: "Style", allow_custom: true,
      fields: [{ id: "style", type: "radio", label: "Style", options: [{ value: "minimal", label: "Minimal" }] }],
    }} />);
    expect(screen.queryByRole("textbox")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));
    expect(screen.getByRole("alert").textContent).toContain("answer at least one");
  });

  it("supports inline Other on radio/checkbox/legacy, respects allow_custom=false, and renders numbered badges + AnsweredQuestionsCard", async () => {
    const answerQuestion = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ answerQuestion });
    const { container, rerender } = render(
      <QuestionCard
        sessionId="s2"
        question={{
          approval_id: "q-other", action: "ask_human", detail: "Prefs",
          fields: [
            { id: "style", type: "radio", label: "Style", required: true, options: [{ value: "min", label: "Minimal" }] },
            { id: "tags", type: "checkbox", label: "Tags", options: [{ value: "fast", label: "Fast" }] },
          ],
        }}
      />,
    );
    expect(screen.getByText("2 questions")).toBeTruthy();
    expect([...container.querySelectorAll("[data-index]")].map((el) => el.getAttribute("data-index"))).toEqual(["1", "2", "1", "2"]);
    const [otherRadio, otherCheck] = screen.getAllByLabelText("Other");
    fireEvent.click(otherRadio);
    fireEvent.change(screen.getByLabelText("Other for Style"), { target: { value: "Editorial" } });
    fireEvent.click(screen.getByLabelText("Fast"));
    fireEvent.click(otherCheck);
    fireEvent.change(screen.getByLabelText("Other for Tags"), { target: { value: "offline" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Submit" })); });
    expect(answerQuestion).toHaveBeenCalledWith("s2", "q-other", { answers: { style: "Editorial", tags: ["fast", "offline"] } });

    // Legacy quick options, Other…, and Skip
    rerender(<QuestionCard sessionId="s2" question={{ approval_id: "q-leg", action: "ask_human", detail: "Continue?", options: ["Yes", "No"] }} />);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Yes" })); });
    expect(answerQuestion).toHaveBeenLastCalledWith("s2", "q-leg", { answer: "Yes" });
    fireEvent.click(screen.getByRole("button", { name: "Other…" }));
    fireEvent.change(screen.getByLabelText("Other answer"), { target: { value: "Tomorrow" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Send" })); });
    expect(answerQuestion).toHaveBeenLastCalledWith("s2", "q-leg", { custom_answer: "Tomorrow" });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Skip" })); });
    expect(answerQuestion).toHaveBeenLastCalledWith("s2", "q-leg", { skip: true });

    // Closed choice hides Other
    rerender(<QuestionCard sessionId="s2" question={{ approval_id: "q-c", action: "ask_human", detail: "Mode", allow_custom: false, fields: [{ id: "m", type: "radio", label: "Mode", options: [{ value: "a", label: "A" }] }] }} />);
    expect(screen.queryByLabelText("Other")).toBeNull();

    // Filled AnsweredQuestionsCard
    rerender(<AnsweredQuestionsCard group={{ id: "g1", turn_id: "t1", items: [
      { question: "Squash?", answer: "(Recommended) After plan" },
      { question: "Push?", answer: "Force", write_in: true },
      { question: "Bench?", answer: null, skipped: true },
    ] }} />);
    expect(screen.getByText("3 questions")).toBeTruthy();
    expect(screen.getByText("(write-in)")).toBeTruthy();
    expect(screen.getByText("Skipped")).toBeTruthy();
  });

  it("clears draft and notifies via toast on 409 stale question error", async () => {
    const pushToast = vi.fn();
    useAppStore.setState({ answerQuestion: vi.fn().mockRejectedValueOnce(new ApiError(409, "This question is no longer waiting for a response")), pushToast });
    const drafts = new Map([["s3:q-stale", { text: "", answers: { login: "yes" }, other: {} }]]);
    render(<QuestionCard sessionId="s3" drafts={drafts} question={{ approval_id: "q-stale", action: "ask_human", detail: "Signed in?", nonblocking: true, fields: [{ id: "login", type: "radio", label: "Signed in?", options: [{ value: "yes", label: "Yes" }] }] }} />);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Submit" })); });
    expect(drafts.has("s3:q-stale")).toBe(false);
    expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ title: "This question is no longer waiting for a response", tone: "info", sessionId: "s3" }));
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("PreviewInspector", () => {
  it("renders isolated sandboxed iframe, viewport toggles, and Stop server button", () => {
    const closeSessionPreview = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      activeSessionId: "sess-preview",
      closeSessionPreview,
      previewBySession: {
        "sess-preview": {
          token: "tok123",
          mode: "proxy",
          title: "Transformer Explorer",
          port: 43121,
          job_id: "job-abc",
          url: "http://127.0.0.1:59999/p/tok123/",
        },
      },
    });

    render(<PreviewInspector />);
    const frame = screen.getByTitle("Transformer Explorer") as HTMLIFrameElement;
    expect(frame.src).toBe("http://127.0.0.1:59999/p/tok123/");
    expect(frame.getAttribute("sandbox")).toContain("allow-scripts");
    expect(frame.getAttribute("sandbox")).not.toContain("allow-same-origin");

    fireEvent.click(screen.getByRole("button", { name: "Preview options" }));
    fireEvent.click(screen.getByRole("button", { name: "Mobile (390px)" }));
    expect(frame.style.width).toBe("390px");

    fireEvent.click(screen.getByRole("button", { name: /Stop/i }));
    expect(closeSessionPreview).toHaveBeenCalledWith("sess-preview", true);
  });
});
