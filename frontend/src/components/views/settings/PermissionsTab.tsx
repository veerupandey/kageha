import { useCallback, useState } from "react";
import { api } from "../../../lib/api";
import { useAppStore } from "../../../store/appStore";
import { Button, Notice, ResourceState, Section } from "./shared";
import { useAction, useResource } from "./settingsState";

const PROFILES = [
  { id: "full", label: "Full", description: "Allow actions without approval prompts. Use only for work you trust the assistant to carry out unattended." },
  { id: "session", label: "Session Routine", description: "Use the runtime’s routine approval policy and retained session grants. Actions outside that policy can still require approval." },
  { id: "ask", label: "Ask", description: "Ask before actions that require approval. You decide what the assistant may do." },
] as const;

const THREAD_PROFILES = [
  { id: "ask", label: "Ask" },
  { id: "auto_review", label: "Routine review" },
  { id: "full", label: "Full" },
] as const;

const selectedCardClass = (selected: boolean, idleBorder = "border-[var(--border)]") =>
  selected ? "border-[var(--accent)] bg-[var(--accent-soft)]" : `${idleBorder} hover:bg-[var(--surface-hover)]`;

export function PermissionsTab() {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const load = useCallback(async () => {
    const permissions = await api.getPermissions(sessionId);
    useAppStore.setState({ permissions });
    return permissions;
  }, [sessionId]);
  const resource = useResource(load);
  const action = useAction();
  const [confirmFull, setConfirmFull] = useState(false);
  const current = resource.data?.scope;
  const threadProfile = resource.data?.profile;
  const reviewerAvailable = resource.data?.reviewer_available === true;

  const savePermissions = (body: Parameters<typeof api.setPermissions>[0], message: string, after?: () => void) =>
    action.run(async () => {
      await api.setPermissions(body);
      after?.();
      await resource.refresh();
    }, message);

  function apply(id: "full" | "session" | "ask") {
    if (id === "full" && current !== "full" && !confirmFull) {
      setConfirmFull(true);
      return;
    }
    void savePermissions({ mode: id }, "Autonomy settings saved.", () => setConfirmFull(false));
  }

  return (
    <div className="space-y-7">
      <Section
        title="Autonomy" aria-label="Autonomy"
        description="Choose the runtime’s default approval policy. Explicit thread profiles and managed requirements still apply."
      >
        <ResourceState {...resource} />
        <Notice {...action} />
        <div className="space-y-2" role="group" aria-label="Autonomy profile">
          {PROFILES.map((profile) => {
            const active = current === profile.id;
            return (
              <button
                key={profile.id}
                type="button"
                aria-label={profile.label}
                aria-pressed={active}
                disabled={action.busy || resource.loading || Boolean(resource.error)}
                onClick={() => {
                  if (profile.id !== "full") setConfirmFull(false);
                  apply(profile.id);
                }}
                className={`flex w-full items-start gap-3 rounded-xl border p-4 text-left focus-visible:outline-2 focus-visible:outline-[var(--accent)] disabled:opacity-50 ${selectedCardClass(active)}`}
              >
                <span
                  aria-hidden="true"
                  className={`mt-0.5 h-4 w-4 shrink-0 rounded-full border ${active ? "border-[var(--accent)] bg-[var(--accent)]" : "border-[var(--text-muted)]"}`}
                />
                <span>
                  <span className="block text-sm font-medium">{profile.label}</span>
                  <span className="mt-1 block text-sm leading-relaxed text-[var(--text-secondary)]">{profile.description}</span>
                </span>
              </button>
            );
          })}
        </div>
        {confirmFull && (
          <div className="space-y-3 rounded-md bg-[var(--warning-soft)] p-4">
            <p className="text-sm text-[var(--text)]">
              Full access allows actions such as modifying files and using connected services without asking each time.
            </p>
            <div className="flex flex-wrap gap-2">
              <Button disabled={action.busy} onClick={() => apply("full")}>Enable Full access</Button>
              <Button disabled={action.busy} onClick={() => setConfirmFull(false)}>Cancel</Button>
            </div>
          </div>
        )}
        {sessionId && resource.data && (
          <div className="space-y-2 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-control font-medium text-[var(--text)]">Current thread override</span>
              <span className="text-meta text-[var(--text-muted)]">
                Active: {(threadProfile || "default").replaceAll("_", " ")}
              </span>
            </div>
            <div className="flex flex-wrap gap-1.5">
              {THREAD_PROFILES.map((tp) => (
                <Button
                  key={tp.id}
                  disabled={action.busy || (tp.id === "auto_review" && !reviewerAvailable)}
                  onClick={() =>
                    void savePermissions(
                      { session_id: sessionId, profile: tp.id, confirm_full: tp.id === "full" },
                      "Current thread autonomy updated.",
                    )
                  }
                >
                  {tp.label}{threadProfile === tp.id ? " ✓" : ""}
                </Button>
              ))}
            </div>
          </div>
        )}
      </Section>

    </div>
  );
}
