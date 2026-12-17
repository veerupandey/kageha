import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import {
  Archive, ArchiveRestore, BookOpen, CalendarClock, ChevronRight, Download, GitFork, Loader2, Moon,
  MoreHorizontal, PanelLeftClose, PanelLeftOpen, Pencil, Pin, Plus, Search, Settings,
  Sparkles, Sun, Trash2, Upload, X,
} from "lucide-react";
import { api } from "../../lib/api";
import { useAppStore } from "../../store/appStore";
import type { SecondaryView, SessionSummary } from "../../lib/types";

type SidebarTab = "all" | "archived";
type StatusKind = "handoff" | "vault" | "waiting_input" | "approval" | "failed" | "running" | "idle";
type SidebarSession = SessionSummary;
interface RunHint { status: string; blocking: boolean; handoff: boolean }
interface CalBounds { today: number; yesterday: number; week: number }

const GROUP_ORDER = ["Needs attention", "Running", "Pinned", "Today", "Yesterday", "Past 7 days", "Earlier"] as const;
const COLLAPSED_GROUPS_KEY = "kageha.sidebarCollapsedGroups.v1";

function loadCollapsedGroups(): Record<string, boolean> {
  try {
    const raw = JSON.parse(localStorage.getItem(COLLAPSED_GROUPS_KEY) || "null") as unknown;
    return raw && typeof raw === "object" && !Array.isArray(raw) ? (raw as Record<string, boolean>) : {};
  } catch { return {}; }
}
const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"] as const;
const RING = "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent-ring)]";
const ICON_BTN = `flex h-8 w-8 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] ${RING}`;
const NAV_ROW = `flex h-8 w-full items-center justify-between gap-2 rounded-md px-2.5 text-control transition ${RING}`;
const MENU_ITEM = "flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-1.5 text-[var(--text)] outline-none hover:bg-[var(--surface-hover)] focus:bg-[var(--surface-hover)]";
const ROW_ACT = `flex h-5 w-5 items-center justify-center rounded text-[var(--text-muted)] transition hover:bg-[var(--bg)] hover:text-[var(--text)] focus-visible:opacity-100 ${RING}`;

const toMs = (ts: number) => (ts > 1e12 ? ts : ts * 1000);
const isMobile = () => typeof window !== "undefined" && window.innerWidth < 768;
function getCalBounds(nowMs: number): CalBounds {
  const d = new Date(nowMs);
  return {
    today: new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime(),
    yesterday: new Date(d.getFullYear(), d.getMonth(), d.getDate() - 1).getTime(),
    week: new Date(d.getFullYear(), d.getMonth(), d.getDate() - 7).getTime(),
  };
}

function groupLabel(updatedSec: number, pinned: boolean | undefined, b: CalBounds): string {
  if (pinned) return "Pinned";
  if (!updatedSec) return "Earlier";
  const ms = toMs(updatedSec);
  return ms >= b.today ? "Today" : ms >= b.yesterday ? "Yesterday" : ms >= b.week ? "Past 7 days" : "Earlier";
}

function formatRelTime(updatedSec: number, nowMs: number, b: CalBounds): string {
  if (!updatedSec) return "";
  const ms = toMs(updatedSec);
  if (ms >= b.today) {
    const s = Math.max(0, Math.floor((nowMs - ms) / 1000));
    return s < 60 ? "now" : s < 3600 ? `${Math.floor(s / 60)}m` : `${Math.floor(s / 3600)}h`;
  }
  if (ms >= b.yesterday) return "Yesterday";
  const d = new Date(ms);
  return ms >= b.week ? DAYS[d.getDay()] : `${MONTHS[d.getMonth()]} ${d.getDate()}`;
}

function deriveState(item: SidebarSession, run: RunHint | undefined, inInbox: boolean): { kind: StatusKind; label: string | null; keywords: string } {
  const lc = (item.lifecycle_status || item.status || "").toLowerCase();
  const ap = item.pending_approval;
  const apAct = (ap?.action || "").toLowerCase();
  const rk = item.remote_active || item.remote_host_id ? " remote" : "";
  if (run?.handoff || lc.includes("handoff")) return { kind: "handoff", label: "Browser handoff", keywords: `waiting handoff browser${rk}` };
  if (lc.includes("vault") || apAct.includes("vault")) return { kind: "vault", label: "Vault unlock", keywords: `waiting approval vault${rk}` };
  if (lc.includes("input") || lc.includes("question") || apAct === "ask_user" || apAct === "question" || Boolean(ap?.fields?.length)) {
    return { kind: "waiting_input", label: "Waiting for input", keywords: `waiting input${rk}` };
  }
  if (run?.blocking || run?.status === "waiting_approval" || Boolean(ap) || lc.includes("approval") || lc.includes("waiting")) {
    return { kind: "approval", label: "Approval needed", keywords: `waiting approval${rk}` };
  }
  if (run?.status === "error" || lc === "failed" || lc === "error" || lc === "interrupted") {
    return { kind: "failed", label: lc === "interrupted" ? "Interrupted" : "Failed", keywords: `failed error interrupted${rk}` };
  }
  if (run?.status === "streaming" || item.active || Boolean(item.active_turn?.turn_id) || lc === "running" || lc === "streaming") {
    return { kind: "running", label: null, keywords: `running active${rk}` };
  }
  return inInbox
    ? { kind: "approval", label: "Needs attention", keywords: `waiting approval attention${rk}` }
    : { kind: "idle", label: null, keywords: rk.trim() };
}

const threadTitle = (item: SidebarSession) =>
  (!item.title || item.title === "New thread" ? item.first_user_message?.trim() : item.title) || "New thread";

function openSessionResponsive(id: string) {
  const s = useAppStore.getState();
  void s.openSession(id);
  if (isMobile()) s.setSidebarOpen(false);
}

function exportThread(id: string) {
  const a = document.createElement("a");
  a.href = api.exportSessionUrl(id);
  a.download = `kageha-session-${id}.zip`;
  a.click();
}

interface ThreadRowProps {
  item: SidebarSession;
  isActive: boolean;
  isHighlighted: boolean;
  isEditing: boolean;
  isConfirmingDelete: boolean;
  inWorkInbox: boolean;
  personaName: string;
  nowMs: number;
  bounds: CalBounds;
  onStartRename: (id: string) => void;
  onEndRename: () => void;
  onRequestDelete: (id: string) => void;
  onClearDelete: () => void;
}

const ThreadRow = memo(function ThreadRow({
  item, isActive, isHighlighted, isEditing, isConfirmingDelete, inWorkInbox, personaName, nowMs, bounds,
  onStartRename, onEndRename, onRequestDelete, onClearDelete,
}: ThreadRowProps) {
  const runKey = useAppStore((s) => {
    const r = s.runsById[item.session_id];
    if (!r) return "";
    const blocking = Boolean(r.pendingApprovals?.some((a) => a.nonblocking !== true) || (r.pendingApproval && r.pendingApproval.nonblocking !== true));
    return `${r.status}|${blocking ? 1 : 0}|${r.browserHandoff ? 1 : 0}`;
  });
  const [menuOpen, setMenuOpen] = useState(false);
  const [draftTitle, setDraftTitle] = useState("");
  const rowRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const cancelledRef = useRef(false);

  const beginRename = () => { setDraftTitle(item.title || ""); onStartRename(item.session_id); };
  const commitRename = () => {
    const next = draftTitle.trim();
    if (next && next !== (item.title || "")) void useAppStore.getState().renameSession(item.session_id, next);
    onEndRename();
  };

  useEffect(() => {
    if (!isEditing) return;
    cancelledRef.current = false;
    inputRef.current?.focus();
    inputRef.current?.select();
  }, [isEditing]);
  useEffect(() => { if (isHighlighted) rowRef.current?.scrollIntoView?.({ block: "nearest" }); }, [isHighlighted]);

  let runHint: RunHint | undefined;
  if (runKey) {
    const [status, b, h] = runKey.split("|");
    runHint = { status, blocking: b === "1", handoff: h === "1" };
  }
  const { kind, label: statusLabel } = deriveState(item, runHint, inWorkInbox);
  const isRemote = Boolean(item.remote_active || item.remote_host_id);
  const showPersona = Boolean(item.persona_id && item.persona_id !== "main");
  const showProject = Boolean(item.project?.name);
  const hasMeta = Boolean(isRemote || showPersona || showProject);
  const relTime = formatRelTime(item.updated_at || 0, nowMs, bounds);
  const title = threadTitle(item).replace(/\s+/g, " ");

  return (
    <div
      ref={rowRef}
      data-highlighted={isHighlighted ? "true" : undefined}
      className={`group relative flex items-start gap-2 rounded-md py-1.5 pr-2 pl-2.5 text-control transition ${
        isActive ? "bg-[var(--surface-active)] text-[var(--text)]"
          : isHighlighted ? "bg-[var(--surface-hover)] text-[var(--text)] ring-1 ring-[var(--accent-ring)]"
          : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
      }`}
    >
      {kind !== "idle" && (
        <span
          className={`mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full ${
            kind === "running"
              ? "animate-pulse motion-reduce:animate-none bg-[var(--accent)]"
              : kind === "failed"
                ? "bg-[var(--danger)]"
                : "bg-[var(--warning)]"
          }`}
          title={statusLabel || "Running"}
        />
      )}

      {isConfirmingDelete ? (
        <div className="flex min-w-0 flex-1 flex-col gap-1 py-0.5 text-xs" onKeyDown={(e) => { if (e.key === "Escape") { e.preventDefault(); onClearDelete(); } }}>
          <div className="flex items-center justify-between gap-1.5">
            <span className="truncate font-medium text-[var(--danger)]">Delete thread?</span>
            <div className="flex shrink-0 items-center gap-1">
              <button type="button" onClick={() => { onClearDelete(); void useAppStore.getState().deleteSession(item.session_id); }} className={`rounded-md bg-[var(--danger)] px-2 py-0.5 text-meta font-medium text-white transition hover:opacity-90 ${RING}`}>Delete</button>
              <button type="button" onClick={onClearDelete} className={`rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-2 py-0.5 text-meta text-[var(--text-secondary)] transition hover:text-[var(--text)] ${RING}`}>Cancel</button>
            </div>
          </div>
          {kind === "running" && <span className="text-meta text-[var(--warning)]">Currently running — deleting stops it</span>}
        </div>
      ) : isEditing ? (
        <input
          ref={inputRef}
          aria-label="Rename thread"
          value={draftTitle}
          onChange={(e) => setDraftTitle(e.target.value)}
          onBlur={() => { if (cancelledRef.current) { cancelledRef.current = false; return; } commitRename(); }}
          onKeyDown={(e) => {
            if (e.key === "Enter") { e.preventDefault(); commitRename(); }
            else if (e.key === "Escape") { e.preventDefault(); cancelledRef.current = true; onEndRename(); }
          }}
          className="min-w-0 flex-1 rounded-md border border-[var(--accent)] bg-[var(--bg)] px-1.5 py-0.5 text-control text-[var(--text)] ring-2 ring-[var(--accent-ring)] focus:outline-none"
        />
      ) : (
        <>
          <button type="button" onClick={() => openSessionResponsive(item.session_id)} onDoubleClick={beginRename} title={[title, relTime].filter(Boolean).join(" · ")} className={`min-w-0 flex-1 rounded text-left ${RING}`}>
            <span className="flex items-center gap-1">
              {item.pinned && <Pin className="h-[11px] w-[11px] shrink-0 text-[var(--text-muted)]" aria-hidden="true" />}
              <span className={`truncate leading-snug ${isActive ? "font-medium" : ""}`}>{title}</span>
            </span>
            {hasMeta && (
              <span className="mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-meta leading-tight text-[var(--text-muted)]">
                {isRemote && <span className="rounded border border-[var(--border-strong)] px-1 py-px text-meta text-[var(--text-secondary)]">Remote</span>}
                {showPersona && <span className="truncate">{personaName || item.persona_id}</span>}
                {showProject && (
                  <span className="inline-flex min-w-0 items-center gap-1 truncate">
                    <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: item.project?.color || "var(--accent)" }} />
                    <span className="truncate">{item.project?.name}</span>
                  </span>
                )}
              </span>
            )}
          </button>

          <div className="relative flex h-5 w-5 shrink-0 items-center pt-0.5">
            <div className={`absolute top-0 right-0 flex items-center gap-0.5 rounded-md pl-1 transition-opacity ${isActive ? "bg-[var(--surface-active)]" : "bg-[var(--surface-hover)]"} ${menuOpen ? "opacity-100" : "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100"}`}>
              <DropdownMenu.Root open={menuOpen} onOpenChange={setMenuOpen}>
                <DropdownMenu.Trigger asChild>
                  <button type="button" aria-label="Thread options" className={ROW_ACT}><MoreHorizontal className="h-3.5 w-3.5" /></button>
                </DropdownMenu.Trigger>
                <DropdownMenu.Portal>
                  <DropdownMenu.Content align="end" sideOffset={4} onCloseAutoFocus={(e) => e.preventDefault()} className="z-50 min-w-[160px] rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-1 text-xs shadow-xl">
                    <DropdownMenu.Item onSelect={beginRename} className={MENU_ITEM}><Pencil className="h-3.5 w-3.5" /> Rename</DropdownMenu.Item>
                    <DropdownMenu.Item onSelect={() => void useAppStore.getState().togglePinSession(item.session_id)} className={MENU_ITEM}><Pin className="h-3.5 w-3.5" /> {item.pinned ? "Unpin" : "Pin"}</DropdownMenu.Item>
                    <DropdownMenu.Item onSelect={() => void useAppStore.getState().forkSession(item.session_id)} className={MENU_ITEM}><GitFork className="h-3.5 w-3.5" /> Fork thread</DropdownMenu.Item>
                    <DropdownMenu.Item onSelect={() => exportThread(item.session_id)} className={MENU_ITEM}><Download className="h-3.5 w-3.5" /> Export (.zip)</DropdownMenu.Item>
                    <DropdownMenu.Item onSelect={() => void useAppStore.getState().archiveSession(item.session_id, !item.archived)} className={MENU_ITEM}>
                      {item.archived ? <ArchiveRestore className="h-3.5 w-3.5" /> : <Archive className="h-3.5 w-3.5" />}{item.archived ? "Restore" : "Archive"}
                    </DropdownMenu.Item>
                    <DropdownMenu.Separator className="my-1 h-px bg-[var(--border)]" />
                    <DropdownMenu.Item onSelect={() => onRequestDelete(item.session_id)} className="flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-1.5 text-[var(--danger)] outline-none hover:bg-[var(--danger-soft)] focus:bg-[var(--danger-soft)]">
                      <Trash2 className="h-3.5 w-3.5" /> Delete
                    </DropdownMenu.Item>
                  </DropdownMenu.Content>
                </DropdownMenu.Portal>
              </DropdownMenu.Root>
            </div>
          </div>
        </>
      )}
    </div>
  );
});

export function Sidebar({ collapsed = false }: { collapsed?: boolean } = {}) {
  const sessionsById = useAppStore((s) => s.sessionsById) as Record<string, SidebarSession>;
  const sessionOrder = useAppStore((s) => s.sessionOrder);
  const activeSessionId = useAppStore((s) => s.activeSessionId);
  const searchQuery = useAppStore((s) => s.searchQuery);
  const activeView = useAppStore((s) => s.activeView);
  const theme = useAppStore((s) => s.theme);
  const agents = useAppStore((s) => s.agents);
  const notificationsCount = useAppStore((s) => s.notifications?.length ?? 0);
  const workInboxAttention = useAppStore((s) => s.workInbox?.attention);
  const sessionsNextOffset = useAppStore((s) => s.sessionsNextOffset);
  const loadingMoreSessions = useAppStore((s) => s.loadingMoreSessions);

  // Primitive run-status signature keeps Sidebar immune to token-stream re-renders.
  const runStatusSig = useAppStore((s) => {
    let sig = "";
    for (const id of s.sessionOrder) {
      const r = s.runsById[id];
      if (!r) continue;
      const b = Boolean(r.pendingApprovals?.some((a) => a.nonblocking !== true) || (r.pendingApproval && r.pendingApproval.nonblocking !== true));
      if (r.status !== "idle" || b || r.browserHandoff) sig += `${id}|${r.status}|${b ? 1 : 0}|${r.browserHandoff ? 1 : 0};`;
    }
    return sig;
  });

  const [tabState, setTabState] = useState<{ tab: SidebarTab; atSessionId: string | null }>({ tab: "all", atSessionId: activeSessionId });
  const [editingId, setEditingId] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<{ id: string; scope: string } | null>(null);
  const [highlight, setHighlight] = useState<{ index: number; scope: string }>({ index: -1, scope: "" });
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>(loadCollapsedGroups);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const importInputRef = useRef<HTMLInputElement>(null);

  const toggleGroup = useCallback((name: string) => {
    setCollapsedGroups((prev) => {
      const next = { ...prev, [name]: !prev[name] };
      try { localStorage.setItem(COLLAPSED_GROUPS_KEY, JSON.stringify(next)); } catch { /* ignore */ }
      return next;
    });
  }, []);

  const runHintMap = useMemo(() => {
    const map = new Map<string, RunHint>();
    for (const part of runStatusSig.split(";")) {
      if (!part) continue;
      const [id, status, b, h] = part.split("|");
      map.set(id, { status, blocking: b === "1", handoff: h === "1" });
    }
    return map;
  }, [runStatusSig]);

  const personaNameById = useMemo(() => new Map((agents ?? []).map((a) => [a.id, a.name])), [agents]);
  const workInboxIds = useMemo(() => new Set((workInboxAttention ?? []).map((a) => a.session).filter(Boolean)), [workInboxAttention]);

  const activeSession = activeSessionId ? sessionsById[activeSessionId] : undefined;
  const tab: SidebarTab = tabState.tab === "archived" && activeSessionId !== tabState.atSessionId && activeSession && !activeSession.archived ? "all" : tabState.tab;

  const setTab = useCallback((next: SidebarTab) => setTabState({ tab: next, atSessionId: useAppStore.getState().activeSessionId }), []);
  const scope = `${tab}|${activeSessionId ?? ""}|${searchQuery}`;
  const confirmDeleteId = confirmDelete?.scope === scope ? confirmDelete.id : null;
  const highlightedIndex = highlight.scope === scope ? highlight.index : -1;

  useEffect(() => { const id = window.setInterval(() => setNowMs(Date.now()), 60_000); return () => window.clearInterval(id); }, []);
  useEffect(() => {
    if (!confirmDeleteId) return;
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setConfirmDelete(null); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [confirmDeleteId]);

  const bounds = useMemo(() => getCalBounds(nowMs), [nowMs]);
  const q = searchQuery.trim().toLowerCase();

  const { groups, flatVisible, archivedMatches, activeMatches, runningCount } = useMemo(() => {
    const map = new Map<string, SidebarSession[]>();
    let archivedHits = 0, activeHits = 0, running = 0;
    for (const id of sessionOrder) {
      const item = sessionsById[id];
      if (!item) continue;
      const inInbox = workInboxIds.has(id);
      const st = deriveState(item, runHintMap.get(id), inInbox);
      if (!item.archived && st.kind === "running") running++;
      const needsAttn = !item.archived && ((st.kind !== "idle" && st.kind !== "running") || inInbox);
      const isRunning = !item.archived && st.kind === "running";
      const persona = item.persona_id ? (personaNameById.get(item.persona_id) ?? "") : "";
      const pid = item.persona_id && item.persona_id !== "main" ? item.persona_id : "";
      const hit = !q || `${threadTitle(item)} ${item.project?.name || ""} ${persona} ${pid} ${item.model_override || ""} ${st.keywords}`.toLowerCase().includes(q);
      if (q && hit) { if (item.archived) archivedHits++; else activeHits++; }
      const inTab = tab === "archived" ? Boolean(item.archived) : !item.archived;
      if (!inTab || !hit) continue;
      const g = needsAttn ? "Needs attention" : isRunning ? "Running" : groupLabel(item.updated_at || 0, item.pinned, bounds);
      const list = map.get(g) ?? [];
      list.push(item);
      map.set(g, list);
    }
    const ordered = GROUP_ORDER.filter((g) => map.has(g)).map((name) => ({ name, items: map.get(name)! }));
    const visible = ordered.flatMap((g) => (!q && collapsedGroups[g.name] ? [] : g.items));
    return {
      groups: ordered, flatVisible: visible, archivedMatches: archivedHits, activeMatches: activeHits, runningCount: running,
    };
  }, [sessionOrder, sessionsById, workInboxIds, runHintMap, personaNameById, q, tab, bounds, collapsedGroups]);

  const workAttentionCount = workInboxAttention?.length ?? 0;
  const inboxBadgeCount = notificationsCount + workAttentionCount;

  const handleCreateSession = useCallback(() => {
    setTab("all");
    const s = useAppStore.getState();
    void s.createSession();
    if (isMobile()) s.setSidebarOpen(false);
  }, [setTab]);
  const handleStartRename = useCallback((id: string) => { setConfirmDelete(null); setEditingId(id); }, []);
  const handleEndRename = useCallback(() => setEditingId(null), []);
  const handleRequestDelete = useCallback((id: string) => { setEditingId(null); setConfirmDelete({ id, scope }); }, [scope]);
  const handleClearDelete = useCallback(() => setConfirmDelete(null), []);
  const toggleView = useCallback((view: Exclude<SecondaryView, null>) => {
    const s = useAppStore.getState();
    s.setActiveView(s.activeView === view ? null : view);
    if (isMobile()) s.setSidebarOpen(false);
  }, []);
  const handleToggleTheme = useCallback(() => {
    const s = useAppStore.getState();
    s.toggleTheme();
  }, []);

  const utilityNav: Array<{ view: Exclude<SecondaryView, null>; label: string; icon: ReactNode; badge?: number; urgent?: boolean }> = [
    { view: "schedules", label: "Inbox & Schedules", icon: <CalendarClock className="h-4 w-4 shrink-0" />, badge: inboxBadgeCount, urgent: workAttentionCount > 0 },
    { view: "knowledge", label: "Knowledge", icon: <BookOpen className="h-4 w-4 shrink-0" /> },
  ];
  const themeLabel = theme === "dark" ? "Switch to light mode" : "Switch to dark mode";

  if (collapsed) {
    return (
      <aside aria-label="Sidebar rail" className="flex h-full w-12 shrink-0 flex-col items-center justify-between border-r border-[var(--border)] bg-[var(--bg-subtle)] py-2 select-none">
        <div className="flex flex-col items-center gap-1">
          <span title={runningCount > 0 ? `${runningCount} running` : "Kageha"} className="relative mb-1 flex h-7 w-7 items-center justify-center rounded-md bg-[var(--accent-soft)] text-[var(--accent)]">
            <Sparkles className="h-3.5 w-3.5" aria-hidden="true" />
            {runningCount > 0 && (
              <span aria-label={`${runningCount} running`} className="absolute -top-0.5 -right-0.5 h-2 w-2 animate-pulse motion-reduce:animate-none rounded-full bg-[var(--accent)] ring-2 ring-[var(--bg-subtle)]" />
            )}
          </span>
          <button type="button" aria-label="Expand sidebar" title="Expand sidebar (⌘B)" onClick={() => useAppStore.getState().setSidebarOpen(true)} className={ICON_BTN}><PanelLeftOpen className="h-4 w-4" /></button>
          <button type="button" aria-label="New thread" title="New thread (⌘N)" onClick={handleCreateSession} className={ICON_BTN}><Plus className="h-4 w-4" /></button>
          <button type="button" aria-label="Command palette (⌘K)" title="Command palette (⌘K)" onClick={() => useAppStore.getState().setCommandPaletteOpen(true)} className={ICON_BTN}><Search className="h-4 w-4" /></button>
        </div>
        <div className="flex flex-col items-center gap-1">
          {utilityNav.map((item) => {
            const isCurrent = activeView === item.view;
            const ariaLabel = item.badge && item.badge > 0 ? `${item.label} (${item.badge})` : item.label;
            return (
              <button key={item.view} type="button" aria-label={ariaLabel} aria-current={isCurrent ? "page" : undefined} title={ariaLabel} onClick={() => toggleView(item.view)} className={`relative ${ICON_BTN} ${isCurrent ? "bg-[var(--surface-active)] text-[var(--text)]" : ""}`}>
                {item.icon}
                {item.badge !== undefined && item.badge > 0 && (
                  <span aria-hidden="true" className={`absolute -top-1 -right-1 flex h-3.5 min-w-[14px] items-center justify-center rounded-full px-1 text-[10px] font-semibold leading-none text-white ring-2 ring-[var(--bg-subtle)] ${item.urgent ? "bg-[var(--warning)]" : "bg-[var(--accent)]"}`}>
                    {item.badge > 9 ? "9+" : item.badge}
                  </span>
                )}
              </button>
            );
          })}
          <span className="my-0.5 h-px w-6 bg-[var(--border)]" />
          <button type="button" aria-label={themeLabel} title={themeLabel} onClick={handleToggleTheme} className={ICON_BTN}>{theme === "dark" ? <Sun className="h-4 w-4" /> : <Moon className="h-4 w-4" />}</button>
          <button type="button" aria-label="Settings" aria-current={activeView === "settings" ? "page" : undefined} title="Settings (⌘,)" onClick={() => toggleView("settings")} className={`${ICON_BTN} ${activeView === "settings" ? "bg-[var(--surface-active)] text-[var(--text)]" : ""}`}><Settings className="h-4 w-4" /></button>
        </div>
      </aside>
    );
  }

  return (
    <aside aria-label="Sidebar" className="flex h-full w-full min-w-0 flex-col border-r border-[var(--border)] bg-[var(--bg-subtle)] select-none">
      <input ref={importInputRef} type="file" accept=".zip,application/zip" className="hidden" onChange={(e) => { const f = e.target.files?.[0]; e.target.value = ""; if (f) void useAppStore.getState().importSession(f); }} />

      <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-[var(--border)] px-3">
        <div className="flex min-w-0 items-center gap-2">
          <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-[var(--accent-soft)] text-[var(--accent)]"><Sparkles className="h-3 w-3" /></span>
          <span className="truncate text-control font-semibold leading-none tracking-tight text-[var(--text)]">Kageha</span>
        </div>
        <button type="button" aria-label="Collapse sidebar" title="Collapse sidebar (⌘B)" onClick={() => useAppStore.getState().setSidebarOpen(false)} className={`flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] ${RING}`}><PanelLeftClose className="h-3.5 w-3.5" /></button>
      </div>

      <div className="flex items-center gap-1.5 px-2.5 pt-2.5 pb-1.5">
        <button type="button" onClick={handleCreateSession} title="New thread (⌘N)" aria-label="New thread (⌘N)" className={`flex h-8 flex-1 items-center justify-center gap-1.5 rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-2.5 text-control font-medium text-[var(--text)] transition hover:border-[var(--accent)] hover:bg-[var(--surface-hover)] ${RING}`}>
          <Plus className="h-3.5 w-3.5 text-[var(--accent)]" /><span>New thread</span>
        </button>

      </div>

      <div className="flex items-center gap-1.5 px-2.5 pb-2">
        <div className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1 text-xs transition focus-within:border-[var(--accent)] focus-within:ring-2 focus-within:ring-[var(--accent-ring)]">
          <Search className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
          <input
            type="text"
            aria-label="Filter threads"
            value={searchQuery}
            onChange={(e) => useAppStore.getState().setSearchQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown" && flatVisible.length > 0) { e.preventDefault(); setHighlight({ scope, index: (highlightedIndex + 1) % flatVisible.length }); }
              else if (e.key === "ArrowUp" && flatVisible.length > 0) { e.preventDefault(); setHighlight({ scope, index: highlightedIndex <= 0 ? flatVisible.length - 1 : highlightedIndex - 1 }); }
              else if (e.key === "Enter" && flatVisible.length > 0) { const target = flatVisible[highlightedIndex >= 0 ? highlightedIndex : 0]; if (target) { e.preventDefault(); openSessionResponsive(target.session_id); } }
              else if (e.key === "Escape") { e.preventDefault(); setHighlight({ scope, index: -1 }); if (searchQuery) useAppStore.getState().setSearchQuery(""); else e.currentTarget.blur(); }
            }}
            placeholder={tab === "archived" ? "Filter archived…" : "Filter threads…"}
            className="w-full bg-transparent text-body text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none"
          />
          {searchQuery && <button type="button" aria-label="Clear filter" onClick={() => useAppStore.getState().setSearchQuery("")} className="shrink-0 text-[var(--text-muted)] transition hover:text-[var(--text)]"><X className="h-3 w-3" /></button>}
        </div>
        <button type="button" aria-label="Open command palette" title="Command palette (⌘K)" onClick={() => useAppStore.getState().setCommandPaletteOpen(true)} className={`flex h-7 shrink-0 items-center justify-center rounded-md border border-[var(--border)] bg-[var(--surface)] px-1.5 font-mono text-meta font-medium text-[var(--text-muted)] transition hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] ${RING}`}>⌘K</button>
      </div>

      <nav className="flex-1 overflow-y-auto px-2 pb-2" aria-label="Threads">
        {groups.length === 0 ? (
          <div className="flex flex-col items-center gap-2 px-3 py-8 text-center text-xs text-[var(--text-muted)]">
            <span>{q ? "No matching threads" : tab === "archived" ? "No archived threads" : "Start a new thread to begin"}</span>
            {q && (
              <div className="flex flex-col items-center gap-1.5">
                <button type="button" onClick={() => useAppStore.getState().setSearchQuery("")} className={`rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-2.5 py-1 text-meta font-medium text-[var(--text)] transition hover:bg-[var(--surface-hover)] ${RING}`}>Clear filter</button>
                {tab !== "archived" && archivedMatches > 0 && (
                  <button type="button" onClick={() => setTab("archived")} className={`rounded px-1 text-meta font-medium text-[var(--accent)] hover:underline ${RING}`}>{archivedMatches} {archivedMatches === 1 ? "match" : "matches"} in Archived →</button>
                )}
                {tab === "archived" && activeMatches > 0 && (
                  <button type="button" onClick={() => setTab("all")} className={`rounded px-1 text-meta font-medium text-[var(--accent)] hover:underline ${RING}`}>{activeMatches} {activeMatches === 1 ? "match" : "matches"} in All →</button>
                )}
              </div>
            )}
          </div>
        ) : (
          groups.map((group) => {
            const isCollapsed = !q && Boolean(collapsedGroups[group.name]);
            return (
              <div key={group.name} className={group.name === "Pinned" ? "mb-2.5 border-b border-[var(--border)] pb-2.5" : "mb-2.5"}>
                <button
                  type="button"
                  aria-expanded={!isCollapsed}
                  onClick={() => toggleGroup(group.name)}
                  className={`sticky top-0 z-10 flex w-full items-center justify-between gap-1.5 rounded-md bg-[var(--bg-subtle)] px-2 py-1.5 text-meta font-medium text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)]/70 hover:text-[var(--text-secondary)] ${RING}`}
                >
                  <span className="truncate">{group.name}</span>
                  <span className="inline-flex shrink-0 items-center gap-1 text-[11px] tabular-nums opacity-75">
                    {isCollapsed && <span>{group.items.length}</span>}
                    <ChevronRight className={`h-3 w-3 transition-transform duration-150 ${isCollapsed ? "" : "rotate-90"}`} />
                  </span>
                </button>
                {!isCollapsed && (
                  <div className="mt-0.5 space-y-0.5">
                    {group.items.map((item) => (
                      <ThreadRow
                        key={item.session_id}
                        item={item}
                        isActive={item.session_id === activeSessionId}
                        isHighlighted={highlightedIndex >= 0 && flatVisible[highlightedIndex]?.session_id === item.session_id}
                        isEditing={editingId === item.session_id}
                        isConfirmingDelete={confirmDeleteId === item.session_id}
                        inWorkInbox={workInboxIds.has(item.session_id)}
                        personaName={item.persona_id ? (personaNameById.get(item.persona_id) ?? "") : ""}
                        nowMs={nowMs}
                        bounds={bounds}
                        onStartRename={handleStartRename}
                        onEndRename={handleEndRename}
                        onRequestDelete={handleRequestDelete}
                        onClearDelete={handleClearDelete}
                      />
                    ))}
                  </div>
                )}
              </div>
            );
          })
        )}

        {sessionsNextOffset !== null && !q && tab !== "archived" && (
          <div className="px-1 pt-1 pb-2">
            <button type="button" disabled={loadingMoreSessions} onClick={() => void useAppStore.getState().loadMoreSessions()} className={`flex w-full items-center justify-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface)] px-3 py-1.5 text-xs font-medium text-[var(--text-secondary)] transition hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-60 ${RING}`}>
              {loadingMoreSessions && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
              <span>{loadingMoreSessions ? "Loading…" : "Load more threads"}</span>
            </button>
          </div>
        )}
        <div className="pt-2"><DropdownMenu.Root><DropdownMenu.Trigger asChild><button type="button" aria-label="Thread list options" className={`${NAV_ROW} text-[var(--text-muted)]`}>{tab === "archived" ? "Archived threads" : "More"}<MoreHorizontal className="h-4 w-4" /></button></DropdownMenu.Trigger>
          <DropdownMenu.Portal><DropdownMenu.Content align="start" className="z-50 rounded-xl border border-[var(--border)] bg-[var(--surface-elevated)] p-1 text-control shadow-xl">
            <DropdownMenu.Item className={MENU_ITEM} onSelect={() => setTab(tab === "archived" ? "all" : "archived")}>{tab === "archived" ? "Recent threads" : "Archived threads"}</DropdownMenu.Item>
            <DropdownMenu.Item className={MENU_ITEM} onSelect={() => importInputRef.current?.click()}><Upload className="h-3.5 w-3.5" />Import thread (.zip)</DropdownMenu.Item>
          </DropdownMenu.Content></DropdownMenu.Portal>
        </DropdownMenu.Root></div>
      </nav>

      <div className="space-y-0.5 border-t border-[var(--border)] px-2 py-1.5" role="navigation" aria-label="Workspace">
        {utilityNav.map((item) => {
          const isCurrent = activeView === item.view;
          return (
            <button key={item.view} type="button" aria-current={isCurrent ? "page" : undefined} onClick={() => toggleView(item.view)} className={`${NAV_ROW} ${isCurrent ? "bg-[var(--surface-active)] font-medium text-[var(--text)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"}`}>
              <span className="flex min-w-0 items-center gap-2">{item.icon}<span className="truncate">{item.label}</span></span>
              {item.badge !== undefined && item.badge > 0 && (
                <span className={`shrink-0 rounded-full px-1.5 py-0.5 text-meta font-semibold tabular-nums leading-none ${item.urgent ? "bg-[var(--warning-soft)] text-[var(--warning)]" : "bg-[var(--accent-soft)] text-[var(--accent)]"}`}>
                  {item.badge > 99 ? "99+" : item.badge}
                </span>
              )}
            </button>
          );
        })}
      </div>

      <div className="flex items-center justify-between gap-1 border-t border-[var(--border)] px-2 py-1.5">
        <button type="button" aria-label="Settings" aria-current={activeView === "settings" ? "page" : undefined} title="Settings (⌘,)" onClick={() => toggleView("settings")} className={`flex-1 ${NAV_ROW} ${activeView === "settings" ? "bg-[var(--surface-active)] font-medium text-[var(--text)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"}`}>
          <span className="flex items-center gap-2"><Settings className="h-4 w-4 shrink-0" /><span>Settings</span></span>
          <kbd className="font-mono text-meta text-[var(--text-muted)]">⌘,</kbd>
        </button>
        <button type="button" aria-label={themeLabel} title={themeLabel} onClick={handleToggleTheme} className={`shrink-0 ${ICON_BTN}`}>
          {theme === "dark" ? <Sun className="h-4 w-4" /> : <Moon className="h-4 w-4" />}
        </button>
      </div>
    </aside>
  );
}
