import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ToolList, ToolPill } from "./ToolPill";
import { api } from "../../lib/api";
import { filterVisibleTools, friendlyToolName, QUIET_READ_TOOLS, summarizeToolArgs } from "./toolFormat";
import type { ToolCall } from "../../lib/types";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("ToolPill and ToolList", () => {
  it("expands a tool pill and renders unified diff when present", () => {
    const tool: ToolCall = {
      id: "t1",
      name: "edit_file",
      status: "done",
      args_preview: '{"path":"src/main.ts"}',
      result_preview: "@@ -1,2 +1,2 @@\n-old\n+new",
    };
    render(<ToolPill tool={tool} />);
    expect(screen.getByText("Edited file")).toBeTruthy();
    expect(screen.getByText("src/main.ts")).toBeTruthy();
    fireEvent.click(screen.getByRole("button"));
    expect(screen.getAllByText("+1").length).toBeGreaterThan(0);
    expect(screen.getAllByText("-1").length).toBeGreaterThan(0);
  });

  it("renders consecutive read tools as a flat chronological list", () => {
    const tools: ToolCall[] = [
      { id: "1", name: "read_file", status: "done", args_preview: '{"path":"a.ts"}' },
      { id: "2", name: "read_file", status: "done", args_preview: '{"path":"b.ts"}' },
      { id: "3", name: "web_search", status: "done", args_preview: '{"query":"foo"}' },
    ];
    render(<ToolList tools={tools} />);
    expect(screen.queryByText(/Explored/)).toBeNull();
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual([expect.stringContaining("a.ts"), expect.stringContaining("b.ts"), expect.stringContaining("foo")]);
  });

  it("filters task_plan, ui, and non-failing worker wait calls while keeping failing ones", () => {
    const filtered = filterVisibleTools([
      { id: "1", name: "task_plan", status: "done" },
      { id: "2", name: "agent_wait", status: "done" },
      { id: "3", name: "agent_wait_all", status: "running" },
      { id: "4", name: "agent_wait", status: "failed" },
      { id: "5", name: "shell", status: "done" },
      { id: "6", name: "ui", status: "done" },
      { id: "7", name: "ui", status: "failed" },
    ]);
    expect(filtered.map((t) => t.id)).toEqual(["4", "5", "7"]);
  });

  it("formats agent_spawn subagent_graph and browser captions cleanly", () => {
    const spawn: ToolCall = {
      id: "s1",
      name: "agent_spawn",
      status: "done",
      subagent_graph: [{ id: "j1", name: "Code audit", task: "Check router lifecycle", status: "running" }],
    };
    const browser: ToolCall = {
      id: "b1",
      name: "browser",
      status: "done",
      args_preview: '{"action":"run","url":"https://www.github.com/org/repo","input":{"click":"Issues"}}',
    };
    render(
      <>
        <ToolPill tool={spawn} />
        <ToolPill tool={browser} />
      </>,
    );
    expect(screen.getByText("Delegated task")).toBeTruthy();
    expect(screen.getByText("Code audit — Check router lifecycle")).toBeTruthy();
    expect(screen.getByText('run · "Issues" · github.com/org/repo')).toBeTruthy();
  });
});

it("retries detail fetch failures and exposes output and full arguments", async () => {
  const getDetails = vi.spyOn(api, "getToolDetails").mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce({ arguments: { command: "cargo check" }, result: "Checks passed" });
  render(<ToolPill tool={{ id: "t", name: "shell", status: "done", attempt_id: "a1" }} sessionId="s1" />);
  const toggle = screen.getByRole("button");
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(toggle);
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.getByText("Checks passed")).toBeTruthy());
  expect(getDetails).toHaveBeenCalledTimes(2);
  expect(getDetails).toHaveBeenLastCalledWith("s1", "a1");
  expect(screen.queryByText("No output recorded")).toBeNull();
});

it.each(["open", "close", "focus", "layout", "toast"])("uses the UI %s action in its summary", (action) => {
  const verb = { open: "Open", close: "Close", focus: "Focus", layout: "Resize", toast: "Toast" }[action];
  expect(summarizeToolArgs({ id: "ui", name: "ui", status: "failed", args_preview: JSON.stringify({ action, surface: "files", path: "README.md" }) })).toBe(`${verb} files · README.md`);
});

it("includes browser tab operations and retains only supported read-tool names", () => {
  expect(summarizeToolArgs({ id: "b", name: "browser", status: "done", args_preview: '{"action":"tab","tab_op":"select"}' })).toBe("tab · select");
  expect(friendlyToolName("shell")).toBe("Ran command");
  expect(friendlyToolName("load_skill")).toBe("Read skill");
  for (const name of ["search_files", "grep", "news_search", "browser_tabs", "browser_preview_status"]) expect(QUIET_READ_TOOLS.has(name)).toBe(false);
});

it.each(["running", "cancelled", "interrupted"])("keeps historical %s tools visibly failed instead of spinning", (status) => {
  render(<ToolPill tool={{ id: "t", name: "shell", status }} historical />);
  expect(screen.getByLabelText("Failed or interrupted")).toBeTruthy();
  expect(screen.queryByLabelText("Running")).toBeNull();
});

it("collapses consecutive browser actions into an Antigravity-style summary and expands on click", () => {
  const tools: ToolCall[] = [
    { id: "r1", name: "read_file", status: "done", args_preview: '{"path":"notes.md"}' },
    { id: "b1", name: "browser", status: "done", args_preview: '{"action":"navigate","url":"https://www.bareandfair.com/shop"}' },
    { id: "b2", name: "browser", status: "done", args_preview: '{"action":"run","input":{"click":"Products"}}' },
    { id: "b3", name: "browser_screenshot", status: "done" },
  ];
  render(<ToolList tools={tools} historical />);
  expect(screen.getByText("notes.md")).toBeTruthy();
  const groupBtn = screen.getByRole("button", { name: /Browser\s*3 actions · bareandfair\.com/i });
  expect(groupBtn.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByText(/run · "Products"/)).toBeNull();

  fireEvent.click(groupBtn);
  expect(groupBtn.getAttribute("aria-expanded")).toBe("true");
  expect(screen.getByText(/run · "Products"/)).toBeTruthy();
});

it("collapses even a single browser action into a Browser summary group by default", () => {
  const tools: ToolCall[] = [
    { id: "b1", name: "browser", status: "done", args_preview: '{"action":"navigate","url":"https://jobs.lever.co/acme"}' },
  ];
  render(<ToolList tools={tools} historical />);
  const groupBtn = screen.getByRole("button", { name: /Browser\s*1 action · jobs\.lever\.co/i });
  expect(groupBtn.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByText(/navigate · jobs\.lever\.co/)).toBeNull();

  fireEvent.click(groupBtn);
  expect(groupBtn.getAttribute("aria-expanded")).toBe("true");
  expect(screen.getByText(/navigate · jobs\.lever\.co/)).toBeTruthy();
});

it("shows a concise inline error hint on failed ToolPill rows and groups consecutive computer tools", () => {
  const tools: ToolCall[] = [
    {
      id: "sh1",
      name: "shell",
      status: "failed",
      args_preview: '{"command":"hdiutil attach app.dmg"}',
      result_preview: 'Tool failed: {"error_code":"mount_failed","message":"No mountable file systems"}',
    },
    { id: "cp1", name: "computer_observe", status: "done" },
    { id: "cp2", name: "computer_click", status: "failed", error_preview: "Desktop control is paused" },
  ];
  render(<ToolList tools={tools} historical />);

  expect(screen.getByTestId("tool-error-hint").textContent).toBe("No mountable file systems");
  const compGroup = screen.getByRole("button", { name: /Computer\s*2 actions · 1 issue/i });
  expect(compGroup.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(compGroup);
  expect(compGroup.getAttribute("aria-expanded")).toBe("true");
  expect(screen.getByText("Desktop control is paused")).toBeTruthy();
});

it("extracts human-readable error excerpts from truncated JSON and groups consecutive integration reads", () => {
  const tools: ToolCall[] = [
    {
      id: "i1",
      name: "integration_read",
      status: "done",
      result_preview: '{"account":"gmail","connector_outcome":{"connector":"gmail","operation":"list_messages"}}',
    },
    {
      id: "i2",
      name: "integration_read",
      status: "failed",
      result_preview: 'Tool failed: {"error_code":"tool_failed","excerpt":"Gmail attachment read failed: invalid id',
    },
  ];
  render(<ToolList tools={tools} historical />);
  const groupBtn = screen.getByRole("button", { name: /Integrations\s*2 calls · gmail · 1 issue/i });
  expect(groupBtn.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(groupBtn);
  expect(screen.getByText("gmail · list messages")).toBeTruthy();
  expect(screen.getByTestId("tool-error-hint").textContent).toBe("Gmail attachment read failed: invalid id");
});
