import { AlertCircle, CheckCircle2, Circle, Minus } from "lucide-react";
import type { TaskPlan } from "../../lib/types";

function ActiveDotsIcon({ label }: { label: string }) {
  return (
    <svg
      aria-label={label}
      viewBox="0 0 14 14"
      className="h-3.5 w-3.5 shrink-0 text-[var(--text-secondary)] animate-pulse motion-reduce:animate-none"
      fill="currentColor"
    >
      <circle cx="4.5" cy="4.5" r="1.4" />
      <circle cx="9.5" cy="4.5" r="1.4" opacity="0.55" />
      <circle cx="4.5" cy="9.5" r="1.4" opacity="0.55" />
      <circle cx="9.5" cy="9.5" r="1.4" />
    </svg>
  );
}

const STEP_META = {
  in_progress: { label: "In progress", cls: "font-medium text-[var(--text)]" },
  done: { label: "Done", cls: "text-[var(--text-muted)]" },
  failed: { label: "Failed", cls: "text-[var(--danger)]" },
  skipped: { label: "Skipped", cls: "text-[var(--text-secondary)]" },
  pending: { label: "Pending", cls: "text-[var(--text-secondary)]" },
} as const;

function StepIcon({ status, label }: { status: string; label: string }) {
  if (status === "in_progress") return <ActiveDotsIcon label={label} />;
  if (status === "done") return <CheckCircle2 aria-label={label} className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />;
  if (status === "failed") return <AlertCircle aria-label={label} className="h-3.5 w-3.5 shrink-0 text-[var(--danger)]" />;
  if (status === "skipped") return <Minus aria-label={label} className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />;
  return <Circle aria-label={label} className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]/75" />;
}

export function TaskPlanCard({ plan }: { plan: TaskPlan; streaming: boolean }) {
  return (
    <div
      data-testid="task-plan-card"
      className="rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]/40 px-4 py-3"
    >
      <ul className="space-y-2 text-[13px] leading-snug text-[var(--text-secondary)]">
        {plan.steps.map((step) => {
          const meta = STEP_META[step.status as keyof typeof STEP_META] ?? STEP_META.pending;
          return (
            <li key={step.id} className={`flex items-center gap-2.5 ${meta.cls}`}>
              <StepIcon status={step.status} label={meta.label} />
              <span className={step.status === "skipped" ? "line-through" : ""}>{step.label}</span>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
