import { useEffect, useState } from "react";
import { Check, GitBranch, Loader2, X } from "lucide-react";
import { api } from "../../lib/api";
import type { CanvasBoard, CanvasBranchSummary } from "../../lib/types";
import { SurfaceBoard } from "./CanvasInspector";

interface BranchCompareProps {
  sessionId: string;
  branches: CanvasBranchSummary[];
  onPromote: (branchId: string) => Promise<void>;
  onClose: () => void;
}

export function BranchCompare({ sessionId, branches, onPromote, onClose }: BranchCompareProps) {
  const [leftId, setLeftId] = useState(() => branches[0]?.id ?? "main");
  const [rightId, setRightId] = useState(() => branches[1]?.id ?? branches[0]?.id ?? "main");
  const [boards, setBoards] = useState<Record<string, CanvasBoard | null>>({});
  const [promoting, setPromoting] = useState<string | null>(null);

  const leftBranch = branches.find((b) => b.id === leftId) ?? branches[0];
  const rightBranch = branches.find((b) => b.id === rightId) ?? branches[1] ?? branches[0];

  useEffect(() => {
    let active = true;
    const targets = [leftBranch, rightBranch].filter((b): b is CanvasBranchSummary => Boolean(b));
    for (const b of targets) {
      const key = `${b.id}:${b.headRevision}`;
      if (boards[key] !== undefined) continue;
      void api.getCanvasRevision(sessionId, b.headRevision)
        .then((res) => { if (active) setBoards((prev) => ({ ...prev, [key]: res.board })); })
        .catch(() => { if (active) setBoards((prev) => ({ ...prev, [key]: null })); });
    }
    return () => { active = false; };
  }, [sessionId, leftBranch, rightBranch, boards]);

  const panes = [
    { side: "left", branch: leftBranch, setId: setLeftId },
    { side: "right", branch: rightBranch, setId: setRightId },
  ];

  return (
    <div className="kageha-fade-in flex min-h-0 flex-1 flex-col overflow-hidden">
      <div className="flex items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-3 py-2 text-xs">
        <span className="inline-flex items-center gap-1.5 font-medium text-[var(--text)]">
          <GitBranch className="h-3.5 w-3.5 text-[var(--accent)]" />
          Compare branches side-by-side
        </span>
        <button
          type="button"
          onClick={onClose}
          className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
        >
          <X className="h-3 w-3" /> Exit compare
        </button>
      </div>

      <div className="grid min-h-0 flex-1 grid-cols-1 divide-y divide-[var(--border)] overflow-auto @min-[520px]:grid-cols-2 @min-[520px]:divide-x @min-[520px]:divide-y-0">
        {panes.map(({ side, branch, setId }) => {
          if (!branch) return null;
          const key = `${branch.id}:${branch.headRevision}`;
          const board = boards[key];
          const busy = promoting === branch.id;
          return (
            <div key={side} className="@container flex min-w-0 flex-col bg-[var(--bg)]">
              <div className="flex flex-nowrap items-center justify-between gap-2 border-b border-[var(--border)]/70 bg-[var(--surface)]/70 px-2.5 py-2">
                <div className="flex min-w-0 items-center gap-1.5">
                  {branches.length > 2 ? (
                    <select
                      aria-label={`Select ${side} branch`}
                      value={branch.id}
                      onChange={(e) => setId(e.target.value)}
                      className="min-w-0 max-w-32 truncate rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] px-1.5 py-0.5 font-mono text-[11px] font-medium text-[var(--text)]"
                    >
                      {branches.map((b) => <option key={b.id} value={b.id}>{b.id}</option>)}
                    </select>
                  ) : (
                    <span className="truncate font-mono text-xs font-semibold text-[var(--text)]">{branch.id}</span>
                  )}
                  <span className="shrink-0 whitespace-nowrap text-[11px] text-[var(--text-muted)]">
                    v{branch.headRevision}<span className="hidden @min-[270px]:inline"> · {branch.blockCount} block{branch.blockCount === 1 ? "" : "s"}</span>
                  </span>
                </div>
                <button
                  type="button"
                  disabled={Boolean(promoting)}
                  onClick={() => {
                    setPromoting(branch.id);
                    void onPromote(branch.id).finally(() => setPromoting(null));
                  }}
                  className="inline-flex shrink-0 items-center gap-1 rounded-md bg-[var(--accent)] px-2 py-1 text-[11px] font-medium text-[var(--bg)] transition hover:bg-[var(--accent-strong)] disabled:opacity-50"
                >
                  {busy ? <Loader2 className="h-3 w-3 animate-spin" /> : <Check className="h-3 w-3" />}
                  <span>Promote winner</span>
                </button>
              </div>
              <div className="flex-1 overflow-auto p-3">
                {board === undefined ? (
                  <div className="flex items-center gap-2 py-6 text-xs text-[var(--text-muted)]">
                    <Loader2 className="h-3.5 w-3.5 animate-spin" /> Loading {branch.id}…
                  </div>
                ) : board && board.blocks.length > 0 ? (
                  <SurfaceBoard sessionId={sessionId} board={board} readOnly />
                ) : (
                  <p className="py-6 text-xs text-[var(--text-muted)]">Empty branch.</p>
                )}
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
