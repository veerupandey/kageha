import { useState } from "react";
import { PanelLeftOpen, PanelRight, Pencil } from "lucide-react";
import { useAppStore } from "../../store/appStore";
import { MessageList } from "./MessageList";
import { Composer } from "./Composer";
import { MeterChip } from "./MeterChip";
import { RemoteTargetChip } from "./RemoteTargetChip";

const STARTER_PROMPTS = [
  ["Summarize my work", "Summarize my recent work and open items"],
  ["Inspect workspace", "Inspect the current workspace and suggest improvements"],
  ["Research a topic", "Help me research a topic"],
];

const EMPTY_MESSAGES: NonNullable<ReturnType<typeof useAppStore.getState>["detailsById"][string]>["messages"] = [];

export function ThreadView() {
  const activeSessionId = useAppStore((s) => s.activeSessionId);
  const loadingSessionId = useAppStore((s) => s.loadingSessionId);
  const detail = useAppStore((s) => (s.activeSessionId ? s.detailsById[s.activeSessionId] : undefined));
  const summary = useAppStore((s) => (s.activeSessionId ? s.sessionsById[s.activeSessionId] : undefined));
  const hasLiveRun = useAppStore((s) => {
    const r = s.activeSessionId ? s.runsById[s.activeSessionId] : undefined;
    return Boolean(
      r && (
        r.liveText
        || r.liveThinking
        || r.error
        || r.toolOrder.length
        || r.taskPlan
        || r.pendingApproval
        || r.browserHandoff
        || r.status === "streaming"
      ),
    );
  });
  const sidebarOpen = useAppStore((s) => s.sidebarOpen);
  const inspectorOpen = useAppStore((s) => s.inspectorOpen);
  const setSidebarOpen = useAppStore((s) => s.setSidebarOpen);
  const setInspectorOpen = useAppStore((s) => s.setInspectorOpen);
  const renameSession = useAppStore((s) => s.renameSession);
  const sendMessage = useAppStore((s) => s.sendMessage);

  const [editingTitle, setEditingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState("");

  const messages = detail?.messages ?? EMPTY_MESSAGES;
  const title = detail?.title || summary?.title || "New thread";
  const isLoadingThread = Boolean(activeSessionId && loadingSessionId === activeSessionId && !detail);
  const isEmpty = !isLoadingThread && messages.length === 0 && !hasLiveRun;

  const commitTitle = () => {
    setEditingTitle(false);
    if (activeSessionId && titleDraft.trim() && titleDraft.trim() !== title) {
      void renameSession(activeSessionId, titleDraft);
    }
  };

  return (
    <div className="flex h-full min-h-0 flex-col bg-[var(--bg)]">
      <header className="flex h-10 shrink-0 items-center justify-between border-b border-[var(--border)] px-3">
        <div className="flex min-w-0 items-center gap-1.5">
          {!sidebarOpen && (
            <button
              type="button"
              onClick={() => setSidebarOpen(true)}
              title="Open sidebar (⌘B)"
              aria-label="Open sidebar"
              className="relative flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] md:hidden"
            >
              <PanelLeftOpen className="h-4 w-4" />
            </button>
          )}

          {editingTitle ? (
            <input
              autoFocus
              value={titleDraft}
              onChange={(e) => setTitleDraft(e.target.value)}
              onBlur={commitTitle}
              onKeyDown={(e) => {
                if (e.key === "Enter") commitTitle();
                else if (e.key === "Escape") setEditingTitle(false);
              }}
              className="w-64 max-w-[45vw] rounded-md border border-[var(--accent)]/50 bg-[var(--surface)] px-2 py-0.5 text-[14px] font-medium text-[var(--text)] focus:outline-none"
            />
          ) : activeSessionId ? (
            <button
              type="button"
              onClick={() => {
                setTitleDraft(title);
                setEditingTitle(true);
              }}
              title="Click to rename thread"
              className="group flex min-w-0 items-center gap-1.5 rounded-md px-1.5 py-0.5 text-left transition hover:bg-[var(--surface-hover)]"
            >
              <h1 className="truncate text-[13px] font-medium tracking-tight text-[var(--text)]">
                {title}
              </h1>
              <Pencil className="h-3 w-3 shrink-0 text-[var(--text-muted)] opacity-0 transition group-hover:opacity-100" />
            </button>
          ) : (
            <h1 className="truncate px-1.5 py-0.5 text-[13px] font-medium tracking-tight text-[var(--text)]">
              {title}
            </h1>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-2">
          <RemoteTargetChip sessionId={activeSessionId} />
          <MeterChip sessionId={activeSessionId} />
          <button
            type="button"
            onClick={() => setInspectorOpen(!inspectorOpen)}
            title={"Toggle agent panel (⌘\\)"}
            aria-label="Toggle agent panel"
            aria-pressed={inspectorOpen}
            className={`relative flex h-7 items-center gap-1.5 rounded-md px-2 text-[13px] transition ${
              inspectorOpen
                ? "bg-[var(--surface-active)] text-[var(--text)]"
                : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
            }`}
          >
            <PanelRight className="h-3.5 w-3.5" />
          </button>
        </div>
      </header>

      {isLoadingThread ? (
        <div className="flex min-h-0 flex-1 items-center justify-center text-[13px] text-[var(--text-muted)]">
          Loading thread…
        </div>
      ) : isEmpty ? (
        <div className="flex min-h-0 flex-1 flex-col justify-center">
          <p className="mx-auto mb-6 w-full max-w-[740px] px-4 text-[14px] text-[var(--text-secondary)]">What should we work on?</p>
          <Composer />
          <div className="mx-auto mt-3 flex w-full max-w-[740px] flex-wrap gap-2 px-4">
            {STARTER_PROMPTS.map(([label, prompt]) => (
              <button key={label} type="button" onClick={() => void sendMessage(prompt)} className="rounded-md px-2 py-1 text-[13px] text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">{label}</button>
            ))}
          </div>
        </div>
      ) : (
        <MessageList sessionId={activeSessionId} messages={messages} />
      )}

      {!isEmpty && <Composer />}
    </div>
  );
}
