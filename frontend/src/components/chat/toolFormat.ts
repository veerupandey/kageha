import type { ToolCall } from "../../lib/types";
import { formatActivityLabel } from "../../lib/sessionStream";

const INTERNAL_HIDDEN_TOOLS = new Set([
  "task_plan",
  "ui",
  "ask_human",
  "agent_wait",
  "agent_wait_any",
  "agent_wait_all",
  "agent_status",
]);

export const isBrowserTool = (name: string): boolean => name === "browser" || name.startsWith("browser_");

export const isComputerTool = (name: string): boolean =>
  name === "computer" || name.startsWith("computer_") || name.startsWith("desktop_") || name.startsWith("gui_");

export const isIntegrationTool = (name: string): boolean =>
  name === "integration_read" || name === "integration_write";

export const dedupeActivityLabel = (raw?: string | null): string => formatActivityLabel(raw, null, " · ") ?? "";

export function firstErrorLine(raw?: string | null): string {
  if (!raw) return "";
  const cleaned = raw.trim().replace(/^Tool failed:\s*/i, "");
  if (!cleaned) return "";
  const jsonIdx = cleaned.indexOf("{");
  if (jsonIdx >= 0) {
    const jsonSlice = cleaned.slice(jsonIdx);
    try {
      const parsed = JSON.parse(jsonSlice) as Record<string, unknown>;
      const detailObj = parsed.detail && typeof parsed.detail === "object" ? (parsed.detail as Record<string, unknown>) : null;
      const msg = [parsed.excerpt, parsed.summary, parsed.message, detailObj?.message, parsed.error, parsed.detail, parsed.reason]
        .find((value): value is string => typeof value === "string" && value.trim().length > 0);
      if (msg) return msg.replace(/\s+/g, " ").trim().slice(0, 110);
    } catch {
      const m = jsonSlice.match(/"(?:excerpt|summary|message|error|detail|reason)"\s*:\s*"((?:[^"\\]|\\.)+)/);
      if (m?.[1]) return m[1].replace(/\\"/g, '"').replace(/\\n/g, " ").replace(/\s+/g, " ").trim().slice(0, 110);
    }
  }
  const line = cleaned.split(/\r?\n/).map((l) => l.trim()).find(Boolean) ?? "";
  return line.replace(/\s+/g, " ").slice(0, 110);
}

export function isFailureStatus(status?: string): boolean {
  return ["failed", "error", "denied", "blocked", "unconfirmed", "cancelled", "interrupted"].includes(status ?? "");
}

export function isActiveBrowserHandoff(
  handoff: Record<string, unknown> | null | undefined,
): handoff is Record<string, unknown> {
  if (!handoff || typeof handoff !== "object") return false;
  const state = typeof handoff.state === "string" ? handoff.state : typeof handoff.status === "string" ? handoff.status : "";
  return state === "" || state === "waiting" || state === "taken" || state === "reconnect";
}

export function summarizeWorkActivity(tools: ToolCall[]): string {
  const counts = { explore: 0, command: 0, edit: 0, browser: 0, computer: 0, search: 0, integration: 0, delegate: 0 };
  const order: Array<keyof typeof counts> = [];
  const bump = (k: keyof typeof counts) => {
    if (counts[k] === 0) order.push(k);
    counts[k] += 1;
  };
  for (const t of tools) {
    if (isBrowserTool(t.name)) bump("browser");
    else if (isComputerTool(t.name)) bump("computer");
    else if (isIntegrationTool(t.name)) bump("integration");
    else if (t.name === "edit_file" || t.name === "write_file") bump("edit");
    else if (t.name === "shell" || t.name === "shell_job" || t.name === "remote_exec" || t.name === "remote_job") bump("command");
    else if (t.name === "read_file" || t.name === "list_workspace_files" || t.name === "find_past_files" || t.name === "skill_read" || t.name === "load_skill") bump("explore");
    else if (t.name === "web_search" || t.name === "web_fetch" || t.name === "knowledge_search") bump("search");
    else if (t.name === "agent_spawn") bump("delegate");
  }
  const phrases: string[] = [];
  for (const k of order.slice(0, 3)) {
    const n = counts[k];
    if (k === "explore") phrases.push(n === 1 ? "explored file" : "explored files");
    else if (k === "command") phrases.push(n === 1 ? "ran command" : "ran commands");
    else if (k === "edit") phrases.push(n === 1 ? "edited file" : "edited files");
    else if (k === "browser") {
      const hosts = summarizeBrowserRun(tools.filter((t) => isBrowserTool(t.name))).hosts;
      phrases.push(hosts.length ? `browsed ${hosts.join(", ")}` : "used browser");
    } else if (k === "computer") phrases.push("used computer");
    else if (k === "integration") {
      const providers = summarizeIntegrationRun(tools.filter((t) => isIntegrationTool(t.name))).providers;
      phrases.push(providers.length ? `checked ${providers.join(", ")}` : "checked integrations");
    } else if (k === "search") phrases.push("searched web");
    else if (k === "delegate") phrases.push(n === 1 ? "delegated task" : "delegated tasks");
  }
  if (!phrases.length) return "";
  const joined = phrases.join(", ");
  return joined.charAt(0).toUpperCase() + joined.slice(1);
}

export function countDiffLines(diff?: string | null): { added: number; removed: number } | null {
  if (!diff) return null;
  let added = 0;
  let removed = 0;
  for (const line of diff.split("\n")) {
    if (line.startsWith("+") && !line.startsWith("+++")) added += 1;
    else if (line.startsWith("-") && !line.startsWith("---")) removed += 1;
  }
  return added > 0 || removed > 0 ? { added, removed } : null;
}

export function parseFileLineRange(rawArgs?: string): string {
  if (!rawArgs) return "";
  try {
    const p = JSON.parse(rawArgs) as Record<string, unknown>;
    const start = Number(p.start_line ?? p.StartLine ?? p.line);
    const end = Number(p.end_line ?? p.EndLine);
    if (Number.isFinite(start) && start > 0) {
      return Number.isFinite(end) && end >= start ? `#L${start}-${end}` : `#L${start}`;
    }
  } catch { /* ignore */ }
  return "";
}

export function summarizeBrowserRun(tools: ToolCall[]): { hosts: string[]; summary: string } {
  const hosts: string[] = [];
  let failedCount = 0;
  for (const tool of tools) {
    if (isFailureStatus(tool.status)) failedCount += 1;
    try {
      const url = (JSON.parse(tool.args_preview || "{}") as Record<string, unknown>).url;
      const host = typeof url === "string" && url ? new URL(url).hostname.replace(/^www\./, "") : "";
      if (host && !hosts.includes(host) && hosts.length < 2) hosts.push(host);
    } catch { /* ignore */ }
  }
  const count = tools.length;
  const parts = [`${count} ${count === 1 ? "action" : "actions"}`];
  if (hosts.length) parts.push(hosts.join(", "));
  if (failedCount) parts.push(`${failedCount} ${failedCount === 1 ? "issue" : "issues"}`);
  return { hosts, summary: parts.join(" · ") };
}

export function summarizeComputerRun(tools: ToolCall[]): { summary: string } {
  const failedCount = tools.filter((t) => isFailureStatus(t.status)).length;
  const count = tools.length;
  const parts = [`${count} ${count === 1 ? "action" : "actions"}`];
  if (failedCount) parts.push(`${failedCount} ${failedCount === 1 ? "issue" : "issues"}`);
  return { summary: parts.join(" · ") };
}

function extractIntegrationMeta(tool: ToolCall): { provider: string; op: string } {
  const sources = [tool.args_preview, tool.result_preview];
  let provider = "";
  let op = "";
  for (const raw of sources) {
    if (!raw) continue;
    const provMatch = raw.match(/"(?:connector|integration|provider|service|account)"\s*:\s*"([a-zA-Z0-9_-]{2,24})"/);
    if (!provider && provMatch?.[1]) provider = provMatch[1];
    if (!provider && raw.includes('"accessRole"') && raw.includes('"items"')) provider = "calendar";
    if (!provider) {
      const accMatch = raw.match(/"accounts"\s*:\s*\[\s*\{\s*"id"\s*:\s*"([a-zA-Z0-9_-]{2,24})"/);
      if (accMatch?.[1]) provider = accMatch[1];
    }
    const opMatch = raw.match(/"(?:operation|capability|action|resource|method)"\s*:\s*"([a-zA-Z0-9_.-]{2,32})"/);
    if (!op && opMatch?.[1]) op = opMatch[1];
  }
  return { provider: provider.replace(/^google[_-]/, ""), op: op.replace(/_/g, " ") };
}

export function summarizeIntegrationRun(tools: ToolCall[]): { providers: string[]; summary: string } {
  const providers: string[] = [];
  let failedCount = 0;
  for (const tool of tools) {
    if (isFailureStatus(tool.status)) failedCount += 1;
    const { provider } = extractIntegrationMeta(tool);
    if (provider && !providers.includes(provider) && providers.length < 3) providers.push(provider);
  }
  const count = tools.length;
  const parts = [`${count} ${count === 1 ? "call" : "calls"}`];
  if (providers.length) parts.push(providers.join(", "));
  if (failedCount) parts.push(`${failedCount} ${failedCount === 1 ? "issue" : "issues"}`);
  return { providers, summary: parts.join(" · ") };
}

/**
 * Strips pure UI-state updates (`task_plan`) and non-failing worker polling calls
 * (`agent_wait*` / `agent_status`) so the activity trace stays focused on real work.
 */
export function filterVisibleTools(tools: ToolCall[]): ToolCall[] {
  return tools.filter((tool) => !INTERNAL_HIDDEN_TOOLS.has(tool.name) || isFailureStatus(tool.status));
}

export function formatWorkedDuration(totalSec: number): string {
  const sec = Math.max(0, Math.round(totalSec));
  if (sec < 1) return "";
  if (sec < 60) return `${sec}s`;
  const mins = Math.floor(sec / 60);
  const rem = sec % 60;
  if (mins >= 10 || rem === 0) return `${mins}m`;
  return `${mins}m ${rem}s`;
}

const TOOL_LABELS: Record<string, string | readonly [string, string]> = {
  read_file: ["Read file", "Reading file"],
  edit_file: ["Edited file", "Editing file"],
  write_file: ["Wrote file", "Writing file"],
  list_workspace_files: ["Listed files", "Listing files"],
  find_past_files: ["Found files", "Finding files"],
  shell: ["Ran command", "Running command"],
  shell_job: ["Background job", "Checking background job"],
  remote_exec: ["Ran remote command", "Running remote command"],
  remote_job: ["Remote job", "Checking remote job"],
  remote_file: "Remote file",
  browser: ["Used browser", "Using browser"],
  browser_secret: "Browser auth",
  web_search: ["Searched web", "Searching web"],
  web_fetch: ["Fetched page", "Fetching page"],
  knowledge_search: ["Knowledge search", "Searching knowledge"],
  agent_spawn: ["Delegated task", "Delegating task"],
  agent_wait: "Wait worker",
  agent_wait_any: "Wait worker",
  agent_wait_all: "Wait workers",
  agent_status: "Worker status",
  skill_read: ["Read skill", "Reading skill"],
  load_skill: ["Read skill", "Reading skill"],
  discover_capabilities: ["Inspected tools", "Inspecting tools"],
  ask_human: "Asked you",
  mcp_call: "MCP tool",
  attach_past_files: "Attach files",
  integration_read: ["Read integration", "Checking integration"],
  integration_write: ["Updated integration", "Updating integration"],
  view_image: ["Viewed image", "Viewing image"],
  view_video: ["Viewed video", "Viewing video"],
  computer: ["Used computer", "Using computer"],
  canvas: "Canvas",
  ui: "Workspace UI",
};

export function friendlyToolName(name: string, live = false): string {
  const entry = TOOL_LABELS[name];
  if (entry) return typeof entry === "string" ? entry : entry[live ? 1 : 0];
  if (name.startsWith("browser_")) return `Browser · ${name.slice(8).replace(/_/g, " ")}`;
  if (name.startsWith("computer_")) return `Computer · ${name.slice(9).replace(/_/g, " ")}`;
  const spaced = name.replace(/_/g, " ");
  return spaced ? spaced.charAt(0).toUpperCase() + spaced.slice(1) : name;
}

const SHELL_BOILERPLATE_RE = /^(?:mkdir\b|cd\b|set\s+-[a-z]|cat\s+<<|python3?\s+-\s*<<|export\s+)/i;

export function formatLiveToolActivity(tool: ToolCall): string {
  try {
    const summary = tool.args_preview ? (JSON.parse(tool.args_preview) as { summary?: unknown }).summary : undefined;
    if (typeof summary === "string" && summary.trim()) return summary.trim().slice(0, 80);
  } catch { /* ignore */ }
  const label = friendlyToolName(tool.name, true);
  const args = summarizeToolArgs(tool);
  if ((tool.name === "shell" || tool.name === "remote_exec") && (!args || SHELL_BOILERPLATE_RE.test(args))) return label;
  return [label, args].filter(Boolean).join(" · ");
}

function shortHost(rawUrl: string): string {
  try {
    const u = new URL(rawUrl);
    const path = u.pathname && u.pathname !== "/" ? u.pathname : "";
    return `${u.hostname.replace(/^www\./, "")}${path}`.slice(0, 64);
  } catch {
    return rawUrl.slice(0, 64);
  }
}

export function summarizeToolArgs(tool: ToolCall): string {
  if (tool.name === "agent_spawn") {
    const graphEntry = tool.subagent_graph?.[0];
    const graphTitle = graphEntry?.title || graphEntry?.name;
    const graphTask = graphEntry?.objective || graphEntry?.task;
    if (graphTitle && graphTask && graphTitle !== graphTask) {
      return `${graphTitle} — ${graphTask}`.slice(0, 88);
    }
    if (graphTask) return graphTask.slice(0, 88);
    if (graphTitle) return graphTitle.slice(0, 88);
  }
  if (isIntegrationTool(tool.name)) {
    const { provider, op } = extractIntegrationMeta(tool);
    const label = [provider, op].filter(Boolean).join(" · ");
    if (label) return label.slice(0, 76);
  }
  const raw = tool.args_preview;
  if (!raw) return "";
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (typeof parsed.summary === "string" && parsed.summary.trim()) {
      return parsed.summary.trim().slice(0, 80);
    }
    if (tool.name === "shell_job") {
      const action = typeof parsed.action === "string" ? parsed.action : "";
      const port = typeof parsed.port === "number" ? parsed.port : null;
      const pattern = typeof parsed.pattern === "string" ? parsed.pattern : "";
      if (action === "wait_for_port" && port) return `Wait for port ${port}`;
      if (action === "wait_for_output") return pattern ? `Wait for "${pattern}"` : "Wait for output";
      if (action === "stop") return "Stop server";
      if (action === "output") return "Read job output";
      if (action === "status") return "Check job status";
      if (action === "wait") return "Wait for job exit";
    }
    if (tool.name === "ui") {
      const surface = typeof parsed.surface === "string" ? parsed.surface : "";
      const title = typeof parsed.title === "string" ? parsed.title : "";
      const path = typeof parsed.path === "string" ? parsed.path : "";
      const port = typeof parsed.preview_port === "number" ? parsed.preview_port : null;
      const action = typeof parsed.action === "string" ? parsed.action : "open";
      const verb = ({ open: "Open", close: "Close", focus: "Focus", layout: "Resize", resize: "Resize", toast: "Toast" } as Record<string, string>)[action] || action.replace(/_/g, " ");
      const detail = title || path || (port ? `:${port}` : "");
      return `${verb}${surface ? ` ${surface}` : ""}${detail ? ` · ${detail}` : ""}`.slice(0, 88);
    }
    if (tool.name === "browser") {
      const bits: string[] = [];
      if (typeof parsed.action === "string" && parsed.action) bits.push(parsed.action);
      if (typeof parsed.tab_op === "string" && parsed.tab_op) bits.push(parsed.tab_op.replace(/_/g, " "));
      const input =
        parsed.input && typeof parsed.input === "object"
          ? (parsed.input as Record<string, unknown>)
          : null;
      if (input && typeof input.click === "string" && input.click) bits.push(`"${input.click}"`);
      if (typeof parsed.url === "string" && parsed.url) bits.push(shortHost(parsed.url));
      if (bits.length > 0) return bits.join(" · ").slice(0, 76);
    }
    if (tool.name === "browser_secret" && typeof parsed.operation === "string") {
      return parsed.operation.replace(/_/g, " ");
    }
    if (tool.name === "agent_spawn") {
      const title = typeof parsed.title === "string" ? parsed.title.trim() : "";
      const obj = typeof parsed.objective === "string" ? parsed.objective.trim() : "";
      if (title && obj && title !== obj) return `${title} — ${obj}`.slice(0, 88);
      if (obj) return obj.slice(0, 88);
      if (title) return title.slice(0, 88);
    }
    if (typeof parsed.count === "number") {
      return `${parsed.count} ${parsed.count === 1 ? "worker" : "workers"}`;
    }
    if (typeof parsed.job_id === "string" && parsed.job_id.trim()) {
      return "Worker";
    }
    if (typeof parsed.url === "string" && parsed.url.trim()) {
      return shortHost(parsed.url.trim());
    }
    const candidate =
      parsed.path ||
      parsed.file ||
      parsed.command ||
      parsed.query ||
      parsed.pattern ||
      parsed.skill ||
      parsed.title ||
      parsed.objective ||
      parsed.task ||
      parsed.prompt ||
      parsed.action ||
      parsed.operation ||
      parsed.name;
    if (typeof candidate === "string" && candidate.trim()) {
      return candidate.trim().slice(0, 76);
    }
    return "";
  } catch {
    // Plain preview string
  }
  const plain = raw.replace(/\s+/g, " ").trim();
  if (plain.startsWith("{") && plain.endsWith("}")) return "";
  return plain.slice(0, 76);
}
