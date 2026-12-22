import { useCallback, useEffect, useRef, useState } from "react";
import type { ComponentProps, FormEvent, ReactNode } from "react";
import { AlertCircle, Bell, CalendarClock, Clock, Inbox, Plus, RefreshCw, Zap } from "lucide-react";
import { openSettingsTab } from "./SettingsDialog";
import { api } from "../../lib/api";
import type { EventTriggerItem } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { Button, ConfirmButton, RowMenu, EmptyBox, ErrorBanner, FormFooter, ICON_BTN_CLS, INPUT_CLS, ViewDialog } from "./viewPrimitives";

type TabId = "inbox" | "schedules";
type ScheduleKind = "task" | "reminder";
type ScheduleCadence = "once" | "daily" | "weekdays" | "weekly" | "monthly";

interface ScheduledJob {
  id: string;
  revision: number;
  active: boolean;
  kind?: ScheduleKind;
  name: string;
  instruction: string;
  next_run?: string | null;
  delivery?: string;
  timing?: { cadence?: ScheduleCadence; timezone?: string; time?: string; start_date?: string | null };
  last_run?: { scheduled_for?: string; session_id?: string | null; state?: string; delivery_state?: string; reason?: string | null } | null;
}

interface SchedulesPayload {
  jobs?: ScheduledJob[];
  timezone_preference?: { timezone?: string | null };
}

const CADENCE_LABELS: Record<ScheduleCadence, string> = {
  daily: "Every day",
  weekdays: "Weekdays",
  weekly: "Weekly",
  monthly: "Monthly",
  once: "Once",
};

const OP_LABELS = { pause: "Schedule paused", resume: "Schedule resumed", run_existing: "Run triggered", delete: "Schedule deleted" } as const;
const DATE_FMT: Intl.DateTimeFormatOptions = { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" };

const browserTimezone = () => {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
};

const toIsoDate = (d: Date) =>
  `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;

function formatWhen(value?: number | string | null, fallback = ""): string {
  if (value === undefined || value === null || value === 0 || value === "") return fallback;
  const d = typeof value === "number" ? new Date(value > 1e12 ? value : value * 1000) : new Date(value);
  if (Number.isNaN(d.getTime())) return typeof value === "string" ? value : fallback;
  return d.toLocaleString(undefined, DATE_FMT);
}

function nextDateForWeekday(targetDow: number): string {
  const now = new Date();
  const delta = ((((targetDow % 7) + 7) % 7) - now.getDay() + 7) % 7;
  return toIsoDate(new Date(now.getFullYear(), now.getMonth(), now.getDate() + delta));
}

function nextDateForDayOfMonth(dayOfMonth: number): string {
  const clamped = Math.max(1, Math.min(31, dayOfMonth));
  const now = new Date();
  let year = now.getFullYear();
  let month = now.getMonth();
  if (clamped < now.getDate() && ++month > 11) {
    month = 0;
    year += 1;
  }
  return toIsoDate(new Date(year, month, Math.min(clamped, new Date(year, month + 1, 0).getDate())));
}

/**
 * Parses either a 5-field cron shorthand ("0 9 * * 1-5" -> weekdays @ 09:00)
 * or a plain HH:MM clock string into backend timing fields.
 */
export function parseScheduleSpec(
  spec: string,
  fallbackCadence: ScheduleCadence,
  fallbackTime: string,
): { cadence: ScheduleCadence; time: string; derivedStartDate?: string } {
  const trimmed = spec.trim();
  const hhmm = trimmed.match(/^(\d{1,2}):(\d{2})$/);
  if (hhmm) {
    const h = Math.min(23, Math.max(0, Number.parseInt(hhmm[1], 10)));
    const m = Math.min(59, Math.max(0, Number.parseInt(hhmm[2], 10)));
    return { cadence: fallbackCadence, time: `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}` };
  }
  const parts = trimmed.split(/\s+/);
  if (parts.length === 5) {
    const min = Number.parseInt(parts[0], 10);
    const hour = Number.parseInt(parts[1], 10);
    const [, , dom, , dow] = parts;
    if (Number.isFinite(min) && Number.isFinite(hour) && min >= 0 && min <= 59 && hour >= 0 && hour <= 23) {
      const time = `${String(hour).padStart(2, "0")}:${String(min).padStart(2, "0")}`;
      if (dow === "1-5" || dow.toLowerCase() === "mon-fri") return { cadence: "weekdays", time };
      if (dow !== "*" && dow !== "?") {
        const dowMap: Record<string, number> = { sun: 0, mon: 1, tue: 2, wed: 3, thu: 4, fri: 5, sat: 6 };
        const numDow = /^\d+$/.test(dow) ? Number.parseInt(dow, 10) : dowMap[dow.toLowerCase().slice(0, 3)];
        return { cadence: "weekly", time, ...(numDow !== undefined ? { derivedStartDate: nextDateForWeekday(numDow) } : {}) };
      }
      if (dom !== "*" && dom !== "?") {
        const numDom = Number.parseInt(dom, 10);
        return { cadence: "monthly", time, ...(Number.isFinite(numDom) ? { derivedStartDate: nextDateForDayOfMonth(numDom) } : {}) };
      }
      return { cadence: "daily", time };
    }
  }
  return { cadence: fallbackCadence, time: fallbackTime };
}

interface ScheduleForm {
  editingJobId: string | null;
  kind: ScheduleKind;
  name: string;
  prompt: string;
  delivery: string;
  cadence: ScheduleCadence;
  scheduleInput: string;
  useRelativeDelay: boolean;
  delayMinutes: string;
  startDate: string;
}

const emptyForm = (): ScheduleForm => ({
  editingJobId: null,
  kind: "task",
  name: "",
  prompt: "",
  delivery: "chat",
  cadence: "daily",
  scheduleInput: "09:00",
  useRelativeDelay: false,
  delayMinutes: "15",
  startDate: toIsoDate(new Date()),
});

export const plainExcerpt = (value: string) => value
  .replace(/(^|\n)\s*(?:`{3,}|~{3,})[^\n]*/g, "$1")
  .replace(/!?\[([^\]]*)\]\((?:[^()\s]|\([^()\s]*\))*\)?/g, "$1").replace(/<[^>]*>/g, "")
  .replace(/(^|\n)\s{0,3}(?:#{1,6}\s|>\s?|[-*+]\s|\d+\.\s)/g, "$1")
  .replace(/[*~`]/g, "").replace(/(^|\W)_+|_+(?=\W|$)/g, "$1").replace(/\s+/g, " ").trim();

function RunStatus({ state }: { state?: string | null }) {
  if (!state) return null;
  const label = /^(success|completed|done|sent|delivered)$/.test(state) ? "Completed"
    : /^(failed|error|missed)$/.test(state) ? "Failed"
    : /^(blocked|denied|waiting_for_unlock|pending_review)$/.test(state) ? "Blocked" : state.replaceAll("_", " ");
  return <span className={`inline-flex shrink-0 items-center gap-1.5 text-meta ${label === "Completed" ? "text-[var(--success)]" : label === "Failed" ? "text-[var(--danger)]" : "text-[var(--warning)]"}`}>
    <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-current" />{label}
  </span>;
}
const kindLabel = (kind: string) => kind === "schedule_run" ? "Scheduled run" : kind === "app_reflex" ? "Event reflex" : kind.replaceAll("_", " ");

function ScheduleField({ label, children }: { label: string; children: ReactNode }) {
  return <label className="block space-y-1">
    <span className="text-meta font-medium text-[var(--text-secondary)]">{label}</span>{children}
  </label>;
}

function ScheduleInput({ label, onValue, className = INPUT_CLS, ...props }:
  Omit<ComponentProps<"input">, "onChange"> & { label?: string; onValue: (value: string) => void }) {
  const input = <input {...props} className={className} onChange={(e) => onValue(e.target.value)} />;
  return label ? <ScheduleField label={label}>{input}</ScheduleField> : input;
}

function ScheduleSelect({ label, value, onValue, options, className }: {
  label?: string; value: string; onValue: (value: string) => void;
  options: Record<string, string>; className: string;
}) {
  const select = <select value={value} onChange={(e) => onValue(e.target.value)} className={className}>
    {Object.entries(options).map(([id, text]) => <option key={id} value={id}>{text}</option>)}
  </select>;
  return label ? <ScheduleField label={label}>{select}</ScheduleField> : select;
}

export function SchedulesInboxView({ onClose }: { onClose: () => void }) {
  const notifications = useAppStore((s) => s.notifications);
  const workInbox = useAppStore((s) => s.workInbox);
  const openSession = useAppStore((s) => s.openSession);
  const markNotificationRead = useAppStore((s) => s.markNotificationRead);
  const pushToast = useAppStore((s) => s.pushToast);

  const [tab, setTab] = useState<TabId>("inbox");
  const [jobs, setJobs] = useState<ScheduledJob[]>([]);
  const [triggers, setTriggers] = useState<EventTriggerItem[]>([]);
  const [loadingSchedules, setLoadingSchedules] = useState(true);
  const [scheduleError, setScheduleError] = useState<string | null>(null);
  const [busyJobId, setBusyJobId] = useState<string | null>(null);
  const [defaultTz, setDefaultTz] = useState(browserTimezone);
  const [createOpen, setCreateOpen] = useState(false);
  const [confirmDeleteJobId, setConfirmDeleteJobId] = useState<string | null>(null);
  const [form, setForm] = useState<ScheduleForm>(emptyForm);
  const [saving, setSaving] = useState(false);
  const [refreshingInbox, setRefreshingInbox] = useState(false);

  const patchForm = (patch: Partial<ScheduleForm>) => setForm((f) => ({ ...f, ...patch }));
  const attentionItems = workInbox.attention ?? [];
  const recentItems = workInbox.results ?? workInbox.recent ?? [];
  const inboxBadge = notifications.length + attentionItems.length;
  const parsedSpec = parseScheduleSpec(form.scheduleInput, form.cadence, "09:00");

  const triggerRequest = useRef(0);
  const loadTriggers = useCallback(async () => {
    const request = ++triggerRequest.current;
    try {
      const { items } = await api.listTriggers();
      if (request === triggerRequest.current) setTriggers(Array.isArray(items) ? items : []);
    } catch { /* Keep the last list on transient failure. */ }
  }, []);

  const loadSchedules = useCallback(async (isCancelled?: () => boolean) => {
    setLoadingSchedules(true);
    setScheduleError(null);
    try {
      const [raw] = await Promise.all([
        api.getSchedules() as Promise<SchedulesPayload>,
        loadTriggers(),
      ]);
      if (isCancelled?.()) return;
      setJobs(Array.isArray(raw.jobs) ? raw.jobs : []);
      if (raw.timezone_preference?.timezone) setDefaultTz(raw.timezone_preference.timezone);
    } catch (err) {
      if (!isCancelled?.()) setScheduleError(err instanceof Error ? err.message : "Failed to load schedules");
    } finally {
      if (!isCancelled?.()) setLoadingSchedules(false);
    }
  }, [loadTriggers]);

  useEffect(() => {
    let cancelled = false;
    void loadSchedules(() => cancelled);
    const onTriggersChanged = () => { void loadTriggers(); };
    window.addEventListener("kageha:triggers-changed", onTriggersChanged);
    return () => { cancelled = true; triggerRequest.current += 1; window.removeEventListener("kageha:triggers-changed", onTriggersChanged); };
  }, [loadSchedules, loadTriggers]);

  const handleOpenSession = (sessionId: string) => {
    void openSession(sessionId);
    onClose();
  };

  const refreshInbox = async () => {
    setRefreshingInbox(true);
    try {
      const [notifRes, inboxRes] = await Promise.all([api.getNotifications(), api.getWorkInbox()]);
      useAppStore.setState({ notifications: notifRes.notifications ?? [], workInbox: inboxRes });
    } catch (err) {
      pushToast({ title: "Could not refresh inbox", body: err instanceof Error ? err.message : "Unknown error", tone: "error" });
    } finally {
      setRefreshingInbox(false);
    }
  };

  const handleSnooze = async (id: string, minutes = 30) => {
    try {
      await api.snoozeNotification(id, minutes);
      pushToast({ title: `Snoozed for ${minutes} minutes`, tone: "info" });
      await refreshInbox();
    } catch (err) {
      pushToast({ title: "Could not snooze notification", body: err instanceof Error ? err.message : "Unknown error", tone: "error" });
    }
  };

  const runScheduleAction = async (fn: () => Promise<void>, fallback: string, setBusy: (busy: boolean) => void) => {
    setBusy(true);
    setScheduleError(null);
    try { await fn(); }
    catch (err) { setScheduleError(err instanceof Error ? err.message : fallback); }
    finally { setBusy(false); }
  };

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    const trimmedName = form.name.trim();
    const trimmedPrompt = form.prompt.trim() || (form.kind === "reminder" ? trimmedName : "");
    if (!trimmedName || !trimmedPrompt) {
      setScheduleError("Please provide a name and prompt.");
      return;
    }
    await runScheduleAction(async () => {
      const job: Record<string, unknown> = { name: trimmedName, instruction: trimmedPrompt, kind: form.kind, delivery: form.delivery };
      if (form.kind === "reminder" && form.useRelativeDelay && !form.editingJobId) {
        const mins = Number.parseInt(form.delayMinutes, 10);
        if (!Number.isFinite(mins) || mins < 1) {
          setScheduleError("Delay must be at least 1 minute.");
          return;
        }
        job.delay_minutes = mins;
      } else {
        const needsDate = parsedSpec.cadence === "once" || parsedSpec.cadence === "weekly" || parsedSpec.cadence === "monthly";
        job.timing = {
          cadence: parsedSpec.cadence,
          time: parsedSpec.time,
          timezone: defaultTz,
          ...(needsDate ? { start_date: parsedSpec.derivedStartDate ?? form.startDate } : {}),
        };
      }
      if (form.editingJobId) {
        const existing = jobs.find((j) => j.id === form.editingJobId);
        await api.mutateSchedule("POST", {
          op: "update",
          id: form.editingJobId,
          ...(existing ? { expected_revision: existing.revision } : {}),
          job,
        });
        pushToast({ title: "Schedule updated", body: trimmedName, tone: "success" });
      } else {
        await api.mutateSchedule("POST", { op: "create", job });
        pushToast({ title: form.kind === "reminder" ? "Reminder scheduled" : "Schedule created", body: trimmedName, tone: "success" });
      }
      setForm(emptyForm());
      setCreateOpen(false);
      await loadSchedules();
    }, "Could not create schedule", setSaving);
  };

  const handleJobOp = (job: ScheduledJob, op: keyof typeof OP_LABELS) => runScheduleAction(async () => {
    await api.mutateSchedule("POST", { op, id: job.id, expected_revision: job.revision });
    pushToast({ title: OP_LABELS[op], body: job.name, tone: "info" });
    await loadSchedules();
  }, "Schedule action failed", (busy) => setBusyJobId(busy ? job.id : null));

  return <ViewDialog
    title="Schedules & Work Inbox"
    icon={<CalendarClock className="h-4 w-4 text-[var(--accent)]" />}
    tabs={[
      { id: "inbox", label: "Work Inbox", icon: <Inbox className="h-3.5 w-3.5" />, badge: inboxBadge, badgeTone: "accent" },
      { id: "schedules", label: "Schedules", icon: <Clock className="h-3.5 w-3.5" />, badge: jobs.length + triggers.length },
    ]}
    activeTab={tab}
    onTabChange={setTab}
    onClose={onClose}
    actions={
      tab === "schedules" && <div className="flex items-center gap-1.5">
        <button type="button" onClick={() => void loadSchedules()} disabled={loadingSchedules} title="Refresh schedules" aria-label="Refresh schedules" className={ICON_BTN_CLS}>
          <RefreshCw className={`h-3.5 w-3.5 ${loadingSchedules ? "animate-spin" : ""}`} />
        </button>
        <button type="button" onClick={() => { setScheduleError(null); setCreateOpen((v) => !v); }}
          className="inline-flex items-center gap-1 rounded-md bg-[var(--accent)] px-2.5 py-1.5 text-control font-medium text-white transition hover:bg-[var(--accent-strong)]">
          <Plus className="h-3.5 w-3.5" /> New Schedule
        </button>
      </div>
    }
  >
    {tab === "inbox" ? (
      <div className="space-y-5">
        <section className="space-y-2.5">
          <div className="flex items-center justify-between">
            <h3 className="text-control font-semibold tracking-wide text-[var(--text-muted)] uppercase">Needs Attention</h3>
            <span className="text-meta text-[var(--text-muted)]">
              {attentionItems.length} item{attentionItems.length === 1 ? "" : "s"}
            </span>
          </div>
          {attentionItems.length === 0 ? (
            <EmptyBox>Nothing waiting on your approval right now.</EmptyBox>
          ) : (
            <div className="space-y-2">
              {attentionItems.map((item) => (
                <button key={item.id} type="button" onClick={() => handleOpenSession(item.session)}
                  className="flex w-full items-start gap-3 rounded-xl p-3 text-left transition hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)]">
                  <span className="mt-0.5 rounded-md bg-[var(--warning-soft)] p-1.5 text-[var(--warning)]">
                    <AlertCircle className="h-3.5 w-3.5" />
                  </span>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-control font-semibold text-[var(--text)]">{plainExcerpt(item.title || "Action required")}</span>
                      <span className="rounded-full border border-[var(--border)] bg-[var(--surface)] px-1.5 py-0.5 text-meta text-[var(--text-muted)]">{kindLabel(item.kind)}</span>
                    </div>
                    {item.detail && <p className="mt-1 line-clamp-2 text-control text-[var(--text-secondary)]">{plainExcerpt(item.detail)}</p>}
                  </div>
                  <span className="shrink-0 text-meta font-medium text-[var(--accent)]">Open →</span>
                </button>
              ))}
            </div>
          )}
        </section>

        <section className="space-y-2.5">
          <div className="flex items-center justify-between">
            <h3 className="text-control font-semibold tracking-wide text-[var(--text-muted)] uppercase">Notifications</h3>
            <div className="flex items-center gap-2">
              <span className="text-meta text-[var(--text-muted)]">{notifications.length} unread</span>
              {notifications.length > 0 && <button type="button" onClick={() => void Promise.all(notifications.map((n) => markNotificationRead(n.id)))}
                className="text-meta font-medium text-[var(--accent)] hover:underline">
                Mark all read
              </button>}
              <button type="button" disabled={refreshingInbox} onClick={() => void refreshInbox()} title="Refresh inbox"
                aria-label="Refresh inbox"
                className="rounded-md border border-[var(--border)] bg-[var(--surface)] p-1 text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50">
                <RefreshCw className={`h-3 w-3 ${refreshingInbox ? "animate-spin" : ""}`} />
              </button>
            </div>
          </div>
          {notifications.length === 0 ? (
            <EmptyBox>You’re all caught up. Unread notifications will appear here.</EmptyBox>
          ) : (
            <div className="space-y-2">
              {notifications.map((n) => {
                const targetSession = n.session_id || n.origin_session_id;
                return <div key={n.id} className="flex items-start gap-3 rounded-xl p-3">
                  <span className="mt-0.5 rounded-md bg-[var(--accent-soft)] p-1.5 text-[var(--accent)]">
                    <Bell className="h-3.5 w-3.5" />
                  </span>
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-control font-semibold text-[var(--text)]">{plainExcerpt(n.title)}</span>
                      <span className="rounded-full border border-[var(--border)] px-1.5 py-0.5 text-meta text-[var(--text-muted)]">{kindLabel(n.kind)}</span>
                      {n.kind === "schedule_run" && <RunStatus state={n.status === "unread" ? undefined : n.status} />}
                      {n.created_at > 0 && <span className="text-meta text-[var(--text-muted)]">{formatWhen(n.created_at)}</span>}
                    </div>
                    {n.body && <p className="mt-1 line-clamp-2 text-control text-[var(--text-secondary)]">{plainExcerpt(n.body)}</p>}
                  </div>
                  <div className="flex shrink-0 items-center gap-1">
                    {targetSession && <Button onClick={() => handleOpenSession(targetSession)}>Open</Button>}
                    <RowMenu label={`Options for ${n.title}`} items={[
                      { label: "Snooze 30 minutes", onSelect: () => void handleSnooze(n.id, 30) },
                      { label: "Mark read", onSelect: () => void markNotificationRead(n.id) },
                    ]} />
                  </div>
                </div>;
              })}
            </div>
          )}
        </section>

        {recentItems.length > 0 && <section className="space-y-2">
          <h3 className="text-control font-semibold tracking-wide text-[var(--text-muted)] uppercase">Recent Activity</h3>
          <div className="space-y-1.5">
            {recentItems.slice(0, 8).map((item, idx) => (
              <button key={typeof item.id === "string" && item.id ? item.id : `recent-${idx}`} type="button"
                onClick={() => handleOpenSession(typeof item.session === "string" ? item.session : "")}
                className="flex w-full items-center justify-between gap-2 rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] px-3 py-2 text-left text-control transition hover:bg-[var(--surface-hover)]">
                <span className="truncate font-medium text-[var(--text)]">
                  {plainExcerpt((typeof item.title === "string" && item.title) || (typeof item.kind === "string" && item.kind) || "Activity")}
                </span>
                <RunStatus state={typeof item.delivery === "string" ? item.delivery : typeof item.status === "string" ? item.status : undefined} />
              </button>
            ))}
          </div>
        </section>}
      </div>
    ) : (
      <div className="space-y-4">
        <ErrorBanner message={scheduleError} />

        {createOpen && <form onSubmit={(e) => void handleCreate(e)} className="space-y-3 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-subtle)] p-4">
          <div className="flex items-center justify-between">
            <span className="text-control font-semibold text-[var(--text)]">{form.editingJobId ? "Edit Schedule" : "Create Schedule or Reminder"}</span>
            <div className="flex items-center gap-1 rounded-md border border-[var(--border)] bg-[var(--surface)] p-0.5">
              {(["task", "reminder"] as const).map((k) => (
                <button key={k} type="button"
                  onClick={() =>
                    patchForm(k === "reminder" ? { kind: k, cadence: "once" } : { kind: k, useRelativeDelay: false, cadence: "daily" })
                  }
                  className={`rounded-md px-2.5 py-1 text-meta font-medium capitalize transition ${
                    form.kind === k ? "bg-[var(--surface-active)] text-[var(--text)]" : "text-[var(--text-muted)] hover:text-[var(--text)]"
                  }`}>
                  {k}
                </button>
              ))}
            </div>
          </div>

          <div className="grid gap-3 sm:grid-cols-2">
            <ScheduleInput label="Name" required value={form.name} onValue={(name) => patchForm({ name })}
              placeholder={form.kind === "reminder" ? "Call dentist" : "Morning briefing"} />

            <div className="space-y-1">
              <div className="flex items-center justify-between">
                <span className="text-meta font-medium text-[var(--text-secondary)]">Schedule ({defaultTz})</span>
                {form.kind === "reminder" && <button type="button" onClick={() => patchForm({ useRelativeDelay: !form.useRelativeDelay })}
                  className="text-meta font-medium text-[var(--accent)] hover:underline">
                  {form.useRelativeDelay ? "Use clock time" : "In N minutes"}
                </button>}
              </div>
              {form.kind === "reminder" && form.useRelativeDelay ? (
                <div className="flex items-center gap-2">
                  <ScheduleInput type="number" min={1} max={10080} value={form.delayMinutes}
                    onValue={(delayMinutes) => patchForm({ delayMinutes })} className={`${INPUT_CLS} !w-24`} />
                  <span className="text-control text-[var(--text-secondary)]">minutes from now</span>
                </div>
              ) : (
                <div className="flex items-center gap-1.5">
                  <ScheduleSelect value={form.cadence} onValue={(cadence) => patchForm({ cadence: cadence as ScheduleCadence })}
                    options={CADENCE_LABELS} className={`${INPUT_CLS} !w-auto px-2`} />
                  <ScheduleInput value={form.scheduleInput} onValue={(scheduleInput) => patchForm({ scheduleInput })}
                    placeholder="09:00 or 0 9 * * 1-5" title="Enter HH:MM or 5-field cron expression"
                    aria-label="Enter HH:MM or 5-field cron expression" className={`${INPUT_CLS} min-w-0 flex-1 px-2.5 font-mono`} />
                </div>
              )}
            </div>
          </div>

          <div className="grid gap-3 sm:grid-cols-2">
            <ScheduleSelect label="Delivery Channel" value={form.delivery} onValue={(delivery) => patchForm({ delivery })}
              options={{ chat: "In-app chat", telegram: "Telegram", email: "Email" }} className={`${INPUT_CLS} px-2.5`} />
            <ScheduleInput label="Timezone" value={defaultTz} onValue={setDefaultTz} className={`${INPUT_CLS} px-2.5`}
              onBlur={() => {
                if (defaultTz.trim()) void api.mutateSchedule("POST", { op: "preferences", timezone: defaultTz.trim() }).catch(() => {});
              }} />
          </div>

          {!form.useRelativeDelay &&
            (form.cadence === "once" || form.cadence === "weekly" || form.cadence === "monthly" || parsedSpec.cadence !== "daily") && <ScheduleInput label="Start Date" type="date" value={parsedSpec.derivedStartDate ?? form.startDate}
              onValue={(startDate) => patchForm({ startDate })} className={`${INPUT_CLS} !w-auto`} />}

          <ScheduleField label="Prompt / Instruction">
            <textarea rows={2} value={form.prompt} onChange={(e) => patchForm({ prompt: e.target.value })}
              placeholder={
                form.kind === "reminder"
                  ? "Optional note to include with this reminder…"
                  : "Summarize unread emails and today’s calendar priorities…"
              } className={`${INPUT_CLS} resize-none py-2`} />
          </ScheduleField>

          <FormFooter busy={saving} onCancel={() => { setCreateOpen(false); setForm(emptyForm()); }}
            submitLabel={
              saving ? "Saving…" : form.editingJobId ? "Save Changes" : form.kind === "reminder" ? "Create Reminder" : "Create Schedule"
            } />
        </form>}

        {loadingSchedules && jobs.length === 0 && triggers.length === 0 ? (
          <div className="py-10 text-center text-control text-[var(--text-muted)]">Loading schedules…</div>
        ) : jobs.length === 0 && triggers.length === 0 ? (
          <EmptyBox title="No schedules configured yet"
            subtitle="Create recurring tasks or one-time reminders that run automatically." />
        ) : (
          <div className="space-y-4">
            {jobs.length > 0 && <div className="space-y-2.5">
            {jobs.map((job) => {
              const busy = busyJobId === job.id;
              const cadenceLabel = job.timing?.cadence ? CADENCE_LABELS[job.timing.cadence] || job.timing.cadence : "Scheduled";
              return <div key={job.id} className="rounded-xl p-3.5 transition hover:bg-[var(--bg-subtle)]">
                <div className="flex items-start justify-between gap-3">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className={`h-2 w-2 rounded-full ${job.active ? "bg-[var(--success)]" : "bg-[var(--text-muted)]"}`} />
                      <span className="truncate text-control font-semibold text-[var(--text)]">{job.name}</span>
                      <span className="rounded-full border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 text-meta capitalize text-[var(--text-muted)]">
                        {job.active ? "Active" : "Paused"}
                      </span>

                    </div>
                    <p className="mt-1 text-control text-[var(--text-secondary)]">{job.active ? `Next: ${formatWhen(job.next_run, "Not scheduled")}` : "Paused"}</p>
                    {job.instruction && <p className="mt-1 line-clamp-1 text-meta text-[var(--text-muted)]">{plainExcerpt(job.instruction)}</p>}
                    <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-meta text-[var(--text-muted)]">
                      <span>
                        {cadenceLabel}
                        {job.timing?.time ? ` · ${job.timing.time}` : ""}
                        {job.timing?.timezone ? ` (${job.timing.timezone})` : ""}
                      </span>
                      <RunStatus state={job.last_run?.state} />
                      {job.last_run?.session_id && <button type="button" onClick={() => handleOpenSession(job.last_run!.session_id!)}
                        className="font-medium text-[var(--accent)] hover:underline">
                        Open last run
                      </button>}
                      {job.last_run?.reason && <span className="min-w-0 text-[var(--warning)]">
                        {plainExcerpt(job.last_run.reason)}
                        {/gmail.*pairing/i.test(job.last_run.reason) && <> {job.active ? "Schedule remains active." : "Schedule is paused."} <button type="button" onClick={() => openSettingsTab("integrations")} className="font-medium text-[var(--accent)] hover:underline">Review pairing</button></>}
                      </span>}
                    </div>
                  </div>

                  {confirmDeleteJobId === job.id ? (
                    <ConfirmButton active label="Delete schedule" disabled={busy}
                      onStart={() => {}} onCancel={() => setConfirmDeleteJobId(null)}
                      onConfirm={() => { setConfirmDeleteJobId(null); void handleJobOp(job, "delete"); }} />
                  ) :
                    (
                    <RowMenu label={`Options for ${job.name}`} disabled={busy} items={[
                        { label: "Edit schedule", onSelect: () => {
                          setForm({ ...emptyForm(), editingJobId: job.id, kind: job.kind || "task", name: job.name, prompt: job.instruction || "", delivery: job.delivery || "chat", cadence: job.timing?.cadence || "daily", scheduleInput: job.timing?.time || "09:00", startDate: job.timing?.start_date || toIsoDate(new Date()) });
                          if (job.timing?.timezone) setDefaultTz(job.timing.timezone);
                          setCreateOpen(true);
                        } },
                        { label: job.active ? "Pause schedule" : "Resume schedule", onSelect: () => void handleJobOp(job, job.active ? "pause" : "resume") },
                        { label: "Run now", onSelect: () => void handleJobOp(job, "run_existing") },
                        { label: "Delete schedule", danger: true, onSelect: () => setConfirmDeleteJobId(job.id) },
                      ]} />
                  )}

                </div>
              </div>;
            })}
            </div>}
            {triggers.length > 0 && (
              <section className="space-y-2">
                <div className="flex items-center justify-between">
                  <h3 className="inline-flex items-center gap-1.5 text-control font-semibold tracking-wide text-[var(--text-muted)] uppercase">
                    <Zap className="h-3.5 w-3.5 text-[var(--accent)]" /> Event Reflexes &amp; Triggers
                  </h3>
                  <span className="text-meta text-[var(--text-muted)]">$0 LLM while quiet</span>
                </div>
                {triggers.map((t) => {
                  const rx = t.reflex;
                  const status = !t.enabled ? (t.last_error ? "Error" : "Paused")
                    : rx?.active_turn_id ? "Running"
                    : rx?.condition_state === "active" ? "Active incident"
                    : rx ? "Watching" : "Active";
                  return (
                    <div key={t.id} className="flex items-start justify-between gap-3 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-3">
                      <div className="min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className={`h-2 w-2 rounded-full ${t.last_error ? "bg-[var(--danger)]" : t.enabled ? "bg-[var(--accent)]" : "bg-[var(--text-muted)]"}`} />
                          <span className="truncate text-control font-semibold text-[var(--text)]">{t.name}</span>
                          <span className={`rounded-full border border-[var(--border)] px-2 py-0.5 text-meta ${t.last_error ? "text-[var(--danger)]" : t.enabled ? "text-[var(--accent)]" : "text-[var(--text-muted)]"}`}>{status}</span>
                        </div>
                        <p className="mt-1 text-meta text-[var(--text-muted)]">
                          {rx ? `Every ${Math.round(rx.cadence_secs / 60)}m · ${t.fire_count} wakes${rx.skill_name ? ` · skill ${rx.skill_name} v${rx.skill_revision ?? 1}` : ""}` : `${t.kind.replace("_", " ")} · ${t.target} · ${t.fire_count} wakes`}
                          {rx?.last_session_id && (
                            <> · <button type="button" onClick={() => handleOpenSession(rx.last_session_id!)} className="font-medium text-[var(--accent)] hover:underline">Open last run</button></>
                          )}
                        </p>
                        {t.last_error && <p className="mt-1 text-meta text-[var(--danger)]">{t.last_error}</p>}
                      </div>
                      <RowMenu label={`Options for ${t.name}`} items={[
                        { label: t.enabled ? "Pause reflex" : "Resume reflex", onSelect: () => void runScheduleAction(async () => { await api.toggleTrigger(t.id, !t.enabled); }, "Could not update reflex", () => {}) },
                        { label: "Delete reflex", danger: true, onSelect: () => void runScheduleAction(async () => { await api.deleteTrigger(t.id); }, "Could not delete reflex", () => {}) },
                      ]} />
                    </div>
                  );
                })}
              </section>
            )}
          </div>
        )}
      </div>
    )}
  </ViewDialog>;
}
