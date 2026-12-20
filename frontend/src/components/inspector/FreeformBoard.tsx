import { useMemo, useRef, type CSSProperties, type KeyboardEventHandler, type PointerEventHandler, type ReactNode } from "react";
import { GripVertical, Scaling } from "lucide-react";
import type { CanvasBoard, CanvasCard, CanvasPlacement } from "../../lib/types";
import { sortBlocksByPriority } from "./canvasShared";
import { clampInt, useCanvasManipulation, type SpatialRect } from "./useCanvasManipulation";

const DEFAULT_W = 440, DEFAULT_H = 320, PAD = 24, GAP = 20, BAND_SIZE = 20;

export function resolveSpatialRect(block: CanvasCard, index: number): SpatialRect {
  const p = block.placement, band = Math.floor(index / BAND_SIZE), inBand = index % BAND_SIZE;
  return {
    x: clampInt(p?.x ?? (PAD + (band * 2 + (inBand % 2)) * (DEFAULT_W + GAP)), 0, 4000),
    y: clampInt(p?.y ?? (PAD + Math.floor(inBand / 2) * (DEFAULT_H + GAP)), 0, 4000),
    w: clampInt(p?.w ?? DEFAULT_W, 180, 2400),
    h: clampInt(p?.h ?? DEFAULT_H, 120, 2000),
    z: clampInt(p?.z ?? Math.min(99, index + 1), 0, 100),
  };
}

interface GripProps { label: string; onPointerDown: PointerEventHandler<HTMLButtonElement>; onKeyDown?: KeyboardEventHandler<HTMLButtonElement>; className?: string }

function GripButton({ ariaLabel, title, onPointerDown, onKeyDown, className, children }: {
  ariaLabel: string; title: string; onPointerDown: PointerEventHandler<HTMLButtonElement>;
  onKeyDown?: KeyboardEventHandler<HTMLButtonElement>; className: string; children: ReactNode;
}) {
  return (
    <button type="button" aria-label={ariaLabel} title={title} onPointerDown={onPointerDown} onKeyDown={onKeyDown}
      onClick={(e) => e.stopPropagation()} style={{ touchAction: "none" }} className={className}>
      {children}
    </button>
  );
}

export function DragGrip({ label, onPointerDown, onKeyDown, className = "" }: GripProps) {
  return (
    <GripButton ariaLabel={`Move ${label}`} title="Drag or use arrow keys to move" onPointerDown={onPointerDown} onKeyDown={onKeyDown}
      className={`-ml-1 -my-1 flex h-8 w-8 shrink-0 cursor-grab items-center justify-center rounded-lg text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] active:cursor-grabbing [@media(pointer:coarse)]:min-h-[44px] [@media(pointer:coarse)]:min-w-[44px] ${className}`}>
      <GripVertical size={15} />
    </GripButton>
  );
}

export function ResizeGrip({ label, onPointerDown, onKeyDown, className = "" }: GripProps) {
  return (
    <GripButton ariaLabel={`Resize ${label}`} title="Drag corner or use arrow keys to resize" onPointerDown={onPointerDown} onKeyDown={onKeyDown}
      className={`absolute right-0 bottom-0 z-20 flex h-11 w-11 cursor-nwse-resize items-end justify-end rounded-br-xl p-1.5 text-[var(--text-muted)] opacity-65 transition hover:opacity-100 hover:text-[var(--accent)] [@media(hover:none)]:opacity-95 [@media(pointer:fine)]:h-7 [@media(pointer:fine)]:w-7 ${className}`}>
      <Scaling size={13} />
    </GripButton>
  );
}

export function DragShield() {
  return <div data-canvas-drag-shield="" aria-hidden="true" className="fixed inset-0 z-[120] cursor-grabbing bg-transparent" style={{ touchAction: "none" }} />;
}

interface FreeformCardSlot {
  block: CanvasCard; style: CSSProperties; isDragging: boolean; isBoardManipulating: boolean; dragHandle: ReactNode; resizeHandle: ReactNode;
}

export function FreeformBoard({
  board, editable, onCommitPlacement, renderCard,
}: {
  board: CanvasBoard; editable: boolean;
  onCommitPlacement?: (blockId: string, placement: CanvasPlacement) => void | Promise<void>;
  renderCard: (slot: FreeformCardSlot) => ReactNode;
}) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const ordered = useMemo(() => sortBlocksByPriority(board.blocks), [board.blocks]);
  const { rects, maxZ } = useMemo(() => {
    const map = new Map<string, SpatialRect>();
    let z = 1;
    ordered.forEach((b, i) => { const r = resolveSpatialRect(b, i); map.set(b.id, r); if (r.z > z) z = r.z; });
    return { rects: map, maxZ: z };
  }, [ordered]);
  const { preview, isManipulating, start } = useCanvasManipulation(editable ? onCommitPlacement : undefined);

  const stage = useMemo(() => {
    let w = board.layout?.width ?? 960, h = board.layout?.height ?? 680;
    const all = preview?.spatial ? [...rects.values(), preview.spatial] : [...rects.values()];
    for (const r of all) { w = Math.max(w, r.x + r.w + PAD * 2); h = Math.max(h, r.y + r.h + PAD * 2); }
    return { width: Math.min(6500, w), height: Math.min(6500, h) };
  }, [board.layout?.height, board.layout?.width, preview, rects]);

  const nudge = (blockId: string, r: SpatialRect, kind: "move" | "resize"): KeyboardEventHandler<HTMLButtonElement> => (e) => {
    if (!onCommitPlacement) return;
    const step = e.shiftKey ? 64 : 16;
    const dx = e.key === "ArrowRight" ? step : e.key === "ArrowLeft" ? -step : 0;
    const dy = e.key === "ArrowDown" ? step : e.key === "ArrowUp" ? -step : 0;
    if (!dx && !dy) return;
    e.preventDefault(); e.stopPropagation();
    void onCommitPlacement(blockId, kind === "move"
      ? { ...r, x: clampInt(r.x + dx, 0, 4000), y: clampInt(r.y + dy, 0, 4000), z: Math.min(100, Math.max(r.z, maxZ + 1)) }
      : { ...r, w: clampInt(r.w + dx, 180, 2400), h: clampInt(r.h + dy, 120, 2000) });
  };

  return (
    <div ref={scrollRef} data-canvas-scroll="freeform" className="relative h-full min-h-[360px] w-full flex-1 overflow-auto rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]">
      <div data-canvas-mode="freeform" className="relative"
        style={{ ...stage, backgroundImage: "radial-gradient(color-mix(in srgb, var(--border-strong) 70%, transparent) 1px, transparent 1px)", backgroundSize: "20px 20px" }}>
        {ordered.map((block) => {
          const rect = rects.get(block.id)!, active = preview?.blockId === block.id ? preview : null, isDragging = active?.kind === "move", label = block.title || block.id;
          const begin = (kind: "move" | "resize"): PointerEventHandler<HTMLButtonElement> =>
            (event) => start({ event, blockId: block.id, kind, mode: "freeform", initial: rect, maxZ, scrollContainer: scrollRef.current });
          const style: CSSProperties = {
            position: "absolute", left: rect.x, top: rect.y, width: rect.w, height: rect.h, zIndex: active ? 110 : rect.z,
            transform: isDragging && active ? `translate3d(${active.dx}px, ${active.dy}px, 0)` : undefined,
            willChange: isDragging ? "transform" : undefined,
          };
          return renderCard({
            block, style, isDragging, isBoardManipulating: isManipulating,
            dragHandle: editable ? <DragGrip label={label} onKeyDown={nudge(block.id, rect, "move")} onPointerDown={begin("move")} /> : null,
            resizeHandle: editable ? <ResizeGrip label={label} onKeyDown={nudge(block.id, rect, "resize")} onPointerDown={begin("resize")} /> : null,
          });
        })}
        {preview?.kind === "resize" && preview.spatial && (
          <div data-canvas-resize-preview="" aria-hidden="true" className="pointer-events-none absolute z-[115] rounded-xl border-2 border-dashed border-[var(--accent)] bg-[var(--accent-soft)]/25"
            style={{ left: preview.spatial.x, top: preview.spatial.y, width: preview.spatial.w, height: preview.spatial.h }}>
            <span className="absolute right-2 bottom-2 rounded bg-[var(--surface-elevated)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--accent)] shadow-sm">{preview.spatial.w}×{preview.spatial.h}</span>
          </div>
        )}
      </div>
      {isManipulating && <DragShield />}
    </div>
  );
}
