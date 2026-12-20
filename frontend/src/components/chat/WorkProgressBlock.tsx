import { memo, useEffect, useMemo, useState, type ReactNode } from "react";
import { AlertCircle, ArrowUpRight, CheckCircle2, ChevronRight, Loader2 } from "lucide-react";
import type { AnsweredQuestionGroup, TaskPlan, ToolCall, WorkerJob, WorkTimelineEntry } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { AnsweredQuestionsCard } from "./QuestionCard";
import { TaskPlanCard } from "./TaskPlanCard";
import { ToolList } from "./ToolPill";
import { Markdown } from "./Markdown";
import { dedupeActivityLabel, filterVisibleTools, friendlyToolName, formatLiveToolActivity, formatWorkedDuration, isFailureStatus, summarizeToolArgs, summarizeWorkActivity } from "./toolFormat";

interface DelegatedTaskItem { id: string; title: string; objective?: string; status: string; childChat?: string }
type NormWorkerStatus = "running" | "waiting" | "done" | "failed";

const WORKER_STATUS_ICON: Record<NormWorkerStatus, { Icon: typeof Loader2; cls: string }> = {
  running: { Icon: Loader2, cls: "animate-spin motion-reduce:animate-none text-[var(--text-muted)]" },
  waiting: { Icon: AlertCircle, cls: "text-[var(--warning)]" },
  failed: { Icon: AlertCircle, cls: "text-[var(--danger)]" },
  done: { Icon: CheckCircle2, cls: "text-[var(--text-muted)]" },
};

const trimStr = (v: unknown) => (typeof v === "string" ? v.trim() || undefined : undefined);

function parseSpawnArgs(raw?: string): { title?: string; agentId?: string; objective?: string } {
  if (!raw) return {};
  try {
    const p = JSON.parse(raw) as Record<string, unknown>;
    return { title: trimStr(p.title), agentId: trimStr(p.agent_id), objective: trimStr(p.objective) };
  } catch { return {}; }
}

function normalizeWorkerStatus(raw?: string): NormWorkerStatus {
  const s = (raw || "").toLowerCase();
  if (/fail|error|denied|cancel/.test(s)) return "failed";
  if (/approval|waiting_input|blocked/.test(s)) return "waiting";
  return /succeed|complete|done/.test(s) ? "done" : "running";
}

function buildDelegatedTasks(tools: ToolCall[], workers: WorkerJob[] | undefined, isLive: boolean): DelegatedTaskItem[] {
  const workerList = workers ?? [], byId = new Map(workerList.map((w) => [w.id, w])), byObj = new Map<string, WorkerJob>();
  for (const w of workerList) { const obj = (w.objective || w.task || "").trim(); if (obj && !byObj.has(obj)) byObj.set(obj, w); }
  const items: DelegatedTaskItem[] = [], seen = new Set<string>();
  const push = (id: string, live: WorkerJob | undefined, fb: { title?: string; objective?: string; status: string }) => {
    const resolvedId = live?.id || id;
    if (seen.has(resolvedId)) return;
    seen.add(resolvedId);
    const title = live?.title || live?.name || fb.title || live?.agent_id || "Delegated task";
    const objective = live?.objective || live?.task || fb.objective || undefined;
    items.push({
      id: resolvedId, title, objective: objective && objective !== title ? objective : undefined,
      status: live?.pending_approval ? "waiting_input" : live?.status || live?.state || fb.status, childChat: live?.child_chat,
    });
  };
  for (const tool of tools) {
    if (tool.name !== "agent_spawn") continue;
    const baseStatus = tool.status === "failed" || tool.status === "error" ? "failed" : !isLive ? "done" : "running";
    if (tool.subagent_graph?.length) {
      for (const raw of tool.subagent_graph) {
        const e = raw as WorkerJob & { job_id?: string }, id = e.job_id || e.id || tool.id;
        if (seen.has(id)) continue;
        const obj = (e.objective || e.task || "").trim();
        push(id, byId.get(id) ?? (obj ? byObj.get(obj) : undefined), { title: e.title || e.name, objective: obj, status: e.status || e.state || baseStatus });
      }
    } else {
      const p = parseSpawnArgs(tool.args_preview);
      push(tool.id, p.objective ? byObj.get(p.objective) : undefined, { title: p.title || p.agentId, objective: p.objective, status: baseStatus });
    }
  }
  if (isLive) {
    for (const w of workerList) {
      const n = normalizeWorkerStatus(w.pending_approval ? "waiting_input" : w.status || w.state);
      if (n === "running" || n === "waiting") push(w.id, w, { status: "running" });
    }
  }
  return items;
}

// Short activity log of actual dispatches when no explicit plan is available (never persisted as a plan).
function observedActions(tools: ToolCall[]): TaskPlan | null {
  const recent = Array.from(new Map(tools.map((t) => [t.id, t])).values()).slice(-5);
  if (recent.length < 3) return null;
  const steps: TaskPlan["steps"] = [];
  for (const tool of recent) {
    const { id, name, status } = tool;
    if (status !== "done" && status !== "pending" && status !== "running" && status !== "failed" && status !== "skipped") return null;
    const arg = summarizeToolArgs(tool);
    const label = arg && (name === "shell" || name === "read_file" || name === "write_file" || name === "edit_file")
      ? `${friendlyToolName(name, status === "running")}: ${arg.length > 56 ? `${arg.slice(0, 55)}…` : arg}`
      : friendlyToolName(name, status === "running");
    steps.push({ id, label, status: status === "running" ? "in_progress" : status });
  }
  return new Set(steps.map((s) => s.label)).size === 1
    ? null : { revision: 0, steps, done: steps.filter((s) => s.status === "done").length, total: steps.length };
}

function computeDurationSec(isLive: boolean, durationSec: number | undefined, plan: TaskPlan | null | undefined, tools: ToolCall[], startedAt: number | undefined, now: number): number | undefined {
  if (isLive) {
    const earliest = tools.reduce<number | undefined>((min, t) => {
      if (typeof t.started_at !== "number") return min;
      const ms = t.started_at > 1e12 ? t.started_at : t.started_at * 1000;
      return min === undefined ? ms : Math.min(min, ms);
    }, undefined);
    const origin = startedAt ?? plan?.started_ms ?? earliest;
    return origin !== undefined ? Math.max(0, (now - origin) / 1000) : durationSec;
  }
  if (durationSec !== undefined) return durationSec;
  const endMs = plan?.finished_ms ?? plan?.updated_ms;
  if (plan?.started_ms && endMs && endMs > plan.started_ms) return (endMs - plan.started_ms) / 1000;
  let minStart: number | undefined, maxEnd: number | undefined;
  for (const t of tools) {
    if (typeof t.started_at === "number") minStart = minStart === undefined ? t.started_at : Math.min(minStart, t.started_at);
    const end = t.finished_at ?? t.started_at;
    if (typeof end === "number") maxEnd = maxEnd === undefined ? end : Math.max(maxEnd, end);
  }
  return minStart !== undefined && maxEnd !== undefined && maxEnd > minStart ? maxEnd - minStart : undefined;
}

const GENERIC_ACTIVITY_RE = /^(?:thinking|working|starting|preparing(?:\s+\w+)?\s+action)[….]*$/i;
const CODE_LINE_RE = /[{};]|=>|<\/?[a-z][\w-]*[\s>]|^\s*(?:(?:async\s+)?function\b|(?:const|let|var)\s+\w+\s*=|return\s+[\w({"'`]|import\s+|export\s+|class\s+\w+|def\s+\w+\(|\/\/|\/\*|\*\/|<!--)/i;

function latestReasoningHeading(reasoning?: string): string | null {
  if (!reasoning) return null;
  let last: string | null = null;
  for (const m of reasoning.matchAll(/^[ \t]*(?:\*\*([^*\n]{3,120})\*\*(?=\s|$)|#{1,6}[ \t]+([^\n]{3,120})$)/gm)) {
    const cleaned = (m[1] ?? m[2]).replace(/[`*]/g, "").replace(/\s+/g, " ").trim();
    if (cleaned && !CODE_LINE_RE.test(cleaned)) last = cleaned;
  }
  if (last) return last;
  let tail = "", inFence = false;
  for (const raw of reasoning.split(/\n+/)) {
    const trimmed = raw.trim();
    if (trimmed.startsWith("```")) { inFence = !inFence; continue; }
    if (inFence) continue;
    const line = trimmed.replace(/^\s*(?:[-*•]|\d+[.)])\s+/, "").trim();
    if (line && !CODE_LINE_RE.test(line)) tail = line;
  }
  if (!tail) return null;
  const sentences = tail.split(/(?<=[.!?])\s+/).map((s) => s.trim()).filter((s) => s && !CODE_LINE_RE.test(s));
  const candidate = [...sentences].reverse().find((s) => s.length >= 12) ?? sentences.at(-1);
  if (!candidate) return null;
  const stripped = candidate
    .replace(/^(?:(?:okay|ok|alright|now|so|next|wait|hmm|well|good|great|first)[,:\s]+)+/i, "")
    .replace(/^(?:let me|let's|i(?:'ll| will| should| need to| am going to)|we need to|we should)\s+/i, "")
    .replace(/[`*]/g, "").replace(/\s+/g, " ").replace(/[.:\s]+$/, "").trim();
  if (stripped.length < 6) return null;
  const titled = stripped.charAt(0).toUpperCase() + stripped.slice(1);
  return titled.length > 84 ? `${titled.slice(0, 83).replace(/\s+\S*$/, "")}…` : titled;
}

function LiveWorkingLabel({
  durationSec, plan, tools, startedAt, activity,
}: { durationSec?: number; plan?: TaskPlan | null; tools: ToolCall[]; startedAt?: number; activity: string }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => { const id = window.setInterval(() => setNow(Date.now()), 1000); return () => window.clearInterval(id); }, []);
  const durationText = formatWorkedDuration(computeDurationSec(true, durationSec, plan, tools, startedAt, now) ?? 0);
  return (
    <span className="flex min-w-0 items-center gap-2">
      <Loader2 aria-hidden className="size-3.5 shrink-0 text-[var(--text-secondary)] motion-safe:animate-spin" />
      <span className="truncate kageha-shimmer-text" title={activity}>{activity}</span>{" "}
      {durationText && <span className="shrink-0 text-xs tabular-nums text-[var(--text-muted)]">{durationText}</span>}
    </span>
  );
}

type TimelineSegment = { kind: "note"; id: string; text: string; repeat: number } | { kind: "tools"; id: string; tools: ToolCall[] };

function buildTimelineSegments(timeline: WorkTimelineEntry[] | undefined, visibleTools: ToolCall[]): TimelineSegment[] {
  if (!timeline?.length) return visibleTools.length ? [{ kind: "tools", id: visibleTools[0].id, tools: visibleTools }] : [];
  const visibleById = new Map(visibleTools.map((t) => [t.id, t])), placed = new Set<string>(), segments: TimelineSegment[] = [];
  const pushTool = (tool: ToolCall) => {
    const prev = segments[segments.length - 1];
    if (prev?.kind === "tools") prev.tools.push(tool); else segments.push({ kind: "tools", id: tool.id, tools: [tool] });
  };
  for (const entry of timeline) {
    if (entry.kind === "note") {
      const text = entry.text.trim();
      if (!text) continue;
      const norm = text.replace(/\s+/g, " "), prev = segments[segments.length - 1];
      if (prev?.kind === "note" && prev.text.replace(/\s+/g, " ") === norm) prev.repeat += 1;
      else segments.push({ kind: "note", id: entry.id, text, repeat: 1 });
    } else {
      const tool = visibleById.get(entry.id);
      if (tool && !placed.has(tool.id)) { placed.add(tool.id); pushTool(tool); }
    }
  }
  for (const tool of visibleTools) if (!placed.has(tool.id)) pushTool(tool);
  return segments;
}

function ExpandToggle({ expanded, onToggle, className = "mt-0.5" }: { expanded: boolean; onToggle: () => void; className?: string }) {
  return (
    <button type="button" aria-expanded={expanded} onClick={onToggle} className={`${className} rounded-md text-[12px] text-[var(--text-muted)] hover:text-[var(--text)]`}>
      {expanded ? "Show less" : "Show more"}
    </button>
  );
}

function StepNote({ text, repeat, sessionId }: { text: string; repeat: number; sessionId?: string | null }) {
  const [expanded, setExpanded] = useState(false);
  const isLong = text.length > 260 || text.split("\n").length > 3;
  return (
    <div data-testid="timeline-step-note" className="py-0.5 pl-1">
      <div className="flex items-start gap-2">
        <div className={`min-w-0 flex-1 ${isLong && !expanded ? "line-clamp-3" : ""}`}>
          <Markdown text={text} sessionId={sessionId} variant="reasoning" />
        </div>
        {repeat > 1 && <span className="mt-0.5 shrink-0 rounded-full bg-[var(--surface)] px-1.5 py-0.5 text-[11px] tabular-nums text-[var(--text-muted)]">×{repeat}</span>}
      </div>
      {isLong && <ExpandToggle expanded={expanded} onToggle={() => setExpanded((v) => !v)} />}
    </div>
  );
}

export const WorkProgressBlock = memo(function WorkProgressBlock({
  mode, plan, tools, reasoning, timeline, answeredQuestions, hasLiveAnswer = false, workers, durationSec, startedAt, activityLabel, sessionId, children, failed = false,
}: {
  mode: "live" | "completed"; plan?: TaskPlan | null; tools: ToolCall[]; reasoning?: string;
  timeline?: WorkTimelineEntry[]; answeredQuestions?: AnsweredQuestionGroup[]; hasLiveAnswer?: boolean;
  workers?: WorkerJob[]; durationSec?: number; startedAt?: number; activityLabel?: string | null; sessionId?: string | null;
  children?: ReactNode; failed?: boolean;
}) {
  const isLive = mode === "live";
  const setInspectorOpen = useAppStore((s) => s.setInspectorOpen);
  const openSession = useAppStore((s) => s.openSession);
  const visibleTools = useMemo(() => filterVisibleTools(tools), [tools]);
  const timelineSegments = useMemo(() => buildTimelineSegments(timeline, visibleTools), [timeline, visibleTools]);
  const latestNote = useMemo(() => timeline?.findLast((e): e is Extract<WorkTimelineEntry, { kind: "note" }> => e.kind === "note" && Boolean(e.text.trim())) ?? null, [timeline]);
  const hasTimelineNotes = Boolean(latestNote);
  const delegatedTasks = useMemo(() => buildDelegatedTasks(tools, workers, isLive), [tools, workers, isLive]);
  const issueCount = tools.filter((t) => isFailureStatus(t.status)).length
    + delegatedTasks.filter((t) => normalizeWorkerStatus(t.status) === "failed").length
    + (plan?.steps.filter((s) => s.status === "failed").length ?? 0);
  const hasIssues = failed || issueCount > 0;
  const [open, setOpen] = useState(false);
  const [reasoningExpanded, setReasoningExpanded] = useState(false);

  const durationText = isLive ? "" : (formatWorkedDuration(computeDurationSec(false, durationSec, plan, tools, startedAt, 0) ?? 0) || "");
  const stepCount = visibleTools.length || plan?.steps.length || 0;
  const activityPhrase = useMemo(() => summarizeWorkActivity(visibleTools), [visibleTools]);
  const issueTag = !isLive && issueCount > 0 ? ` · ${issueCount} ${issueCount === 1 ? "issue" : "issues"}` : "";
  const tasksDone = plan && plan.total > 0 && plan.done === plan.total && !hasIssues;
  const thoughtOnly = !stepCount && reasoning?.trim() && !hasTimelineNotes && !children && !delegatedTasks.length && !hasIssues;
  const completedLabel = tasksDone
    ? `${plan.total} ${plan.total === 1 ? "task" : "tasks"} completed${durationText ? ` in ${durationText}` : ""}`
    : thoughtOnly ? (durationText ? `Thought for ${durationText}` : "Thinking summary")
    : activityPhrase ? `${activityPhrase}${issueTag}`
    : `${durationText ? `Worked for ${durationText}` : "Worked"}${stepCount ? ` · ${stepCount} ${stepCount === 1 ? "step" : "steps"}` : ""}${issueTag}`;
  const runningTool = visibleTools.findLast((t) => t.status === "running" || t.status === "pending");
  const reasoningHeading = isLive ? latestReasoningHeading(reasoning) : null;
  const actions = useMemo(() => isLive && !plan?.steps.length && !hasLiveAnswer && !open ? observedActions(visibleTools) : null, [isLive, plan, hasLiveAnswer, open, visibleTools]);
  const steps = plan?.steps ?? [], activeIndex = steps.findIndex((s) => s.status === "in_progress");
  const normalized = (text: string) => text.toLowerCase().replace(/[.…]+$/, "").trim();
  const detail = [plan?.focus, runningTool && formatLiveToolActivity(runningTool), activityLabel, reasoningHeading]
    .map((v) => dedupeActivityLabel(v))
    .find((v) => v && !GENERIC_ACTIVITY_RE.test(v) && !(actions?.steps ?? steps).some((s) => normalized(s.label) === normalized(v)));
  const activity = hasLiveAnswer && !runningTool ? "Writing response"
    : tasksDone && !runningTool ? "Preparing response"
    : detail || (activeIndex >= 0 ? `Working on step ${activeIndex + 1} of ${steps.length}` : !tools.length && !hasTimelineNotes && !reasoning ? "Reviewing your request" : "Thinking");
  const hasReasoning = Boolean(reasoning?.trim());
  const longReasoning = Boolean(reasoning && (reasoning.length > 420 || reasoning.split("\n").length > 6));
  const hasPlanSteps = Boolean(plan && plan.steps.length > 0);
  const writing = isLive && hasLiveAnswer && !runningTool;
  const inlinePlan = Boolean(hasPlanSteps && ((isLive && !writing) || (failed && (plan?.done ?? 0) < (plan?.total ?? 0))));
  const hasDetails = Boolean((hasPlanSteps && !inlinePlan) || visibleTools.length || hasReasoning || hasTimelineNotes || delegatedTasks.length || children);
  const showLiveIntent = Boolean(isLive && !open && latestNote && !hasLiveAnswer && latestNote.text.trim() !== activity);
  const answeredCards = answeredQuestions?.length ? answeredQuestions.map((g) => <AnsweredQuestionsCard key={g.id} group={g} />) : null;
  const showToggleRow = hasDetails || issueCount > 0 || (isLive && !hasLiveAnswer);
  if (!showToggleRow && !inlinePlan && !answeredCards) return null;

  return (
    <div className="mb-2 space-y-2" data-testid="work-progress-block">
      {isLive && answeredCards}
      {actions && <TaskPlanCard plan={actions} streaming title="Recent actions" />}
      {inlinePlan && plan && <TaskPlanCard plan={plan} streaming={isLive} />}
      {showToggleRow && (
        <button type="button" onClick={() => setOpen((v) => !v)} disabled={!hasDetails} aria-expanded={hasDetails ? open : undefined}
          className="group inline-flex max-w-full items-center gap-1.5 rounded-lg px-2 py-1 -ml-2 text-left text-[13px] text-[var(--text-muted)] transition enabled:hover:bg-[var(--surface-hover)] enabled:hover:text-[var(--text-secondary)]">
          {!isLive && tasksDone && <CheckCircle2 aria-hidden className="size-4 shrink-0 text-[var(--success)]" />}
          {!isLive && hasIssues && <AlertCircle aria-hidden="true" className="h-3.5 w-3.5 shrink-0 text-[var(--warning)]" />}
          <span className="min-w-0 truncate text-[var(--text-secondary)]">
            {isLive ? <LiveWorkingLabel durationSec={durationSec} plan={plan} tools={tools} startedAt={startedAt} activity={activity} /> : completedLabel}
          </span>
          {hasDetails && <ChevronRight className={`h-3.5 w-3.5 shrink-0 opacity-65 transition-transform duration-150 group-hover:opacity-100 ${open ? "rotate-90" : ""}`} />}
        </button>
      )}
      {showLiveIntent && latestNote && (
        <button type="button" onClick={() => setOpen(true)} data-testid="live-intent-caption"
          className="w-full text-left text-sm leading-relaxed text-[var(--text)] line-clamp-3 hover:underline underline-offset-4">
          {latestNote.text}
        </button>
      )}
      {open && hasDetails && (
        <div data-testid="work-trace-drawer" className="ml-1.5 space-y-2 border-l border-[var(--border)] pl-3 pt-0.5">
          {hasReasoning && (
            <div className="pl-1">
              <div className={longReasoning && !reasoningExpanded ? "max-h-[9.6em] overflow-hidden text-[13px]" : ""}>
                <Markdown text={reasoning!} streaming={isLive} sessionId={sessionId} variant="reasoning" />
              </div>
              {longReasoning && <ExpandToggle expanded={reasoningExpanded} onToggle={() => setReasoningExpanded((v) => !v)} className="mt-1" />}
            </div>
          )}
          {hasPlanSteps && !inlinePlan && plan && <TaskPlanCard plan={plan} streaming={isLive && !writing} />}
          {timelineSegments.map((seg) => seg.kind === "note"
            ? <StepNote key={seg.id} text={seg.text} repeat={seg.repeat} sessionId={sessionId} />
            : <ToolList key={seg.id} tools={seg.tools} sessionId={sessionId} historical={!isLive} />)}
          {delegatedTasks.length > 0 && (
            <ul data-testid="delegated-tasks-list" className="space-y-1">
              {delegatedTasks.map((task) => {
                const { Icon, cls } = WORKER_STATUS_ICON[normalizeWorkerStatus(task.status)];
                return (
                  <li key={task.id}>
                    <button type="button" onClick={() => task.childChat ? void openSession(task.childChat) : setInspectorOpen(true, "subagents")}
                      className="group flex w-full items-center gap-2 rounded-md px-1.5 py-1 text-left text-[13px] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
                      <Icon className={`h-3 w-3 shrink-0 ${cls}`} />
                      <span className="truncate">{task.title}{task.objective ? ` · ${task.objective}` : ""}</span>
                      <ArrowUpRight className="h-3 w-3 shrink-0 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100" />
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
          {children}
        </div>
      )}
      {!isLive && answeredCards}
    </div>
  );
});
