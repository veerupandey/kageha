import { useState } from "react";
import { AlertCircle, ChevronRight, FileCode2, Globe, Loader2, Monitor, Plug } from "lucide-react";
import { api } from "../../lib/api";
import type { ToolCall } from "../../lib/types";
import { DiffView, looksLikeDiff } from "./DiffView";
import { countDiffLines, firstErrorLine, friendlyToolName, isBrowserTool, isComputerTool, isFailureStatus, isIntegrationTool, parseFileLineRange, summarizeBrowserRun, summarizeComputerRun, summarizeIntegrationRun, summarizeToolArgs } from "./toolFormat";

const FILE_TOOLS = new Set(["read_file", "edit_file", "write_file"]);

export function ToolPill({ tool, sessionId, historical = false }: {
  tool: ToolCall; sessionId?: string | null; historical?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [details, setDetails] = useState<{ output: string; args?: string } | null>(null);
  const [loading, setLoading] = useState(false);
  const [fetchFailed, setFetchFailed] = useState(false);
  const running = !historical && (tool.status === "pending" || tool.status === "running");
  const failed = isFailureStatus(tool.status)
    || (historical && (tool.status === "pending" || tool.status === "running"));
  const summary = summarizeToolArgs(tool);
  const output = details?.output ?? (tool.error_preview || tool.result_preview || "");
  const args = details?.args ?? tool.args_preview;
  const diff = tool.diff || (looksLikeDiff(output) ? output : null);
  const diffCounts = countDiffLines(diff);
  const lineRange = tool.name === "read_file" ? parseFileLineRange(args) : "";
  const isFileTool = FILE_TOOLS.has(tool.name);
  const errorHint = failed && !open ? firstErrorLine(tool.error_preview || tool.result_preview) : "";

  const fetchDetails = async () => {
    if (!sessionId || !tool.attempt_id || loading) return;
    setLoading(true);
    setFetchFailed(false);
    try {
      const res = await api.getToolDetails(sessionId, tool.attempt_id);
      setDetails({ output: res.error || res.result || "", args: res.arguments === undefined ? undefined : JSON.stringify(res.arguments, null, 2) });
    } catch {
      setFetchFailed(true);
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="text-[13px]">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => { setOpen(!open); if (!open && !details) void fetchDetails(); }}
        className="group/tool flex w-full items-center gap-2 rounded-md px-1.5 py-1 text-left text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
      >
        {failed ? (
          <AlertCircle aria-label="Failed or interrupted" className="h-3.5 w-3.5 shrink-0 text-[var(--danger)]" />
        ) : running ? (
          <Loader2 aria-label="Running" className="h-3.5 w-3.5 shrink-0 animate-spin text-[var(--text-muted)] motion-reduce:animate-none" />
        ) : null}
        <span className="shrink-0 text-[var(--text-muted)]">{friendlyToolName(tool.name)}</span>
        {isFileTool && summary && <FileCode2 aria-hidden="true" className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)] opacity-80" />}
        {summary && <span className="min-w-0 truncate text-[var(--text-secondary)] group-hover/tool:text-[var(--text)]">{summary}</span>}
        {lineRange && <span className="shrink-0 font-mono text-[12px] text-[var(--text-muted)]">{lineRange}</span>}
        {diffCounts && (
          <span className="inline-flex shrink-0 items-center gap-1 font-mono text-[12px] tabular-nums">
            <span className="text-[var(--success)]">+{diffCounts.added}</span>
            <span className="text-[var(--danger)]">-{diffCounts.removed}</span>
          </span>
        )}
        <ChevronRight className={`ml-auto h-3 w-3 shrink-0 text-[var(--text-muted)] opacity-0 transition group-hover/tool:opacity-80 ${open ? "rotate-90 opacity-80" : ""}`} />
      </button>
      {errorHint && (
        <p data-testid="tool-error-hint" className="truncate pb-1 pl-6 pr-2 text-[12px] text-[var(--danger)]/85" title={errorHint}>
          {errorHint}
        </p>
      )}
      {open && (
        <div className="space-y-2 py-2 pl-4 text-[12px] text-[var(--text-secondary)]">
          {args && <div><div className="mb-1 text-[var(--text-muted)]">Input</div><pre className="max-h-40 overflow-auto whitespace-pre-wrap rounded-md bg-[var(--code-bg)] p-2">{args}</pre></div>}
          {diff ? <DiffView diff={diff} /> : output ? <div><div className="mb-1 text-[var(--text-muted)]">{failed ? "Error" : "Output"}</div><pre className="max-h-64 overflow-auto whitespace-pre-wrap break-words rounded-md bg-[var(--code-bg)] p-2">{output}</pre></div> : null}
          {loading ? <p className="text-[var(--text-muted)]">Loading output…</p> : fetchFailed ? (
            <p className="text-[var(--text-muted)]">Couldn’t load details. <button type="button" onClick={() => void fetchDetails()} className="rounded-md underline underline-offset-2 hover:text-[var(--text)]">Retry</button></p>
          ) : !output && !diff && <p className="text-[var(--text-muted)]">No output recorded</p>}
        </div>
      )}
    </div>
  );
}

function ToolRunGroup({ label, icon: DefaultIcon, summary, tools, sessionId, historical = false }: {
  label: string; icon: typeof Globe; summary: string; tools: ToolCall[]; sessionId?: string | null; historical?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const running = !historical && tools.some((t) => t.status === "pending" || t.status === "running");
  const hasIssue = tools.some((t) => isFailureStatus(t.status) || (historical && (t.status === "pending" || t.status === "running")));
  const Icon = hasIssue ? AlertCircle : running ? Loader2 : DefaultIcon;
  const iconCls = hasIssue ? "text-[var(--danger)]" : running ? "animate-spin text-[var(--text-muted)] motion-reduce:animate-none" : "text-[var(--text-muted)]";

  return (
    <div className="text-[13px]">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className="group/run flex w-full items-center gap-2 rounded-lg px-2 py-1 text-left text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
      >
        <Icon aria-label={hasIssue ? `${label} issues` : running ? `${label} running` : `${label} summary`} className={`h-3.5 w-3.5 shrink-0 ${iconCls}`} />
        <span className="shrink-0 font-medium">{label}</span>
        <span className="min-w-0 flex-1 truncate text-[var(--text-muted)]">{summary}</span>
        <ChevronRight className={`h-3 w-3 shrink-0 text-[var(--text-muted)] opacity-70 transition-transform duration-150 group-hover/run:opacity-100 ${open ? "rotate-90" : ""}`} />
      </button>
      {open && (
        <div className="ml-3 mt-1 space-y-0.5 border-l border-[var(--border)] pl-2.5">
          {tools.map((tool) => <ToolPill key={tool.id} tool={tool} sessionId={sessionId} historical={historical} />)}
        </div>
      )}
    </div>
  );
}

export function ToolList({ tools, sessionId, historical = false }: {
  tools: ToolCall[]; sessionId?: string | null; historical?: boolean;
}) {
  const segments: ToolCall[][] = [];
  for (const tool of tools) {
    const prev = segments[segments.length - 1];
    if ((isBrowserTool(tool.name) && prev && isBrowserTool(prev[0].name))
      || (isComputerTool(tool.name) && prev && isComputerTool(prev[0].name))
      || (isIntegrationTool(tool.name) && prev && isIntegrationTool(prev[0].name))) prev.push(tool);
    else segments.push([tool]);
  }
  return (
    <div className="space-y-0.5">
      {segments.map((seg) => isBrowserTool(seg[0].name)
        ? <ToolRunGroup key={seg[0].id} label="Browser" icon={Globe} summary={summarizeBrowserRun(seg).summary} tools={seg} sessionId={sessionId} historical={historical} />
        : isComputerTool(seg[0].name)
          ? <ToolRunGroup key={seg[0].id} label="Computer" icon={Monitor} summary={summarizeComputerRun(seg).summary} tools={seg} sessionId={sessionId} historical={historical} />
          : isIntegrationTool(seg[0].name) && seg.length > 1
            ? <ToolRunGroup key={seg[0].id} label="Integrations" icon={Plug} summary={summarizeIntegrationRun(seg).summary} tools={seg} sessionId={sessionId} historical={historical} />
            : <ToolPill key={seg[0].id} tool={seg[0]} sessionId={sessionId} historical={historical} />)}
    </div>
  );
}
