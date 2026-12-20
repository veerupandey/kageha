import { useState } from "react";
import { LayoutPanelTop, Pin } from "lucide-react";
import { api } from "../../lib/api";
import type { CanvasBoard } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { CanvasBlockContent } from "../inspector/CanvasBlockRenderer";
import { ASPECTS, blockToneClass, CanvasBlockHeader, sortBlocksByPriority } from "../inspector/canvasShared";

export function InlineWidgetStrip({
  board,
  sessionId,
  turnId,
}: {
  board: CanvasBoard;
  sessionId: string;
  turnId?: string;
}) {
  const setInspectorOpen = useAppStore((s) => s.setInspectorOpen);
  const [promotingId, setPromotingId] = useState<string | null>(null);
  if (!board?.blocks?.length) return null;

  const promote = async (blockId: string) => {
    if (!turnId || promotingId) return;
    setPromotingId(blockId);
    try {
      const res = await api.promoteInlineWidget(sessionId, { turnId, blockId });
      if (useAppStore.getState().activeSessionId !== sessionId) return;
      if (!res.ok || res.applied === false) {
        useAppStore.getState().pushToast({ title: res.rejected?.[0]?.reason || "Could not pin widget to Canvas", tone: "info", sessionId });
        return;
      }
      useAppStore.setState((s) => ({
        artifactVersion: Math.max(s.artifactVersion + 1, res.version ?? s.artifactVersion + 1),
        selectedCanvasCardId: res.promotedBlockId || blockId,
      }));
      setInspectorOpen(true, "canvas");
      useAppStore.getState().pushToast({ title: "Pinned widget to Canvas", tone: "info", sessionId });
    } catch (err) {
      useAppStore.getState().pushToast({ title: err instanceof Error ? err.message : "Could not pin widget to Canvas", tone: "info", sessionId });
    } finally {
      setPromotingId(null);
    }
  };

  return (
    <div className="my-3 space-y-2.5" data-testid="inline-widget-strip">
      {sortBlocksByPriority(board.blocks).map((block) => {
        const isFlush = block.type === "html" || block.type === "svg";
        const fallbackTone = isFlush
          ? "border-[var(--border)] bg-[var(--bg-subtle)]/60"
          : "border-[var(--border)] bg-[var(--surface)]/80";
        const aspectClass = block.type === "image" ? "" : (ASPECTS[block.aspect ?? ""] ?? "");
        return (
          <section
            key={block.id}
            data-inline-block-id={block.id}
            data-block-title={block.title || undefined}
            className={`group/inline relative overflow-hidden rounded-xl border ${blockToneClass(block, fallbackTone)} ${aspectClass} ${
              isFlush ? "p-2.5" : "p-3.5"
            } ${block.emphasis === "subtle" ? "text-[var(--text-secondary)]" : ""}`}
          >
            <CanvasBlockHeader
              block={block}
              inline
              trailing={
                <span className="flex shrink-0 items-center gap-0.5 opacity-0 transition group-hover/inline:opacity-100 focus-within:opacity-100">
                  {turnId && (
                    <button
                      type="button"
                      disabled={promotingId === block.id}
                      onClick={() => void promote(block.id)}
                      title="Pin to Canvas panel"
                      aria-label="Pin to Canvas panel"
                      className="rounded-md p-1 text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50"
                    >
                      <Pin size={13} />
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => setInspectorOpen(true, "canvas")}
                    title="Open Canvas panel"
                    aria-label="Open Canvas panel"
                    className="rounded-md p-1 text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                  >
                    <LayoutPanelTop size={13} />
                  </button>
                </span>
              }
            />
            <CanvasBlockContent
              block={block}
              sessionId={sessionId}
              version={board.version ?? 0}
              turnId={turnId}
              inline
            />
          </section>
        );
      })}
    </div>
  );
}
