import { useCallback, useEffect, useRef, useState } from "react";
import type { CanvasPlacement } from "../../lib/types";

export interface SpatialRect { x: number; y: number; w: number; h: number; z: number }
interface GridRect { col: number; row: number; colSpan: number; rowSpan: number }
type ManipulationKind = "move" | "resize";

interface ActivePreview {
  blockId: string; kind: ManipulationKind; dx: number; dy: number; spatial?: SpatialRect; grid?: GridRect;
}

type StartArgs = {
  event: React.PointerEvent<HTMLElement>; blockId: string; kind: ManipulationKind; scrollContainer: HTMLElement | null;
} & (
  | { mode: "freeform"; initial: SpatialRect; maxZ: number }
  | { mode: "grid"; initial: GridRect; boardEl: HTMLElement | null }
);

export const clampInt = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, Math.round(v)));
const clamp = clampInt;

export function useCanvasManipulation(onCommit?: (blockId: string, placement: CanvasPlacement) => void | Promise<void>) {
  const [preview, setPreview] = useState<ActivePreview | null>(null);
  const [shieldActive, setShieldActive] = useState(false);
  const rafRef = useRef<number | null>(null);
  const scrollRafRef = useRef<number | null>(null);
  const pendingRef = useRef<ActivePreview | null>(null);
  const detachRef = useRef<(() => void) | null>(null);
  const commitRef = useRef(onCommit);
  commitRef.current = onCommit;

  const sRef = useRef<{
    pointerId: number; el: HTMLElement; blockId: string; kind: ManipulationKind; mode: "freeform" | "grid";
    threshold: number; startX: number; startY: number; lastX: number; lastY: number;
    scrollL: number; scrollT: number; sc: HTMLElement | null; boardW: number; moved: boolean;
    spatial?: SpatialRect; grid?: GridRect; nextZ: number; latest: ActivePreview | null;
  } | null>(null);

  const flush = useCallback((next: ActivePreview | null) => {
    pendingRef.current = next;
    if (rafRef.current === null) rafRef.current = requestAnimationFrame(() => { rafRef.current = null; setPreview(pendingRef.current); });
  }, []);

  const compute = useCallback((cx: number, cy: number): ActivePreview | null => {
    const s = sRef.current;
    if (!s) return null;
    const dx = cx - s.startX + ((s.sc?.scrollLeft ?? 0) - s.scrollL);
    const dy = cy - s.startY + ((s.sc?.scrollTop ?? 0) - s.scrollT);
    if (!s.moved) { if (Math.hypot(dx, dy) < s.threshold) return null; s.moved = true; }
    if (s.mode === "freeform" && s.spatial) {
      const i = s.spatial;
      const spatial: SpatialRect = s.kind === "move"
        ? { x: clamp(i.x + dx, 0, 4000), y: clamp(i.y + dy, 0, 4000), w: i.w, h: i.h, z: s.nextZ }
        : { x: i.x, y: i.y, w: clamp(i.w + dx, 180, 2400), h: clamp(i.h + dy, 120, 2000), z: s.nextZ };
      return { blockId: s.blockId, kind: s.kind, dx: spatial.x - i.x, dy: spatial.y - i.y, spatial };
    }
    if (s.mode === "grid" && s.grid) {
      const i = s.grid;
      const dCol = Math.round(dx / Math.max(40, s.boardW / 12)), dRow = Math.round(dy / 140);
      const grid: GridRect = s.kind === "move"
        ? { col: clamp(i.col + dCol, 1, Math.max(1, 13 - i.colSpan)), row: clamp(i.row + dRow, 1, 200), colSpan: i.colSpan, rowSpan: i.rowSpan }
        : { col: i.col, row: i.row, colSpan: clamp(i.colSpan + dCol, 1, Math.max(1, 13 - i.col)), rowSpan: clamp(i.rowSpan + dRow, 1, 12) };
      return { blockId: s.blockId, kind: s.kind, dx, dy, grid };
    }
    return null;
  }, []);

  const stop = useCallback(() => {
    detachRef.current?.(); detachRef.current = null;
    const s = sRef.current;
    if (s) {
      try { if (s.el.hasPointerCapture?.(s.pointerId)) s.el.releasePointerCapture(s.pointerId); } catch { /* ignore */ }
      sRef.current = null;
    }
    if (rafRef.current !== null) { cancelAnimationFrame(rafRef.current); rafRef.current = null; }
    if (scrollRafRef.current !== null) { cancelAnimationFrame(scrollRafRef.current); scrollRafRef.current = null; }
    pendingRef.current = null;
    setPreview(null);
    setShieldActive(false);
  }, []);

  useEffect(() => stop, [stop]);

  const start = useCallback((args: StartArgs) => {
    const { event, blockId, kind, mode, scrollContainer } = args;
    if (sRef.current || !event.isPrimary || (event.pointerType === "mouse" && event.button !== 0) || !commitRef.current) return;
    event.stopPropagation();
    const el = event.currentTarget;
    try { el.setPointerCapture?.(event.pointerId); } catch { /* ignore */ }
    setShieldActive(true);
    sRef.current = {
      pointerId: event.pointerId, el, blockId, kind, mode,
      threshold: event.pointerType === "touch" ? 7 : 4,
      startX: event.clientX, startY: event.clientY, lastX: event.clientX, lastY: event.clientY,
      scrollL: scrollContainer?.scrollLeft ?? 0, scrollT: scrollContainer?.scrollTop ?? 0, sc: scrollContainer,
      boardW: mode === "grid" ? (args.boardEl?.clientWidth ?? 720) : 0, moved: false,
      spatial: mode === "freeform" ? args.initial : undefined,
      grid: mode === "grid" ? args.initial : undefined,
      nextZ: mode === "freeform" ? Math.min(100, Math.max(args.initial.z, args.maxZ + 1)) : 1,
      latest: null,
    };

    const pumpScroll = () => {
      scrollRafRef.current = null;
      const s = sRef.current;
      if (!s || !s.moved || !s.sc) return;
      const r = s.sc.getBoundingClientRect(), edge = 42;
      const vx = s.lastX < r.left + edge ? -Math.ceil(((r.left + edge - s.lastX) / edge) * 14) : s.lastX > r.right - edge ? Math.ceil(((s.lastX - (r.right - edge)) / edge) * 14) : 0;
      const vy = s.lastY < r.top + edge ? -Math.ceil(((r.top + edge - s.lastY) / edge) * 14) : s.lastY > r.bottom - edge ? Math.ceil(((s.lastY - (r.bottom - edge)) / edge) * 14) : 0;
      if (!vx && !vy) return;
      const pL = s.sc.scrollLeft, pT = s.sc.scrollTop;
      s.sc.scrollLeft = Math.max(0, pL + vx); s.sc.scrollTop = Math.max(0, pT + vy);
      if (s.sc.scrollLeft !== pL || s.sc.scrollTop !== pT) {
        const next = compute(s.lastX, s.lastY);
        if (next) { s.latest = next; flush(next); }
      }
      scrollRafRef.current = requestAnimationFrame(pumpScroll);
    };

    const onMove = (ev: PointerEvent) => {
      const s = sRef.current;
      if (!s || ev.pointerId !== s.pointerId) return;
      s.lastX = ev.clientX; s.lastY = ev.clientY;
      const next = compute(ev.clientX, ev.clientY);
      if (!next) return;
      ev.preventDefault();
      s.latest = next; flush(next);
      if (scrollRafRef.current === null && s.sc) scrollRafRef.current = requestAnimationFrame(pumpScroll);
    };
    const onEnd = (ev: PointerEvent) => {
      const s = sRef.current;
      if (!s || ev.pointerId !== s.pointerId) return;
      const finalPreview = compute(ev.clientX, ev.clientY) ?? s.latest;
      const { moved, blockId: bid } = s;
      stop();
      const placement = moved && finalPreview ? (finalPreview.spatial ?? finalPreview.grid) : null;
      if (placement && commitRef.current) void commitRef.current(bid, placement);
    };
    const onCancel = (ev: PointerEvent) => { if (sRef.current?.pointerId === ev.pointerId) stop(); };
    const onAbort = () => stop();
    const onKey = (ev: KeyboardEvent) => { if (ev.key === "Escape") { ev.preventDefault(); stop(); } };

    window.addEventListener("pointermove", onMove, { passive: false });
    window.addEventListener("pointerup", onEnd);
    window.addEventListener("pointercancel", onCancel);
    window.addEventListener("lostpointercapture", onCancel, true);
    window.addEventListener("blur", onAbort);
    document.addEventListener("visibilitychange", onAbort);
    window.addEventListener("keydown", onKey);
    detachRef.current = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onEnd);
      window.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("lostpointercapture", onCancel, true);
      window.removeEventListener("blur", onAbort);
      document.removeEventListener("visibilitychange", onAbort);
      window.removeEventListener("keydown", onKey);
    };
  }, [compute, flush, stop]);

  return { preview, isManipulating: shieldActive || preview !== null, start };
}
