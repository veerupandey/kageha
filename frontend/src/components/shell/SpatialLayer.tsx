import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Crosshair, Loader2, Monitor, Sparkles, X } from "lucide-react";
import { api } from "../../lib/api";
import { resolveSessionAssetUrl } from "../../lib/sessionFiles";
import type { StageTabId } from "../../lib/types";
import { getAuthGeneration, useAppStore, type SpatialTarget } from "../../store/appStore";

type TargetKind = SpatialTarget["kind"];
interface Box { left: number; top: number; right: number; bottom: number; width: number; height: number }
interface HoverPreview { rect: Box; target: SpatialTarget }
interface DragTether { from: Box; origin: SpatialTarget; x: number; y: number; hover: HoverPreview | null }
interface ParsedSpatialRef { kind: TargetKind; id: string; label: string }

const KIND_ATTR: Record<TargetKind, string> = {
  block: "data-block-id", "inline-block": "data-inline-block-id", file: "data-file-path", message: "data-message-id", surface: "data-surface", desktop: "data-desktop-point",
};
const ANCHOR_SEL = Object.values(KIND_ATTR).map((a) => `[${a}]`).join(",");
const STAGES = new Set<string>(["canvas", "files", "browser", "computer", "docker", "preview", "subagents"]);
const CORNERS = [
  "-top-px -left-px rounded-tl-xl border-t-2 border-l-2",
  "-top-px -right-px rounded-tr-xl border-t-2 border-r-2",
  "-bottom-px -left-px rounded-bl-xl border-b-2 border-l-2",
  "-bottom-px -right-px rounded-br-xl border-b-2 border-r-2",
];
const selFor = (kind: TargetKind, id: string) => `[${KIND_ATTR[kind]}=${JSON.stringify(id)}]`;
const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));

function listen(entries: Array<[EventTarget, string, EventListener, boolean?]>) {
  for (const [t, ev, fn, cap] of entries) t.addEventListener(ev, fn, cap);
  return () => { for (const [t, ev, fn, cap] of entries) t.removeEventListener(ev, fn, cap); };
}

function regionOf(rect: DOMRect, x: number, y: number): string | undefined {
  if (rect.width < 220 || rect.height < 140) return undefined;
  const rx = (x - rect.left) / Math.max(1, rect.width), ry = (y - rect.top) / Math.max(1, rect.height);
  const v = ry < 0.34 ? "upper" : ry > 0.66 ? "lower" : "middle", h = rx < 0.34 ? "left" : rx > 0.66 ? "right" : "center";
  return v === "middle" && h === "center" ? "center" : `${v}-${h}`;
}

function resolveAnchor(x: number, y: number, fallback: EventTarget | null): SpatialTarget | null {
  const stack = typeof document.elementsFromPoint === "function" ? document.elementsFromPoint(x, y) : fallback instanceof Element ? [fallback] : [];
  const el = stack.reduce<HTMLElement | null>((found, node) =>
    found || (node.closest?.("[data-spatial-layer],[data-spatial-control]") ? null : node.closest?.<HTMLElement>(ANCHOR_SEL) ?? null), null);
  if (!el) return null;
  const d = el.dataset, region = regionOf(el.getBoundingClientRect(), x, y);
  if (d.blockId) {
    const bv = Number(d.boardVersion);
    return { kind: "block", id: d.blockId, label: d.blockTitle || d.blockId, selector: selFor("block", d.blockId), region, boardVersion: Number.isFinite(bv) && bv > 0 ? bv : undefined };
  }
  if (d.inlineBlockId) return { kind: "inline-block", id: d.inlineBlockId, label: d.blockTitle || d.inlineBlockId, selector: selFor("inline-block", d.inlineBlockId), region };
  if (d.filePath) return { kind: "file", id: d.filePath, label: d.filePath.split("/").pop() || d.filePath, selector: selFor("file", d.filePath), region };
  if (d.messageId) return { kind: "message", id: d.messageId, label: d.messageRole === "user" ? "User message" : "Assistant message", selector: selFor("message", d.messageId) };
  if (d.surface) return { kind: "surface", id: d.surface, label: d.surfaceLabel || d.surface, selector: selFor("surface", d.surface), region };
  return null;
}

function describeTarget(t: SpatialTarget): string {
  if (t.kind === "desktop") {
    const bits: string[] = [];
    if (t.title) bits.push(`"${t.title}"`);
    if (t.windowId) bits.push(`window_id=${t.windowId}`);
    if (t.rect?.length === 4 && t.rect[2] > 0 && t.rect[3] > 0) bits.push(`rect=${t.rect[0]},${t.rect[1]},${t.rect[2]}x${t.rect[3]}`);
    const path = typeof t.attachment?.path === "string" ? t.attachment.path : undefined;
    if (path) bits.push(`capture=\`${path}\``);
    return `Desktop window \`${t.app || t.label}\`${bits.length ? ` (${bits.join(", ")})` : ""}`;
  }
  const meta = [t.region, t.boardVersion ? `board v${t.boardVersion}` : null].filter(Boolean).join(", ");
  const tail = meta ? ` (${meta})` : "", title = t.label !== t.id ? ` ("${t.label}")` : "";
  if (t.kind === "block" || t.kind === "inline-block") return `${t.kind === "block" ? "Canvas block" : "Inline widget"} \`${t.id}\`${title}${tail}`;
  if (t.kind === "file") return `File \`${t.id}\`${tail}`;
  return t.kind === "message" ? `${t.label} (\`${t.id}\`)` : `${t.label} panel (\`${t.id}\`)${tail}`;
}

export function formatSpatialPrefix(targets: SpatialTarget[]): string {
  if (!targets.length) return "";
  return targets.length === 1
    ? `I'm pointing at ${describeTarget(targets[0])}.`
    : `I'm linking 1) ${describeTarget(targets[0])} and 2) ${describeTarget(targets[1])}.`;
}

const REF_MATCHERS: Array<[RegExp, (m: RegExpMatchArray) => ParsedSpatialRef]> = [
  [/^Desktop window `([^`]+)`(?:\s+\("([^"]+)"[^)]*\))?/, (m) => ({ kind: "desktop", id: m[1], label: m[2] ? `${m[1]} · ${m[2]}` : m[1] })],
  [/^Canvas block `([^`]+)`(?:\s+\("([^"]+)"\))?/, (m) => ({ kind: "block", id: m[1], label: m[2] || m[1] })],
  [/^Inline widget `([^`]+)`(?:\s+\("([^"]+)"\))?/, (m) => ({ kind: "inline-block", id: m[1], label: m[2] || m[1] })],
  [/^File `([^`]+)`/, (m) => ({ kind: "file", id: m[1], label: m[1].split("/").pop() || m[1] })],
  [/^(User|Assistant) message \(`([^`]+)`\)/, (m) => ({ kind: "message", id: m[2], label: `${m[1]} message` })],
  [/^(.+?) panel \(`([^`]+)`\)/, (m) => ({ kind: "surface", id: m[2], label: m[1] })],
];

function parseSingleRef(chunk: string): ParsedSpatialRef | null {
  for (const [re, toRef] of REF_MATCHERS) { const m = chunk.match(re); if (m) return toRef(m); }
  return null;
}

export function parseSpatialPrefix(text: string): { refs: ParsedSpatialRef[]; body: string } {
  const isPoint = text.startsWith("I'm pointing at "), isLink = !isPoint && text.startsWith("I'm linking 1) ");
  if (!isPoint && !isLink) return { refs: [], body: text };
  const sep = text.indexOf("\n\n"), head = (sep >= 0 ? text.slice(0, sep) : text).trim();
  if (!head.endsWith(".")) return { refs: [], body: text };
  const body = sep >= 0 ? text.slice(sep + 2) : "";
  const chunks = isPoint ? [head.slice(16, -1)] : head.slice(15, -1).split(" and 2) ");
  const refs = chunks.map(parseSingleRef);
  return chunks.length === (isPoint ? 1 : 2) && refs.every(Boolean) ? { refs: refs as ParsedSpatialRef[], body } : { refs: [], body: text };
}

export function focusSpatialTarget(target: ParsedSpatialRef & { selector?: string }): void {
  const store = useAppStore.getState(), selector = target.selector ?? selFor(target.kind, target.id);
  if (target.kind === "desktop") {
    store.openStageTab("computer");
    return;
  }
  if (target.kind === "block") {
    store.openStageTab("canvas");
    useAppStore.setState((s) => ({ selectedCanvasCardId: target.id, canvasFocusNonce: s.canvasFocusNonce + 1 }));
  } else if (target.kind === "file") store.openFileInInspector(target.id);
  else if (target.kind === "surface" && STAGES.has(target.id)) store.openStageTab(target.id as StageTabId);
  requestAnimationFrame(() => {
    const el = document.querySelector<HTMLElement>(selector);
    if (el && !document.querySelector("[data-canvas-drag-shield]")) el.scrollIntoView?.({ behavior: "smooth", block: "nearest", inline: "nearest" });
  });
}

function readRect(target: string | HTMLElement | null): Box | null {
  const el = typeof target === "string" ? document.querySelector<HTMLElement>(target) : target;
  if (!el) return null;
  const r = el.getBoundingClientRect();
  if (r.width <= 0 || r.height <= 0) return null;
  let { left, top, right, bottom } = r;
  if (typeof window !== "undefined" && window.innerWidth > 0 && window.innerHeight > 0) {
    left = Math.max(left, 2); top = Math.max(top, 2); right = Math.min(right, window.innerWidth - 2); bottom = Math.min(bottom, window.innerHeight - 2);
    for (let p = el.parentElement; p && p !== document.body; p = p.parentElement) {
      const st = window.getComputedStyle?.(p);
      if (st && /(auto|scroll|hidden|clip)/.test(`${st.overflowX} ${st.overflowY}`)) {
        const pr = p.getBoundingClientRect();
        if (pr.width > 0 && pr.height > 0) {
          left = Math.max(left, pr.left); top = Math.max(top, pr.top); right = Math.min(right, pr.right); bottom = Math.min(bottom, pr.bottom);
        }
      }
    }
  }
  const width = right - left, height = bottom - top;
  return width >= 6 && height >= 6 ? { left, top, right, bottom, width, height } : null;
}

// Edge-docked curved SVG beam so link lines never obscure card or message text.
function computeBeam(r1: Box, r2: Box): { x1: number; y1: number; x2: number; y2: number; d: string } {
  const c1x = r1.left + r1.width / 2, c1y = r1.top + r1.height / 2, c2x = r2.left + r2.width / 2, c2y = r2.top + r2.height / 2;
  if (r1.right + 8 < r2.left || r2.right + 8 < r1.left) {
    const lr = r1.right + 8 < r2.left, x1 = lr ? r1.right + 3 : r1.left - 3, x2 = lr ? r2.left - 3 : r2.right + 3;
    const y1 = clamp(c1y, r1.top + 16, r1.bottom - 16), y2 = clamp(c2y, r2.top + 16, r2.bottom - 16);
    const dx = Math.max(36, Math.abs(x2 - x1) * 0.44) * (lr ? 1 : -1);
    return { x1, y1, x2, y2, d: `M ${x1} ${y1} C ${x1 + dx} ${y1} ${x2 - dx} ${y2} ${x2} ${y2}` };
  }
  const gapY = r1.bottom <= r2.top ? r2.top - r1.bottom : r2.bottom <= r1.top ? r1.top - r2.bottom : -1;
  if (gapY >= 28) {
    const td = r1.bottom <= r2.top, x1 = clamp(c1x, r1.left + 16, r1.right - 16), x2 = clamp(c2x, r2.left + 16, r2.right - 16);
    const y1 = td ? r1.bottom + 3 : r1.top - 3, y2 = td ? r2.top - 3 : r2.bottom + 3, dy = Math.max(24, gapY * 0.45) * (td ? 1 : -1);
    return { x1, y1, x2, y2, d: `M ${x1} ${y1} C ${x1} ${y1 + dy} ${x2} ${y2 - dy} ${x2} ${y2}` };
  }
  const useLeft = Math.min(r1.left, r2.left) > 36;
  const x1 = useLeft ? r1.left - 3 : r1.right + 3, x2 = useLeft ? r2.left - 3 : r2.right + 3;
  const cx = useLeft ? Math.min(x1, x2) - 28 : Math.max(x1, x2) + 28;
  return { x1, y1: c1y, x2, y2: c2y, d: `M ${x1} ${c1y} Q ${cx} ${(c1y + c2y) / 2} ${x2} ${c2y}` };
}

function computeCursorBeam(from: Box, tx: number, ty: number) {
  const x1 = tx > from.right ? from.right + 3 : tx < from.left ? from.left - 3 : clamp(tx, from.left + 14, from.right - 14);
  const y1 = ty > from.bottom ? from.bottom + 3 : ty < from.top ? from.top - 3 : clamp(ty, from.top + 14, from.bottom - 14);
  const my = Math.min(y1, ty) - Math.min(48, Math.hypot(tx - (from.left + from.width / 2), ty - (from.top + from.height / 2)) * 0.16);
  return { x1, y1, x2: tx, y2: ty, d: `M ${x1} ${y1} Q ${(x1 + tx) / 2} ${my} ${tx} ${ty}` };
}

function Brackets({ rect, tone, badge, tag, dashed }: { rect: Box; tone: "cyan" | "violet"; badge?: string; tag?: string; dashed?: boolean }) {
  const isV = tone === "violet", border = isV ? "border-violet-400" : "border-cyan-400";
  const glow = isV
    ? "kageha-echo-pulse shadow-[0_0_26px_rgba(167,139,250,0.48),inset_0_0_16px_rgba(167,139,250,0.2)] border-violet-400/80"
    : dashed ? "border-dashed border-cyan-400/55 shadow-[0_0_14px_rgba(34,211,238,0.2)]"
      : "kageha-reticle-lock shadow-[0_0_20px_rgba(34,211,238,0.35),inset_0_0_12px_rgba(34,211,238,0.14)] border-cyan-400/65";
  return (
    <div data-spatial-bracket={tone} style={{ left: rect.left - 3, top: rect.top - 3, width: rect.width + 6, height: rect.height + 6 }}
      className={`pointer-events-none fixed rounded-xl border ${glow}`}>
      {CORNERS.map((pos) => <span key={pos} className={`pointer-events-none absolute h-3.5 w-3.5 ${border} ${pos}`} />)}
      {badge && (
        <span className={`absolute -top-2.5 -left-2 flex h-5 min-w-5 items-center gap-1 rounded-full border px-1.5 text-[10px] font-bold shadow-lg ${
          isV ? "border-violet-300/70 bg-violet-950/95 text-violet-200" : "border-cyan-300/70 bg-slate-950/95 text-cyan-200"
        }`}>{isV && <Sparkles size={10} />}{badge}</span>
      )}
      {tag && <span className="absolute -top-3 right-2 max-w-[200px] truncate rounded-full border border-cyan-300/60 bg-slate-950/95 px-2 py-0.5 text-[10px] font-medium text-cyan-100 shadow-lg">{tag}</span>}
    </div>
  );
}

function focusComposer(disarm = false) {
  const s = useAppStore.getState();
  if (disarm) s.setSpatialArmed(false);
  if (s.inspectorMode === "fullscreen") s.setInspectorMode("default");
  document.getElementById("composer-prompt")?.focus();
}

export function SpatialLayer() {
  const armed = useAppStore((s) => s.spatialArmed);
  const targets = useAppStore((s) => s.spatialTargets);
  const echo = useAppStore((s) => s.agentEcho);
  const [hover, setHover] = useState<HoverPreview | null>(null);
  const [drag, setDrag] = useState<DragTether | null>(null);
  const [rects, setRects] = useState<Array<Box | null>>([]);
  const [echoRect, setEchoRect] = useState<Box | null>(null);
  const [capturingDesktop, setCapturingDesktop] = useState(false);
  const capRef = useRef<{ sid: string | null; seq: number }>({ sid: null, seq: 0 });
  const swallowRef = useRef<{ target: EventTarget | null; until: number } | null>(null);
  const gestureRef = useRef<{ id: number; x: number; y: number; moved: boolean; type: string; origin: SpatialTarget | null; dragging: boolean } | null>(null);
  const activeSessionId = useAppStore((s) => s.activeSessionId);

  const cancelCapture = () => {
    const sid = capRef.current.sid;
    if (!sid) return;
    capRef.current = { sid: null, seq: capRef.current.seq + 1 };
    void api.captureDesktopPoint(sid, { cancel: true }).catch(() => {});
  };
  useEffect(() => {
    if (armed) document.body.dataset.spatialArmed = "";
    else { delete document.body.dataset.spatialArmed; setHover(null); cancelCapture(); }
    return () => { delete document.body.dataset.spatialArmed; };
  }, [armed]);
  useEffect(() => { if (capRef.current.sid && capRef.current.sid !== activeSessionId) cancelCapture(); }, [activeSessionId]);
  useEffect(() => cancelCapture, []);

  useEffect(() => {
    if (!targets.length) { setRects([]); return; }
    let raf = 0;
    const eq = (a: Box | null, b: Box | null) =>
      a === b || Boolean(a && b && Math.abs(a.left - b.left) < 0.5 && Math.abs(a.top - b.top) < 0.5 && Math.abs(a.width - b.width) < 0.5 && Math.abs(a.height - b.height) < 0.5);
    const sync = () => {
      raf = 0;
      const next = targets.map((t) => readRect(t.selector));
      setRects((prev) => (prev.length === next.length && prev.every((p, i) => eq(p, next[i])) ? prev : next));
    };
    const schedule = () => { if (!raf) raf = requestAnimationFrame(sync); };
    sync();
    const unsub = useAppStore.subscribe(schedule);
    const unlisten = listen([[window, "scroll", schedule, true], [window, "resize", schedule], [window, "pointerup", schedule, true]]);
    return () => { unsub(); unlisten(); if (raf) cancelAnimationFrame(raf); };
  }, [targets]);

  // Agent Echo: highlight live agent focus target in violet for 1400ms (never fires on replay or manual clicks).
  useEffect(() => {
    if (!echo) { setEchoRect(null); return; }
    let cancelled = false, tries = 0, raf = 0, timer = 0;
    const locate = () => {
      if (cancelled) return;
      const el = document.querySelector<HTMLElement>(echo.selector), box = readRect(el);
      if (el && box) {
        if (!document.querySelector("[data-canvas-drag-shield]")) el.scrollIntoView?.({ block: "nearest", inline: "nearest" });
        setEchoRect(readRect(el) ?? box);
        timer = window.setTimeout(() => { if (!cancelled) setEchoRect(null); }, 1400);
      } else if (++tries < 12) raf = requestAnimationFrame(locate);
    };
    locate();
    return () => { cancelled = true; if (raf) cancelAnimationFrame(raf); if (timer) window.clearTimeout(timer); };
  }, [echo]);

  // Armed Point/Link + desktop Alt+Click / Alt+Drag capture (mutually exclusive with Sketch & Drag).
  useEffect(() => {
    const blocked = () => Boolean(document.querySelector("[data-canvas-drag-shield],[data-canvas-sketch-layer]"));
    const swallow = (e: PointerEvent) => {
      swallowRef.current = { target: e.target, until: performance.now() + 350 };
      e.preventDefault(); e.stopPropagation();
    };
    const onPointerDown = (e: PointerEvent) => {
      if (!e.isPrimary || (e.pointerType === "mouse" && e.button !== 0) || blocked()) return;
      const { spatialArmed } = useAppStore.getState();
      if (!spatialArmed && !(e.altKey && e.pointerType === "mouse")) return;
      if ((e.target as Element | null)?.closest?.("[data-spatial-control]")) return;
      if (!spatialArmed && (e.target as HTMLElement | null)?.closest?.("input,textarea,select,[contenteditable]")) return;
      gestureRef.current = { id: e.pointerId, x: e.clientX, y: e.clientY, moved: false, type: e.pointerType, origin: e.pointerType !== "touch" ? resolveAnchor(e.clientX, e.clientY, e.target) : null, dragging: false };
      if (e.pointerType !== "touch") { e.preventDefault(); e.stopPropagation(); }
    };
    const onPointerMove = (e: PointerEvent) => {
      const g = gestureRef.current;
      if (g && g.id === e.pointerId) {
        const dist = Math.hypot(e.clientX - g.x, e.clientY - g.y);
        if (g.type === "touch") { if (dist > 7) g.moved = true; return; }
        if (dist > 10 && g.origin) {
          g.moved = true; g.dragging = true;
          const from = readRect(g.origin.selector), hit = resolveAnchor(e.clientX, e.clientY, e.target);
          const hr = hit && hit.selector !== g.origin.selector ? readRect(hit.selector) : null;
          setDrag(from ? { from, origin: g.origin, x: e.clientX, y: e.clientY, hover: hit && hr ? { rect: hr, target: hit } : null } : null);
          return;
        }
      }
      if (useAppStore.getState().spatialArmed && e.pointerType === "mouse" && !blocked()) {
        const hit = resolveAnchor(e.clientX, e.clientY, e.target), r = hit ? readRect(hit.selector) : null;
        setHover(hit && r ? { rect: r, target: hit } : null);
      }
    };
    const onPointerUp = (e: PointerEvent) => {
      const g = gestureRef.current;
      if (!g || g.id !== e.pointerId) return;
      gestureRef.current = null; setDrag(null);
      if (blocked()) return;
      if (g.dragging && g.origin) {
        swallow(e);
        const end = resolveAnchor(e.clientX, e.clientY, e.target);
        if (end && end.selector !== g.origin.selector) { useAppStore.getState().setSpatialTargets([g.origin, end]); focusComposer(); }
        return;
      }
      if (g.moved) return;
      const hit = resolveAnchor(e.clientX, e.clientY, e.target);
      if (!hit) return;
      swallow(e);
      const s = useAppStore.getState(), idx = s.spatialTargets.findIndex((t) => t.selector === hit.selector);
      if (idx >= 0) s.removeSpatialTarget(idx);
      else { s.addSpatialTarget(hit); if (useAppStore.getState().spatialTargets.length >= 2) focusComposer(); }
    };
    const onCancel = () => { gestureRef.current = null; setDrag(null); };
    const onClickCapture = (e: MouseEvent) => {
      if ((e.target as Element | null)?.closest?.("[data-spatial-control]")) return;
      const sw = swallowRef.current;
      const same = Boolean(sw && performance.now() < sw.until && (e.target === sw.target || (e.target instanceof Node && sw.target instanceof Node && (e.target.contains(sw.target) || sw.target.contains(e.target)))));
      if (same) swallowRef.current = null;
      if (useAppStore.getState().spatialArmed || same) { e.preventDefault(); e.stopPropagation(); }
    };
    return listen([
      [window, "pointerdown", onPointerDown as EventListener, true], [window, "pointermove", onPointerMove as EventListener, true],
      [window, "pointerup", onPointerUp as EventListener, true], [window, "pointercancel", onCancel, true], [window, "click", onClickCapture as EventListener, true],
    ]);
  }, []);

  const r1 = rects[0], r2 = rects[1];
  const beam = drag ? (drag.hover ? computeBeam(drag.from, drag.hover.rect) : computeCursorBeam(drag.from, drag.x, drag.y)) : (r1 && r2 ? computeBeam(r1, r2) : null);
  if (!armed && !targets.length && !echoRect && !drag) return null;

  const hoverTag = hover ? (targets.some((t) => t.selector === hover.target.selector) ? `✕ Remove ${hover.target.label}` : targets.length === 1 ? `Link → ${hover.target.label}` : `+ ${hover.target.label}`) : undefined;

  const triggerDesktopCapture = async () => {
    if (capturingDesktop) return;
    const store = useAppStore.getState(), sid = store.activeSessionId;
    if (!sid) { store.pushToast({ title: "Open a thread first", body: "Start or select a chat thread before pointing at a desktop window.", tone: "info" }); return; }
    const seq = ++capRef.current.seq, authGen = getAuthGeneration();
    capRef.current.sid = sid;
    setCapturingDesktop(true);
    try {
      const res = await api.captureDesktopPoint(sid), cur = useAppStore.getState();
      if (seq !== capRef.current.seq || getAuthGeneration() !== authGen || cur.activeSessionId !== sid || !cur.spatialArmed || res.cancelled || !res.capture) return;
      const cap = res.capture, attPath = typeof cap.attachment?.path === "string" ? cap.attachment.path : undefined;
      const shortTitle = cap.title ? (cap.title.length > 26 ? `${cap.title.slice(0, 26)}…` : cap.title) : "";
      cur.addSpatialTarget({
        kind: "desktop", id: cap.id, label: shortTitle ? `${cap.app} · ${shortTitle}` : cap.app,
        selector: selFor("desktop", cap.id), windowId: cap.window_id || undefined, app: cap.app, title: cap.title || undefined,
        rect: cap.rect, previewUrl: (attPath ? resolveSessionAssetUrl(attPath, sid) : null) ?? cap.preview_url ?? undefined,
        attachment: cap.attachment || undefined,
      });
      if (cap.attachment && typeof cap.attachment === "object") {
        cur.updateComposerDraft(sid, (d) => ({
          ...d,
          attachments: d.attachments.length >= 8 || d.attachments.some((a) => a.path && a.path === attPath) ? d.attachments : [...d.attachments, cap.attachment as never],
        }));
      }
      focusComposer(true);
    } catch (err) {
      if (seq === capRef.current.seq) useAppStore.getState().pushToast({ title: "Desktop Point unavailable", body: err instanceof Error ? err.message : "Could not capture desktop region", tone: "error" });
    } finally {
      if (capRef.current.sid === sid) capRef.current.sid = null;
      setCapturingDesktop(false);
    }
  };

  return createPortal(
    <div data-spatial-layer="" className="pointer-events-none fixed inset-0 z-[90]">
      {armed && !drag && hover && <Brackets rect={hover.rect} tone="cyan" tag={hoverTag} dashed />}
      {drag && <Brackets rect={drag.from} tone="cyan" badge="1" />}
      {drag?.hover && <Brackets rect={drag.hover.rect} tone="cyan" badge="2" tag={`Drop to Link → ${drag.hover.target.label}`} dashed />}
      {!drag && rects.map((r, i) => r && <Brackets key={targets[i]?.selector ?? i} rect={r} tone="cyan" badge={String(i + 1)} />)}
      {echoRect && <Brackets rect={echoRect} tone="violet" badge="Kageha" />}
      {beam && (
        <svg data-testid="spatial-link-beam" className="pointer-events-none fixed inset-0 h-full w-full overflow-visible">
          <defs>
            <marker id="kageha-beam-arrow" viewBox="0 0 10 10" refX="7" refY="5" markerWidth="6" markerHeight="6" orient="auto">
              <path d="M 1 1.5 L 8.5 5 L 1 8.5 z" fill="#67e8f9" />
            </marker>
          </defs>
          <path d={beam.d} fill="none" stroke="rgba(34,211,238,0.26)" strokeWidth={7} strokeLinecap="round" />
          <path d={beam.d} fill="none" stroke="#22d3ee" strokeWidth={2} strokeDasharray="8 6" strokeLinecap="round" markerEnd="url(#kageha-beam-arrow)" className="kageha-beam-flow" />
          <circle cx={beam.x1} cy={beam.y1} r={4} fill="#083344" stroke="#67e8f9" strokeWidth={2} />
        </svg>
      )}
      {armed && (
        <div data-spatial-control="" role="status"
          className="pointer-events-auto fixed top-12 left-1/2 z-[95] flex -translate-x-1/2 items-center gap-2 rounded-full border border-cyan-400/50 bg-slate-950/92 px-3.5 py-1.5 text-xs text-sky-100 shadow-2xl backdrop-blur-md">
          <Crosshair size={13} className="text-cyan-300" />
          <span>{capturingDesktop ? "Click a window or drag to lasso on desktop (Esc to cancel)…" : targets.length === 0 ? "Click to Point, or drag A → B to Link" : "1 locked — click a 2nd to Link, or Done"}</span>
          <button
            type="button"
            disabled={capturingDesktop}
            onClick={() => void triggerDesktopCapture()}
            className="inline-flex items-center gap-1 rounded-full border border-cyan-400/40 bg-cyan-500/15 px-2.5 py-0.5 font-medium text-cyan-100 hover:bg-cyan-500/25 disabled:opacity-60"
            title="Point at or lasso any window on your OS desktop"
          >
            {capturingDesktop ? <Loader2 size={11} className="animate-spin" /> : <Monitor size={11} />}
            <span>Desktop</span>
          </button>
          <button type="button" onClick={() => focusComposer(true)} className="rounded-full bg-cyan-400/20 px-2.5 py-0.5 font-medium text-cyan-200 hover:bg-cyan-400/30">Done</button>
          <button type="button" aria-label="Cancel point mode" onClick={() => useAppStore.getState().setSpatialArmed(false)} className="rounded-full p-0.5 text-slate-400 hover:text-white"><X size={13} /></button>
        </div>
      )}
    </div>,
    document.body,
  );
}
