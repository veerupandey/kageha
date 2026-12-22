import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowRight, CheckCircle2, ChevronDown, Clock, Loader2, Pause, Pin, Play, RefreshCw, ShieldAlert, Sparkles, Trash2, X, Zap } from "lucide-react";
import { api, makeClientRequestId } from "../../lib/api";
import type { EventTriggerItem, WorkSurface, WorkSurfaceSummary } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { SurfaceBoard } from "../inspector/CanvasInspector";

const STATE_BADGE: Record<string, { label: string; cls: string }> = {
  awaiting_review: { label: "Needs decision", cls: "bg-[var(--accent-soft)] text-[var(--accent)]" },
  ready: { label: "Ready", cls: "bg-[var(--accent-soft)] text-[var(--accent)]" },
  unverified: { label: "Verify delivery", cls: "bg-[var(--warning-soft)] text-[var(--warning)]" },
  blocked: { label: "Blocked", cls: "bg-[var(--danger-soft)] text-[var(--danger)]" },
  executing: { label: "Running", cls: "bg-[var(--accent-soft)] text-[var(--accent)]" },
  completed: { label: "Done", cls: "bg-[var(--success-soft)] text-[var(--success)]" },
  pinned_app: { label: "Personal app", cls: "bg-[var(--accent-soft)] text-[var(--accent)]" },
};

const SEL_CLS = "rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1 text-[11px] text-[var(--text)]";

function ReflexPanel({
  surface,
  probeActions,
  reflexes,
  onReload,
  onError,
}: {
  surface: WorkSurface;
  probeActions: WorkSurface["actions"];
  reflexes: EventTriggerItem[];
  onReload: () => Promise<void>;
  onError: (msg?: string) => void;
}) {
  const [form, setForm] = useState({ key: "", cadence: 300, cooldown: 300, instruction: "", telegram: false, busy: false });
  const openSession = useAppStore((s) => s.openSession);

  const run = async (fn: () => Promise<unknown>, fallback: string) => {
    onError(undefined);
    try { await fn(); await onReload(); } catch (err) { onError(err instanceof Error ? err.message : fallback); }
  };

  const create = async () => {
    const chosen = probeActions.find((a) => `${a.blockId}:${a.id}` === form.key) ?? probeActions[0];
    if (!chosen || !form.instruction.trim() || form.busy) return;
    setForm((f) => ({ ...f, busy: true }));
    await run(async () => {
      await api.createTrigger({
        name: `${surface.title} · ${chosen.label}`.slice(0, 120), kind: "app_alert", target: surface.id,
        block_id: chosen.blockId, action_id: chosen.id, cadence_secs: form.cadence, cooldown_secs: form.cooldown,
        instruction: form.instruction.trim(), notify: form.telegram ? ["inbox", "telegram"] : ["inbox"],
      });
      setForm((f) => ({ ...f, instruction: "" }));
    }, "Could not save reflex.");
    setForm((f) => ({ ...f, busy: false }));
  };

  return (
    <div className="mb-3 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-3 text-xs">
      <div className="mb-2 flex items-center justify-between">
        <span className="font-medium text-[var(--text)]">Zero-cost Event Reflexes</span>
        <span className="text-[11px] text-[var(--text-muted)]">$0 LLM while quiet · wakes on alert</span>
      </div>
      {reflexes.map((r) => {
        const st = r.reflex;
        const statusText = !r.enabled ? (r.last_error ? "Error" : "Paused") : st?.active_turn_id ? "Running" : st?.condition_state === "active" ? "Active incident" : "Watching";
        return (
          <div key={r.id} className="mb-2 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5">
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-1.5">
                <span className="truncate font-medium text-[var(--text)]">{r.name}</span>
                <span className={`rounded-full px-1.5 py-0.5 text-[10px] font-medium ${r.last_error ? "bg-[var(--danger-soft)] text-[var(--danger)]" : r.enabled ? "bg-[var(--accent-soft)] text-[var(--accent)]" : "bg-[var(--bg-subtle)] text-[var(--text-muted)]"}`}>{statusText}</span>
                <span className="text-[10px] text-[var(--text-muted)]">every {Math.round((st?.cadence_secs ?? 300) / 60)}m · {r.fire_count} wakes{st?.skill_name ? ` · skill ${st.skill_name} v${st.skill_revision ?? 1}` : ""}</span>
              </div>
              {r.last_error && <p className="mt-0.5 truncate text-[11px] text-[var(--danger)]">{r.last_error}</p>}
            </div>
            <div className="flex shrink-0 items-center gap-1">
              {st?.last_session_id && (
                <button type="button" onClick={() => void openSession(st.last_session_id!)} className="rounded px-1.5 py-0.5 text-[11px] text-[var(--accent)] hover:bg-[var(--accent-soft)]">
                  Outcome{st.last_outcome ? ` (${st.last_outcome})` : ""}
                </button>
              )}
              <button type="button" aria-label={r.enabled ? `Pause ${r.name}` : `Enable ${r.name}`} onClick={() => void run(() => api.toggleTrigger(r.id, !r.enabled), "Could not update reflex.")} className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
                {r.enabled ? <Pause className="h-3 w-3" /> : <Play className="h-3 w-3" />}
              </button>
              <button type="button" aria-label={`Delete ${r.name}`} onClick={() => void run(() => api.deleteTrigger(r.id), "Could not delete reflex.")} className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--danger-soft)] hover:text-[var(--danger)]">
                <Trash2 className="h-3 w-3" />
              </button>
            </div>
          </div>
        );
      })}
      {probeActions.length > 0 && (
        <div className="space-y-2 border-t border-[var(--border)] pt-2">
          <div className="flex flex-wrap items-center gap-2">
            <select aria-label="Check action" value={form.key || `${probeActions[0].blockId}:${probeActions[0].id}`} onChange={(e) => setForm((f) => ({ ...f, key: e.target.value }))} className={SEL_CLS}>
              {probeActions.map((a) => <option key={`${a.blockId}:${a.id}`} value={`${a.blockId}:${a.id}`}>{a.label}</option>)}
            </select>
            <select aria-label="Check cadence" value={form.cadence} onChange={(e) => setForm((f) => ({ ...f, cadence: Number(e.target.value) }))} className={SEL_CLS}>
              <option value={60}>Every 1m</option><option value={300}>Every 5m</option><option value={900}>Every 15m</option><option value={3600}>Every 1h</option>
            </select>
            <select aria-label="Wake cooldown" value={form.cooldown} onChange={(e) => setForm((f) => ({ ...f, cooldown: Number(e.target.value) }))} className={SEL_CLS}>
              <option value={300}>Cooldown 5m</option><option value={1800}>Cooldown 30m</option><option value={3600}>Cooldown 1h</option>
            </select>
            <label className="inline-flex items-center gap-1 text-[11px] text-[var(--text-secondary)]">
              <input type="checkbox" checked={form.telegram} onChange={(e) => setForm((f) => ({ ...f, telegram: e.target.checked }))} />Telegram
            </label>
          </div>
          <div className="flex items-center gap-2">
            <input type="text" aria-label="Reflex instruction" value={form.instruction} onChange={(e) => setForm((f) => ({ ...f, instruction: e.target.value }))} placeholder="What should Kageha do when this check alerts?" className="min-w-0 flex-1 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-xs text-[var(--text)] outline-none focus:border-[var(--accent)]" />
            <button type="button" disabled={form.busy || !form.instruction.trim()} onClick={() => void create()} className="rounded-md bg-[var(--accent)] px-2.5 py-1 text-xs font-medium text-[var(--bg)] disabled:opacity-40">
              {form.busy ? "Saving…" : "Add reflex"}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

function ActiveSurfaceDrawer({
  surfaceId,
  onClose,
  onUpdated,
}: {
  surfaceId: string;
  onClose: () => void;
  onUpdated: () => void;
}) {
  const [surface, setSurface] = useState<WorkSurface | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string>();
  const [pinState, setPinState] = useState<"idle" | "pinning" | "pinned">("idle");
  const [refreshingApp, setRefreshingApp] = useState(false);
  const [reflexes, setReflexes] = useState<EventTriggerItem[]>([]);
  const [reflexOpen, setReflexOpen] = useState(false);
  const reflexReloadRef = useRef<Promise<void> | null>(null);
  const reflexRequest = useRef(0);

  const loadReflexes = useCallback(async (sid: string) => {
    const request = ++reflexRequest.current;
    try {
      const res = await api.listTriggers(sid);
      if (request === reflexRequest.current) setReflexes(res.items ?? []);
    } catch { /* optional */ }
  }, []);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const data = await api.getSurface(surfaceId);
      setSurface(data);
      setError(undefined);
      if (data.state === "pinned_app") void loadReflexes(data.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not load Work Surface.");
    } finally {
      setLoading(false);
    }
  }, [surfaceId, loadReflexes]);

  useEffect(() => { void load(); }, [load]);

  const pinnedId = surface?.state === "pinned_app" ? surface.id : undefined;
  useEffect(() => {
    if (!pinnedId) return;
    const reload = () => {
      const p = loadReflexes(pinnedId);
      reflexReloadRef.current = p;
      void p.finally(() => { if (reflexReloadRef.current === p) reflexReloadRef.current = null; });
    };
    if (reflexOpen) reload();
    window.addEventListener("kageha:triggers-changed", reload);
    return () => { reflexReloadRef.current = null; window.removeEventListener("kageha:triggers-changed", reload); };
  }, [pinnedId, reflexOpen, loadReflexes]);

  const handlePinDesktop = useCallback(async () => {
    if (!surface || pinState === "pinning") return;
    setPinState("pinning");
    try {
      await api.projectSurface(surface.id);
      setPinState("pinned");
      setError(undefined);
    } catch (err) {
      setPinState("idle");
      setError(err instanceof Error ? err.message : "Could not project to desktop.");
    }
  }, [surface, pinState]);

  const handleAction = useCallback(
    async (blockId: string, actionId: string, payload?: unknown) => {
      if (!surface) return { ok: false };
      const isPinned = surface.state === "pinned_app";
      const res = await api.postSurfaceAction(surface.id, {
        revision: surface.revision,
        block_id: blockId,
        action_id: actionId,
        request_id: makeClientRequestId(),
        ...(isPinned ? { compact: true } : {}),
        ...(payload !== undefined ? { payload } : {}),
      });
      if (res.surface) {
        setSurface(res.surface);
        onUpdated();
      } else if (res.instant && res.app_state !== undefined && res.app_state !== null) {
        setSurface((cur) => cur && cur.id === surface.id ? {
          ...cur,
          board: {
            ...cur.board,
            blocks: cur.board.blocks.map((b) => b.id === blockId ? { ...b, data: { ...(b.data ?? {}), state: res.app_state } } : b),
          },
        } : cur);
      } else if (!res.instant) {
        onUpdated();
      }
      const label = res.instant
        ? (typeof res.elapsed_ms === "number" ? `Instant · ${res.elapsed_ms}ms` : "Instant")
        : actionId === "send_email"
          ? (res.state === "completed" ? "Sent" : "Check delivery")
          : actionId === "discard_draft" ? "Discarded" : "Saved";
      return { ok: res.ok, label, instant: res.instant, elapsedMs: res.elapsed_ms, data: res.data, state: res.app_state, bindings: res.bindings };
    },
    [surface, onUpdated],
  );

  const handleRefreshApp = useCallback(async () => {
    if (!surface || refreshingApp) return;
    setRefreshingApp(true);
    setError(undefined);
    try {
      const res = await api.refreshSurface(surface.id);
      if (res.surface) setSurface(res.surface);
      onUpdated();
      useAppStore.getState().pushToast({ title: `Refreshing "${surface.title}" in background…`, tone: "info" });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not start background refresh.");
    } finally {
      setRefreshingApp(false);
    }
  }, [surface, refreshingApp, onUpdated]);

  const handleUnpin = useCallback(async () => {
    if (!surface) return;
    try {
      await api.archiveSurface(surface.id);
      onUpdated();
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not remove app.");
    }
  }, [surface, onUpdated, onClose]);

  const probeActions = (surface?.actions ?? []).filter((a) => a.kind === "local_script" && a.readOnly === true);
  const badge = surface ? STATE_BADGE[surface.state] : undefined;

  return (
    <div className="kageha-fade-in rounded-2xl border border-[var(--border-strong)] bg-[var(--surface)] p-4 shadow-lg">
      <div className="mb-3 flex items-start justify-between gap-2">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="truncate text-sm font-semibold text-[var(--text)]">
              {surface?.title || "Work Surface"}
            </h3>
            {badge && (
              <span className={`rounded-full px-2 py-0.5 text-[11px] font-medium ${badge.cls}`}>
                {badge.label}
              </span>
            )}
          </div>
          {surface?.subtitle && (
            <p className="mt-0.5 truncate text-xs text-[var(--text-secondary)]">{surface.subtitle}</p>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {surface && surface.state !== "archived" && (
            <button
              type="button"
              onClick={() => void handlePinDesktop()}
              disabled={pinState === "pinning"}
              title="Pin this Work Surface as a floating desktop card"
              aria-label="Pin to desktop"
              className={`inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium transition ${
                pinState === "pinned"
                  ? "bg-[var(--accent-soft)] text-[var(--accent)]"
                  : "text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
              }`}
            >
              <Pin className="h-3 w-3" />
              <span>{pinState === "pinned" ? "Pinned" : pinState === "pinning" ? "Pinning…" : "Pin to desktop"}</span>
            </button>
          )}
          {surface && surface.state === "pinned_app" && (
            <>
              {(probeActions.length > 0 || reflexes.length > 0) && (
                <button
                  type="button"
                  onClick={() => setReflexOpen((v) => !v)}
                  aria-expanded={reflexOpen}
                  aria-label="Event reflexes"
                  title="Zero-cost local monitoring & autonomous wake-ups"
                  className={`inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium transition ${
                    reflexes.some((r) => r.enabled)
                      ? "bg-[var(--accent-soft)] text-[var(--accent)]"
                      : "text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                  }`}
                >
                  <Zap className="h-3 w-3" />
                  <span>{reflexes.some((r) => r.enabled) ? `Reflex (${reflexes.filter((r) => r.enabled).length})` : "Reflex"}</span>
                </button>
              )}
              <button
                type="button"
                onClick={() => void handleRefreshApp()}
                disabled={refreshingApp}
                title="Run a quiet background Kageha refresh for this personal app"
                aria-label="Refresh with Kageha"
                className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium text-[var(--accent)] transition hover:bg-[var(--accent-soft)] disabled:opacity-50"
              >
                <RefreshCw className={`h-3 w-3 ${refreshingApp ? "animate-spin" : ""}`} />
                <span>{refreshingApp ? "Refreshing…" : "Refresh with Kageha"}</span>
              </button>
              <button
                type="button"
                onClick={() => void handleUnpin()}
                title="Remove from Living Desk"
                aria-label="Remove app"
                className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium text-[var(--text-muted)] transition hover:bg-[var(--danger-soft)] hover:text-[var(--danger)]"
              >
                <Trash2 className="h-3 w-3" />
                <span>Unpin</span>
              </button>
            </>
          )}
          <button
            type="button"
            aria-label="Close surface"
            onClick={onClose}
            className="rounded-md p-1 text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {loading && !surface && (
        <div className="flex items-center gap-2 py-4 text-xs text-[var(--text-muted)]">
          <Loader2 className="h-3.5 w-3.5 animate-spin" /> Loading prepared work…
        </div>
      )}
      {error && <p role="alert" className="mb-2 text-xs text-[var(--danger)]">{error}</p>}
      {surface && surface.state === "pinned_app" && reflexOpen && (
        <ReflexPanel surface={surface} probeActions={probeActions} reflexes={reflexes} onReload={() => reflexReloadRef.current ?? loadReflexes(surface.id)} onError={setError} />
      )}
      {surface && (
        <>
          <SurfaceBoard
            sessionId={surface.origin.sessionId || "desk"}
            surfaceId={surface.id}
            board={surface.board}
            onSurfaceAction={handleAction}
          />
          {surface.evidence.length > 0 && (
            <div className="mt-3 flex flex-wrap items-center gap-1.5 border-t border-[var(--border)] pt-2.5 text-[11px] text-[var(--text-muted)]">
              {surface.evidence.map((ev, i) => (
                <span key={`${ev.ref}-${i}`} className="inline-flex items-center gap-1 rounded-md bg-[var(--bg-subtle)] px-2 py-0.5">
                  {ev.kind === "receipt" ? <CheckCircle2 className="h-3 w-3 text-[var(--success)]" /> : <Clock className="h-3 w-3" />}
                  <span>{ev.accountId ? `${ev.accountId} · ` : ""}{ev.ref}</span>
                </span>
              ))}
            </div>
          )}
        </>
      )}
    </div>
  );
}

export function LivingDesk() {
  const workInbox = useAppStore((s) => s.workInbox);
  const openSession = useAppStore((s) => s.openSession);
  const setActiveView = useAppStore((s) => s.setActiveView);
  const [openSurfaceId, setOpenSurfaceId] = useState<string | null>(null);

  const activeSurfaces: WorkSurfaceSummary[] = (workInbox?.surfaces ?? []).filter((s) => s.state !== "archived");
  const surfaces = activeSurfaces.filter((s) => s.state !== "pinned_app").slice(0, 3);
  const pinnedApps = activeSurfaces.filter((s) => s.state === "pinned_app").slice(0, 6);
  const attention = (workInbox?.attention ?? []).slice(0, Math.max(0, 3 - surfaces.length));
  const recentResults = (workInbox?.results ?? workInbox?.recent ?? []).slice(0, 3);

  const refreshInbox = useCallback(() => {
    void api.getWorkInbox().then((next) => useAppStore.setState({ workInbox: next })).catch(() => {});
  }, []);

  if (!openSurfaceId && surfaces.length === 0 && pinnedApps.length === 0 && attention.length === 0) return null;

  return (
    <section aria-label="Living Desk" className="kageha-fade-in mx-auto mb-5 w-full max-w-[740px] space-y-2.5 px-4">
      <div className="flex items-center justify-between text-xs text-[var(--text-muted)]">
        <span className="font-medium text-[var(--text-secondary)]">
          {surfaces.length > 0 || attention.length > 0 ? "Prepared for your review" : "Your Personal Apps"}
        </span>
        {recentResults.length > 0 && (
          <button
            type="button"
            onClick={() => setActiveView("schedules")}
            className="inline-flex items-center gap-1 text-[var(--text-muted)] transition hover:text-[var(--text)]"
          >
            <CheckCircle2 className="h-3 w-3 text-[var(--success)]" />
            <span>{recentResults.length} handled recently</span>
          </button>
        )}
      </div>

      {openSurfaceId ? (
        <ActiveSurfaceDrawer
          surfaceId={openSurfaceId}
          onClose={() => setOpenSurfaceId(null)}
          onUpdated={refreshInbox}
        />
      ) : (
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          {[
            ...surfaces.map((item) => {
              const b = STATE_BADGE[item.state] ?? { label: item.state, cls: "bg-[var(--surface-hover)] text-[var(--text-secondary)]" };
              return {
                id: item.id, title: item.title, subtitle: item.subtitle,
                badge: <span className={`rounded-full px-2 py-0.5 text-[11px] font-medium ${b.cls}`}>{b.label}</span>,
                meta: item.evidenceCount ? `${item.evidenceCount} source${item.evidenceCount === 1 ? "" : "s"}` : "Prepared",
                cta: "Review →",
              };
            }),
            ...pinnedApps.map((app) => ({
              id: app.id, title: app.title, subtitle: app.subtitle,
              badge: <span className="inline-flex items-center gap-1 rounded-full bg-[var(--accent-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--accent)]"><Sparkles className="h-3 w-3" /> Personal app</span>,
              meta: "Saved micro-app", cta: "Open app →",
            })),
          ].map((card) => (
            <button key={card.id} type="button" onClick={() => setOpenSurfaceId(card.id)}
              className="group flex flex-col justify-between gap-2 rounded-xl border border-[var(--border)] bg-[var(--surface)]/85 p-3.5 text-left transition hover:-translate-y-px hover:border-[var(--accent-ring)] hover:bg-[var(--surface-hover)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-ring)]">
              <div className="space-y-1">
                <div className="flex items-center justify-between gap-2">
                  {card.badge}
                  <ChevronDown className="h-3.5 w-3.5 -rotate-90 text-[var(--text-muted)] transition group-hover:translate-x-0.5 group-hover:text-[var(--text)]" />
                </div>
                <p className="truncate text-[13px] font-semibold text-[var(--text)]">{card.title}</p>
                {card.subtitle && <p className="truncate text-xs text-[var(--text-secondary)]">{card.subtitle}</p>}
              </div>
              <div className="flex items-center justify-between text-[11px] text-[var(--text-muted)]">
                <span>{card.meta}</span>
                <span className="font-medium text-[var(--accent)]">{card.cta}</span>
              </div>
            </button>
          ))}

          {attention.map((item) => (
            <button
              key={item.id}
              type="button"
              onClick={() => void openSession(item.session)}
              className="group flex flex-col justify-between gap-2 rounded-xl border border-[var(--warning)]/25 bg-[var(--warning-soft)]/35 p-3.5 text-left transition hover:-translate-y-px hover:border-[var(--warning)]/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-ring)]"
            >
              <div className="space-y-1">
                <div className="flex items-center justify-between gap-2">
                  <span className="inline-flex items-center gap-1 rounded-full bg-[var(--warning-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--warning)]">
                    <ShieldAlert className="h-3 w-3" /> {item.detail || "Needs input"}
                  </span>
                  <ArrowRight className="h-3.5 w-3.5 text-[var(--text-muted)] transition group-hover:translate-x-0.5 group-hover:text-[var(--text)]" />
                </div>
                <p className="truncate text-[13px] font-semibold text-[var(--text)]">{item.title}</p>
              </div>
              <span className="text-[11px] font-medium text-[var(--text-secondary)]">Open thread →</span>
            </button>
          ))}
        </div>
      )}
    </section>
  );
}
