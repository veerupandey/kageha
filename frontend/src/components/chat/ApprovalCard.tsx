import { useState, type ReactNode } from "react";
import { Check, Globe, Hand, Loader2, Monitor, ShieldAlert } from "lucide-react";
import { api } from "../../lib/api";
import type { ApprovalRequest } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { friendlyToolName } from "./toolFormat";

export function PromptShell({ context, children, testId }: { context: ReactNode; children: ReactNode; testId?: string }) {
  return (
    <div data-testid={testId} className="my-3 rounded-xl bg-[var(--surface)] px-4 py-3 text-sm">
      <div className="whitespace-pre-wrap leading-relaxed text-[var(--text)]">{context}</div>
      {children}
    </div>
  );
}

export function ApprovalCard({ approval }: { approval: ApprovalRequest }) {
  const decideApproval = useAppStore((s) => s.decideApproval);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState("");
  const [showDenyNote, setShowDenyNote] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const quietButton = "rounded-md px-3 py-1.5 text-[13px] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] disabled:opacity-50";

  const submit = async (approved: boolean, scope: "once" | "session" | "full" = "once") => {
    setBusy(true);
    setError(null);
    try {
      await decideApproval(approval.approval_id, approved, scope, note.trim() || undefined);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not submit your decision.");
    } finally {
      setBusy(false);
    }
  };

  return (
    <PromptShell context={<><span title={approval.action}>{friendlyToolName(approval.action)}</span>: {approval.summary || approval.detail}</>}>
      {showDenyNote && (
        <input
          type="text"
          autoFocus
          aria-label="Reason for denying"
          value={note}
          onChange={(e) => setNote(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !busy) { e.preventDefault(); void submit(false); }
            else if (e.key === "Escape" && !busy) { setShowDenyNote(false); setNote(""); }
          }}
          placeholder="Optional instruction or reason for denying…"
          className="mt-2 w-full rounded-md border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-sm text-[var(--text)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-ring)] focus:outline-none"
        />
      )}
      {error && <p role="alert" className="mt-2 text-xs text-[var(--danger)]">{error}</p>}
      <div className="mt-2 flex flex-wrap items-center gap-1">
        <button type="button" disabled={busy} onClick={() => void submit(true)} className="inline-flex items-center gap-1.5 rounded-md bg-[var(--accent-soft)] px-3 py-1.5 text-[13px] font-medium text-[var(--accent)] hover:bg-[var(--surface-hover)] disabled:opacity-50">
          {busy && <Loader2 className="h-3 w-3 animate-spin" />}
          {busy ? "Submitting…" : "Approve once"}
        </button>
        <button type="button" disabled={busy} onClick={() => showDenyNote ? void submit(false) : setShowDenyNote(true)} className={quietButton}>
          {showDenyNote ? "Confirm deny" : "Deny"}
        </button>
        {showDenyNote && <button type="button" disabled={busy} onClick={() => { setShowDenyNote(false); setNote(""); }} className={quietButton}>Cancel</button>}
      </div>
      {approval.risk_class !== "specialist" && (
        <details className="mt-2 text-xs text-[var(--text-muted)]">
          <summary className="w-fit cursor-pointer rounded-md">Approval scope</summary>
          <button type="button" disabled={busy} onClick={() => void submit(true, "session")} className={`mt-1 ${quietButton}`}>Allow for thread</button>
        </details>
      )}
    </PromptShell>
  );
}

export function BrowserHandoffCard({ sessionId, handoff }: { sessionId: string; handoff: Record<string, unknown> }) {
  const openStageTab = useAppStore((s) => s.openStageTab);
  const [busy, setBusy] = useState<"return" | "defer" | null>(null);
  const [error, setError] = useState<string | null>(null);

  const handoffId = typeof handoff.id === "string" ? handoff.id : typeof handoff.handoff_id === "string" ? handoff.handoff_id : "";
  const reason = (typeof handoff.reason === "string" && handoff.reason.trim())
    || (typeof handoff.label === "string" && handoff.label.trim())
    || "Complete the step in the Browser panel, then hand control back so the agent can continue.";

  const runLease = async (kind: "return" | "defer", body: Record<string, unknown>, fallbackError: string) => {
    setBusy(kind);
    setError(null);
    try {
      await api.browserCommand(sessionId, "lease", body);
      useAppStore.setState((s) => {
        const existing = s.runsById[sessionId];
        return {
          liveVersion: s.liveVersion + 1,
          ...(existing ? { runsById: { ...s.runsById, [sessionId]: { ...existing, browserHandoff: null } } } : {}),
        };
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : fallbackError);
    } finally {
      setBusy(null);
    }
  };

  return (
    <PromptShell
      testId="browser-handoff-card"
      context={
        <div className="flex items-start gap-2">
          <Hand className="mt-0.5 h-4 w-4 shrink-0 text-[var(--accent)]" />
          <div>
            <span className="font-medium text-[var(--text)]">Browser control</span>
            <p className="mt-0.5 text-[13px] text-[var(--text-secondary)]">{reason}</p>
          </div>
        </div>
      }
    >
      {error && <p role="alert" className="mt-2 text-xs text-[var(--danger)]">{error}</p>}
      <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          disabled={busy !== null}
          onClick={() => void runLease("return", { action: "return", ...(handoffId ? { handoffId } : {}) }, "Could not hand back browser control.")}
          className="inline-flex items-center gap-1.5 rounded-md bg-[var(--accent-soft)] px-3 py-1.5 text-[13px] font-medium text-[var(--accent)] transition hover:bg-[var(--surface-hover)] disabled:opacity-50"
        >
          {busy === "return" ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Hand className="h-3.5 w-3.5" />}
          {busy === "return" ? "Returning control…" : "I've released control — continue"}
        </button>
        <button
          type="button"
          disabled={busy !== null}
          onClick={() => openStageTab("browser")}
          className="inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-[13px] text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50"
        >
          <Globe className="h-3.5 w-3.5" />
          Open Browser
        </button>
        {handoffId && (
          <button
            type="button"
            disabled={busy !== null}
            onClick={() => void runLease("defer", { action: "defer-handoff", handoffId }, "Could not skip browser handoff.")}
            className="rounded-md px-2.5 py-1.5 text-[13px] text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text-secondary)] disabled:opacity-50"
          >
            {busy === "defer" ? "Skipping…" : "Continue without browser"}
          </button>
        )}
      </div>
    </PromptShell>
  );
}

const PERM_LABELS: Record<string, string> = {
  input_monitoring: "Input Monitoring",
  accessibility: "Accessibility",
  screen_recording: "Screen Recording",
};

export function ComputerHandoffCard({ sessionId, handoff, turnIdle = false }: {
  sessionId: string; handoff: Record<string, unknown>; turnIdle?: boolean;
}) {
  const openStageTab = useAppStore((s) => s.openStageTab);
  const [busy, setBusy] = useState(false);
  const [openingPerm, setOpeningPerm] = useState<string | null>(null);
  const [grantedPerms, setGrantedPerms] = useState<Record<string, boolean>>({});
  const [staleHint, setStaleHint] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const provider = typeof handoff.provider === "string" && handoff.provider.trim() ? handoff.provider.trim() : undefined;
  const isLinux = Boolean(provider && /docker|linux|ssh/i.test(provider));
  const missingPerms = Array.isArray(handoff.missing_permissions)
    ? handoff.missing_permissions.filter((p): p is string => typeof p === "string" && p in PERM_LABELS)
    : [];
  const isPermissionHandoff = handoff.kind === "permissions" || missingPerms.length > 0;
  const permKinds = missingPerms.length > 0 ? missingPerms : ["input_monitoring", "accessibility", "screen_recording"];
  const reason = (typeof handoff.reason === "string" && handoff.reason.trim())
    || (typeof handoff.label === "string" && handoff.label.trim())
    || (isPermissionHandoff
      ? "Enable the missing macOS Privacy & Security permissions for Kageha Computer, then continue."
      : "Desktop control is paused. Hand back control so the agent can continue.");

  const finishHandoff = (resumePrompt: string) => {
    useAppStore.setState((s) => {
      const existing = s.runsById[sessionId];
      return {
        liveVersion: s.liveVersion + 1,
        ...(existing ? { runsById: { ...s.runsById, [sessionId]: { ...existing, computerHandoff: null } } } : {}),
      };
    });
    if (turnIdle) {
      void useAppStore.getState().sendMessage(resumePrompt, { sessionId });
    }
  };

  const requestPermission = async (kind: string) => {
    setOpeningPerm(kind);
    setError(null);
    try {
      const res = await api.computerOp(sessionId, "permission", { kind, open_settings: true });
      const next: Record<string, boolean> = {
        ...grantedPerms,
        ...(typeof res.input_monitoring === "boolean" ? { input_monitoring: res.input_monitoring } : {}),
        ...(typeof res.accessibility === "boolean" ? { accessibility: res.accessibility } : {}),
        ...(typeof res.screen_recording === "boolean" ? { screen_recording: res.screen_recording } : {}),
      };
      setGrantedPerms(next);
      if (next[kind] !== true) setStaleHint(true);
      else if (permKinds.every((p) => next[p] === true)) setStaleHint(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not open macOS Privacy & Security settings.");
    } finally {
      setOpeningPerm(null);
    }
  };

  const handBackAndContinue = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.computerOp(sessionId, "lease", { action: "return" }, isLinux ? provider : undefined);
      finishHandoff(isPermissionHandoff ? "macOS permissions enabled — please continue." : "Computer control returned — please continue.");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not hand back computer control.");
    } finally {
      setBusy(false);
    }
  };

  return (
    <PromptShell
      testId="computer-handoff-card"
      context={
        <div className="flex items-start gap-2">
          {isPermissionHandoff
            ? <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0 text-[var(--warning)]" />
            : <Monitor className="mt-0.5 h-4 w-4 shrink-0 text-[var(--accent)]" />}
          <div>
            <span className="font-medium text-[var(--text)]">
              {isPermissionHandoff ? "macOS permissions required" : isLinux ? "Linux desktop control" : "Computer control"}
            </span>
            <p className="mt-0.5 text-[13px] text-[var(--text-secondary)]">{reason}</p>
          </div>
        </div>
      }
    >
      {error && <p role="alert" className="mt-2 text-xs text-[var(--danger)]">{error}</p>}
      {isPermissionHandoff && (
        <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
          {permKinds.map((kind) => {
            const granted = grantedPerms[kind] === true;
            const loading = openingPerm === kind;
            return (
              <button
                key={kind}
                type="button"
                disabled={busy || openingPerm !== null}
                onClick={() => void requestPermission(kind)}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-[13px] font-medium transition disabled:opacity-50 ${
                  granted
                    ? "bg-[var(--success-soft)] text-[var(--success)]"
                    : "border border-[var(--border-strong)] bg-[var(--bg-subtle)] text-[var(--text)] hover:bg-[var(--surface-hover)]"
                }`}
              >
                {loading ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : granted ? <Check className="h-3.5 w-3.5" /> : <ShieldAlert className="h-3.5 w-3.5 text-[var(--warning)]" />}
                {granted ? `${PERM_LABELS[kind]} enabled` : `Allow ${PERM_LABELS[kind]}`}
              </button>
            );
          })}
        </div>
      )}
      {isPermissionHandoff && staleHint && (
        <p className="mt-1.5 text-[12px] text-[var(--text-muted)]">
          Already switched on in System Settings? Select Kageha Computer, click <strong>−</strong> to remove the old entry, then <strong>+</strong> to re-add it.
        </p>
      )}
      <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          disabled={busy || openingPerm !== null}
          onClick={() => void handBackAndContinue()}
          className="inline-flex items-center gap-1.5 rounded-md bg-[var(--accent-soft)] px-3 py-1.5 text-[13px] font-medium text-[var(--accent)] transition hover:bg-[var(--surface-hover)] disabled:opacity-50"
        >
          {busy ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Hand className="h-3.5 w-3.5" />}
          {busy ? "Returning control…" : isPermissionHandoff ? "Permissions enabled — continue" : "Hand back control & continue"}
        </button>
        {!isPermissionHandoff && (
          <button
            type="button"
            disabled={busy}
            onClick={() => openStageTab(isLinux ? "docker" : "computer")}
            className="inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-[13px] text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50"
          >
            <Monitor className="h-3.5 w-3.5" />
            {isLinux ? "Open Linux Desktop" : "Open Computer"}
          </button>
        )}
        <button
          type="button"
          disabled={busy || openingPerm !== null}
          onClick={() => finishHandoff("Continue without computer control.")}
          className="rounded-md px-2.5 py-1.5 text-[13px] text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text-secondary)] disabled:opacity-50"
        >
          Continue without computer
        </button>
      </div>
    </PromptShell>
  );
}
