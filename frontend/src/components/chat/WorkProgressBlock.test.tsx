import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { WorkProgressBlock } from "./WorkProgressBlock";
import { useAppStore } from "../../store/appStore";
import type { TaskPlan, ToolCall } from "../../lib/types";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const plan: TaskPlan = {
  revision: 1, done: 1, total: 2, focus: "Checking changes",
  steps: [{ id: "1", label: "Read source", status: "done" }, { id: "2", label: "Run checks", status: "in_progress" }],
};
const tool: ToolCall = { id: "cmd", name: "shell", status: "running", args_preview: '{"command":"cargo check"}' };

describe("WorkProgressBlock", () => {
  it("shows the checklist inline while live and keeps workers, reasoning and notices in the expandable disclosure", () => {
    const setInspectorOpen = vi.fn();
    useAppStore.setState({ setInspectorOpen });
    render(<WorkProgressBlock mode="live" plan={plan} tools={[tool]} reasoning="**Checking** the source" workers={[{ id: "w1", title: "Code audit", status: "running" }]} startedAt={Date.now() - 4000}>
      <p>Browser updated</p>
    </WorkProgressBlock>);
    // Antigravity style: inline checklist card is visible while live, focus + timer is the expandable row below it.
    expect(screen.getByTestId("task-plan-card")).toBeTruthy();
    expect(screen.getByText("Run checks")).toBeTruthy();
    const toggle = screen.getByRole("button", { name: "Checking changes 4s" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("Code audit")).toBeNull();
    expect(screen.queryByText("Browser updated")).toBeNull();
    fireEvent.click(toggle);
    expect(screen.getByText("Checking").tagName).toBe("STRONG");
    expect(screen.getByText("Browser updated")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Code audit" }));
    expect(setInspectorOpen).toHaveBeenCalledWith(true, "subagents");
  });

  it.each(["Thinking… — Thinking…", "Thinking… · Thinking…"])("deduplicates %s in the live row", (activityLabel) => {
    const { container } = render(<WorkProgressBlock mode="live" tools={[]} activityLabel={activityLabel} />);
    expect(screen.getByRole("button", { name: "Thinking… 0s" })).toBeTruthy();
    expect(container.querySelector("p")).toBeNull();
  });

  it("shows only a completed summary until expanded, including plan-only turns", () => {
    render(<WorkProgressBlock mode="completed" plan={plan} tools={[]} durationSec={8} />);
    const toggle = screen.getByRole("button", { name: "Worked for 8s · 2 steps" });
    expect(screen.queryByText("Read source")).toBeNull();
    fireEvent.click(toggle);
    expect(screen.getByText("Read source")).toBeTruthy();
    fireEvent.click(toggle);
    expect(screen.queryByTestId("work-trace-drawer")).toBeNull();
  });

  it.each(["live", "completed"] as const)("keeps failures collapsed by default in %s mode and expands on click", (mode) => {
    render(<WorkProgressBlock mode={mode} tools={[{ ...tool, status: "failed" }]} />);
    const toggle = screen.getByRole("button");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("work-trace-drawer")).toBeNull();
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("cargo check")).toBeTruthy();
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("work-trace-drawer")).toBeNull();
  });

  it("stays collapsed when a new failure arrives after user collapsed earlier work", () => {
    const { rerender } = render(<WorkProgressBlock mode="live" tools={[tool]} />);
    const toggle = screen.getByRole("button");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    rerender(<WorkProgressBlock mode="live" tools={[{ ...tool, status: "failed" }]} />);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("work-trace-drawer")).toBeNull();
  });

  it("clamps long markdown reasoning and lets the user expand it", () => {
    render(<WorkProgressBlock mode="completed" tools={[]} reasoning={"**Evidence** and a detailed explanation. ".repeat(30)} />);
    fireEvent.click(screen.getByRole("button", { name: "Worked" }));
    expect(screen.getAllByText("Evidence")[0].tagName).toBe("STRONG");
    const more = screen.getByRole("button", { name: "Show more" });
    expect(more.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(more);
    expect(screen.getByRole("button", { name: "Show less" }).getAttribute("aria-expanded")).toBe("true");
  });

  it("uses Antigravity-style natural activity summaries for browser and multi-tool turns", () => {
    const tools: ToolCall[] = [
      { id: "b1", name: "browser", status: "done", args_preview: '{"action":"navigate","url":"https://www.bareandfair.com"}' },
      { id: "b2", name: "browser", status: "done", args_preview: '{"action":"screenshot"}' },
    ];
    const { rerender } = render(<WorkProgressBlock mode="completed" tools={tools} durationSec={12} />);
    const toggle = screen.getByRole("button", { name: "Browsed bareandfair.com" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText(/2 actions/)).toBeNull();
    fireEvent.click(toggle);
    expect(screen.getByText("2 actions · bareandfair.com")).toBeTruthy();

    rerender(
      <WorkProgressBlock
        mode="completed"
        tools={[
          { id: "r1", name: "read_file", status: "done", args_preview: '{"path":"a.rs"}' },
          { id: "r2", name: "read_file", status: "done", args_preview: '{"path":"b.rs"}' },
          { id: "c1", name: "shell", status: "done", args_preview: '{"command":"cargo test"}' },
          { id: "e1", name: "edit_file", status: "done", args_preview: '{"path":"a.rs"}' },
        ]}
      />,
    );
    expect(screen.getByRole("button", { name: "Explored files, ran command, edited file" })).toBeTruthy();
  });

  it("shows a replaceable muted live intent caption and interleaves notes with tools in the expanded timeline", () => {
    const tools: ToolCall[] = [
      { id: "c1", name: "shell", status: "failed", args_preview: '{"command":"hdiutil attach app.dmg"}', error_preview: "no mountable file systems" },
      { id: "c2", name: "computer_launch_app", status: "running", args_preview: '{"app":"DeepAI"}' },
    ];
    const timeline = [
      { kind: "note" as const, id: "n1", text: "Trying to mount the disk image." },
      { kind: "note" as const, id: "n2", text: "Trying to mount the disk image." },
      { kind: "tool" as const, id: "c1" },
      { kind: "note" as const, id: "n3", text: "Mounting failed — extracting and launching directly." },
      { kind: "tool" as const, id: "c2" },
    ];

    const { rerender } = render(
      <WorkProgressBlock mode="live" tools={tools} timeline={timeline} startedAt={Date.now() - 2000} />,
    );

    // Default collapsed live view shows only the latest note as a quiet 2-line caption.
    const caption = screen.getByTestId("live-intent-caption");
    expect(caption.textContent).toBe("Mounting failed — extracting and launching directly.");
    expect(screen.queryByTestId("work-trace-drawer")).toBeNull();

    // Streaming a live answer hides the caption so prose never duplicates.
    rerender(<WorkProgressBlock mode="live" tools={tools} timeline={timeline} hasLiveAnswer startedAt={Date.now() - 2000} />);
    expect(screen.queryByTestId("live-intent-caption")).toBeNull();

    // Clicking the caption opens the chronological timeline with deduplicated retry count (×2).
    rerender(<WorkProgressBlock mode="live" tools={tools} timeline={timeline} startedAt={Date.now() - 2000} />);
    fireEvent.click(screen.getByTestId("live-intent-caption"));
    expect(screen.getByTestId("work-trace-drawer")).toBeTruthy();
    expect(screen.getAllByTestId("timeline-step-note")).toHaveLength(2);
    expect(screen.getByText("×2")).toBeTruthy();
    expect(screen.getByTestId("tool-error-hint").textContent).toContain("no mountable file systems");

    // Completed turns hide the live caption and summarize computer tools cleanly.
    rerender(
      <WorkProgressBlock
        mode="completed"
        tools={[{ id: "c2", name: "computer_launch_app", status: "done" }]}
        timeline={[{ kind: "note", id: "n3", text: "Launching app." }, { kind: "tool", id: "c2" }]}
      />,
    );
    expect(screen.queryByTestId("live-intent-caption")).toBeNull();
    expect(screen.getByRole("button", { name: "Used computer" })).toBeTruthy();
  });
});
