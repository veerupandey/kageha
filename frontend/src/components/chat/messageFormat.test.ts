import { describe, expect, it } from "vitest";
import {
  classifySystemNotice,
  formatTurnError,
  parseCanvasActionMessage,
  stripSyntheticAttachmentsBlock,
} from "./messageFormat";

describe("parseCanvasActionMessage", () => {
  it("parses inline controls action with JSON payload into clean human entries", () => {
    const raw =
      'User clicked "Apply settings" (action "apply-pipeline") in inline widget "pipeline-controls" (board version 1, drawn in turn "a1f2302052283a693d308e66f9da25b5") with payload {"concurrency":10,"period":"250ms","auto_scale":true}';
    const parsed = parseCanvasActionMessage(raw);
    expect(parsed).toEqual({
      label: "Apply settings",
      actionId: "apply-pipeline",
      surface: "inline widget",
      blockId: "pipeline-controls",
      entries: [
        { key: "Concurrency", value: "10" },
        { key: "Period", value: "250ms" },
        { key: "Auto scale", value: "On" },
      ],
    });
  });

  it("parses panel canvas action without payload or drawn turn", () => {
    const raw =
      'User clicked "Approve plan" (action "approve") in canvas block "review-actions" (board version 3)';
    const parsed = parseCanvasActionMessage(raw);
    expect(parsed).toEqual({
      label: "Approve plan",
      actionId: "approve",
      surface: "canvas block",
      blockId: "review-actions",
      entries: [],
    });
  });

  it("returns null for ordinary user prompts", () => {
    expect(parseCanvasActionMessage("User clicked the button on the staging page")).toBeNull();
    expect(parseCanvasActionMessage("Summarize my inbox")).toBeNull();
  });
});

describe("stripSyntheticAttachmentsBlock", () => {
  it("strips the backend-appended uploads list when attachments are present", () => {
    const raw = "Please review this\n\nAttached files:\n- `uploads/abc/report.pdf`\n";
    expect(stripSyntheticAttachmentsBlock(raw, true)).toBe("Please review this");
  });

  it("handles attachment-only messages cleanly", () => {
    const raw = "\n\nAttached files:\n- `uploads/abc/photo.png`\n";
    expect(stripSyntheticAttachmentsBlock(raw, true)).toBe("");
  });

  it("leaves text untouched when no attachments are present", () => {
    const raw = "Attached files:\n- `example.txt`";
    expect(stripSyntheticAttachmentsBlock(raw, false)).toBe(raw);
  });
});

describe("classifySystemNotice", () => {
  it("humanizes verbose browser panel update steering notes without leaking OS pids", () => {
    const notice = classifySystemNotice({
      role: "user",
      text: "Browser panel update: the user chose their open Mac browser, pid 1234, window_id 5678. Use native computer tools.",
    });
    expect(notice?.kind).toBe("browser");
    expect(notice?.summary).toBe("Switched to your open browser window");
    expect(notice?.summary).not.toContain("1234");
  });

  it("catches synthetic input resume and both OTP variants", () => {
    expect(
      classifySystemNotice({ role: "user", text: "Continuing after your input" })?.summary,
    ).toBe("Continuing with your input");

    expect(
      classifySystemNotice({
        role: "user",
        text: "I sent the verification code, but Kageha couldn't type it on the original tab.",
      })?.summary,
    ).toBe("Verification code needs manual entry in the browser");

    expect(
      classifySystemNotice({
        role: "user",
        text: "I sent the verification code and Kageha entered it on the original tab; the site accepted it.",
      })?.summary,
    ).toBe("Verification code entered in browser");
  });
});

it.each([
  ['Something went wrong. Please say "continue" to try again.', "Couldn’t finish this turn."],
  ["Provider unavailable: send 'continue' to resume", "Provider/auth · Provider unavailable"],
  ["authorization_required", "Provider/auth · Access unavailable"],
  ["runtime_disconnected", "Interrupted before finishing."],
  ["Kageha reached its step limit. Say continue to resume.", "Budget · Request limit reached"],
  ["Conversation exceeds the local Codex input limit", "Context · Input limit reached"],
  ["deadline_exceeded", "Budget · Request limit reached"],
  ["tool_outcome_unconfirmed", "Tool · Step failed"],
  ["cancelled", "Cancelled"],
  ["", "Couldn’t finish this turn."],
])("maps %s to a concise failure", (raw, expected) => expect(formatTurnError(raw)).toBe(expected));

it("uses structured failure evidence and names the last failed step", () => {
  expect(formatTurnError("Something went wrong", { failure_code: "provider_throttled", tools: [
    { id: "1", name: "read_file", status: "failed", args_preview: '{"path":"README.md"}' },
    { id: "2", name: "shell", status: "failed", args_preview: '{"command":"cargo check"}' },
  ] })).toBe("Provider/auth · Provider unavailable · Ran command · cargo check");
  expect(formatTurnError("", { plan: { revision: 1, done: 0, total: 1, steps: [{ id: "1", label: "Run checks", status: "failed" }] } }))
    .toBe("Couldn’t finish this turn. · Run checks");
});

it("uses structured failure evidence before generic status or prose", () => {
  expect(formatTurnError("Something went wrong", { failure_code: "provider_throttled", result_status: "interrupted" })).toBe("Provider/auth · Provider unavailable");
  expect(formatTurnError("Something went wrong", { failure_detail: "Connection lost", result_status: "interrupted" })).toBe("Network · Connection lost");
  expect(formatTurnError("Something went wrong", { failure_code: "tools_failed" })).toBe("Tool · Step failed");
});
