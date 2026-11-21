import { Fragment, useEffect, useRef, useState, type CSSProperties } from "react";
import { api } from "../../lib/api";
import type { CanvasBoard as Board, CanvasCard } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { CanvasBlockContent } from "./CanvasBlockRenderer";
import { ASPECTS, blockToneClass, CanvasBlockHeader, sortBlocksByPriority } from "./canvasShared";

const BENTO_SPANS: Record<string, string> = {
  xs: "@min-[380px]:col-span-1",
  sm: "@min-[380px]:col-span-1 @min-[541px]:col-span-2",
  md: "@min-[380px]:col-span-2 @min-[541px]:col-span-2",
  lg: "@min-[380px]:col-span-2 @min-[541px]:col-span-3",
  xl: "@min-[380px]:col-span-2 @min-[541px]:col-span-4",
  full: "col-span-full",
};
const GAP_CLS: Record<string, string> = { lg: "gap-4", sm: "gap-2" };
const WIDE_TYPES = new Set(["html", "svg", "chart", "table", "controls"]);

interface BoardProps { sessionId: string; board: Board; focus: string | null; changed: string[] }

export function CanvasInspector() {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const version = useAppStore((s) => s.artifactVersion);
  const focus = useAppStore((s) => s.selectedCanvasCardId);
  const focusNonce = useAppStore((s) => s.canvasFocusNonce);
  const changed = useAppStore((s) => s.changedCanvasCardIds);
  const [board, setBoard] = useState<Board | null>();
  const [error, setError] = useState<string>();
  const container = useRef<HTMLElement>(null);

  useEffect(() => {
    if (!sessionId) return;
    let current = true;
    void api.getSessionCanvas(sessionId)
      .then(({ canvas_cards }) => {
        if (!current) return;
        setBoard(Array.isArray(canvas_cards) ? { version: 0, blocks: canvas_cards } : canvas_cards);
        setError(undefined);
      })
      .catch((reason: unknown) => {
        if (current) setError(reason instanceof Error ? reason.message : "Could not load Canvas.");
      });
    return () => { current = false; };
  }, [sessionId, version]);

  useEffect(() => {
    if (!focus) return;
    const el = Array.from(container.current?.querySelectorAll<HTMLElement>("[data-block-id]") ?? []).find((b) => b.dataset.blockId === focus);
    el?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    el?.animate?.([{ backgroundColor: "var(--accent-soft)" }, { backgroundColor: "transparent" }], { duration: 900 });
  }, [board, focus, focusNonce, version]);

  const mode = board?.layout?.mode;
  const boardProps: BoardProps | null = sessionId && board?.blocks.length ? { sessionId, board, focus, changed } : null;
  const isStage = mode === "stage" && Boolean(boardProps);

  return (
    <section ref={container} aria-label="Session Canvas" className={`@container flex h-full flex-col ${isStage ? "overflow-hidden" : "overflow-auto p-3"}`}>
      {error && <p role="alert" className={isStage ? "px-3 pt-2 text-xs text-[var(--danger)]" : "mb-3 text-xs text-[var(--danger)]"}>{error}</p>}
      {boardProps ? (
        isStage ? <StageBoard {...boardProps} />
          : (mode === "grid" || mode === "freeform") ? <ExplicitGridBoard {...boardProps} />
          : <BentoBoard {...boardProps} />
      ) : (
        <p className="p-4 text-sm text-[var(--text-secondary)]">
          {!sessionId ? "Open a session to view its Canvas." : board === undefined ? (error ? "" : "Loading Canvas…") : "Canvas is empty."}
        </p>
      )}
    </section>
  );
}

function CardShell({ block, sessionId, board, focus, changed, className = "", style }: BoardProps & { block: CanvasCard; className?: string; style?: CSSProperties }) {
  const selected = block.id === focus;
  const isChanged = changed.includes(block.id);
  return (
    <article
      data-block-id={block.id}
      data-group={block.group}
      data-changed={isChanged || undefined}
      style={style}
      className={`@container min-w-0 scroll-m-3 rounded-xl border text-sm wrap-break-word ${
        board.layout?.density === "compact" ? "p-2.5" : "p-4"
      } ${ASPECTS[block.aspect ?? ""] ?? ""} ${blockToneClass(block, "bg-[var(--surface)]")} ${
        selected ? "ring-2 ring-[var(--accent)]" : isChanged ? "border-[var(--accent-ring)]" : ""
      } ${block.emphasis === "subtle" ? "text-[var(--text-secondary)]" : ""} ${className}`}
    >
      <CanvasBlockHeader block={block} />
      <CanvasBlockContent block={block} sessionId={sessionId} version={board.version} />
    </article>
  );
}

function BentoBoard(props: BoardProps) {
  const { board } = props;
  const stack = board.layout?.mode === "stack";
  const groups = new Map<string, CanvasCard[]>();
  for (const block of sortBlocksByPriority(board.blocks)) {
    const name = block.group ?? "";
    const list = groups.get(name);
    if (list) list.push(block); else groups.set(name, [block]);
  }
  return (
    <div className={`grid grid-cols-1 items-start ${stack ? "" : "@min-[380px]:grid-cols-2 @min-[541px]:grid-cols-4"} ${GAP_CLS[board.layout?.gap ?? ""] ?? "gap-3"}`}>
      {[...groups].map(([name, group]) => (
        <Fragment key={name}>
          {name && <h3 className="col-span-full mt-2 text-xs font-semibold text-[var(--text-secondary)]">{name}</h3>}
          {group.map((block) => {
            const wide = block.emphasis === "hero" || WIDE_TYPES.has(block.type ?? "");
            const span = wide && (!block.size || block.size === "md")
              ? BENTO_SPANS.full
              : (BENTO_SPANS[block.size ?? ""] ?? (wide ? BENTO_SPANS.full : BENTO_SPANS.md));
            return <CardShell key={block.id} {...props} block={block} className={stack ? "" : span} />;
          })}
        </Fragment>
      ))}
    </div>
  );
}

function ExplicitGridBoard(props: BoardProps) {
  return (
    <div data-canvas-mode="grid" className={`grid grid-cols-1 items-start @min-[480px]:grid-cols-12 ${GAP_CLS[props.board.layout?.gap ?? ""] ?? "gap-3"}`}>
      {sortBlocksByPriority(props.board.blocks).map((block) => {
        const p = block.placement;
        const cssVars: Record<string, string> = {};
        if (p?.col || p?.colSpan) cssVars["--canvas-col"] = p.col ? `${p.col} / span ${p.colSpan ?? 6}` : `span ${p.colSpan ?? 6}`;
        if (p?.row || p?.rowSpan) cssVars["--canvas-row"] = p.rowSpan ? `${p.row ?? "auto"} / span ${p.rowSpan}` : `${p.row}`;
        const cls = [
          p?.col || p?.colSpan ? "@min-[480px]:[grid-column:var(--canvas-col)]" : "@min-[480px]:col-span-6",
          p?.row || p?.rowSpan ? "@min-[480px]:[grid-row:var(--canvas-row)]" : "",
        ].filter(Boolean).join(" ");
        return <CardShell key={block.id} {...props} block={block} className={cls} style={cssVars as CSSProperties} />;
      })}
    </div>
  );
}

function StageBoard({ sessionId, board, focus, changed }: BoardProps) {
  const primary = board.blocks.find((b) => b.emphasis === "hero") ?? board.blocks[0];
  if (!primary) return null;
  return (
    <div data-canvas-mode="stage" className="min-h-0 flex-1 overflow-auto bg-[var(--bg)]">
      {[primary, ...board.blocks.filter((b) => b.id !== primary.id)].map((block) => (
        <div
          key={block.id}
          data-block-id={block.id}
          data-changed={changed.includes(block.id) || undefined}
          className={`min-w-0 scroll-m-3 ${block.id === focus ? "ring-2 ring-inset ring-[var(--accent)]" : changed.includes(block.id) ? "ring-1 ring-inset ring-[var(--accent-ring)]" : ""} ${block === primary ? "flex h-full min-h-80 flex-col" : "p-3"}`}
        >
          <CanvasBlockContent block={block} sessionId={sessionId} version={board.version} fullBleed={block === primary} />
        </div>
      ))}
    </div>
  );
}
