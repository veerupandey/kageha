import { LayoutPanelTop } from "lucide-react";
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
  if (!board?.blocks?.length) return null;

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
            className={`group/inline relative overflow-hidden rounded-xl border ${blockToneClass(block, fallbackTone)} ${aspectClass} ${
              isFlush ? "p-2.5" : "p-3.5"
            } ${block.emphasis === "subtle" ? "text-[var(--text-secondary)]" : ""}`}
          >
            <CanvasBlockHeader
              block={block}
              inline
              trailing={
                <button
                  type="button"
                  onClick={() => setInspectorOpen(true, "canvas")}
                  title="Open Canvas panel"
                  aria-label="Open Canvas panel"
                  className="shrink-0 rounded-md p-1 text-[var(--text-muted)] opacity-0 transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] group-hover/inline:opacity-100 focus-visible:opacity-100"
                >
                  <LayoutPanelTop size={13} />
                </button>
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
