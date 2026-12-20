import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { LayoutGrid, MessageSquarePlus, Move, PenTool } from "lucide-react";
import { api } from "../../lib/api";
import type { CanvasBoard as Board, CanvasCard, CanvasHistory, CanvasPlacement } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { BranchCompare } from "./BranchCompare";
import { CanvasBlockContent } from "./CanvasBlockRenderer";
import { ASPECTS, blockToneClass, CanvasBlockHeader, sortBlocksByPriority, type SurfaceActionHandler } from "./canvasShared";
import { CanvasSketchLayer } from "./CanvasSketchLayer";
import { DragGrip, DragShield, FreeformBoard, ResizeGrip, resolveSpatialRect } from "./FreeformBoard";
import { RevisionScrubber } from "./RevisionScrubber";
import { useCanvasManipulation } from "./useCanvasManipulation";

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

interface BoardProps {
  sessionId: string; board: Board; focus: string | null; changed: string[];
  onSurfaceAction?: SurfaceActionHandler; onSelectBlock?: (id: string) => void;
  onCommitPlacement?: (blockId: string, placement: CanvasPlacement) => void | Promise<void>;
  readOnly?: boolean; surfaceId?: string;
}

const normalizeBoard = (raw: Board | CanvasCard[] | null | undefined): Board | null | undefined =>
  Array.isArray(raw) ? { version: 0, blocks: raw } : raw;

function hasUsableSpatialGeometry(board: Board): boolean {
  if (board.layout?.mode !== "freeform") return false;
  return board.blocks.some((b) =>
    b.placement && (b.placement.x !== undefined || b.placement.y !== undefined || b.placement.w !== undefined || b.placement.h !== undefined),
  ) || board.layout.width !== undefined || board.layout.height !== undefined;
}

function prefillBlockFollowUp(block: CanvasCard) {
  const store = useAppStore.getState();
  const prefix = `[Canvas block: ${block.id}${block.title ? ` (${block.title})` : ""}] `;
  const cur = (store.composerDrafts[store.activeSessionId ?? ""]?.text ?? "").replace(/^\[Canvas block:[^\]]+\]\s*/, "");
  store.setComposerDraft(`${prefix}${cur}`);
  document.getElementById("composer-prompt")?.focus();
}

const isInteractiveTarget = (target: EventTarget | null): boolean =>
  target instanceof Element && Boolean(target.closest("button, a, input, textarea, select, label, summary, iframe, [role='button'], [contenteditable='true']"));

const makeSelectClick = (id: string, onSelectBlock?: (id: string) => void) =>
  onSelectBlock ? (e: React.MouseEvent<HTMLElement>) => {
    if (!isInteractiveTarget(e.target) && !window.getSelection?.()?.toString()) onSelectBlock(id);
  } : undefined;

function AskBlockButton({ block, size = 13, className }: { block: CanvasCard; size?: number; className: string }) {
  const label = `Ask Kageha about ${block.title || block.id}`;
  return (
    <button type="button" onClick={(e) => { e.stopPropagation(); prefillBlockFollowUp(block); }} title={label} aria-label={label} className={className}>
      <MessageSquarePlus size={size} />
    </button>
  );
}

function BoardView(props: BoardProps) {
  const mode = props.board.layout?.mode;
  return mode === "stage" ? <StageBoard {...props} />
    : hasUsableSpatialGeometry(props.board) ? <SpatialCanvasBoard {...props} />
    : (mode === "grid" || mode === "freeform") ? <ExplicitGridBoard {...props} />
    : <BentoBoard {...props} />;
}

export function SurfaceBoard({ sessionId, board, onSurfaceAction, readOnly = false, surfaceId }: { sessionId: string; board: Board; onSurfaceAction?: SurfaceActionHandler; readOnly?: boolean; surfaceId?: string }) {
  if (!board?.blocks?.length) return null;
  return <BoardView sessionId={sessionId} board={board} focus={null} changed={[]} onSurfaceAction={onSurfaceAction} readOnly={readOnly} surfaceId={surfaceId} />;
}

export function CanvasInspector() {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const version = useAppStore((s) => s.artifactVersion);
  const focus = useAppStore((s) => s.selectedCanvasCardId);
  const focusNonce = useAppStore((s) => s.canvasFocusNonce);
  const changed = useAppStore((s) => s.changedCanvasCardIds);
  const [board, setBoard] = useState<Board | null>();
  const [layoutNotice, setLayoutNotice] = useState<string>();
  const [history, setHistory] = useState<CanvasHistory | null>(null);
  const [previewRev, setPreviewRev] = useState<number | null>(null);
  const [previewState, setPreviewState] = useState<{ rev: number; board: Board | null; error?: string } | null>(null);
  const previewBoard = previewRev !== null && previewState?.rev === previewRev ? previewState.board : null;
  const previewError = previewRev !== null && previewState?.rev === previewRev ? previewState.error : undefined;
  const [compareOpen, setCompareOpen] = useState(false);
  const [drawMode, setDrawMode] = useState(false);
  const autoWidenedRef = useRef(false);
  const [error, setError] = useState<string>();
  const container = useRef<HTMLElement>(null);
  const boardHostRef = useRef<HTMLDivElement>(null);

  const setCompareWithLayout = useCallback((open: boolean) => {
    setCompareOpen(open);
    if (open) setDrawMode(false);
    const store = useAppStore.getState();
    if (open && store.inspectorMode === "default") { autoWidenedRef.current = true; store.setInspectorMode("wide"); }
    else if (!open && autoWidenedRef.current) { autoWidenedRef.current = false; if (store.inspectorMode === "wide") store.setInspectorMode("default"); }
  }, []);

  const prevSessionRef = useRef<string | null>(sessionId);
  const confirmedRef = useRef<Board | null>(null);
  const branchRef = useRef<string>("main");
  const pendingRef = useRef<Map<string, CanvasPlacement>>(new Map());
  const savingRef = useRef(false);
  const scopeGenRef = useRef(0);
  const prevNonSpatialModeRef = useRef<"bento" | "grid" | "stack">("bento");

  const applyPendingTo = useCallback((base: Board): Board => !pendingRef.current.size ? base : ({
    ...base,
    blocks: base.blocks.map((b) => { const p = pendingRef.current.get(b.id); return p ? { ...b, placement: { ...b.placement, ...p } } : b; }),
  }), []);

  useEffect(() => {
    const sessionChanged = prevSessionRef.current !== sessionId;
    prevSessionRef.current = sessionId;
    if (sessionChanged || !sessionId) {
      if (sessionChanged) { scopeGenRef.current += 1; pendingRef.current.clear(); savingRef.current = false; confirmedRef.current = null; branchRef.current = "main"; }
      setBoard(undefined); setHistory(null); setError(undefined); setCompareOpen(false); setDrawMode(false); setLayoutNotice(undefined);
    }
    setPreviewRev(null); setPreviewState(null);
    if (!sessionId) return;
    let current = true;
    void api.getSessionCanvas(sessionId)
      .then(({ canvas_cards, branch }) => {
        if (!current) return;
        const loaded = normalizeBoard(canvas_cards);
        if (loaded && confirmedRef.current && loaded.version < confirmedRef.current.version && (branch ?? branchRef.current) === branchRef.current) return;
        confirmedRef.current = loaded ?? null;
        if (branch) {
          if (branch !== branchRef.current) { scopeGenRef.current += 1; pendingRef.current.clear(); }
          branchRef.current = branch;
        }
        setBoard(loaded ? applyPendingTo(loaded) : loaded);
        setError(undefined);
      })
      .catch((reason: unknown) => { if (current) setError(reason instanceof Error ? reason.message : "Could not load Canvas."); });
    void api.getCanvasHistory(sessionId).then((h) => { if (current) setHistory(h); }).catch(() => {});
    return () => { current = false; };
  }, [applyPendingTo, sessionId, version]);

  useEffect(() => {
    if (!sessionId || previewRev === null) { setPreviewState(null); return; }
    setDrawMode(false);
    let active = true;
    void api.getCanvasRevision(sessionId, previewRev)
      .then((res) => { if (active) setPreviewState({ rev: previewRev, board: res.board }); })
      .catch((reason: unknown) => { if (active) setPreviewState({ rev: previewRev, board: null, error: reason instanceof Error ? reason.message : "Could not load revision." }); });
    return () => { active = false; };
  }, [sessionId, previewRev]);

  const displayedBoard = previewRev !== null && previewBoard ? previewBoard : board;
  const lastScrolledFocusRef = useRef<string | null>(null);
  useEffect(() => {
    if (!focus) { lastScrolledFocusRef.current = null; return; }
    const key = `${focus}:${focusNonce}`;
    if (lastScrolledFocusRef.current === key) return;
    const el = Array.from(container.current?.querySelectorAll<HTMLElement>("[data-block-id]") ?? []).find((b) => b.dataset.blockId === focus);
    if (!el) return;
    lastScrolledFocusRef.current = key;
    if (!document.querySelector("[data-canvas-drag-shield]")) el.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [displayedBoard, focus, focusNonce]);

  const mode = displayedBoard?.layout?.mode;
  const isSpatial = Boolean(displayedBoard && hasUsableSpatialGeometry(displayedBoard));
  if (mode === "bento" || mode === "grid" || mode === "stack") prevNonSpatialModeRef.current = mode;

  const handleSelectBlock = (id: string) => useAppStore.setState((s) => ({
    selectedCanvasCardId: s.selectedCanvasCardId === id ? null : id, canvasFocusNonce: s.canvasFocusNonce + 1,
  }));
  const bumpCanvas = () => useAppStore.setState((s) => ({ artifactVersion: s.artifactVersion + 1 }));

  const acceptBoard = useCallback((next: Board, nextBranch?: string) => {
    confirmedRef.current = next;
    if (nextBranch) branchRef.current = nextBranch;
    setBoard(applyPendingTo(next));
    setLayoutNotice(undefined);
  }, [applyPendingTo]);

  const flushPendingLayout = useCallback(async (targetSession: string, gen: number) => {
    if (savingRef.current) return;
    savingRef.current = true;
    try {
      while (pendingRef.current.size > 0 && scopeGenRef.current === gen) {
        const base = confirmedRef.current;
        if (!base) { pendingRef.current.clear(); break; }
        const branch = branchRef.current, batch = [...pendingRef.current.entries()];
        pendingRef.current.clear();
        const batchIds = new Set(batch.map(([id]) => id));
        const changes: Array<{ id: string; placement: CanvasPlacement }> = batch.map(([id, placement]) => ({ id, placement }));
        if (base.layout?.mode === "freeform" && batch.some(([, p]) => (p.z ?? 0) >= 100)) {
          const others = base.blocks.filter((b) => !batchIds.has(b.id)).sort((a, b) => (a.placement?.z ?? 0) - (b.placement?.z ?? 0));
          others.forEach((b, idx) => changes.unshift({ id: b.id, placement: { z: Math.min(99, idx + 1) } }));
          batch.forEach(([, p], idx) => { p.z = Math.min(100, others.length + idx + 1); });
        }
        const prevMap = new Map(batch.map(([id]) => [id, JSON.stringify(base.blocks.find((b) => b.id === id)?.placement ?? null)]));
        const submit = (ver: number, br: string) => api.updateCanvasLayout(targetSession, { branch: br, expectedVersion: ver, changes });
        try {
          const res = await submit(base.version, branch);
          if (scopeGenRef.current !== gen) return;
          acceptBoard(res.board, res.branch);
        } catch (err: unknown) {
          if (scopeGenRef.current !== gen) return;
          if ((err as { status?: number })?.status === 409) {
            try {
              const fresh = await api.getSessionCanvas(targetSession);
              if (scopeGenRef.current !== gen) return;
              const fb = normalizeBoard(fresh.canvas_cards), fBr = fresh.branch ?? branch;
              const untouched = fb && fBr === branch && (fb.layout?.mode ?? "bento") === (base.layout?.mode ?? "bento")
                && batch.every(([id]) => { const blk = fb.blocks.find((b) => b.id === id); return blk && JSON.stringify(blk.placement ?? null) === prevMap.get(id); });
              if (untouched) {
                const retried = await submit(fb.version, fBr);
                if (scopeGenRef.current !== gen) return;
                acceptBoard(retried.board, retried.branch);
                continue;
              }
              pendingRef.current.clear();
              if (fb) acceptBoard(fb, fresh.branch);
              setLayoutNotice("Board changed while dragging — synced latest layout.");
              return;
            } catch { /* fall through to rollback */ }
          }
          pendingRef.current.clear();
          if (confirmedRef.current) setBoard(confirmedRef.current);
          setLayoutNotice(err instanceof Error ? err.message : "Could not save layout.");
          return;
        }
      }
    } finally {
      savingRef.current = false;
    }
  }, [acceptBoard]);

  const handleCommitPlacement = useCallback((blockId: string, placement: CanvasPlacement) => {
    if (!sessionId || !confirmedRef.current || previewRev !== null) return;
    pendingRef.current.set(blockId, { ...pendingRef.current.get(blockId), ...placement });
    setBoard(applyPendingTo(confirmedRef.current));
    setLayoutNotice(undefined);
    void flushPendingLayout(sessionId, scopeGenRef.current);
  }, [applyPendingTo, flushPendingLayout, previewRev, sessionId]);

  const handleToggleFreeform = useCallback(async () => {
    if (!sessionId || !confirmedRef.current || previewRev !== null) return;
    const gen = scopeGenRef.current, base = confirmedRef.current;
    const nextMode = isSpatial ? prevNonSpatialModeRef.current : "freeform";
    const changes = nextMode === "freeform" ? sortBlocksByPriority(base.blocks).map((b, i) => ({ id: b.id, placement: resolveSpatialRect(b, i) })) : [];
    try {
      const res = await api.updateCanvasLayout(sessionId, {
        branch: branchRef.current, expectedVersion: base.version, changes,
        layout: nextMode === "freeform" ? { mode: "freeform", width: base.layout?.width ?? 1200, height: base.layout?.height ?? 860 } : { mode: nextMode },
      });
      if (scopeGenRef.current !== gen) return;
      pendingRef.current.clear();
      acceptBoard(res.board, res.branch);
    } catch (err: unknown) {
      if (scopeGenRef.current !== gen) return;
      setLayoutNotice((err as { status?: number })?.status === 409 ? "Board changed while switching layout — synced latest." : (err instanceof Error ? err.message : "Could not switch layout mode."));
      bumpCanvas();
    }
  }, [acceptBoard, isSpatial, previewRev, sessionId]);

  const boardProps: BoardProps | null = sessionId && displayedBoard?.blocks.length
    ? { sessionId, board: displayedBoard, focus, changed, onSelectBlock: handleSelectBlock, onCommitPlacement: previewRev === null ? handleCommitPlacement : undefined, readOnly: previewRev !== null }
    : null;
  const isStage = mode === "stage" && Boolean(boardProps);

  const runCanvasMutation = async (fn: (sid: string) => Promise<unknown>, clearPreviewState = false) => {
    if (!sessionId) return;
    await fn(sessionId);
    setPreviewRev(null);
    if (clearPreviewState) setPreviewState(null);
    bumpCanvas();
  };

  const handleRestoreRev = (rev: number) => runCanvasMutation((sid) => api.restoreCanvas(sid, { revision: rev }), true);
  const handleSwitchBranch = (branchId: string) => runCanvasMutation((sid) => { useAppStore.getState().clearSpatial(); return api.restoreCanvas(sid, { branch: branchId, promote: false }); });
  const handlePromoteBranch = (branchId: string) => runCanvasMutation(async (sid) => { await api.restoreCanvas(sid, { branch: branchId, promote: true }); setCompareWithLayout(false); });
  const handleForkBranch = () => runCanvasMutation((sid) => api.branchCanvas(sid, { name: `option-${(history?.branches.length ?? 1) + 1}`, from_revision: previewRev ?? undefined, switch: true }));
  const handlePinAsApp = async () => {
    if (!sessionId) return;
    await api.pinCanvasAsApp({ session_id: sessionId, title: displayedBoard?.title, ...(previewRev !== null ? { revision: previewRev } : {}) });
    void api.getWorkInbox().then((next) => useAppStore.setState({ workInbox: next })).catch(() => {});
  };

  const previewLoading = previewRev !== null && previewState?.rev !== previewRev;
  const toolBtn = "inline-flex min-h-[30px] items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] font-medium transition";
  return (
    <section ref={container} aria-label="Session Canvas" className="@container flex h-full flex-col overflow-hidden">
      {sessionId && board && board.blocks.length > 0 && history && (
        <RevisionScrubber
          history={history} previewRev={previewRev} restoreDisabled={previewLoading || Boolean(previewError)} compareOpen={compareOpen}
          onPreviewRev={setPreviewRev} onRestoreRev={handleRestoreRev} onSwitchBranch={handleSwitchBranch}
          onForkBranch={handleForkBranch} onToggleCompare={() => setCompareWithLayout(!compareOpen)} onPinAsApp={handlePinAsApp}
        />
      )}
      {compareOpen && sessionId && history && history.branches.length > 1 ? (
        <BranchCompare sessionId={sessionId} branches={history.branches} onPromote={handlePromoteBranch} onClose={() => setCompareWithLayout(false)} />
      ) : (
        <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
          {boardProps && previewRev === null && (
            <div className={`flex shrink-0 items-center justify-between gap-2 ${isSpatial || isStage ? "border-b border-[var(--border)] bg-[var(--surface)] px-3 py-1.5" : "px-3 pt-2.5"}`}>
              <span className="truncate text-[11px] text-[var(--text-muted)]">
                {drawMode ? "Sketch over cards — Attach or Send to Kageha" : isSpatial ? "Drag handles to move or resize components" : mode === "grid" ? "Drag handles to move or resize grid cards" : ""}
              </span>
              <div className="flex shrink-0 items-center gap-1.5">
                <button
                  type="button" aria-pressed={drawMode} aria-label={drawMode ? "Close sketch overlay" : "Sketch over Canvas"}
                  title={drawMode ? "Exit draw mode (Esc)" : "Draw over Canvas and send sketch to Kageha"}
                  onClick={() => setDrawMode((d) => { if (!d) useAppStore.getState().setSpatialArmed(false); return !d; })}
                  className={`${toolBtn} ${drawMode ? "border-[var(--accent-ring)] bg-[var(--accent-soft)] text-[var(--accent)]" : "border-[var(--border-strong)] bg-[var(--surface-elevated)] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"}`}
                >
                  <PenTool size={12} /><span>Draw</span>
                </button>
                {!isStage && (
                  <button
                    type="button" onClick={() => void handleToggleFreeform()}
                    aria-label={isSpatial ? "Switch to bento grid layout" : "Enable freeform drag layout"}
                    title={isSpatial ? "Switch back to responsive bento layout" : "Switch to touch-draggable freeform spatial board"}
                    className={`${toolBtn} border-[var(--border-strong)] bg-[var(--surface-elevated)] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]`}
                  >
                    {isSpatial ? <LayoutGrid size={12} /> : <Move size={12} />}<span>{isSpatial ? "Bento" : "Freeform"}</span>
                  </button>
                )}
              </div>
            </div>
          )}
          <div className="relative min-h-0 flex-1 overflow-hidden">
            <div ref={boardHostRef} style={drawMode ? { overflow: "hidden" } : undefined}
              className={`relative flex h-full flex-col ${isStage || isSpatial ? "overflow-hidden" : "overflow-auto p-3"}`}>
              {(previewError ?? error ?? layoutNotice) && (
                <p role="alert" className={isStage || isSpatial ? "px-3 pt-2 text-xs text-[var(--danger)]" : "mb-3 text-xs text-[var(--danger)]"}>
                  {previewError ?? error ?? layoutNotice}
                </p>
              )}
              {boardProps ? <BoardView {...boardProps} /> : (
                <p className="p-4 text-sm text-[var(--text-secondary)]">
                  {!sessionId ? "Open a session to view its Canvas." : board === undefined ? (error ? "" : "Loading Canvas…") : "Canvas is empty."}
                </p>
              )}
            </div>
            {drawMode && sessionId && displayedBoard && previewRev === null && (
              <CanvasSketchLayer sessionId={sessionId} board={displayedBoard} hostRef={boardHostRef} onClose={() => setDrawMode(false)} />
            )}
          </div>
        </div>
      )}
    </section>
  );
}

function CardShell({
  block, sessionId, board, focus, changed, onSurfaceAction, onSelectBlock, readOnly, surfaceId,
  className = "", style, leading, resizeHandle, shieldContent = false, fillBody = false,
}: BoardProps & {
  block: CanvasCard; className?: string; style?: CSSProperties;
  leading?: ReactNode; resizeHandle?: ReactNode; shieldContent?: boolean; fillBody?: boolean;
}) {
  const selected = block.id === focus, isChanged = changed.includes(block.id);
  const headerTrailing = onSelectBlock ? (
    <span className="flex shrink-0 items-center gap-1">
      {selected && <span className="rounded-full bg-[var(--accent-soft)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--accent)]">Selected</span>}
      {!readOnly && (
        <AskBlockButton block={block} className={`rounded-md p-1 text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] [@media(hover:none)]:opacity-100 ${selected ? "opacity-100" : "opacity-0 group-hover/card:opacity-100 focus-visible:opacity-100"}`} />
      )}
    </span>
  ) : undefined;
  return (
    <article
      data-block-id={block.id} data-block-title={block.title || undefined} data-board-version={board.version}
      data-group={block.group} data-selected={selected || undefined} data-changed={isChanged || undefined}
      style={style} onClick={makeSelectClick(block.id, onSelectBlock)}
      className={`group/card @container relative min-w-0 scroll-m-3 rounded-xl border text-sm wrap-break-word transition-[box-shadow,border-color] ${
        board.layout?.density === "compact" ? "p-2.5" : "p-4"
      } ${fillBody ? "flex flex-col overflow-hidden" : (ASPECTS[block.aspect ?? ""] ?? "")} ${blockToneClass(block, "bg-[var(--surface)]")} ${
        onSelectBlock ? "cursor-pointer" : ""
      } ${selected ? "ring-2 ring-[var(--accent)]" : isChanged ? "border-[var(--accent-ring)]" : ""} ${
        block.emphasis === "subtle" ? "text-[var(--text-secondary)]" : ""
      } ${className}`}
    >
      <CanvasBlockHeader block={block} leading={leading} trailing={headerTrailing} />
      <div className={`${fillBody ? "min-h-0 flex-1 overflow-auto" : ""} ${shieldContent ? "pointer-events-none select-none" : ""}`}>
        <CanvasBlockContent block={block} sessionId={sessionId} version={board.version} onSurfaceAction={onSurfaceAction} readOnly={readOnly} surfaceId={surfaceId} fullBleed={fillBody && block.type === "html"} />
      </div>
      {resizeHandle}
    </article>
  );
}

function SpatialCanvasBoard(props: BoardProps) {
  const editable = !props.readOnly && Boolean(props.onCommitPlacement);
  return (
    <div className={`flex min-h-0 flex-1 p-2 ${editable ? "" : "max-h-[75vh]"}`}>
      <FreeformBoard
        board={props.board} editable={editable} onCommitPlacement={props.onCommitPlacement}
        renderCard={({ block, style, isDragging, isBoardManipulating, dragHandle, resizeHandle }) => (
          <CardShell key={block.id} {...props} block={block} style={style} leading={dragHandle} resizeHandle={resizeHandle}
            shieldContent={isBoardManipulating} fillBody className={isDragging ? "shadow-2xl ring-2 ring-[var(--accent)]" : "shadow-sm"} />
        )}
      />
    </div>
  );
}

function BentoBoard(props: BoardProps) {
  const { board } = props, stack = board.layout?.mode === "stack";
  const groups = new Map<string, CanvasCard[]>();
  for (const block of sortBlocksByPriority(board.blocks)) {
    const name = block.group ?? "", list = groups.get(name);
    if (list) list.push(block); else groups.set(name, [block]);
  }
  return (
    <div className={`grid grid-cols-1 items-start ${stack ? "" : "@min-[380px]:grid-cols-2 @min-[541px]:grid-cols-4"} ${GAP_CLS[board.layout?.gap ?? ""] ?? "gap-3"}`}>
      {[...groups].map(([name, group]) => (
        <Fragment key={name}>
          {name && <h3 className="col-span-full mt-2 text-xs font-semibold text-[var(--text-secondary)]">{name}</h3>}
          {group.map((block) => {
            const wide = block.emphasis === "hero" || WIDE_TYPES.has(block.type ?? "");
            const span = wide && (!block.size || block.size === "md") ? BENTO_SPANS.full : (BENTO_SPANS[block.size ?? ""] ?? (wide ? BENTO_SPANS.full : BENTO_SPANS.md));
            return <CardShell key={block.id} {...props} block={block} className={stack ? "" : span} />;
          })}
        </Fragment>
      ))}
    </div>
  );
}

function ExplicitGridBoard(props: BoardProps) {
  const boardRef = useRef<HTMLDivElement>(null);
  const editable = !props.readOnly && Boolean(props.onCommitPlacement);
  const ordered = useMemo(() => sortBlocksByPriority(props.board.blocks), [props.board.blocks]);
  const { preview, isManipulating, start } = useCanvasManipulation(editable ? props.onCommitPlacement : undefined);
  return (
    <div ref={boardRef} data-canvas-mode="grid" className={`relative grid grid-cols-1 items-start @min-[480px]:grid-cols-12 ${GAP_CLS[props.board.layout?.gap ?? ""] ?? "gap-3"}`}>
      {ordered.map((block, index) => {
        const p = block.placement, active = preview?.blockId === block.id ? preview : null;
        const eff = active?.grid ?? { col: p?.col ?? ((index % 2) * 6 + 1), row: p?.row ?? (Math.floor(index / 2) + 1), colSpan: p?.colSpan ?? 6, rowSpan: p?.rowSpan ?? 1 };
        const hasCol = Boolean(active?.grid || p?.col || p?.colSpan), hasRow = Boolean(active?.grid || p?.row || p?.rowSpan);
        const cssVars: Record<string, string> = {};
        if (hasCol) cssVars["--canvas-col"] = `${eff.col} / span ${eff.colSpan}`;
        if (hasRow) cssVars["--canvas-row"] = eff.rowSpan > 1 ? `${eff.row} / span ${eff.rowSpan}` : `${eff.row}`;
        const cls = [hasCol ? "@min-[480px]:[grid-column:var(--canvas-col)]" : "@min-[480px]:col-span-6", hasRow ? "@min-[480px]:[grid-row:var(--canvas-row)]" : "", active ? "z-30 shadow-xl ring-2 ring-[var(--accent)]" : ""].filter(Boolean).join(" ");
        const label = block.title || block.id;
        const begin = (kind: "move" | "resize") => (event: React.PointerEvent<HTMLButtonElement>) =>
          start({ event, blockId: block.id, kind, mode: "grid", initial: eff, boardEl: boardRef.current, scrollContainer: boardRef.current?.parentElement ?? null });
        const nudgeGrid = (kind: "move" | "resize") => (e: React.KeyboardEvent<HTMLButtonElement>) => {
          if (!props.onCommitPlacement) return;
          const dc = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : 0;
          const dr = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
          if (!dc && !dr) return;
          e.preventDefault(); e.stopPropagation();
          void props.onCommitPlacement(block.id, kind === "move"
            ? { ...eff, col: Math.max(1, Math.min(13 - eff.colSpan, eff.col + dc)), row: Math.max(1, Math.min(200, eff.row + dr)) }
            : { ...eff, colSpan: Math.max(1, Math.min(13 - eff.col, eff.colSpan + dc)), rowSpan: Math.max(1, Math.min(12, eff.rowSpan + dr)) });
        };
        return (
          <CardShell
            key={block.id} {...props} block={block} className={cls} style={cssVars as CSSProperties} shieldContent={isManipulating}
            leading={editable ? <DragGrip label={label} className="hidden @min-[480px]:flex" onKeyDown={nudgeGrid("move")} onPointerDown={begin("move")} /> : null}
            resizeHandle={editable ? <ResizeGrip label={label} className="hidden @min-[480px]:flex" onKeyDown={nudgeGrid("resize")} onPointerDown={begin("resize")} /> : null}
          />
        );
      })}
      {isManipulating && <DragShield />}
    </div>
  );
}

function StageBoard({ sessionId, board, focus, changed, onSurfaceAction, onSelectBlock, readOnly, surfaceId }: BoardProps) {
  const primary = board.blocks.find((b) => b.emphasis === "hero") ?? board.blocks[0];
  if (!primary) return null;
  return (
    <div data-canvas-mode="stage" className="min-h-0 flex-1 overflow-auto bg-[var(--bg)]">
      {[primary, ...board.blocks.filter((b) => b.id !== primary.id)].map((block) => (
        <div
          key={block.id} data-block-id={block.id} data-block-title={block.title || undefined} data-board-version={board.version}
          data-selected={block.id === focus || undefined} data-changed={changed.includes(block.id) || undefined}
          onClick={makeSelectClick(block.id, onSelectBlock)}
          className={`group/stage relative min-w-0 scroll-m-3 ${block.id === focus ? "ring-2 ring-inset ring-[var(--accent)]" : changed.includes(block.id) ? "ring-1 ring-inset ring-[var(--accent-ring)]" : ""} ${block === primary ? "flex h-full min-h-80 flex-col" : "p-3"}`}
        >
          {onSelectBlock && !readOnly && (
            <AskBlockButton block={block} size={12} className="absolute bottom-2 right-2 z-10 flex h-6 w-6 items-center justify-center rounded-md border border-[var(--border-strong)] bg-[var(--surface-elevated)]/90 text-[var(--text-secondary)] opacity-0 backdrop-blur-sm transition hover:text-[var(--text)] group-hover/stage:opacity-100 focus-visible:opacity-100" />
          )}
          <CanvasBlockContent block={block} sessionId={sessionId} version={board.version} onSurfaceAction={onSurfaceAction} readOnly={readOnly} surfaceId={surfaceId} fullBleed={block === primary} />
        </div>
      ))}
    </div>
  );
}
