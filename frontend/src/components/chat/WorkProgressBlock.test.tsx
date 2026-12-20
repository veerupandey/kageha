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
    // Inline checklist card is visible while live, focus + timer is the expandable row below it.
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
    expect(screen.getByRole("button", { name: "Reviewing your request" })).toBeTruthy();
    expect(container.querySelector("p")).toBeNull();
  });

  it("shows the latest live reasoning heading instead of generic Thinking… when no plan focus is active", () => {
    render(
      <WorkProgressBlock
        mode="live"
        tools={[]}
        activityLabel="Thinking…"
        reasoning={"**Setting up workspace**\n\nPreparing files.\n\n**Designing expressive audio engine**\n\nStructuring oscillators."}
      />,
    );
    expect(screen.getByRole("button", { name: "Designing expressive audio engine" })).toBeTruthy();
  });

  it("renders focus-only task plans without an empty card and formats live shell commands in present tense", () => {
    const { rerender } = render(
      <WorkProgressBlock mode="live" plan={{ revision: 1, done: 0, total: 0, steps: [], focus: "Checking calendar availability" }} tools={[]} />,
    );
    expect(screen.queryByTestId("task-plan-card")).toBeNull();
    expect(screen.getByRole("button", { name: "Checking calendar availability" })).toBeTruthy();

    rerender(<WorkProgressBlock mode="live" tools={[{ id: "s1", name: "shell", status: "running", args_preview: '{"command":"mkdir -p audio","summary":"Synthesizing audio track"}' }]} />);
    expect(screen.getByRole("button", { name: "Synthesizing audio track" })).toBeTruthy();

    rerender(<WorkProgressBlock mode="live" tools={[{ id: "s2", name: "shell", status: "running", args_preview: '{"command":"mkdir -p piano-app/audio"}' }]} />);
    expect(screen.getByRole("button", { name: "Running command" })).toBeTruthy();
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
    fireEvent.click(screen.getByRole("button", { name: "Thinking summary" }));
    expect(screen.getAllByText("Evidence")[0].tagName).toBe("STRONG");
    const more = screen.getByRole("button", { name: "Show more" });
    expect(more.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(more);
    expect(screen.getByRole("button", { name: "Show less" }).getAttribute("aria-expanded")).toBe("true");
  });

  it("uses natural activity summaries for browser and multi-tool turns", () => {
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

it("keeps a collapsed checklist current and stops animating interrupted steps", () => {
  const { rerender } = render(<WorkProgressBlock mode="live" plan={plan} tools={[]} />);
  const header = screen.getByRole("button", { name: "Tasks 1 of 2 done" });
  fireEvent.click(header);
  expect(header.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByRole("list")).toBeNull();
  const revised = { ...plan, revision: 2, total: 3, steps: [...plan.steps, { id: "3", label: "Report findings", status: "pending" as const }] };
  rerender(<WorkProgressBlock mode="live" plan={revised} tools={[]} />);
  expect(screen.getByRole("button", { name: "Tasks Run checks 1 of 3 done" })).toBe(header);
  fireEvent.click(header);
  expect(screen.getAllByRole("listitem")).toHaveLength(3);
  rerender(<WorkProgressBlock mode="completed" failed plan={revised} tools={[]} />);
  expect(screen.getByLabelText("Unfinished")).toBeTruthy();
  expect(screen.queryByLabelText("In progress")).toBeNull();
});

it("summarizes a finished checklist and allows inspecting the steps", () => {
  const finished = { ...plan, done: 2, steps: plan.steps.map(step => ({ ...step, status: "done" as const })) };
  render(<WorkProgressBlock mode="completed" plan={finished} tools={[]} durationSec={18} />);
  fireEvent.click(screen.getByRole("button", { name: "2 tasks completed in 18s" }));
  expect(screen.getByText("2 of 2 done")).toBeTruthy();
});

it("updates generic thinking with the latest summary heading and keeps the elapsed time", () => {
  const { rerender } = render(<WorkProgressBlock mode="live" tools={[]} durationSec={57} activityLabel="Thinking…" />);
  expect(screen.getByRole("button", { name: "Reviewing your request 57s" })).toBeTruthy();
  const reasoning = "### Checking the attachments\n\nReading the file list.";
  rerender(<WorkProgressBlock mode="live" tools={[]} durationSec={58} activityLabel="Thinking…" reasoning={reasoning} />);
  expect(screen.getByRole("button", { name: "Checking the attachments 58s" })).toBeTruthy();
  expect(screen.queryByText("Reading the file list.")).toBeNull();
  rerender(<WorkProgressBlock mode="completed" tools={[]} durationSec={59} reasoning={reasoning} />);
  fireEvent.click(screen.getByRole("button", { name: "Thought for 59s" }));
  expect(screen.getByText("Reading the file list.")).toBeTruthy();
});

it("omits empty work rows during an answer and after completion", () => {
  const { rerender, container } = render(<WorkProgressBlock mode="live" tools={[]} hasLiveAnswer />);
  expect(container.childElementCount).toBe(0);
  rerender(<WorkProgressBlock mode="completed" tools={[]} />);
  expect(container.childElementCount).toBe(0);
});

it("does not repeat a checklist label and clears stale focus after the last step", () => {
  const current = { ...plan, focus: "Run checks" };
  const { rerender } = render(<WorkProgressBlock mode="live" plan={current} tools={[]} />);
  expect(screen.getAllByText("Run checks")).toHaveLength(1);
  expect(screen.getByText("Working on step 2 of 2")).toBeTruthy();
  rerender(<WorkProgressBlock mode="live" tools={[]} plan={{ ...current, done: 2, steps: current.steps.map(step => ({ ...step, status: "done" })) }} />);
  expect(screen.getByText("Preparing response")).toBeTruthy();
  rerender(<WorkProgressBlock mode="completed" tools={[]} durationSec={21.693} />);
  expect(screen.queryByTestId("work-progress-block")).toBeNull();
});

it("shows only distinct recorded actions until a real plan arrives", () => {
  const tools = [{ id: "a", name: "read_file", status: "done" }, { id: "b", name: "write_file", status: "done" }, tool, tool];
  const { rerender } = render(<WorkProgressBlock mode="live" tools={tools} />);
  expect(screen.getByText("Recent actions")).toBeTruthy();
  expect(screen.getByText("2 of 3 done")).toBeTruthy();
  rerender(<WorkProgressBlock mode="live" tools={tools} plan={plan} />);
  expect(screen.queryByText("Recent actions")).toBeNull();
  expect(screen.getByText("Tasks")).toBeTruthy();
  rerender(<WorkProgressBlock mode="completed" tools={tools} />);
  expect(screen.queryByTestId("task-plan-card")).toBeNull();
});

it("folds the last saved checkpoint when the answer starts without inventing completion", () => {
  render(<WorkProgressBlock mode="live" tools={[{ ...tool, status: "done" }]} plan={plan} hasLiveAnswer />);
  expect(screen.queryByTestId("task-plan-card")).toBeNull();
  fireEvent.click(screen.getByText("Writing response"));
  expect(screen.getByText("1 of 2 done")).toBeTruthy();
  expect(screen.getByText("Unfinished")).toBeTruthy();
});

it("surfaces plain-text OpenAI-compatible reasoning and distinct shell actions when no markdown headings or plan exist", () => {
  const { rerender } = render(
    <WorkProgressBlock
      mode="live"
      tools={[]}
      activityLabel="Thinking…"
      reasoning={"Okay, let me inspect the Ubuntu desktop and count PNGs in outputs/."}
    />,
  );
  expect(screen.getByRole("button", { name: "Inspect the Ubuntu desktop and count PNGs in outputs/" })).toBeTruthy();

  rerender(
    <WorkProgressBlock
      mode="live"
      tools={[
        { id: "s1", name: "shell", status: "done", args_preview: '{"command":"ls -la outputs/"}' },
        { id: "s2", name: "shell", status: "done", args_preview: '{"command":"nproc && free -h"}' },
        { id: "s3", name: "shell", status: "running", args_preview: '{"command":"df -h"}' },
      ]}
    />,
  );
  expect(screen.getByText("Recent actions")).toBeTruthy();
  expect(screen.getByText("2 of 3 done")).toBeTruthy();
});

it("skips raw JS and HTML code drafts inside reasoning when choosing the live activity heading", () => {
  const { rerender } = render(
    <WorkProgressBlock
      mode="live"
      tools={[]}
      activityLabel="Thinking…"
      reasoning={
        "Now I will build the compact Linux process monitor board.\n"
        + "function tok(n, fb){ return (css.getPropertyValue(n)||\"\").trim() || fb; }\n"
        + "const rows = data.procs.map(p => p.pid);\n"
        + "<div class=\"card\">"
      }
    />,
  );
  expect(screen.getByRole("button", { name: "Build the compact Linux process monitor board" })).toBeTruthy();

  rerender(
    <WorkProgressBlock
      mode="live"
      tools={[]}
      activityLabel="Thinking…"
      reasoning={"function tok(n, fb){ return (css.getPropertyValue(n)||\"\").trim() || fb; }"}
    />,
  );
  expect(screen.getByRole("button", { name: "Thinking" })).toBeTruthy();
});
