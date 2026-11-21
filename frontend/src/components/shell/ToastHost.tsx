import { X } from "lucide-react";
import { useAppStore } from "../../store/appStore";

export function ToastHost() {
  const toasts = useAppStore((s) => s.toasts);
  const dismissToast = useAppStore((s) => s.dismissToast);
  const openSession = useAppStore((s) => s.openSession);

  if (toasts.length === 0) return null;

  return (
    <div
      aria-live="polite"
      className="pointer-events-none fixed right-4 bottom-4 z-50 flex w-[340px] max-w-[90vw] flex-col gap-2"
    >
      {toasts.map((toast) => (
        <div
          key={toast.id}
          className={`pointer-events-auto flex items-start gap-2.5 rounded-xl border bg-[var(--surface)] px-3.5 py-2.5 text-control shadow-lg ${
            toast.tone === "error"
              ? "border-[var(--danger)]"
              : toast.tone === "warning"
                ? "border-[var(--warning)]"
                : toast.tone === "success"
                  ? "border-[var(--success)]"
                  : "border-[var(--border-strong)]"
          }`}
        >
          <div className="min-w-0 flex-1">
            <div className="font-medium text-[var(--text)]">{toast.title}</div>
            {toast.body && (
              <div className="mt-0.5 line-clamp-2 text-body text-[var(--text-secondary)]">{toast.body}</div>
            )}
            {toast.sessionId && (
              <button
                type="button"
                onClick={() => {
                  void openSession(toast.sessionId!);
                  dismissToast(toast.id);
                }}
                className="mt-1 text-meta font-medium text-[var(--accent)] hover:underline"
              >
                Open thread
              </button>
            )}
          </div>
          <button
            type="button"
            onClick={() => dismissToast(toast.id)}
            aria-label="Dismiss"
            className="rounded p-0.5 text-[var(--text-muted)] hover:text-[var(--text)]"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      ))}
    </div>
  );
}
