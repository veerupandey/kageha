import { useState } from "react";
import { Compass, FileText, FolderSearch, PanelLeftOpen, PanelRight, Pencil, Sparkles, Zap } from "lucide-react";
import { useAppStore } from "../../store/appStore";
import { MessageList } from "./MessageList";
import { Composer } from "./Composer";
import { MeterChip } from "./MeterChip";
import { RemoteTargetChip } from "./RemoteTargetChip";
import { LivingDesk } from "../desk/LivingDesk";

const STARTER_PROMPTS = [
  { label: "Summarize my work", hint: "Recent progress & open items", prompt: "Summarize my recent work and open items", Icon: FileText },
  { label: "Inspect workspace", hint: "Audit code & suggest improvements", prompt: "Inspect the current workspace and suggest improvements", Icon: FolderSearch },
  { label: "Research a topic", hint: "Gather sources & synthesize notes", prompt: "Help me research a topic", Icon: Compass },
  { label: "Automate a task", hint: "Plan & run a multi-step workflow", prompt: "Help me plan and automate a recurring task", Icon: Zap },
] as const;

function greetingText() {
  const h = new Date().getHours();
  return h < 12 ? "Good morning" : h < 18 ? "Good afternoon" : "Good evening";
}

const EMPTY_MESSAGES: NonNullable<ReturnType<typeof useAppStore.getState>["detailsById"][string]>["messages"] = [];

export function ThreadView() {
  const activeSessionId = useAppStore((s) => s.activeSessionId);
  const loadingSessionId = useAppStore((s) => s.loadingSessionId);
  const detail = useAppStore((s) => (s.activeSessionId ? s.detailsById[s.activeSessionId] : undefined));
  const summary = useAppStore((s) => (s.activeSessionId ? s.sessionsById[s.activeSessionId] : undefined));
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
  const isEmpty = useAppStore((s) => {
    if (isLoadingThread || messages.length) return false;
    const run = activeSessionId ? s.runsById[activeSessionId] : undefined;
    return !run || !(run.liveText || run.liveThinking || run.error || run.toolOrder.length
      || run.taskPlan || run.pendingApproval || run.browserHandoff || run.status === "streaming");
  });

  const commitTitle = () => {
    setEditingTitle(false);
    if (activeSessionId && titleDraft.trim() && titleDraft.trim() !== title) {
      void renameSession(activeSessionId, titleDraft);
    }
  };

  return (
    <div className="flex h-full min-h-0 flex-col bg-[var(--bg)]">
      <header className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-[var(--border)] px-3">
        <div className="flex min-w-0 flex-1 items-center gap-1.5">
          {!sidebarOpen && (
            <button type="button" onClick={() => setSidebarOpen(true)} title="Open sidebar (⌘B)" aria-label="Open sidebar"
              className="relative flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] md:hidden">
              <PanelLeftOpen className="h-4 w-4" />
            </button>
          )}
          {editingTitle ? (
            <input autoFocus value={titleDraft} onChange={(e) => setTitleDraft(e.target.value)} onBlur={commitTitle}
              onKeyDown={(e) => { if (e.key === "Enter") commitTitle(); else if (e.key === "Escape") setEditingTitle(false); }}
              className="min-w-0 flex-1 max-w-sm rounded-md border border-[var(--accent)]/50 bg-[var(--surface)] px-2 py-0.5 text-[14px] font-medium text-[var(--text)] focus:outline-none" />
          ) : activeSessionId ? (
            <button type="button" onClick={() => { setTitleDraft(title); setEditingTitle(true); }} title="Click to rename thread"
              className="group flex min-w-0 items-center gap-1.5 rounded-md px-1.5 py-0.5 text-left transition hover:bg-[var(--surface-hover)]">
              <h1 className="truncate text-[13px] font-medium tracking-tight text-[var(--text)]">{title}</h1>
              <Pencil className="h-3 w-3 shrink-0 text-[var(--text-muted)] opacity-0 transition group-hover:opacity-100" />
            </button>
          ) : (
            <h1 className="truncate px-1.5 py-0.5 text-[13px] font-medium tracking-tight text-[var(--text)]">{title}</h1>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <RemoteTargetChip sessionId={activeSessionId} />
          <MeterChip sessionId={activeSessionId} />
          <button type="button" onClick={() => setInspectorOpen(!inspectorOpen)} title="Toggle agent panel (⌘\)"
            aria-label="Toggle agent panel" aria-pressed={inspectorOpen}
            className={`relative flex h-7 items-center gap-1.5 rounded-md px-2 text-[13px] transition ${
              inspectorOpen ? "bg-[var(--surface-active)] text-[var(--text)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
            }`}>
            <PanelRight className="h-3.5 w-3.5" />
          </button>
        </div>
      </header>

      {isLoadingThread ? (
        <div className="flex min-h-0 flex-1 items-center justify-center text-[13px] text-[var(--text-muted)]">
          Loading thread…
        </div>
      ) : isEmpty ? (
        <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">
          <div className="my-auto w-full py-4">
            <div className="kageha-fade-in relative mx-auto mb-5 flex w-full max-w-[740px] flex-col items-center px-4 text-center">
              <div aria-hidden="true" className="pointer-events-none absolute -top-12 h-32 w-72 rounded-full bg-[var(--accent)]/12 blur-3xl" />
              <div className="relative mb-3 flex h-11 w-11 items-center justify-center rounded-2xl border border-[var(--accent-ring)] bg-[var(--accent-soft)] text-[var(--accent)] shadow-sm">
                <Sparkles className="h-5 w-5" />
              </div>
              <h2 className="relative text-xl font-semibold tracking-tight text-[var(--text)]">
                {greetingText()}
              </h2>
              <p className="relative mt-1 text-[13px] text-[var(--text-muted)]">
                What should we build, research, or automate?
              </p>
            </div>
            <LivingDesk />
            <div className="kageha-fade-in mx-auto mt-3 grid w-full max-w-[740px] grid-cols-1 gap-2 px-4 sm:grid-cols-2">
              {STARTER_PROMPTS.map(({ label, hint, prompt, Icon }) => (
                <button
                  key={label}
                  type="button"
                  onClick={() => void sendMessage(prompt)}
                  className="group flex items-start gap-2.5 rounded-xl border border-[var(--border)] bg-[var(--surface)]/70 px-3.5 py-2.5 text-left transition hover:-translate-y-px hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-ring)]"
                >
                  <span className="mt-0.5 flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-[var(--bg-subtle)] text-[var(--text-muted)] transition group-hover:bg-[var(--accent-soft)] group-hover:text-[var(--accent)]">
                    <Icon className="h-3.5 w-3.5" />
                  </span>
                  <span className="min-w-0">
                    <span className="block text-[13px] font-medium text-[var(--text)]">{label}</span>
                    <span className="block truncate text-xs text-[var(--text-muted)]">{hint}</span>
                  </span>
                </button>
              ))}
            </div>
          </div>
        </div>
      ) : (
        <MessageList sessionId={activeSessionId} messages={messages} />
      )}
      <Composer />
    </div>
  );
}
