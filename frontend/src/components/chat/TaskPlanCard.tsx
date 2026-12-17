import { useId, useState } from "react";
import { AlertCircle, Check, ChevronDown, Circle, CircleDashed, CirclePause, ListChecks, Minus } from "lucide-react";
import type { TaskPlan } from "../../lib/types";

const STEP_META = {
  in_progress: { label: "In progress", Icon: CircleDashed, color: "text-[var(--accent)] motion-safe:animate-spin" },
  paused: { label: "Unfinished", Icon: CirclePause, color: "text-[var(--warning)]" },
  done: { label: "Done", Icon: Check, color: "rounded-full bg-[var(--success-soft)] p-0.5 text-[var(--success)]" },
  failed: { label: "Failed", Icon: AlertCircle, color: "text-[var(--danger)]" },
  skipped: { label: "Skipped", Icon: Minus, color: "text-[var(--text-muted)]" },
  pending: { label: "Pending", Icon: Circle, color: "text-[var(--text-muted)]/70" },
};

export function TaskPlanCard({ plan, streaming, title = "Tasks" }: { plan: TaskPlan; streaming: boolean; title?: string }) {
  const [expanded, setExpanded] = useState(true);
  const listId = useId();
  const current = streaming && plan.steps.find((step) => step.status === "in_progress");
  if (!plan.steps.length) return null;
  return (
    <section data-testid="task-plan-card" className="overflow-hidden rounded-2xl border border-[var(--border-strong)] bg-[var(--bg-subtle)]">
      <button
        type="button"
        aria-expanded={expanded}
        aria-controls={listId}
        onClick={() => setExpanded(!expanded)}
        className="flex w-full items-center gap-2.5 px-4 py-3 text-[13px] hover:bg-[var(--surface)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--accent)]"
      >
        <ListChecks aria-hidden className="size-4.5 shrink-0 text-[var(--text-secondary)]" />
        <span className="shrink-0 font-semibold">{title}</span>{" "}
        {!expanded && current && <span className="truncate text-[var(--text-secondary)]">{current.label}</span>}{" "}
        <span aria-live="polite" className="ml-auto shrink-0 text-xs tabular-nums text-[var(--text-secondary)]">{plan.done} of {plan.total} done</span>
        <span aria-hidden className="hidden h-1.5 w-20 shrink-0 overflow-hidden rounded-full bg-[var(--border-strong)] sm:block">
          <span className="block h-full rounded-full bg-[var(--success)] motion-safe:transition-[width] motion-safe:duration-300" style={{ width: `${100 * plan.done / Math.max(1, plan.total)}%` }} />
        </span>
        <ChevronDown aria-hidden className={`size-4 shrink-0 text-[var(--text-muted)] motion-safe:transition-transform ${expanded ? "" : "-rotate-90"}`} />
      </button>
      <ol id={listId} hidden={!expanded} className="border-t border-[var(--border)] p-2 text-[13px] leading-5">
        {plan.steps.map((step) => {
          const status = step.status === "in_progress" && !streaming ? "paused" : step.status;
          const { Icon, label, color } = STEP_META[status] ?? STEP_META.pending;
          const active = status === "in_progress";
          return (
            <li key={step.id} aria-current={active ? "step" : undefined}
              className={`group/step relative flex items-start gap-3 rounded-lg px-2 py-2 ${active ? "bg-[var(--accent-soft)] font-medium" : "text-[var(--text-secondary)]"}`}>
              <span aria-hidden className="absolute left-[16px] top-[29px] -bottom-[7px] w-px bg-[var(--border-strong)] group-last/step:hidden" />
              <Icon aria-label={label} strokeWidth={status === "done" ? 3 : 2} className={`mt-px size-4.5 shrink-0 ${color}`} />
              <span className={`min-w-0 [overflow-wrap:anywhere] ${status === "skipped" ? "line-through" : ""}`}>{step.label}</span>
              {(active || status === "failed" || status === "paused") && (
                <span aria-hidden className={`ml-auto hidden shrink-0 text-xs leading-5 sm:block ${active ? "text-[var(--accent)]" : status === "failed" ? "text-[var(--danger)]" : "text-[var(--warning)]"}`}>{label}</span>
              )}
            </li>
          );
        })}
      </ol>
    </section>
  );
}
