import { useEffect, useState } from "react";
import * as Popover from "@radix-ui/react-popover";
import { MoreHorizontal, AppWindow, ExternalLink, Maximize, Monitor, RotateCw, Smartphone, Square, Tablet } from "lucide-react";
import { useAppStore } from "../../store/appStore";

const VIEWPORTS = [
  { id: "fill", label: "Fill panel", width: "100%", Icon: Maximize },
  { id: "desktop", label: "Desktop (1280px)", width: "1280px", Icon: Monitor },
  { id: "tablet", label: "Tablet (768px)", width: "768px", Icon: Tablet },
  { id: "mobile", label: "Mobile (390px)", width: "390px", Icon: Smartphone },
] as const;

type ViewportPreset = (typeof VIEWPORTS)[number]["id"];

const TOOL_BTN_CLS =
  "flex h-6 w-6 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]";

export function PreviewInspector() {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const preview = useAppStore((s) => (s.activeSessionId ? s.previewBySession[s.activeSessionId] ?? null : null));
  const loadSessionPreview = useAppStore((s) => s.loadSessionPreview);
  const closeSessionPreview = useAppStore((s) => s.closeSessionPreview);
  const [viewport, setViewport] = useState<ViewportPreset>("fill");
  const [reloadNonce, setReloadNonce] = useState(0);
  const [stopping, setStopping] = useState(false);

  useEffect(() => {
    if (sessionId) void loadSessionPreview(sessionId);
  }, [sessionId, loadSessionPreview]);

  if (!sessionId || !preview) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center text-sm text-[var(--text-muted)]">
        <span className="flex h-11 w-11 items-center justify-center rounded-2xl border border-[var(--border)] bg-[var(--surface)] text-[var(--text-secondary)]">
          <AppWindow className="h-5 w-5" />
        </span>
        <div className="space-y-1">
          <p className="font-medium text-[var(--text)]">No active app preview</p>
          <p className="max-w-xs text-xs leading-relaxed text-[var(--text-muted)]">
            When Kageha builds a web app or launches a preview server, it opens interactively right here. You can also open any HTML build from the Files tab.
          </p>
        </div>
      </div>
    );
  }

  const badgeText = preview.mode === "proxy" ? `Live :${preview.port ?? "?"}` : preview.dir_path || "Static app";
  const width = (VIEWPORTS.find((v) => v.id === viewport) ?? VIEWPORTS[0]).width;

  const handleStop = async () => {
    if (!sessionId || stopping) return;
    setStopping(true);
    try { await closeSessionPreview(sessionId, Boolean(preview.job_id)); } finally { setStopping(false); }
  };

  return (
    <div data-testid="preview-inspector" className="flex h-full min-h-0 flex-col bg-[var(--bg-subtle)]">
      <div className="flex shrink-0 justify-end gap-1 px-3 py-1.5">
        <button type="button" aria-label="Reload preview" title="Reload preview" onClick={() => setReloadNonce((n) => n + 1)} className={TOOL_BTN_CLS}><RotateCw size={13} /></button>
        <a href={preview.url} target="_blank" rel="noopener noreferrer" aria-label="Open preview in new tab" title="Open in new tab" className={TOOL_BTN_CLS}><ExternalLink size={13} /></a>
        <Popover.Root>
          <Popover.Trigger asChild><button type="button" aria-label="Preview options" className={TOOL_BTN_CLS}><MoreHorizontal size={13} /></button></Popover.Trigger>
          <Popover.Portal>
            <Popover.Content align="end" sideOffset={6} className="z-50 w-52 rounded-xl border border-[var(--border)] bg-[var(--surface-elevated)] p-1 shadow-xl">
              <p className="truncate px-2 py-1 text-xs text-[var(--text-muted)]" title={badgeText}>{badgeText}</p>
              {VIEWPORTS.map(({ id, label, Icon }) => (
                <button key={id} type="button" aria-pressed={viewport === id} onClick={() => setViewport(id)} className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] hover:bg-[var(--surface-hover)] ${viewport === id ? "text-[var(--accent)]" : "text-[var(--text-secondary)]"}`}>
                  <Icon size={13} />{label}
                </button>
              ))}
              {preview.job_id && <button type="button" disabled={stopping} onClick={() => void handleStop()} className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-[13px] text-[var(--danger)] hover:bg-[var(--surface-hover)] disabled:opacity-50"><Square size={12} />{stopping ? "Stopping…" : "Stop preview server"}</button>}
            </Popover.Content>
          </Popover.Portal>
        </Popover.Root>
      </div>

      <div className="flex min-h-0 flex-1 items-stretch justify-center overflow-auto bg-[var(--bg-subtle)]">
        <iframe
          key={`${preview.token}:${reloadNonce}`}
          title={preview.title || "Interactive App Preview"}
          src={preview.url}
          sandbox="allow-scripts allow-forms allow-downloads allow-pointer-lock allow-modals allow-popups"
          referrerPolicy="no-referrer"
          style={{ width }}
          className={`h-full min-h-0 bg-[var(--surface)] transition-[width] duration-150 ${viewport === "fill" ? "w-full border-0" : "my-3 max-w-full rounded-xl border border-[var(--border-strong)] shadow-lg"}`}
        />
      </div>
    </div>
  );
}
