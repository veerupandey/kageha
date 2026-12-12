import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { TaskPlanCard } from "./TaskPlanCard";
import { AnsweredQuestionsCard, QuestionCard } from "./QuestionCard";
import { PreviewInspector } from "../inspector/PreviewInspector";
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
          focus_started_ms: Date.now() - 5000,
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
  it("submits structured text, radio, checkbox, select, and confirm answers", async () => {
    const answerQuestion = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ answerQuestion });

    render(
      <QuestionCard
        sessionId="sess-1"
        question={{
          approval_id: "question-1",
          action: "ask_human",
          detail: "Configure deployment",
          question: "Configure deployment",
          nonblocking: true,
          fields: [
            { id: "env", type: "radio", label: "Environment", required: true, options: [{ value: "staging", label: "Staging" }, { value: "prod", label: "Prod" }] },
            { id: "formats", type: "checkbox", label: "Outputs", options: [{ value: "pdf", label: "PDF" }, { value: "zip", label: "ZIP" }] },
            { id: "note", type: "text", label: "Release note", placeholder: "Optional note" },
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

    expect(answerQuestion).toHaveBeenCalledWith("sess-1", "question-1", {
      answers: {
        env: "staging",
        formats: ["pdf", "zip"],
        note: "v1.2",
        notify: true,
      },
    });
  });

  it("keeps blocking choices inline and leaves custom text to the composer", () => {
    render(<QuestionCard sessionId="sess-1" question={{
      approval_id: "question-2", action: "ask_human", detail: "Choose style", allow_custom: true,
      fields: [{ id: "style", type: "radio", label: "Style", required: true, options: [{ value: "minimal", label: "Minimal" }] }],
    }} />);
    expect(screen.getByLabelText("Minimal")).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByRole("button", { name: "Send text" })).toBeNull();
    expect(screen.getByText("Choose an option or reply in the composer.")).toBeTruthy();
  });

  it("preserves nonblocking custom answers because the composer is not answering them", async () => {
    const answerQuestion = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ answerQuestion });
    render(<QuestionCard sessionId="sess-1" question={{
      approval_id: "question-3", action: "ask_human", detail: "Choose style", nonblocking: true,
      fields: [{ id: "style", type: "radio", label: "Style", options: [{ value: "minimal", label: "Minimal" }] }],
    }} />);
    fireEvent.change(screen.getByLabelText("Or specify a custom response in text"), { target: { value: "Quiet dark theme" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Send text" })); });
    expect(answerQuestion).toHaveBeenCalledWith("sess-1", "question-3", { custom_answer: "Quiet dark theme" });
  });

  it("preserves legacy option and skip payloads without a duplicate input", async () => {
    const answerQuestion = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ answerQuestion });
    render(<QuestionCard sessionId="sess-2" question={{ approval_id: "q4", action: "ask_human", detail: "Continue?", options: ["Yes", "No"] }} />);
    expect(screen.queryByRole("textbox")).toBeNull();
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Yes" })); });
    expect(answerQuestion).toHaveBeenCalledWith("sess-2", "q4", { answer: "Yes" });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Skip" })); });
    expect(answerQuestion).toHaveBeenLastCalledWith("sess-2", "q4", { skip: true });
  });

  it("supports inline Other custom input on radio, checkbox, and quick options, and hides it when allow_custom is false", async () => {
    const answerQuestion = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ answerQuestion });
    const { rerender } = render(
      <QuestionCard
        sessionId="sess-3"
        question={{
          approval_id: "q-other",
          action: "ask_human",
          detail: "Pick preferences",
          fields: [
            { id: "style", type: "radio", label: "Style", required: true, options: [{ value: "minimal", label: "Minimal" }] },
            { id: "tags", type: "checkbox", label: "Tags", options: [{ value: "fast", label: "Fast" }] },
          ],
        }}
      />,
    );
    expect(screen.queryByRole("textbox")).toBeNull();
    const otherInputs = screen.getAllByLabelText("Other");
    fireEvent.click(otherInputs[0]);
    fireEvent.change(screen.getByLabelText("Other for Style"), { target: { value: "Editorial serif" } });
    fireEvent.click(screen.getByLabelText("Fast"));
    fireEvent.click(otherInputs[1]);
    fireEvent.change(screen.getByLabelText("Other for Tags"), { target: { value: "offline-first" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Submit" })); });
    expect(answerQuestion).toHaveBeenCalledWith("sess-3", "q-other", {
      answers: { style: "Editorial serif", tags: ["fast", "offline-first"] },
    });

    rerender(<QuestionCard sessionId="sess-3" question={{ approval_id: "q-legacy-other", action: "ask_human", detail: "Continue?", options: ["Yes", "No"] }} />);
    fireEvent.click(screen.getByRole("button", { name: "Other…" }));
    fireEvent.change(screen.getByLabelText("Other answer"), { target: { value: "Wait until tomorrow" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Send" })); });
    expect(answerQuestion).toHaveBeenLastCalledWith("sess-3", "q-legacy-other", { custom_answer: "Wait until tomorrow" });

    rerender(
      <QuestionCard
        sessionId="sess-3"
        question={{
          approval_id: "q-strict",
          action: "ask_human",
          detail: "Closed choice",
          allow_custom: false,
          fields: [{ id: "mode", type: "radio", label: "Mode", options: [{ value: "a", label: "A" }] }],
        }}
      />,
    );
    expect(screen.queryByLabelText("Other")).toBeNull();
  });

  it("renders numbered option badges, question count header, and filled AnsweredQuestionsCard", () => {
    const { container, rerender } = render(
      <QuestionCard
        sessionId="sess-num"
        question={{
          approval_id: "q-num", action: "ask_human", detail: "Git history", question: "Git history",
          fields: [
            { id: "when", type: "radio", label: "When to squash?", required: true, options: [{ value: "plan", label: "(Recommended) After plan" }, { value: "now", label: "Now" }] },
            { id: "push", type: "radio", label: "Force-push?", required: true, options: [{ value: "yes", label: "Yes" }] },
          ],
        }}
      />,
    );
    expect(screen.getByText("2 questions")).toBeTruthy();
    expect([...container.querySelectorAll("[data-index]")].map((el) => el.getAttribute("data-index"))).toEqual(["1", "2", "3", "1", "2"]);

    rerender(
      <AnsweredQuestionsCard
        group={{
          id: "q-summary-1", turn_id: "t1",
          items: [
            { question: "When should we squash?", answer: "(Recommended) After plan" },
            { question: "Force-push main?", answer: "#1 and delete branches", write_in: true },
            { question: "Run benchmarks?", answer: null, skipped: true },
          ],
        }}
      />,
    );
    expect(screen.getByText("3 questions")).toBeTruthy();
    expect(screen.getByText("(Recommended) After plan")).toBeTruthy();
    expect(screen.getByText("(write-in)")).toBeTruthy();
    expect(screen.getByText("Skipped")).toBeTruthy();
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
