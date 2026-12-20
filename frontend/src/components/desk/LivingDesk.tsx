import { useCallback, useEffect, useState } from "react";
import { ArrowRight, CheckCircle2, ChevronDown, Clock, Loader2, Pin, RefreshCw, ShieldAlert, Sparkles, Trash2, X } from "lucide-react";
import { api, makeClientRequestId } from "../../lib/api";
import type { WorkSurface, WorkSurfaceSummary } from "../../lib/types";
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

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const data = await api.getSurface(surfaceId);
      setSurface(data);
      setError(undefined);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not load Work Surface.");
    } finally {
      setLoading(false);
    }
  }, [surfaceId]);

  useEffect(() => { void load(); }, [load]);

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
      const res = await api.postSurfaceAction(surface.id, {
        revision: surface.revision,
        block_id: blockId,
        action_id: actionId,
        request_id: makeClientRequestId(),
        ...(payload !== undefined ? { payload } : {}),
      });
      if (res.surface) setSurface(res.surface);
      onUpdated();
      const label = actionId === "send_email"
        ? (res.state === "completed" ? "Sent" : "Check delivery")
        : actionId === "discard_draft" ? "Discarded" : "Saved";
      return { ok: res.ok, label };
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
