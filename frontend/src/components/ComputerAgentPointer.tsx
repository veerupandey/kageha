import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { RefObject } from "react";
import type { ComputerPointerEvent, ComputerPointerPoint } from "../api/types";

type Preview = HTMLImageElement | HTMLCanvasElement;
const arrow = "polygon(0 0, 100% 63%, 56% 67%, 74% 94%, 57% 100%, 40% 74%, 17% 98%)";

export function previewContentRect(media: Preview, fallback: { width: number; height: number }) {
  const rect = media.getBoundingClientRect();
  const width = media instanceof HTMLImageElement ? media.naturalWidth : media.width;
  const height = media instanceof HTMLImageElement ? media.naturalHeight : media.height;
  const nativeWidth = Math.max(1, width || fallback.width);
  const nativeHeight = Math.max(1, height || fallback.height);
  const scale = Math.min(rect.width / nativeWidth, rect.height / nativeHeight);
  const displayWidth = nativeWidth * scale;
  const displayHeight = nativeHeight * scale;
  return {
    left: rect.left + (rect.width - displayWidth) / 2,
    top: rect.top + (rect.height - displayHeight) / 2,
    width: displayWidth,
    height: displayHeight,
  };
}

function position(point: ComputerPointerPoint) {
  return { left: `${point.x * 100}%`, top: `${point.y * 100}%` };
}

export function ComputerAgentPointer({
  stage, preview, events, visible,
}: {
  stage: RefObject<HTMLDivElement | null>;
  preview: RefObject<Preview | null>;
  events: ComputerPointerEvent[];
  visible: boolean;
}) {
  const marker = useRef<HTMLDivElement>(null);
  const ripple = useRef<HTMLSpanElement>(null);
  const [rect, setRect] = useState<ReturnType<typeof previewContentRect> | null>(null);
  const [trail, setTrail] = useState<ComputerPointerPoint[]>([]);
  const playback = useRef({
    queue: [] as ComputerPointerEvent[],
    sequence: 0,
    current: null as ComputerPointerPoint | null,
    generation: 0,
    running: false,
    dragging: false,
  });

  useLayoutEffect(() => {
    if (!visible) return;
    const media = preview.current;
    const container = stage.current;
    if (!media || !container) return;
    const measure = () => {
      const content = previewContentRect(media, { width: 0, height: 0 });
      const stageRect = container.getBoundingClientRect();
      setRect({ ...content, left: content.left - stageRect.left, top: content.top - stageRect.top });
    };
    measure();
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(measure) : null;
    observer?.observe(container);
    observer?.observe(media);
    media.addEventListener("load", measure);
    window.addEventListener("resize", measure);
    return () => {
      observer?.disconnect();
      media.removeEventListener("load", measure);
      window.removeEventListener("resize", measure);
    };
  }, [preview, stage, visible]);

  useEffect(() => {
    const state = playback.current;
    const nodes = [marker.current, ripple.current];
    return () => {
      state.generation++;
      state.queue.length = 0;
      state.sequence = 0;
      state.running = false;
      state.dragging = false;
      state.current = null;
      nodes.forEach(node => node?.getAnimations?.().forEach(animation => animation.cancel()));
      if (nodes[0]) nodes[0].hidden = true;
    };
  }, []);

  useEffect(() => {
    const cursor = marker.current;
    if (!cursor || !visible) return;
    const state = playback.current;
    for (const event of events) {
      if (event.sequence <= state.sequence || event.points.length === 0) continue;
      state.sequence = event.sequence;
      state.queue.push(event);
    }
    if (state.running || state.queue.length === 0) return;
    state.running = true;
    const generation = state.generation;
    const reducedMotion = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    const place = (point: ComputerPointerPoint) => {
      Object.assign(cursor.style, position(point));
      state.current = point;
    };
    const travel = async (points: ComputerPointerPoint[], duration: number) => {
      const end = points[points.length - 1];
      if (!end || state.generation !== generation) return;
      const start = state.current;
      if (start && !reducedMotion && typeof cursor.animate === "function"
        && points.some(point => point.x !== start.x || point.y !== start.y)) {
        const animation = cursor.animate([start, ...points].map(position), { duration, easing: "linear" });
        try { await animation.finished; } catch { /* The preview changed. */ }
        if (state.generation !== generation) return;
      }
      place(end);
    };
    const setDragging = (dragging: boolean) => {
      state.dragging = dragging;
      cursor.dataset.dragging = String(dragging);
    };
    const play = async () => {
      while (state.generation === generation && state.queue.length > 0) {
        const event = state.queue.shift()!;
        if (!state.current) place(event.points[0]);
        cursor.hidden = false;
        cursor.dataset.action = event.kind;
        if (event.kind === "drag") {
          setTrail([]);
          setDragging(false);
          await travel([event.points[0]], 130);
          if (state.generation !== generation) return;
          setDragging(true);
          setTrail(event.points);
          await travel(event.points.slice(1), Math.min(850, 160 * event.points.length));
        } else {
          const dragging = event.kind === "drag_move" || (event.kind === "drag_end" && state.dragging);
          if (dragging && state.current) setTrail([state.current, ...event.points]);
          else if (event.kind !== "drag_end") setTrail([]);
          setDragging(dragging);
          await travel(event.points, state.queue.length > 4 ? 75 : 150);
        }
        if (state.generation !== generation) return;
        setDragging(event.kind === "drag_start" || event.kind === "drag_move");
        if (event.kind === "click") {
          const pulse = ripple.current?.animate?.(
            [{ scale: 0.5, opacity: 1 }, { scale: reducedMotion ? 1 : 2.4, opacity: 0 }],
            { duration: 175, iterations: event.clicks ?? 1 },
          );
          try { await pulse?.finished; } catch { /* The preview changed. */ }
        }
      }
      if (state.generation === generation) state.running = false;
    };
    void play();
  }, [events, visible]);

  return (
    <div aria-hidden="true" hidden={!visible} className="pointer-events-none absolute z-[4]" style={rect ?? { width: 0, height: 0 }}>
      {rect && trail.slice(1).map((point, index) => {
        const from = trail[index];
        const dx = (point.x - from.x) * rect.width;
        const dy = (point.y - from.y) * rect.height;
        return <span key={index} data-testid="agent-drag-segment" className="absolute h-px origin-left bg-emerald-200/80 shadow-[0_0_1px_1px_#10251d]" style={{
          ...position(from), width: Math.hypot(dx, dy), transform: `rotate(${Math.atan2(dy, dx)}rad)`,
        }} />;
      })}
      <div ref={marker} data-testid="agent-pointer" hidden className="group absolute">
        <span ref={ripple} className="absolute -left-2 -top-2 size-4 rounded-full border-2 border-emerald-200 opacity-0" />
        <span className="absolute left-0 top-0 h-[22px] w-[18px] bg-slate-950" style={{ clipPath: arrow }}>
          <span className="absolute inset-[2px] bg-emerald-300 group-data-[dragging=true]:bg-white" style={{ clipPath: arrow }} />
        </span>
        <span className="absolute left-[16px] top-[16px] rounded bg-slate-950/90 px-1 py-px text-[10px] leading-tight text-emerald-100">
          Agent
        </span>
      </div>
    </div>
  );
}
