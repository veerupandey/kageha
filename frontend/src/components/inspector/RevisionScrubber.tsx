import { useState } from "react";
import { Bookmark, Check, ChevronLeft, ChevronRight, Columns2, GitBranch, History, RotateCcw } from "lucide-react";
import type { CanvasHistory } from "../../lib/types";

interface RevisionScrubberProps {
  history: CanvasHistory;
  previewRev: number | null;
  restoreDisabled?: boolean;
  compareOpen: boolean;
  onPreviewRev: (rev: number | null) => void;
  onRestoreRev: (rev: number) => Promise<void>;
  onSwitchBranch: (branchId: string) => Promise<void>;
  onForkBranch: () => Promise<void>;
  onToggleCompare: () => void;
  onPinAsApp: () => Promise<void>;
}

export function RevisionScrubber({
  history,
  previewRev,
  restoreDisabled = false,
  compareOpen,
  onPreviewRev,
  onRestoreRev,
  onSwitchBranch,
  onForkBranch,
  onToggleCompare,
  onPinAsApp,
}: RevisionScrubberProps) {
  const [timelineOpen, setTimelineOpen] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [pinnedApp, setPinnedApp] = useState(false);

  const revs = history.revisions;
  const branches = history.branches;
  const currentIdx = previewRev !== null
    ? Math.max(0, revs.findIndex((r) => r.revision === previewRev))
    : Math.max(0, revs.length - 1);
  const shown = revs[currentIdx];

  return (
    <div className="shrink-0 border-b border-[var(--border)]/80 bg-[var(--bg-subtle)]/85 px-2.5 py-1.5 text-xs">
      <div className="flex flex-wrap items-center gap-1.5">
        {/* Branch switcher */}
        <span className="inline-flex max-w-36 shrink-0 items-center gap-1 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 font-mono text-[11px] text-[var(--text-secondary)]">
          <GitBranch className="h-3 w-3 shrink-0 text-[var(--accent)]" />
          {branches.length > 1 ? (
            <select
              aria-label="Active canvas branch"
              value={history.activeBranch}
              disabled={Boolean(busy)}
              onChange={(e) => {
                const next = e.target.value;
                setBusy("switch");
                void onSwitchBranch(next).finally(() => setBusy(null));
              }}
              className="min-w-0 truncate bg-transparent font-mono text-[11px] text-[var(--text)] focus:outline-none"
            >
              {branches.map((b) => (
                <option key={b.id} value={b.id}>{b.id}</option>
              ))}
            </select>
          ) : (
            <span className="truncate">{history.activeBranch}</span>
          )}
        </span>

        {/* Fork branch */}
        <button
          type="button"
          disabled={Boolean(busy)}
          title="Fork a parallel branch to compare alternatives"
          onClick={() => {
            setBusy("fork");
            void onForkBranch().finally(() => setBusy(null));
          }}
          className="inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50"
        >
          <span>+ Branch</span>
        </button>

        {/* Compare branches */}
        {branches.length > 1 && (
          <button
            type="button"
            aria-pressed={compareOpen}
            onClick={onToggleCompare}
            className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium transition ${
              compareOpen
                ? "bg-[var(--accent)] text-[var(--bg)]"
                : "bg-[var(--accent-soft)] text-[var(--accent)] hover:bg-[var(--accent)] hover:text-[var(--bg)]"
            }`}
          >
            <Columns2 className="h-3 w-3" />
            <span>Compare ({branches.length})</span>
          </button>
        )}

        {/* History scrubber toggle */}
        {revs.length > 1 && !compareOpen && (
          <button
            type="button"
            aria-pressed={timelineOpen || previewRev !== null}
            onClick={() => setTimelineOpen((v) => !v)}
            className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium transition ${
              timelineOpen || previewRev !== null
                ? "bg-[var(--surface-active)] text-[var(--text)]"
                : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
            }`}
          >
            <History className="h-3 w-3" />
            <span>History ({revs.length})</span>
          </button>
        )}

        {/* Keep as Personal App */}
        <button
          type="button"
          disabled={Boolean(busy)}
          title="Save this Canvas as a persistent Personal App on your Living Desk"
          onClick={() => {
            setBusy("pin");
            void onPinAsApp()
              .then(() => { setPinnedApp(true); setTimeout(() => setPinnedApp(false), 3000); })
              .finally(() => setBusy(null));
          }}
          className={`ml-auto inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium transition ${
            pinnedApp
              ? "bg-[var(--success-soft)] text-[var(--success)]"
              : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
          }`}
        >
          {pinnedApp ? <Check className="h-3 w-3" /> : <Bookmark className="h-3 w-3" />}
          <span>{pinnedApp ? "Saved to Desk" : "Keep as App"}</span>
        </button>
      </div>

      {/* Time-travel scrubber bar */}
      {(timelineOpen || previewRev !== null) && revs.length > 1 && !compareOpen && (
        <div className="kageha-fade-in mt-1.5 flex flex-wrap items-center gap-2 rounded-lg border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5">
          <button
            type="button"
            aria-label="Previous revision"
            disabled={currentIdx <= 0}
            onClick={() => onPreviewRev(revs[Math.max(0, currentIdx - 1)].revision)}
            className="rounded p-0.5 text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-35"
          >
            <ChevronLeft className="h-3.5 w-3.5" />
          </button>
          <input
            type="range"
            aria-label="Scrub canvas revisions"
            min={0}
            max={revs.length - 1}
            value={currentIdx}
            onChange={(e) => {
              const idx = Number(e.target.value);
              const rev = revs[idx]?.revision;
              onPreviewRev(idx === revs.length - 1 ? null : (rev ?? null));
            }}
            className="h-1 min-w-24 flex-1 accent-[var(--accent)]"
          />
          <button
            type="button"
            aria-label="Next revision"
            disabled={currentIdx >= revs.length - 1}
            onClick={() => {
              const nextIdx = Math.min(revs.length - 1, currentIdx + 1);
              onPreviewRev(nextIdx === revs.length - 1 ? null : revs[nextIdx].revision);
            }}
            className="rounded p-0.5 text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-35"
          >
            <ChevronRight className="h-3.5 w-3.5" />
          </button>

          {shown && (
            <span className="font-mono text-[11px] text-[var(--text-secondary)]">
              v{shown.revision} · {shown.op} · {shown.branchId}
            </span>
          )}

          {previewRev !== null && (
            <div className="ml-auto flex items-center gap-1.5">
              <button
                type="button"
                disabled={Boolean(busy) || restoreDisabled}
                onClick={() => {
                  setBusy("restore");
                  void onRestoreRev(previewRev).finally(() => setBusy(null));
                }}
                className="inline-flex items-center gap-1 rounded-md bg-[var(--accent)] px-2 py-0.5 text-[11px] font-medium text-[var(--bg)] transition hover:bg-[var(--accent-strong)] disabled:opacity-50"
              >
                <RotateCcw className="h-3 w-3" />
                <span>Restore v{previewRev}</span>
              </button>
              <button
                type="button"
                onClick={() => onPreviewRev(null)}
                className="rounded-md px-1.5 py-0.5 text-[11px] text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
              >
                Latest
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
