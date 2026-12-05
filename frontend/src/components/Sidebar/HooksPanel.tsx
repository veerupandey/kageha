import { useEffect, useState } from "react";
import { api } from "../../api/client";
import { integrationError } from "../../lib/integrationError";

type Hook = {
  event: string;
  action: "command" | "webhook" | "deny";
  matcher: string;
  plugin: string | null;
};

const actions = { command: "Shell command", webhook: "Webhook", deny: "Block action" };

export function HooksPanel({ onOpenPlugin }: { onOpenPlugin: (name: string) => void }) {
  const [hooks, setHooks] = useState<Hook[]>();
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    api<{ hooks: Hook[] }>("/api/hooks", { signal: controller.signal })
      .then(data => { if (!controller.signal.aborted) setHooks(data.hooks); })
      .catch(error => { if (!controller.signal.aborted) setError(integrationError(error)); });
    return () => controller.abort();
  }, [attempt]);

  return <section className="space-y-3 p-4" aria-label="Active hooks">
    <h2 className="text-sm font-semibold text-ink">Active hooks</h2>
    <p className="text-xs text-muted">Manage local hooks in .kageha/hooks.json and package hooks under Installed.</p>
    {error ? <div className="space-y-2">
      <p className="text-sm text-warn" role="alert">{error}</p>
      <button type="button" className="text-sm text-accent underline" onClick={() => {
        setError("");
        setAttempt(value => value + 1);
      }}>Retry loading hooks</button>
    </div> : !hooks ? <p className="text-sm text-muted" role="status">Loading hooks…</p>
      : hooks.length === 0 ? <p className="text-sm text-muted">No active hooks.</p>
      : <ul className="divide-y divide-line">
        {hooks.map((hook, index) => <li key={`${hook.plugin ?? "local"}-${hook.event}-${index}`} className="space-y-1 py-2">
          <p className="text-sm font-medium text-ink">{hook.event} · {actions[hook.action]}</p>
          {hook.matcher && <p className="text-xs text-muted">Matches {hook.matcher}</p>}
          {hook.plugin && <button type="button" className="text-xs text-accent underline"
            onClick={() => onOpenPlugin(hook.plugin!)}>Plugin: {hook.plugin}</button>}
        </li>)}
      </ul>}
  </section>;
}
