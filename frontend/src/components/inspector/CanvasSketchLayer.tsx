import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import { Loader2, Paperclip, Send, Trash2, Undo2, X } from "lucide-react";
import { api } from "../../lib/api";
import type { CanvasBoard } from "../../lib/types";
import { useAppStore } from "../../store/appStore";

interface StrokePoint { x: number; y: number; w: number }
interface Stroke { color: string; points: StrokePoint[] }

const COLORS = [["#22d3ee", "Cyan"], ["#fb7185", "Coral"], ["#fbbf24", "Amber"], ["#4ade80", "Green"]] as const;

function traceStroke(ctx: CanvasRenderingContext2D, pts: StrokePoint[], s: number) {
  ctx.beginPath();
  ctx.moveTo(pts[0].x * s, pts[0].y * s);
  for (let i = 1; i < pts.length - 1; i++) {
    const a = pts[i], b = pts[i + 1];
    ctx.quadraticCurveTo(a.x * s, a.y * s, ((a.x + b.x) / 2) * s, ((a.y + b.y) / 2) * s);
  }
  ctx.lineTo(pts[pts.length - 1].x * s, pts[pts.length - 1].y * s);
  ctx.stroke();
}

function drawStrokes(ctx: CanvasRenderingContext2D, strokes: Stroke[], s = 1) {
  ctx.lineCap = "round"; ctx.lineJoin = "round";
  for (const { color, points: pts } of strokes) {
    if (!pts.length) continue;
    ctx.strokeStyle = color; ctx.fillStyle = color;
    if (pts.length === 1) {
      ctx.beginPath(); ctx.arc(pts[0].x * s, pts[0].y * s, Math.max(1.5, pts[0].w * 0.5) * s, 0, Math.PI * 2); ctx.fill();
      continue;
    }
    // Fast layered glow (avoids expensive software Canvas2D shadowBlur on Retina).
    ctx.globalAlpha = 0.24; ctx.lineWidth = pts[0].w * 2.5 * s; traceStroke(ctx, pts, s);
    ctx.globalAlpha = 1; ctx.lineWidth = pts[0].w * s; traceStroke(ctx, pts, s);
  }
}

function hitTestBlocks(container: HTMLElement | null, board: CanvasBoard, strokes: Stroke[]) {
  if (!container) return [];
  const root = container.getBoundingClientRect();
  if (!root.width || !root.height) return [];
  const titles = new Map(board.blocks.map((b) => [b.id, b.title || b.id]));
  const out: Array<{ id: string; title: string; x: number; y: number; w: number; h: number; touched: boolean }> = [];
  for (const el of container.querySelectorAll<HTMLElement>("[data-block-id]")) {
    const id = el.dataset.blockId; if (!id) continue;
    const r = el.getBoundingClientRect(), x = r.left - root.left, y = r.top - root.top, w = r.width, h = r.height;
    if (w <= 0 || h <= 0 || x + w < 0 || y + h < 0 || x > root.width || y > root.height) continue;
    const touched = strokes.some((s) => s.points.some((p) => p.x >= x - 12 && p.x <= x + w + 12 && p.y >= y - 12 && p.y <= y + h + 12));
    out.push({ id, title: titles.get(id) ?? id, x, y, w, h, touched });
  }
  return out;
}

async function renderBlueprintPng(w: number, h: number, boxes: ReturnType<typeof hitTestBlocks>, strokes: Stroke[]): Promise<Blob> {
  const s = Math.min(2, 1400 / Math.max(w, h, 1));
  const out = document.createElement("canvas");
  out.width = Math.max(1, Math.round(w * s)); out.height = Math.max(1, Math.round(h * s));
  const ctx = out.getContext("2d");
  if (!ctx || typeof out.toBlob !== "function") throw new Error("Canvas PNG export unavailable.");
  ctx.fillStyle = "#0b1120"; ctx.fillRect(0, 0, out.width, out.height);
  // Single-path blueprint grid (fast 1 draw call vs thousands of fillRects).
  ctx.strokeStyle = "rgba(148,163,184,0.08)"; ctx.lineWidth = 1; ctx.beginPath();
  for (let gx = 24 * s; gx < out.width; gx += 24 * s) { ctx.moveTo(gx, 0); ctx.lineTo(gx, out.height); }
  for (let gy = 24 * s; gy < out.height; gy += 24 * s) { ctx.moveTo(0, gy); ctx.lineTo(out.width, gy); }
  ctx.stroke();
  for (const b of boxes) {
    const bx = b.x * s, by = b.y * s, bw = b.w * s, bh = b.h * s;
    ctx.fillStyle = b.touched ? "rgba(34,211,238,0.09)" : "rgba(15,23,42,0.8)";
    ctx.strokeStyle = b.touched ? "rgba(34,211,238,0.75)" : "rgba(148,163,184,0.35)";
    ctx.lineWidth = (b.touched ? 2 : 1.2) * s;
    ctx.fillRect(bx, by, bw, bh); ctx.strokeRect(bx, by, bw, bh);
    ctx.fillStyle = b.touched ? "#67e8f9" : "#94a3b8";
    ctx.font = `600 ${Math.round(12 * s)}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.fillText((b.title && b.title !== b.id ? `#${b.id} · ${b.title}` : `#${b.id}`).slice(0, 44), bx + 8 * s, by + 18 * s);
  }
  drawStrokes(ctx, strokes, s);
  return new Promise<Blob>((resolve, reject) =>
    out.toBlob((b) => (b ? resolve(b) : reject(new Error("Canvas PNG export failed."))), "image/png"),
  );
}

export function CanvasSketchLayer({
  sessionId, board, hostRef, onClose,
}: { sessionId: string; board: CanvasBoard; hostRef: RefObject<HTMLDivElement | null>; onClose: () => void }) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [color, setColor] = useState<string>(COLORS[0][0]);
  const [strokes, setStrokes] = useState<Stroke[]>([]);
  const [busy, setBusy] = useState<"attach" | "send" | null>(null);
  const [err, setErr] = useState<string>();
  const activeRef = useRef<{ id: number; stroke: Stroke } | null>(null);
  const strokesRef = useRef<Stroke[]>([]);
  const rafRef = useRef<number | null>(null);
  const mountedRef = useRef(true);
  strokesRef.current = strokes;

  const paintNow = useCallback(() => {
    rafRef.current = null;
    const cv = canvasRef.current, host = hostRef.current;
    if (!cv) return;
    const dpr = window.devicePixelRatio || 1;
    if (host) {
      const tw = Math.max(1, Math.round(host.clientWidth * dpr)), th = Math.max(1, Math.round(host.clientHeight * dpr));
      if (cv.width !== tw || cv.height !== th) { cv.width = tw; cv.height = th; }
    }
    const ctx = cv.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, cv.width, cv.height);
    const active = activeRef.current?.stroke;
    drawStrokes(ctx, active ? [...strokesRef.current, active] : strokesRef.current, dpr);
  }, [hostRef]);

  const schedulePaint = useCallback(() => {
    if (rafRef.current === null) rafRef.current = requestAnimationFrame(paintNow);
  }, [paintNow]);

  useEffect(() => {
    mountedRef.current = true;
    paintNow();
    const ro = typeof ResizeObserver === "function" ? new ResizeObserver(paintNow) : null;
    if (ro && hostRef.current) ro.observe(hostRef.current);
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      if (e.key === "Escape") { e.preventDefault(); onClose(); return; }
      const el = e.target;
      const editable = el instanceof HTMLElement && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName));
      if (!editable && (e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "z") { e.preventDefault(); setStrokes((s) => s.slice(0, -1)); }
    };
    window.addEventListener("keydown", onKey);
    return () => {
      mountedRef.current = false; ro?.disconnect(); window.removeEventListener("keydown", onKey);
      if (rafRef.current !== null) cancelAnimationFrame(rafRef.current);
    };
  }, [hostRef, onClose, paintNow]);

  useEffect(() => { paintNow(); }, [strokes, paintNow]);

  const toPoint = (e: React.PointerEvent<HTMLCanvasElement>): StrokePoint => {
    const r = e.currentTarget.getBoundingClientRect();
    const p = e.pointerType === "pen" && e.pressure > 0 ? e.pressure : 0.5;
    return { x: e.clientX - r.left, y: e.clientY - r.top, w: Math.max(2, Math.min(7, 2 + p * 4)) };
  };

  const finishStroke = () => {
    const a = activeRef.current; if (!a) return;
    activeRef.current = null;
    setStrokes((prev) => [...prev, a.stroke]);
  };

  const submitSketch = async (mode: "attach" | "send") => {
    if (!strokes.length || busy) return;
    setBusy(mode); setErr(undefined);
    try {
      const host = hostRef.current;
      const boxes = hitTestBlocks(host, board, strokes);
      const blob = await renderBlueprintPng(Math.max(1, host?.clientWidth ?? 800), Math.max(1, host?.clientHeight ?? 600), boxes, strokes);
      const uploaded = await api.uploadFile(sessionId, new File([blob], `canvas-sketch-v${board.version}.png`, { type: "image/png" }));
      const getState = useAppStore.getState, store = getState();
      if (!mountedRef.current || store.activeSessionId !== sessionId) return;
      const touched = boxes.filter((b) => b.touched).map((b) => b.id);
      const prefix = `[Canvas sketch · v${board.version}${touched.length ? ` · blocks: ${touched.join(", ")}` : ""}] `;

      if (mode === "send") {
        const hadDraft = Boolean(store.composerDrafts[sessionId]?.text || store.composerDrafts[sessionId]?.attachments.length);
        const ok = await store.sendMessage(
          `${prefix}Interpret my hand-drawn sketch on the Canvas (attached PNG shows visible block outlines + ink marks). Use canvas(action:"inspect") if needed and update or respond accordingly.`,
          { attachments: [uploaded], sessionId },
        );
        if (!mountedRef.current || getState().activeSessionId !== sessionId) return;
        if (ok || getState().composerDrafts[sessionId]?.attachments.includes(uploaded)) { onClose(); return; }
        if (!hadDraft) store.pushToast({ title: "Turn busy — sketch attached to your composer draft instead", tone: "info", sessionId });
      }
      const cur = getState().composerDrafts[sessionId];
      if (cur && cur.attachments.length + cur.uploads >= 8) throw new Error("Remove an attachment before adding your sketch (max 8).");
      store.updateComposerDraft(sessionId, (d) => ({ ...d, text: `${prefix}${d.text.replace(/^\[Canvas sketch[^\]]*\]\s*/, "")}`, attachments: [...d.attachments, uploaded], sendError: "" }));
      onClose();
      document.getElementById("composer-prompt")?.focus();
    } catch (e: unknown) {
      if (mountedRef.current) setErr(e instanceof Error ? e.message : "Could not export sketch.");
    } finally {
      if (mountedRef.current) setBusy(null);
    }
  };

  const disabled = !strokes.length || Boolean(busy);
  const iconBtn = "rounded-md p-1.5 text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-40";
  const endIfActive = (e: React.PointerEvent<HTMLCanvasElement>) => { if (activeRef.current?.id === e.pointerId) finishStroke(); };

  return (
    <div data-canvas-sketch-layer="" className="absolute inset-0 z-40">
      <canvas
        ref={canvasRef} aria-label="Canvas sketch pad" style={{ touchAction: "none" }}
        className="h-full w-full cursor-crosshair bg-slate-950/15"
        onPointerDown={(e) => {
          if (activeRef.current || !e.isPrimary || (e.pointerType === "mouse" && e.button !== 0)) return;
          e.stopPropagation();
          try { e.currentTarget.setPointerCapture?.(e.pointerId); } catch { /* ignore */ }
          activeRef.current = { id: e.pointerId, stroke: { color, points: [toPoint(e)] } };
          schedulePaint();
        }}
        onPointerMove={(e) => {
          const a = activeRef.current; if (!a || a.id !== e.pointerId) return;
          e.preventDefault();
          const pt = toPoint(e), prev = a.stroke.points[a.stroke.points.length - 1];
          if (Math.hypot(pt.x - prev.x, pt.y - prev.y) < 1.5) return;
          a.stroke.points.push(pt); schedulePaint();
        }}
        onPointerUp={(e) => { if (activeRef.current?.id !== e.pointerId) return; activeRef.current.stroke.points.push(toPoint(e)); finishStroke(); }}
        onPointerCancel={endIfActive}
        onLostPointerCapture={endIfActive}
      />
      <div className="pointer-events-auto absolute bottom-3 left-1/2 z-50 flex max-w-[calc(100%-1.5rem)] -translate-x-1/2 flex-wrap items-center gap-1.5 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)]/95 px-2.5 py-1.5 text-xs shadow-2xl backdrop-blur-md">
        <div className="flex items-center gap-1 pr-1">
          {COLORS.map(([hex, name]) => (
            <button key={hex} type="button" aria-label={`${name} ink`} aria-pressed={color === hex} onClick={() => setColor(hex)}
              className={`h-5 w-5 rounded-full border-2 transition ${color === hex ? "scale-110 border-white" : "border-transparent opacity-75 hover:opacity-100"}`} style={{ backgroundColor: hex }} />
          ))}
        </div>
        <button type="button" disabled={disabled} onClick={() => setStrokes((s) => s.slice(0, -1))} aria-label="Undo stroke" title="Undo (Cmd+Z)" className={iconBtn}><Undo2 size={13} /></button>
        <button type="button" disabled={disabled} onClick={() => setStrokes([])} aria-label="Clear sketch" title="Clear sketch" className={iconBtn}><Trash2 size={13} /></button>
        <span className="h-4 w-px bg-[var(--border)]" />
        <button type="button" disabled={disabled} onClick={() => void submitSketch("attach")} className="inline-flex items-center gap-1 rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-2 py-1 text-[11px] font-medium text-[var(--text)] hover:bg-[var(--surface-hover)] disabled:opacity-40">
          {busy === "attach" ? <Loader2 size={12} className="animate-spin" /> : <Paperclip size={12} />}<span>Attach</span>
        </button>
        <button type="button" disabled={disabled} onClick={() => void submitSketch("send")} className="inline-flex items-center gap-1 rounded-md bg-[var(--accent)] px-2.5 py-1 text-[11px] font-medium text-[var(--bg)] hover:bg-[var(--accent-strong)] disabled:opacity-40">
          {busy === "send" ? <Loader2 size={12} className="animate-spin" /> : <Send size={12} />}<span>Send</span>
        </button>
        <button type="button" onClick={onClose} aria-label="Exit draw mode" title="Exit draw mode (Esc)" className="rounded-md p-1.5 text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"><X size={13} /></button>
        {err && <span role="alert" className="w-full text-[11px] text-[var(--danger)]">{err}</span>}
      </div>
    </div>
  );
}
