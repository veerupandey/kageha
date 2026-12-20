import { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { api } from "../../lib/api";
import { globalEventBus } from "../../lib/eventBus";

interface OverlayState {
  revision: number;
  width: number;
  height: number;
  dismiss_pill?: boolean;
  shapes: { shape: string; presentation?: string }[];
  live_caption?: { role: string; state: string; text: string } | null;
}

const parse = (raw: unknown): OverlayState | null => {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  return {
    revision: Number(r.revision) || 0,
    width: Number(r.width) || 1440,
    height: Number(r.height) || 900,
    dismiss_pill: r.dismiss_pill !== false,
    shapes: Array.isArray(r.shapes) ? (r.shapes as OverlayState["shapes"]) : [],
    live_caption: r.live_caption && typeof r.live_caption === "object" ? (r.live_caption as OverlayState["live_caption"]) : null,
  };
};

export function DesktopOverlayStage({ sessionId }: { sessionId: string }) {
  const [overlay, setOverlay] = useState<OverlayState | null>(null);
  const frameRef = useRef<HTMLIFrameElement>(null);

  useEffect(() => {
    let alive = true;
    const load = () => void api.getOverlay(sessionId).then((r) => { if (alive) setOverlay(parse(r)); }).catch(() => {});
    load();
    const unsub = globalEventBus.subscribe((ev) => {
      if (ev.kind === "resync") { load(); return; }
      if (ev.kind !== "overlay_update" || (ev.session_id && ev.session_id !== sessionId)) return;
      const next = parse(ev.data);
      if (!next) return;
      setOverlay((cur) => (!ev.session_id && cur ? { ...cur, live_caption: next.live_caption } : next));
    });
    return () => { alive = false; unsub(); };
  }, [sessionId]);

  const sync = () => { if (overlay) frameRef.current?.contentWindow?.postMessage({ kagehaOverlay: overlay }, "*"); };
  useEffect(sync, [overlay]);

  if (!overlay || (overlay.shapes.length === 0 && !overlay.live_caption?.text)) return null;
  const interactive = overlay.shapes.some((s) => (s.shape === "html" || s.shape === "widget") && s.presentation !== "scene");

  return (
    <div data-testid="desktop-overlay-stage" className="pointer-events-none absolute inset-0 z-10 overflow-hidden">
      <iframe ref={frameRef} title="Desktop HUD overlay" src="/api/overlay/stage" onLoad={sync}
        sandbox="allow-scripts"
        className={`absolute inset-0 h-full w-full border-0 bg-transparent ${interactive ? "pointer-events-auto" : "pointer-events-none"}`} />
      {overlay.dismiss_pill !== false && overlay.shapes.length > 0 && (
        <button type="button" aria-label="Clear HUD overlay"
          onClick={() => void api.clearOverlay(sessionId).then(() => setOverlay((c) => c ? { ...c, shapes: [], live_caption: null } : null))}
          className="pointer-events-auto absolute top-2.5 right-2.5 inline-flex items-center gap-1 rounded-full border border-cyan-400/40 bg-slate-950/85 px-2.5 py-1 text-[11px] font-medium text-sky-100 shadow-lg backdrop-blur-md hover:bg-slate-900">
          <X size={11} />Clear HUD
        </button>
      )}
    </div>
  );
}
