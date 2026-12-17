import { Fragment, useCallback, useEffect, useRef, useState, type CSSProperties } from "react";
import { api } from "../../lib/api";
import type { CanvasBoard as Board, CanvasCard, CanvasHistory } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { BranchCompare } from "./BranchCompare";
import { CanvasBlockContent } from "./CanvasBlockRenderer";
import { ASPECTS, blockToneClass, CanvasBlockHeader, sortBlocksByPriority, type SurfaceActionHandler } from "./canvasShared";
import { RevisionScrubber } from "./RevisionScrubber";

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

interface BoardProps { sessionId: string; board: Board; focus: string | null; changed: string[]; onSurfaceAction?: SurfaceActionHandler; onSelectBlock?: (id: string) => void }

function isInteractiveTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  return Boolean(target.closest("button, a, input, textarea, select, label, summary, iframe, [role='button'], [contenteditable='true']"));
}

export function SurfaceBoard({ sessionId, board, onSurfaceAction }: { sessionId: string; board: Board; onSurfaceAction?: SurfaceActionHandler }) {
  if (!board?.blocks?.length) return null;
  const props: BoardProps = { sessionId, board, focus: null, changed: [], onSurfaceAction };
  const mode = board.layout?.mode;
  return mode === "stage" ? <StageBoard {...props} />
    : (mode === "grid" || mode === "freeform") ? <ExplicitGridBoard {...props} />
    : <BentoBoard {...props} />;
}

export function CanvasInspector() {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const version = useAppStore((s) => s.artifactVersion);
  const focus = useAppStore((s) => s.selectedCanvasCardId);
  const focusNonce = useAppStore((s) => s.canvasFocusNonce);
  const changed = useAppStore((s) => s.changedCanvasCardIds);
  const [board, setBoard] = useState<Board | null>();
  const [history, setHistory] = useState<CanvasHistory | null>(null);
  const [previewRev, setPreviewRev] = useState<number | null>(null);
  const [previewState, setPreviewState] = useState<{ rev: number; board: Board | null; error?: string } | null>(null);
  const previewBoard = previewRev !== null && previewState?.rev === previewRev ? previewState.board : null;
  const previewError = previewRev !== null && previewState?.rev === previewRev ? previewState.error : undefined;
  const [compareOpen, setCompareOpen] = useState(false);
  const autoWidenedRef = useRef(false);
  const [error, setError] = useState<string>();
  const container = useRef<HTMLElement>(null);

  const setCompareWithLayout = useCallback((open: boolean) => {
    setCompareOpen(open);
    const store = useAppStore.getState();
    if (open) {
      if (store.inspectorMode === "default") {
        autoWidenedRef.current = true;
        store.setInspectorMode("wide");
      }
    } else if (autoWidenedRef.current) {
      autoWidenedRef.current = false;
      if (store.inspectorMode === "wide") store.setInspectorMode("default");
    }
  }, []);

  const prevSessionRef = useRef<string | null>(sessionId);
  useEffect(() => {
    const sessionChanged = prevSessionRef.current !== sessionId;
    prevSessionRef.current = sessionId;
    if (!sessionId) {
      setBoard(undefined);
      setHistory(null);
      setError(undefined);
      setPreviewRev(null);
      setPreviewState(null);
      setCompareOpen(false);
      return;
    }
    let current = true;
    if (sessionChanged) {
      setBoard(undefined);
      setHistory(null);
      setError(undefined);
      setCompareOpen(false);
    }
    setPreviewRev(null);
    setPreviewState(null);
    void api.getSessionCanvas(sessionId)
      .then(({ canvas_cards }) => {
        if (!current) return;
        setBoard(Array.isArray(canvas_cards) ? { version: 0, blocks: canvas_cards } : canvas_cards);
        setError(undefined);
      })
      .catch((reason: unknown) => {
        if (current) setError(reason instanceof Error ? reason.message : "Could not load Canvas.");
      });
    if (typeof api.getCanvasHistory === "function") {
      void api.getCanvasHistory(sessionId).then((h) => { if (current) setHistory(h); }).catch(() => {});
    }
    return () => { current = false; };
  }, [sessionId, version]);

  useEffect(() => {
    if (!sessionId || previewRev === null) { setPreviewState(null); return; }
    let active = true;
    void api.getCanvasRevision(sessionId, previewRev)
      .then((res) => { if (active) setPreviewState({ rev: previewRev, board: res.board }); })
      .catch((reason: unknown) => {
        if (active) setPreviewState({ rev: previewRev, board: null, error: reason instanceof Error ? reason.message : "Could not load revision." });
      });
    return () => { active = false; };
  }, [sessionId, previewRev]);

  const displayedBoard = previewRev !== null && previewBoard ? previewBoard : board;

  useEffect(() => {
    if (!focus) return;
    const el = Array.from(container.current?.querySelectorAll<HTMLElement>("[data-block-id]") ?? []).find((b) => b.dataset.blockId === focus);
    el?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    el?.animate?.([{ backgroundColor: "var(--accent-soft)" }, { backgroundColor: "transparent" }], { duration: 900 });
  }, [displayedBoard, focus, focusNonce, version]);

  const mode = displayedBoard?.layout?.mode;
  const handleSelectBlock = (id: string) => {
    useAppStore.setState((s) => ({
      selectedCanvasCardId: s.selectedCanvasCardId === id ? null : id,
      canvasFocusNonce: s.canvasFocusNonce + 1,
    }));
  };
  const boardProps: BoardProps | null = sessionId && displayedBoard?.blocks.length ? { sessionId, board: displayedBoard, focus, changed, onSelectBlock: handleSelectBlock } : null;
  const isStage = mode === "stage" && Boolean(boardProps);
  const bumpCanvas = () => useAppStore.setState((s) => ({ artifactVersion: s.artifactVersion + 1 }));

  const handleRestoreRev = async (rev: number) => {
    if (!sessionId) return;
    await api.restoreCanvas(sessionId, { revision: rev });
    setPreviewRev(null);
    setPreviewState(null);
    bumpCanvas();
  };

  const handleSwitchBranch = async (branchId: string) => {
    if (!sessionId) return;
    await api.restoreCanvas(sessionId, { branch: branchId, promote: false });
    setPreviewRev(null);
    bumpCanvas();
  };

  const handlePromoteBranch = async (branchId: string) => {
    if (!sessionId) return;
    await api.restoreCanvas(sessionId, { branch: branchId, promote: true });
    setCompareWithLayout(false);
    setPreviewRev(null);
    bumpCanvas();
  };

  const handleForkBranch = async () => {
    if (!sessionId) return;
    const count = (history?.branches.length ?? 1) + 1;
    const name = `option-${count}`;
    await api.branchCanvas(sessionId, { name, from_revision: previewRev ?? undefined, switch: true });
    setPreviewRev(null);
    bumpCanvas();
  };

  const handlePinAsApp = async () => {
    if (!sessionId) return;
    await api.pinCanvasAsApp({ session_id: sessionId, title: board?.title });
    if (typeof api.getWorkInbox === "function") {
      void api.getWorkInbox().then((next) => useAppStore.setState({ workInbox: next })).catch(() => {});
    }
  };

  const previewLoading = previewRev !== null && previewState?.rev !== previewRev;
  return (
    <section ref={container} aria-label="Session Canvas" className="@container flex h-full flex-col overflow-hidden">
      {sessionId && board && board.blocks.length > 0 && history && (
        <RevisionScrubber
          history={history}
          previewRev={previewRev}
          restoreDisabled={previewLoading || Boolean(previewError)}
          compareOpen={compareOpen}
          onPreviewRev={setPreviewRev}
          onRestoreRev={handleRestoreRev}
          onSwitchBranch={handleSwitchBranch}
          onForkBranch={handleForkBranch}
          onToggleCompare={() => setCompareWithLayout(!compareOpen)}
          onPinAsApp={handlePinAsApp}
        />
      )}
      {compareOpen && sessionId && history && history.branches.length > 1 ? (
        <BranchCompare
          sessionId={sessionId}
          branches={history.branches}
          onPromote={handlePromoteBranch}
          onClose={() => setCompareWithLayout(false)}
        />
      ) : (
        <div className={`flex min-h-0 flex-1 flex-col ${isStage ? "overflow-hidden" : "overflow-auto p-3"}`}>
          {(previewError ?? error) && <p role="alert" className={isStage ? "px-3 pt-2 text-xs text-[var(--danger)]" : "mb-3 text-xs text-[var(--danger)]"}>{previewError ?? error}</p>}
          {boardProps ? (
            isStage ? <StageBoard {...boardProps} />
              : (mode === "grid" || mode === "freeform") ? <ExplicitGridBoard {...boardProps} />
              : <BentoBoard {...boardProps} />
          ) : (
            <p className="p-4 text-sm text-[var(--text-secondary)]">
              {!sessionId ? "Open a session to view its Canvas." : board === undefined ? (error ? "" : "Loading Canvas…") : "Canvas is empty."}
            </p>
          )}
        </div>
      )}
    </section>
  );
}

function CardShell({ block, sessionId, board, focus, changed, onSurfaceAction, onSelectBlock, className = "", style }: BoardProps & { block: CanvasCard; className?: string; style?: CSSProperties }) {
  const selected = block.id === focus;
  const isChanged = changed.includes(block.id);
  const handleClick = onSelectBlock
    ? (e: React.MouseEvent<HTMLElement>) => {
        if (isInteractiveTarget(e.target)) return;
        if (window.getSelection?.()?.toString()) return;
        onSelectBlock(block.id);
      }
    : undefined;
  const selectedBadge = selected && onSelectBlock ? (
    <span className="shrink-0 rounded-full bg-[var(--accent-soft)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--accent)]">
      Selected
    </span>
  ) : undefined;
  const hasHeader = Boolean(block.title || block.subtitle || block.icon);
  return (
    <article
      data-block-id={block.id}
      data-group={block.group}
      data-selected={selected || undefined}
      data-changed={isChanged || undefined}
      style={style}
      onClick={handleClick}
      className={`@container relative min-w-0 scroll-m-3 rounded-xl border text-sm wrap-break-word transition-[box-shadow,border-color] ${
        board.layout?.density === "compact" ? "p-2.5" : "p-4"
      } ${ASPECTS[block.aspect ?? ""] ?? ""} ${blockToneClass(block, "bg-[var(--surface)]")} ${
        onSelectBlock ? "cursor-pointer" : ""
      } ${
        selected ? "ring-2 ring-[var(--accent)]" : isChanged ? "border-[var(--accent-ring)]" : ""
      } ${block.emphasis === "subtle" ? "text-[var(--text-secondary)]" : ""} ${className}`}
    >
      {!hasHeader && selectedBadge && (
        <div className="mb-1.5 flex justify-end">{selectedBadge}</div>
      )}
      <CanvasBlockHeader block={block} trailing={selectedBadge} />
      <CanvasBlockContent block={block} sessionId={sessionId} version={board.version} onSurfaceAction={onSurfaceAction} />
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

function StageBoard({ sessionId, board, focus, changed, onSurfaceAction, onSelectBlock }: BoardProps) {
  const primary = board.blocks.find((b) => b.emphasis === "hero") ?? board.blocks[0];
  if (!primary) return null;
  return (
    <div data-canvas-mode="stage" className="min-h-0 flex-1 overflow-auto bg-[var(--bg)]">
      {[primary, ...board.blocks.filter((b) => b.id !== primary.id)].map((block) => (
        <div
          key={block.id}
          data-block-id={block.id}
          data-selected={block.id === focus || undefined}
          data-changed={changed.includes(block.id) || undefined}
          onClick={onSelectBlock ? (e) => {
            if (isInteractiveTarget(e.target) || window.getSelection?.()?.toString()) return;
            onSelectBlock(block.id);
          } : undefined}
          className={`min-w-0 scroll-m-3 ${block.id === focus ? "ring-2 ring-inset ring-[var(--accent)]" : changed.includes(block.id) ? "ring-1 ring-inset ring-[var(--accent-ring)]" : ""} ${block === primary ? "flex h-full min-h-80 flex-col" : "p-3"}`}
        >
          <CanvasBlockContent block={block} sessionId={sessionId} version={board.version} onSurfaceAction={onSurfaceAction} fullBleed={block === primary} />
        </div>
      ))}
    </div>
  );
}
