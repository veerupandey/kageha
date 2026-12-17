import type { ChatMessage, TaskPlan, ToolCall } from "../../lib/types";
import { friendlyToolName, isFailureStatus, summarizeToolArgs } from "./toolFormat";

export interface CanvasActionEntry {
  key: string;
  value: string;
}

export interface ParsedCanvasAction {
  label: string;
  actionId: string;
  surface: string;
  blockId: string;
  entries: CanvasActionEntry[];
}

export interface ClassifiedNotice {
  kind: "browser" | "verification" | "resume" | "system";
  summary: string;
  detail?: string;
}

function humanizeKey(raw: string): string {
  const spaced = raw
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/[_-]+/g, " ")
    .trim();
  if (!spaced) return raw;
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

function formatPayloadValue(value: unknown): string {
  if (typeof value === "boolean") return value ? "On" : "Off";
  if (typeof value === "number") return String(value);
  if (typeof value === "string") return value;
  if (Array.isArray(value)) {
    return value.map((item) => formatPayloadValue(item)).filter(Boolean).join(", ");
  }
  if (value && typeof value === "object") {
    const parts = Object.entries(value as Record<string, unknown>)
      .slice(0, 4)
      .map(([k, v]) => `${humanizeKey(k)}: ${formatPayloadValue(v)}`);
    return parts.join(", ");
  }
  return "";
}

function unquoteJsonString(raw: string): string {
  try {
    const parsed = JSON.parse(raw);
    return typeof parsed === "string" ? parsed : raw.slice(1, -1);
  } catch {
    return raw.slice(1, -1);
  }
}

const CANVAS_ACTION_RE =
  /^User clicked ("(?:\\.|[^"\\])*") \(action ("(?:\\.|[^"\\])*")\) in (inline HTML widget|agent-drawn HTML block|inline widget|canvas block) ("(?:\\.|[^"\\])*") \(board version \d+(?:, drawn in turn "(?:\\.|[^"\\])*")?\)(?: with payload ([\s\S]+))?$/;

/**
 * Parses backend `ui_canvas::action_note` turns so the transcript can render a
 * sleek Canvas Action Chip instead of raw internal IDs and JSON.
 */
export function parseCanvasActionMessage(text: string): ParsedCanvasAction | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("User clicked ")) return null;
  const match = CANVAS_ACTION_RE.exec(trimmed);
  if (!match) return null;

  const label = unquoteJsonString(match[1]);
  const actionId = unquoteJsonString(match[2]);
  const surface = match[3];
  const blockId = unquoteJsonString(match[4]);
  const rawPayload = match[5]?.trim();

  const entries: CanvasActionEntry[] = [];
  if (rawPayload) {
    try {
      const parsed = JSON.parse(rawPayload) as unknown;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
          if (v === null || v === undefined || v === "") continue;
          const formatted = formatPayloadValue(v);
          if (formatted) {
            entries.push({ key: humanizeKey(k), value: formatted });
          }
        }
      } else if (parsed !== null && parsed !== undefined) {
        const formatted = formatPayloadValue(parsed);
        if (formatted) entries.push({ key: "Value", value: formatted });
      }
    } catch {
      // Malformed payload: keep label-only chip rather than dumping raw text.
    }
  }

  return { label, actionId, surface, blockId, entries };
}

/**
 * Strips the backend-appended `\n\nAttached files:\n- \`uploads/...\`` block
 * when the user bubble already renders attachment chips.
 */
export function stripSyntheticAttachmentsBlock(text: string, hasAttachments: boolean): string {
  if (!hasAttachments || !text) return text;
  const cleaned = text.replace(/\n*Attached files:\n(?:- `[^`\n]+`\n?)+$/m, "");
  return cleaned.trimEnd();
}

/**
 * Classifies synthetic system/browser/resume messages persisted as `user` or `system`
 * turns and converts verbose model-facing steering notes into calm human notices.
 */
export function classifySystemNotice(message: ChatMessage): ClassifiedNotice | null {
  const t = (message.text || "").trim();
  if (message.role === "system") {
    return { kind: "system", summary: t };
  }
  if (message.role !== "user") return null;

  if (t.startsWith("Browser panel update:")) {
    const body = t.slice("Browser panel update:".length).trim();
    const lower = body.toLowerCase();
    let summary = "Browser panel updated";
    if (lower.includes("took control of the browser")) {
      summary = "You took control of the browser";
    } else if (lower.includes("returned control") || lower.includes("handed control back") || lower.includes("released control")) {
      summary = "Returned browser control to Kageha";
    } else if (lower.includes("chose their open") || lower.includes("selected their open")) {
      summary = "Switched to your open browser window";
    } else if (lower.includes("chose the isolated") || lower.includes("kageha browser") || lower.includes("managed browser")) {
      summary = "Switched to Kageha's managed browser";
    } else if (lower.includes("closed")) {
      summary = "Browser session closed";
    } else if (body.length <= 96 && !/\b(pid|window_id)\b/i.test(body)) {
      summary = body;
    }
    return {
      kind: "browser",
      summary,
      detail: body !== summary ? body : undefined,
    };
  }

  if (t === "Continuing after your input" || t.startsWith("Continuing after your input")) {
    return { kind: "resume", summary: "Continuing with your input" };
  }

  if (t.startsWith("Resuming after ")) {
    return { kind: "resume", summary: t };
  }

  if (t.startsWith("I sent the verification code")) {
    const lower = t.toLowerCase();
    if (lower.includes("couldn't type") || lower.includes("could not type")) {
      return {
        kind: "verification",
        summary: "Verification code needs manual entry in the browser",
        detail: t,
      };
    }
    if (lower.includes("still shows the verification")) {
      return {
        kind: "verification",
        summary: "Verification code entered — awaiting confirmation",
        detail: t,
      };
    }
    return {
      kind: "verification",
      summary: "Verification code entered in browser",
      detail: t,
    };
  }

  if (t.startsWith("[system]")) {
    return { kind: "system", summary: t.replace(/^\[system\]\s*/i, "") || "System notice" };
  }

  return null;
}

export const INTERRUPTED_TURN = "Interrupted before finishing.";

/** Keep historical recovery instructions out of the answer. */
export function formatTurnError(raw: string, context: {
  failure_code?: string | null; failure_detail?: string | null; result_status?: string;
  tools?: ToolCall[]; plan?: TaskPlan | null;
} = {}): string {
  const tool = context.tools?.findLast((t) => isFailureStatus(t.status))
    ?? context.tools?.findLast((t) => t.status === "running" || t.status === "pending");
  const evidence = [context.failure_code, context.failure_detail, context.result_status, raw, tool?.error_preview];
  const categories: [RegExp, string][] = [
    [/cancelled|canceled|aborted by (?:the )?user/i, "Cancelled"],
    [/runtime_disconnected|interrupted|waiting_input/i, INTERRUPTED_TURN],
    [/input.limit|context.limit|token.limit|exceeds.*limit/i, "Context · Input limit reached"],
    [/budget|step.limit|deadline|time.?out|time allowed/i, "Budget · Request limit reached"],
    [/auth|credential|api.key|\b40[13]\b|lost access/i, "Provider/auth · Access unavailable"],
    [/network|disconnect|connection|offline|fetch failed|failed to fetch/i, "Network · Connection lost"],
    [/provider|rate.limit|throttl|billing|credits|quota|\b429\b/i, "Provider/auth · Provider unavailable"],
    [/tool|checkpoint|couldn't save/i, "Tool · Step failed"],
  ];
  const category = evidence.map((e) => categories.find(([pattern]) => pattern.test(e ?? ""))?.[1]).find(Boolean);
  const step = context.plan?.steps.findLast((s) => s.status === "failed")?.label
    || (tool ? [friendlyToolName(tool.name), summarizeToolArgs(tool)].filter(Boolean).join(" · ") : "");
  return [category || (tool ? "Tool · Step failed" : "Couldn’t finish this turn."), step?.replace(/\s+/g, " ").slice(0, 100)].filter(Boolean).join(" · ");
}
