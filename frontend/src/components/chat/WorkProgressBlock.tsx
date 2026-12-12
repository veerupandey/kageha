import { memo, useEffect, useMemo, useState, type ReactNode } from "react";
import { AlertCircle, ArrowUpRight, CheckCircle2, ChevronRight, Loader2 } from "lucide-react";
import type { AnsweredQuestionGroup, TaskPlan, ToolCall, WorkerJob, WorkTimelineEntry } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { AnsweredQuestionsCard } from "./QuestionCard";
import { TaskPlanCard } from "./TaskPlanCard";
import { ToolList } from "./ToolPill";
import { Markdown } from "./Markdown";
import { dedupeActivityLabel, filterVisibleTools, formatWorkedDuration, friendlyToolName, isFailureStatus, summarizeToolArgs, summarizeWorkActivity } from "./toolFormat";

interface DelegatedTaskItem {
  id: string;
  title: string;
  objective?: string;
  status: string;
  childChat?: string;
}

type NormWorkerStatus = "running" | "waiting" | "done" | "failed";

const WORKER_STATUS_ICON: Record<NormWorkerStatus, { Icon: typeof Loader2; cls: string }> = {
  running: { Icon: Loader2, cls: "animate-spin motion-reduce:animate-none text-[var(--text-muted)]" },
  waiting: { Icon: AlertCircle, cls: "text-[var(--warning)]" },
  failed: { Icon: AlertCircle, cls: "text-[var(--danger)]" },
  done: { Icon: CheckCircle2, cls: "text-[var(--text-muted)]" },
};

function parseSpawnArgs(raw?: string): { title?: string; agentId?: string; objective?: string } {
  if (!raw) return {};
  try {
    const p = JSON.parse(raw) as Record<string, unknown>;
    return {
      title: typeof p.title === "string" ? p.title.trim() : undefined,
      agentId: typeof p.agent_id === "string" ? p.agent_id.trim() : undefined,
      objective: typeof p.objective === "string" ? p.objective.trim() : undefined,
    };
  } catch {
    return {};
  }
}

function normalizeWorkerStatus(raw?: string): NormWorkerStatus {
  const s = (raw || "").toLowerCase();
  if (/fail|error|denied|cancel/.test(s)) return "failed";
  if (/approval|waiting_input|blocked/.test(s)) return "waiting";
  if (/succeed|complete|done/.test(s)) return "done";
  return "running";
}

function buildDelegatedTasks(tools: ToolCall[], workers: WorkerJob[] | undefined, isLive: boolean): DelegatedTaskItem[] {
  const workerList = workers ?? [];
  const workersById = new Map(workerList.map((w) => [w.id, w]));
  const workersByObjective = new Map<string, WorkerJob>();
  for (const w of workerList) {
    const obj = (w.objective || w.task || "").trim();
    if (obj && !workersByObjective.has(obj)) workersByObjective.set(obj, w);
  }

  const items: DelegatedTaskItem[] = [];
  const seenIds = new Set<string>();
  const pushTask = (id: string, live: WorkerJob | undefined, fallback: { title?: string; objective?: string; status: string }) => {
    const resolvedId = live?.id || id;
    if (seenIds.has(resolvedId)) return;
    seenIds.add(resolvedId);
    const title = live?.title || live?.name || fallback.title || live?.agent_id || "Delegated task";
    const objective = live?.objective || live?.task || fallback.objective || undefined;
    items.push({
      id: resolvedId,
      title,
      objective: objective && objective !== title ? objective : undefined,
      status: live?.pending_approval ? "waiting_input" : live?.status || live?.state || fallback.status,
      childChat: live?.child_chat,
    });
  };

  for (const tool of tools) {
    if (tool.name !== "agent_spawn") continue;
    const baseStatus = tool.status === "failed" || tool.status === "error" ? "failed" : !isLive ? "done" : "running";
    const graphEntries = tool.subagent_graph ?? [];
    if (graphEntries.length > 0) {
      for (const raw of graphEntries) {
        const entry = raw as WorkerJob & { job_id?: string };
        const id = entry.job_id || entry.id || tool.id;
        if (seenIds.has(id)) continue;
        const entryObj = (entry.objective || entry.task || "").trim();
        const live = workersById.get(id) ?? (entryObj ? workersByObjective.get(entryObj) : undefined);
        pushTask(id, live, { title: entry.title || entry.name, objective: entryObj, status: entry.status || entry.state || baseStatus });
      }
    } else {
      const parsed = parseSpawnArgs(tool.args_preview);
      pushTask(tool.id, parsed.objective ? workersByObjective.get(parsed.objective) : undefined, {
        title: parsed.title || parsed.agentId, objective: parsed.objective, status: baseStatus,
      });
    }
  }

  if (isLive) {
    for (const w of workerList) {
      const norm = normalizeWorkerStatus(w.pending_approval ? "waiting_input" : w.status || w.state);
      if (norm === "running" || norm === "waiting") pushTask(w.id, w, { status: "running" });
    }
  }
  return items;
}

function computeDurationSec(isLive: boolean, durationSec: number | undefined, plan: TaskPlan | null | undefined, tools: ToolCall[], startedAt: number | undefined, now: number): number | undefined {
  if (isLive) {
    const earliestToolMs = tools.reduce<number | undefined>((min, t) => {
      if (typeof t.started_at !== "number") return min;
      const ms = t.started_at > 1e12 ? t.started_at : t.started_at * 1000;
      return min === undefined ? ms : Math.min(min, ms);
    }, undefined);
    const originMs = startedAt ?? plan?.started_ms ?? earliestToolMs;
    return originMs !== undefined ? Math.max(0, (now - originMs) / 1000) : durationSec;
  }
  if (durationSec !== undefined) return durationSec;
  const endMs = plan?.finished_ms ?? plan?.updated_ms;
  if (plan?.started_ms && endMs && endMs > plan.started_ms) return (endMs - plan.started_ms) / 1000;
  let minStart: number | undefined;
  let maxEnd: number | undefined;
  for (const t of tools) {
    if (typeof t.started_at === "number") minStart = minStart === undefined ? t.started_at : Math.min(minStart, t.started_at);
    const end = t.finished_at ?? t.started_at;
    if (typeof end === "number") maxEnd = maxEnd === undefined ? end : Math.max(maxEnd, end);
  }
  return minStart !== undefined && maxEnd !== undefined && maxEnd > minStart ? maxEnd - minStart : undefined;
}

function LiveWorkingLabel({
  durationSec, plan, tools, startedAt, activity,
}: { durationSec?: number; plan?: TaskPlan | null; tools: ToolCall[]; startedAt?: number; activity: string }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);
  const duration = computeDurationSec(true, durationSec, plan, tools, startedAt, now);
  const durationText = formatWorkedDuration(duration ?? 0) || "0s";
  const hasSpecificActivity = Boolean(activity && !/^working[….]*$/i.test(activity));
  return (
    <span className="inline-flex min-w-0 items-center gap-2">
      <span className="truncate kageha-shimmer-text motion-reduce:animate-none">
        {hasSpecificActivity ? activity : "Working…"}
      </span>
      {" "}
      <span className="shrink-0 tabular-nums text-[var(--text-muted)]">{durationText}</span>
    </span>
  );
}

type TimelineSegment =
  | { kind: "note"; id: string; text: string; repeat: number }
  | { kind: "tools"; id: string; tools: ToolCall[] };

function buildTimelineSegments(timeline: WorkTimelineEntry[] | undefined, visibleTools: ToolCall[]): TimelineSegment[] {
  if (!timeline?.length) {
    return visibleTools.length ? [{ kind: "tools", id: visibleTools[0].id, tools: visibleTools }] : [];
  }
  const visibleById = new Map(visibleTools.map((t) => [t.id, t]));
  const placedIds = new Set<string>();
  const segments: TimelineSegment[] = [];

  const pushTool = (tool: ToolCall) => {
    const prev = segments[segments.length - 1];
    if (prev?.kind === "tools") prev.tools.push(tool);
    else segments.push({ kind: "tools", id: tool.id, tools: [tool] });
  };

  for (const entry of timeline) {
    if (entry.kind === "note") {
      const text = entry.text.trim();
      if (!text) continue;
      const norm = text.replace(/\s+/g, " ");
      const prev = segments[segments.length - 1];
      if (prev?.kind === "note" && prev.text.replace(/\s+/g, " ") === norm) {
        prev.repeat += 1;
      } else {
        segments.push({ kind: "note", id: entry.id, text, repeat: 1 });
      }
    } else {
      const tool = visibleById.get(entry.id);
      if (tool && !placedIds.has(tool.id)) {
        placedIds.add(tool.id);
        pushTool(tool);
      }
    }
  }
  for (const tool of visibleTools) {
    if (!placedIds.has(tool.id)) pushTool(tool);
  }
  return segments;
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
        {repeat > 1 && (
          <span className="mt-0.5 shrink-0 rounded-full bg-[var(--surface)] px-1.5 py-0.5 text-[11px] tabular-nums text-[var(--text-muted)]">
            ×{repeat}
          </span>
        )}
      </div>
      {isLong && (
        <button
          type="button"
          aria-expanded={expanded}
          onClick={() => setExpanded((v) => !v)}
          className="mt-0.5 rounded-md text-[12px] text-[var(--text-muted)] hover:text-[var(--text)]"
        >
          {expanded ? "Show less" : "Show more"}
        </button>
      )}
    </div>
  );
}

export const WorkProgressBlock = memo(function WorkProgressBlock({
  mode, plan, tools, reasoning, timeline, answeredQuestions, hasLiveAnswer = false, workers, durationSec, startedAt, activityLabel, sessionId, children, failed = false, showPlanInline = false,
}: {
  mode: "live" | "completed"; plan?: TaskPlan | null; tools: ToolCall[]; reasoning?: string;
  timeline?: WorkTimelineEntry[]; answeredQuestions?: AnsweredQuestionGroup[]; hasLiveAnswer?: boolean;
  workers?: WorkerJob[]; durationSec?: number; startedAt?: number; activityLabel?: string | null; sessionId?: string | null;
  children?: ReactNode; failed?: boolean; showPlanInline?: boolean;
}) {
  const isLive = mode === "live";
  const setInspectorOpen = useAppStore((s) => s.setInspectorOpen);
  const openSession = useAppStore((s) => s.openSession);
  const visibleTools = useMemo(() => filterVisibleTools(tools), [tools]);
  const timelineSegments = useMemo(() => buildTimelineSegments(timeline, visibleTools), [timeline, visibleTools]);
  const latestNote = useMemo(
    () => timeline?.findLast((entry): entry is Extract<WorkTimelineEntry, { kind: "note" }> => entry.kind === "note" && Boolean(entry.text.trim())) ?? null,
    [timeline],
  );
  const hasTimelineNotes = Boolean(latestNote);
  const delegatedTasks = useMemo(() => buildDelegatedTasks(tools, workers, isLive), [tools, workers, isLive]);
  const issueCount = tools.filter((t) => isFailureStatus(t.status)).length
    + delegatedTasks.filter((t) => normalizeWorkerStatus(t.status) === "failed").length
    + (plan?.steps.filter((s) => s.status === "failed").length ?? 0);
  const hasIssues = failed || issueCount > 0;
  // Always collapsed by default (Antigravity style) — never explode raw tool/browser logs into chat.
  const [open, setOpen] = useState(false);
  const [reasoningExpanded, setReasoningExpanded] = useState(false);

  const duration = isLive ? undefined : computeDurationSec(false, durationSec, plan, tools, startedAt, 0);
  const durationText = isLive ? "" : (formatWorkedDuration(duration ?? 0) || "");
  const stepCount = visibleTools.length || plan?.steps.length || 0;
  const activityPhrase = useMemo(() => summarizeWorkActivity(visibleTools), [visibleTools]);
  const issueTag = !isLive && issueCount > 0 ? ` · ${issueCount} ${issueCount === 1 ? "issue" : "issues"}` : "";
  const completedLabel = activityPhrase
    ? `${activityPhrase}${issueTag}`
    : `${durationText ? `Worked for ${durationText}` : "Worked"}${stepCount ? ` · ${stepCount} ${stepCount === 1 ? "step" : "steps"}` : ""}${issueTag}`;
  const runningTool = visibleTools.findLast((t) => t.status === "running" || t.status === "pending");
  const rawActivity = plan?.focus || plan?.steps.find((s) => s.status === "in_progress")?.label
    || (runningTool ? [friendlyToolName(runningTool.name), summarizeToolArgs(runningTool)].filter(Boolean).join(" · ") : activityLabel);
  const activity = dedupeActivityLabel(rawActivity);
  const hasReasoning = Boolean(reasoning?.trim());
  const longReasoning = Boolean(reasoning && (reasoning.length > 420 || reasoning.split("\n").length > 6));
  const inlinePlan = Boolean(plan && (isLive || showPlanInline));
  const hasDetails = Boolean((plan && !inlinePlan) || visibleTools.length || hasReasoning || hasTimelineNotes || delegatedTasks.length || children);
  const showLiveIntent = Boolean(isLive && !open && latestNote && !hasLiveAnswer);
  const hasAnsweredQuestions = Boolean(answeredQuestions && answeredQuestions.length > 0);
  const showToggleRow = isLive || hasDetails || hasIssues || !hasAnsweredQuestions;

  return (
    <div className="mb-2 space-y-2" data-testid="work-progress-block">
      {isLive && hasAnsweredQuestions && answeredQuestions!.map((group) => (
        <AnsweredQuestionsCard key={group.id} group={group} />
      ))}
      {inlinePlan && plan && <TaskPlanCard plan={plan} streaming={isLive} />}
      {showToggleRow && (
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          disabled={!hasDetails}
          aria-expanded={hasDetails ? open : undefined}
          className="group inline-flex max-w-full items-center gap-1.5 rounded-lg px-2 py-1 -ml-2 text-left text-[13px] text-[var(--text-muted)] transition enabled:hover:bg-[var(--surface-hover)] enabled:hover:text-[var(--text-secondary)]"
        >
          {!isLive && hasIssues && (
            <AlertCircle aria-hidden="true" className="h-3.5 w-3.5 shrink-0 text-[var(--warning)]" />
          )}
          <span className="min-w-0 truncate">
            {isLive
              ? <LiveWorkingLabel durationSec={durationSec} plan={plan} tools={tools} startedAt={startedAt} activity={activity} />
              : completedLabel}
          </span>
          {hasDetails && <ChevronRight className={`h-3.5 w-3.5 shrink-0 opacity-65 transition-transform duration-150 group-hover:opacity-100 ${open ? "rotate-90" : ""}`} />}
        </button>
      )}
      {showLiveIntent && latestNote && (
        <button
          type="button"
          onClick={() => setOpen(true)}
          data-testid="live-intent-caption"
          className="block w-full border-l-2 border-[var(--border-strong)] pl-2.5 text-left text-[13px] leading-[1.5] text-[var(--text-secondary)] line-clamp-2 transition hover:border-[var(--text-muted)] hover:text-[var(--text)] kageha-fade-in"
        >
          {latestNote.text}
        </button>
      )}
      {open && hasDetails ? (
        <div
          data-testid="work-trace-drawer"
          className="ml-1.5 space-y-2 border-l border-[var(--border)] pl-3 pt-0.5"
        >
          {hasReasoning && (
            <div className="pl-1">
              <div className={longReasoning && !reasoningExpanded ? "max-h-[9.6em] overflow-hidden text-[13px]" : ""}>
                <Markdown text={reasoning!} streaming={isLive} sessionId={sessionId} variant="reasoning" />
              </div>
              {longReasoning && <button type="button" aria-expanded={reasoningExpanded} onClick={() => setReasoningExpanded(!reasoningExpanded)} className="mt-1 rounded-md text-[12px] text-[var(--text-muted)] hover:text-[var(--text)]">{reasoningExpanded ? "Show less" : "Show more"}</button>}
            </div>
          )}
          {plan && !inlinePlan && <TaskPlanCard plan={plan} streaming={isLive} />}
          {timelineSegments.map((seg) => seg.kind === "note"
            ? <StepNote key={seg.id} text={seg.text} repeat={seg.repeat} sessionId={sessionId} />
            : <ToolList key={seg.id} tools={seg.tools} sessionId={sessionId} historical={!isLive} />)}
          {delegatedTasks.length > 0 && (
            <ul data-testid="delegated-tasks-list" className="space-y-1">
              {delegatedTasks.map((task) => {
                const { Icon, cls } = WORKER_STATUS_ICON[normalizeWorkerStatus(task.status)];
                return (
                  <li key={task.id}>
                    <button type="button" onClick={() => task.childChat ? void openSession(task.childChat) : setInspectorOpen(true, "subagents")} className="group flex w-full items-center gap-2 rounded-md px-1.5 py-1 text-left text-[13px] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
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
      ) : null}
      {!isLive && hasAnsweredQuestions && answeredQuestions!.map((group) => (
        <AnsweredQuestionsCard key={group.id} group={group} />
      ))}
    </div>
  );
});
