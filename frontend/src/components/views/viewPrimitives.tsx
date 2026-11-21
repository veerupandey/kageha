import type { ButtonHTMLAttributes, ReactNode } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { MoreHorizontal, X } from "lucide-react";

export const INPUT_CLS =
  "w-full rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-3 py-1.5 text-body text-[var(--text)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none";
export const ICON_BTN_CLS =
  "rounded-md border border-[var(--border)] bg-[var(--surface)] p-1.5 text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50";

export interface ViewTab<T extends string> {
  id: T;
  label: string;
  icon: ReactNode;
  badge?: number;
  badgeTone?: "accent" | "muted";
}

export function ViewDialog<T extends string>({
  title, icon, widthClass = "w-[min(720px,94vw)]", tabs, activeTab, onTabChange, actions, beforeHeader, onClose, children,
}: {
  title: string; icon: ReactNode; widthClass?: string; tabs: ReadonlyArray<ViewTab<T>>;
  activeTab: T; onTabChange: (id: T) => void; actions?: ReactNode; beforeHeader?: ReactNode;
  onClose: () => void; children: ReactNode;
}) {
  return (
    <Dialog.Root open onOpenChange={(open) => { if (!open) onClose(); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 backdrop-blur-[1px]" />
        <Dialog.Content
          aria-describedby={undefined}
          className={`fixed top-1/2 left-1/2 z-50 flex max-h-[82vh] ${widthClass} -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden rounded-xl border border-[var(--border-strong)] bg-[var(--surface)] text-[var(--text)] shadow-2xl`}
        >
          {beforeHeader}
          <div className="flex items-center justify-between border-b border-[var(--border)] px-5 py-3.5">
            <div className="flex items-center gap-2.5">
              {icon}
              <Dialog.Title className="text-sm font-semibold">{title}</Dialog.Title>
            </div>
            <button type="button" onClick={onClose} aria-label="Close" className="rounded-md p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
              <X className="h-4 w-4" />
            </button>
          </div>
          <div className="sticky top-0 z-10 flex shrink-0 items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-5 py-2">
            <div className="flex items-center gap-1">
              {tabs.map((t) => (
                <button
                  key={t.id}
                  type="button"
                  onClick={() => onTabChange(t.id)}
                  className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-control font-medium transition ${
                    activeTab === t.id ? "bg-[var(--surface-active)] text-[var(--text)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                  }`}
                >
                  {t.icon}
                  {t.label}
                  {t.badge !== undefined && t.badge > 0 && (
                    <span className={t.badgeTone === "accent"
                      ? "rounded-full bg-[var(--accent-soft)] px-1.5 py-0.5 text-meta font-semibold text-[var(--accent)]"
                      : "rounded-full bg-[var(--surface)] px-1.5 py-0.5 text-meta text-[var(--text-muted)]"}>
                      {t.badge}
                    </span>
                  )}
                </button>
              ))}
            </div>
            {actions}
          </div>
          <div className="min-h-0 flex-1 overflow-y-scroll overscroll-contain p-5 [scrollbar-gutter:stable]">{children}</div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export function Button({ className = "", variant = "quiet", ...props }: ButtonHTMLAttributes<HTMLButtonElement> & { variant?: "quiet" | "primary" | "danger" }) {
  const tone = variant === "primary" ? "bg-[var(--accent)] text-[var(--bg)] hover:bg-[var(--accent-strong)]" : variant === "danger" ? "bg-[var(--danger-soft)] text-[var(--danger)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]";
  return <button type="button" className={`inline-flex shrink-0 items-center justify-center gap-2 rounded-md px-3 py-1.5 text-control font-medium focus-visible:outline-2 focus-visible:outline-[var(--accent)] disabled:opacity-50 ${tone} ${className}`} {...props} />;
}
export function IconButton({ title, className = "", ...props }: ButtonHTMLAttributes<HTMLButtonElement> & { title: string }) {
  return <button type="button" title={title} aria-label={title} className={`${ICON_BTN_CLS} ${className}`} {...props} />;
}
export function Notice({ error, message }: { error?: string; message?: string }) {
  return <>{error && <p role="alert" className="rounded-md bg-[var(--danger-soft)] px-3 py-2 text-body text-[var(--danger)]">{error}</p>}
    {message && <p role="status" className="text-body text-[var(--success)]">{message}</p>}</>;
}
export function ErrorBanner({ message }: { message: string | null }) { return <Notice error={message ?? undefined} />; }
export function EmptyState({ title, subtitle, children }: { title?: string; subtitle?: string; children?: ReactNode }) {
  return <div className="px-4 py-7 text-center text-body text-[var(--text-secondary)]">
    {title && <p className="font-medium">{title}</p>}{subtitle && <p className="mt-1 text-meta text-[var(--text-muted)]">{subtitle}</p>}{children}
  </div>;
}
export { EmptyState as EmptyBox };
export function ConfirmButton({ active, disabled, label, confirmLabel = "Delete", onStart, onCancel, onConfirm }: {
  active: boolean; disabled?: boolean; label: ReactNode; confirmLabel?: string;
  onStart: () => void; onCancel: () => void; onConfirm: () => void;
}) {
  return active ? <div className="flex items-center gap-1"><Button variant="danger" disabled={disabled} onClick={onConfirm}>{confirmLabel}</Button><Button disabled={disabled} onClick={onCancel}>Cancel</Button></div>
    : <Button disabled={disabled} onClick={onStart}>{label}</Button>;
}
export function RowMenu({ label, disabled, items }: { label: string; disabled?: boolean; items: { label: string; onSelect: () => void; danger?: boolean }[] }) {
  return <DropdownMenu.Root><DropdownMenu.Trigger asChild><IconButton title={label} disabled={disabled}><MoreHorizontal className="h-4 w-4" /></IconButton></DropdownMenu.Trigger>
    <DropdownMenu.Portal><DropdownMenu.Content align="end" sideOffset={4} className="z-[60] min-w-40 rounded-xl border border-[var(--border)] bg-[var(--surface-elevated)] p-1 text-control shadow-xl">
      {items.map((item) => <DropdownMenu.Item key={item.label} onSelect={item.onSelect} className={`cursor-pointer rounded-md px-3 py-2 outline-none focus:bg-[var(--surface-hover)] ${item.danger ? "text-[var(--danger)]" : "text-[var(--text)]"}`}>{item.label}</DropdownMenu.Item>)}
    </DropdownMenu.Content></DropdownMenu.Portal></DropdownMenu.Root>;
}
export function FormFooter({ onCancel, submitLabel, busy }: { onCancel: () => void; submitLabel: string; busy?: boolean; compact?: boolean }) {
  return <div className="flex items-center justify-end gap-2"><Button onClick={onCancel}>Cancel</Button><Button type="submit" variant="primary" disabled={busy}>{submitLabel}</Button></div>;
}
