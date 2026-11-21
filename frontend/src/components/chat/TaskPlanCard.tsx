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

export function TaskPlanCard({ plan }: { plan: TaskPlan; streaming: boolean }) {
  return (
    <div
      data-testid="task-plan-card"
      className="rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]/40 px-4 py-3"
    >
      <ul className="space-y-2 text-[13px] leading-snug text-[var(--text-secondary)]">
        {plan.steps.map((step) => {
          const active = step.status === "in_progress";
          const done = step.status === "done";
          const failed = step.status === "failed";
          const skipped = step.status === "skipped";
          const label = active ? "In progress" : done ? "Done" : failed ? "Failed" : skipped ? "Skipped" : "Pending";
          return (
            <li
              key={step.id}
              className={`flex items-center gap-2.5 ${
                failed
                  ? "text-[var(--danger)]"
                  : active
                    ? "font-medium text-[var(--text)]"
                    : done
                      ? "text-[var(--text-muted)]"
                      : "text-[var(--text-secondary)]"
              }`}
            >
              {active ? (
                <ActiveDotsIcon label={label} />
              ) : done ? (
                <CheckCircle2 aria-label={label} className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
              ) : failed ? (
                <AlertCircle aria-label={label} className="h-3.5 w-3.5 shrink-0 text-[var(--danger)]" />
              ) : skipped ? (
                <Minus aria-label={label} className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
              ) : (
                <Circle aria-label={label} className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]/75" />
              )}
              <span className={skipped ? "line-through" : ""}>{step.label}</span>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
