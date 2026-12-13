import type { ReactNode } from "react";
import { LoaderCircle, RefreshCw } from "lucide-react";
import { Button, EmptyState as Empty, Notice } from "../viewPrimitives";
export { Button, EmptyState as Empty, Notice, IconButton, ConfirmButton } from "../viewPrimitives";

export function Section({ title, description, children, action }: {
  title: string; description?: string; children: ReactNode; action?: ReactNode;
}) {
  return (
    <section aria-label={title} className="space-y-4 border-b border-[var(--border)] pb-7 last:border-0">
      <div className="flex items-start justify-between gap-3">
        <div><h3 className="text-sm font-semibold">{title}</h3>
          {description && <p className="mt-1 text-sm leading-relaxed text-[var(--text-secondary)]">{description}</p>}
        </div>{action}
      </div>{children}
    </section>
  );
}
export function Field({ label, children }: { label: string; children: ReactNode }) {
  return <label className="grid min-w-0 gap-1.5 text-sm text-[var(--text-secondary)]">{label}{children}</label>;
}
export function ResourceState({ loading, error, refresh, label = "Loading…" }: {
  loading: boolean; error: string; refresh: () => Promise<void>; label?: string;
}) {
  return <>{loading && <p role="status" className="flex items-center gap-2 text-sm text-[var(--text-secondary)]"><LoaderCircle aria-hidden="true" className="h-4 w-4 motion-safe:animate-spin" />{label}</p>}
    {error && <div className="space-y-2"><Notice error={error} /><Button onClick={() => void refresh()}>Retry</Button></div>}</>;
}
export function RefreshButton({ loading, refresh }: { loading: boolean; refresh: () => Promise<void> }) {
  return <Button disabled={loading} onClick={() => void refresh()} aria-label="Refresh list"><RefreshCw aria-hidden="true" className="h-3.5 w-3.5" />Refresh</Button>;
}
export function Status({ ready, label }: { ready: boolean; label?: string }) {
  return <span className={`inline-flex shrink-0 items-center gap-1.5 text-control ${ready ? "text-[var(--success)]" : "text-[var(--text-secondary)]"}`}>
    <span aria-hidden="true" className={`h-1.5 w-1.5 rounded-full ${ready ? "bg-[var(--success)]" : "bg-[var(--text-muted)]"}`} />{label ?? (ready ? "Ready" : "Not connected")}
  </span>;
}
export function Toggle({ checked, disabled, label, onChange }: {
  checked: boolean; disabled?: boolean; label: string; onChange: () => void;
}) {
  return <button type="button" role="switch" aria-checked={checked} aria-label={label} disabled={disabled} onClick={onChange}
    className={`relative h-6 w-10 shrink-0 rounded-full border border-[var(--border-strong)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--accent)] disabled:opacity-50 ${checked ? "bg-[var(--accent)]" : "bg-[var(--surface-active)]"}`}>
    <span className={`absolute top-0.5 h-4.5 w-4.5 rounded-full bg-[var(--bg)] shadow-sm ${checked ? "left-4.5" : "left-0.5"}`} />
  </button>;
}
export function ResourceSection({ title, description, resource, action, empty, children, footer }: {
  title: string; description?: string;
  resource: { loading: boolean; error: string; refresh: () => Promise<void> };
  action?: { busy: boolean; error: string; message: string };
  empty?: ReactNode; children: ReactNode; footer?: ReactNode;
}) {
  return (
    <Section title={title} description={description} action={<RefreshButton loading={resource.loading || Boolean(action?.busy)} refresh={resource.refresh} />}>
      <ResourceState {...resource} />
      {action && <Notice {...action} />}
      {children}
      {empty && !resource.loading && !resource.error && <Empty>{empty}</Empty>}
      {footer}
    </Section>
  );
}
