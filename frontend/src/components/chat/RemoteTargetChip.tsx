import { useEffect, useRef, useState } from "react";
import { Check, ChevronDown, Laptop, Server, Settings } from "lucide-react";
import { api } from "../../lib/api";
import type { RemoteHost } from "../../lib/types";
import { useAppStore } from "../../store/appStore";

export function RemoteTargetChip({ sessionId }: { sessionId: string | null }) {
  const [hosts, setHosts] = useState<RemoteHost[]>([]);
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const ref = useRef<HTMLDivElement>(null);

  const detail = useAppStore((s) => (sessionId ? s.detailsById[sessionId] : undefined));
  const summary = useAppStore((s) => (sessionId ? s.sessionsById[sessionId] : undefined));
  const isStreaming = useAppStore((s) => (sessionId ? s.runsById[sessionId]?.status === "streaming" : false));
  const activeRemoteId = (detail?.remote_active ?? summary?.remote_active) ? (detail?.remote_host_id ?? summary?.remote_host_id ?? "") : "";
  const activeHost = hosts.find((h) => h.id === activeRemoteId) ?? null;

  useEffect(() => {
    let alive = true;
    const load = () => {
      void api.getRemote(sessionId).then((res) => {
        if (alive && Array.isArray(res?.hosts)) setHosts(res.hosts);
      }).catch(() => {});
    };
    load();
    window.addEventListener("kageha-remote-changed", load);
    return () => { alive = false; window.removeEventListener("kageha-remote-changed", load); };
  }, [sessionId]);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => { if (!ref.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);

  if (!hosts.length) return null;

  const choose = async (hostId: string | null) => {
    if (busy || isStreaming) return;
    setBusy(true);
    setError("");
    try {
      let sid = sessionId;
      if (!sid) sid = await useAppStore.getState().createSession({ carryComposerDraft: true });
      if (!sid) throw new Error("Could not create thread");
      await api.activateRemoteHost(sid, Boolean(hostId), hostId ?? "");
      const chosen = hosts.find((h) => h.id === hostId);
      useAppStore.setState((s) => ({
        sessionsById: s.sessionsById[sid!] ? { ...s.sessionsById, [sid!]: { ...s.sessionsById[sid!], remote_active: Boolean(hostId), remote_host_id: hostId } } : s.sessionsById,
        detailsById: s.detailsById[sid!] ? { ...s.detailsById, [sid!]: { ...s.detailsById[sid!], remote_active: Boolean(hostId), remote_host_id: hostId } } : s.detailsById,
        liveVersion: s.liveVersion + 1,
        liveMode: chosen?.enable_desktop ? "docker" : (s.liveMode === "docker" ? "computer" : s.liveMode),
      }));
      setOpen(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not switch target");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div ref={ref} className="relative">
      <button
        type="button"
        disabled={busy || isStreaming}
        onClick={() => { setError(""); setOpen((v) => !v); }}
        title={isStreaming ? "Stop the current turn to change execution target" : "Switch execution target"}
        aria-label="Execution target"
        aria-expanded={open}
        className={`flex h-7 items-center gap-1.5 rounded-md border px-2 text-[12px] transition disabled:opacity-50 ${
          activeHost
            ? "border-[var(--accent)]/40 bg-[var(--accent-soft)] text-[var(--accent)]"
            : "border-[var(--border)] bg-[var(--surface)] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
        }`}
      >
        {activeHost ? <Server className="h-3.5 w-3.5 shrink-0" /> : <Laptop className="h-3.5 w-3.5 shrink-0" />}
        <span className="max-w-[140px] truncate">{activeHost ? (activeHost.label || activeHost.host) : "This host"}</span>
        <ChevronDown className="h-3 w-3 shrink-0 opacity-70" />
      </button>

      {open && (
        <div role="menu" className="absolute right-0 z-40 mt-1.5 w-60 rounded-lg border border-[var(--border-strong)] bg-[var(--bg)] p-1 shadow-xl">
          <button
            type="button" role="menuitem" disabled={busy}
            onClick={() => void choose(null)}
            className="flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-[12px] text-[var(--text)] hover:bg-[var(--surface-hover)]"
          >
            <Laptop className="h-3.5 w-3.5 shrink-0 text-[var(--text-secondary)]" />
            <span className="flex-1 truncate">This host (Local)</span>
            {!activeHost && <Check className="h-3.5 w-3.5 text-[var(--accent)]" />}
          </button>
          <div className="my-1 border-t border-[var(--border)]" />
          {hosts.map((h) => (
            <button
              key={h.id} type="button" role="menuitem" disabled={busy}
              onClick={() => void choose(h.id)}
              className="flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-[12px] text-[var(--text)] hover:bg-[var(--surface-hover)]"
            >
              <Server className="h-3.5 w-3.5 shrink-0 text-[var(--text-secondary)]" />
              <span className="min-w-0 flex-1">
                <span className="block truncate font-medium">{h.label || h.host}</span>
                <span className="block truncate text-[11px] text-[var(--text-muted)]">{h.user ? `${h.user}@${h.host}` : h.host}</span>
              </span>
              {activeHost?.id === h.id && <Check className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />}
            </button>
          ))}
          {error && <p className="px-2.5 py-1 text-[11px] text-[var(--danger)]">{error}</p>}
          <div className="mt-1 border-t border-[var(--border)] pt-1">
            <button
              type="button" role="menuitem"
              onClick={() => { setOpen(false); void import("../views/SettingsDialog").then((m) => m.openSettingsTab("remote")); }}
              className="flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-[12px] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
            >
              <Settings className="h-3.5 w-3.5 shrink-0" />
              <span>Manage remote VMs…</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
