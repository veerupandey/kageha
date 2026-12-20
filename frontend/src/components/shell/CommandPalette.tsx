import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import {
  AppWindow,
  BookOpen,
  CalendarClock,
  FolderOpen,
  Globe,
  LayoutPanelTop,
  MessageSquare,
  Monitor,
  Moon,
  Plus,
  Search,
  Settings,
  Sparkles,
  Sun,
  Terminal,
  Users,
} from "lucide-react";
import { api } from "../../lib/api";
import type { SecondaryView, StageTabId } from "../../lib/types";
import { useAppStore } from "../../store/appStore";

interface PaletteItem {
  id: string;
  group: string;
  label: string;
  hint?: string;
  icon: ReactNode;
  run: () => void;
}

const INSPECTOR_COMMANDS: ReadonlyArray<{ tab: StageTabId; label: string; icon: ReactNode; hint?: string }> = [
  { tab: "preview", label: "Open App Preview", icon: <AppWindow className="h-4 w-4" /> },
  { tab: "canvas", label: "Open Canvas", icon: <LayoutPanelTop className="h-4 w-4" /> },
  { tab: "browser", label: "Open Browser", hint: "⌘\\", icon: <Globe className="h-4 w-4" /> },
  { tab: "computer", label: "Open Local Computer", icon: <Monitor className="h-4 w-4" /> },
  { tab: "docker", label: "Open Linux Desktop", icon: <Terminal className="h-4 w-4" /> },
  { tab: "files", label: "Open Files", icon: <FolderOpen className="h-4 w-4" /> },
  { tab: "subagents", label: "Open Subagents", icon: <Users className="h-4 w-4" /> },
];

const VIEW_COMMANDS: ReadonlyArray<{
  view: Exclude<SecondaryView, null>;
  label: string;
  icon: ReactNode;
  hint?: string;
}> = [
  { view: "schedules", label: "Inbox & Schedules", icon: <CalendarClock className="h-4 w-4" /> },
  { view: "knowledge", label: "Knowledge", icon: <BookOpen className="h-4 w-4" /> },
  { view: "settings", label: "Settings", hint: "⌘,", icon: <Settings className="h-4 w-4" /> },
];

export function CommandPalette() {
  const open = useAppStore((s) => s.commandPaletteOpen);
  return open ? <CommandPaletteInner /> : null;
}

function CommandPaletteInner() {
  const open = useAppStore((s) => s.commandPaletteOpen);
  const sessionsById = useAppStore((s) => s.sessionsById);
  const sessionOrder = useAppStore((s) => s.sessionOrder);
  const modelsAll = useAppStore((s) => s.models.all);
  const theme = useAppStore((s) => s.theme);

  const [query, setQuery] = useState("");
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [recallItems, setRecallItems] = useState<PaletteItem[]>([]);
  const listRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const q = query.trim();
    if (q.length < 2) {
      setRecallItems([]);
      return;
    }
    const controller = new AbortController();
    const timer = window.setTimeout(() => {
      void api.recall(q, 8, controller.signal)
        .then((res) => {
          if (controller.signal.aborted) return;
          const mapped: PaletteItem[] = (res.items ?? []).map((item) => {
            const group = item.kind === "knowledge" ? "Knowledge Base"
              : item.kind === "app" ? "Personal Apps"
              : item.kind === "canvas" ? "Canvas Boards" : "Thread Matches";
            const icon = item.kind === "knowledge" ? <BookOpen className="h-3.5 w-3.5" />
              : item.kind === "app" ? <Sparkles className="h-3.5 w-3.5" />
              : item.kind === "canvas" ? <LayoutPanelTop className="h-3.5 w-3.5" />
              : <MessageSquare className="h-3.5 w-3.5" />;
            return {
              id: `recall-${item.id}`,
              group,
              label: item.title,
              hint: item.snippet ? `${item.meta ? `${item.meta} · ` : ""}${item.snippet.slice(0, 64)}` : item.meta,
              icon,
              run: () => {
                const s = useAppStore.getState();
                s.setCommandPaletteOpen(false);
                if (item.kind === "knowledge") {
                  s.setActiveView("knowledge");
                } else if (item.kind === "canvas" && item.session_id) {
                  void s.openSession(item.session_id).then(() => useAppStore.getState().openStageTab("canvas"));
                } else if (item.kind === "app") {
                  if (item.session_id) void s.openSession(item.session_id);
                  else s.setActiveView(null);
                } else if (item.session_id) {
                  void s.openSession(item.session_id);
                }
              },
            };
          });
          setRecallItems(mapped);
        })
        .catch(() => { if (!controller.signal.aborted) setRecallItems([]); });
    }, 180);
    return () => { window.clearTimeout(timer); controller.abort(); };
  }, [query]);

  const items = useMemo<PaletteItem[]>(() => {
    const exec = (fn: (s: ReturnType<typeof useAppStore.getState>) => unknown) => () => {
      const s = useAppStore.getState();
      s.setCommandPaletteOpen(false);
      void fn(s);
    };
    const list: PaletteItem[] = [
      { id: "new-thread", group: "Actions", label: "New Thread", hint: "⌘N", icon: <Plus className="h-4 w-4" />, run: exec((s) => s.createSession()) },
      ...INSPECTOR_COMMANDS.map((c) => ({
        id: `inspector-${c.tab}`,
        group: "Actions",
        label: c.label,
        hint: c.hint,
        icon: c.icon,
        run: exec((s) => s.openStageTab(c.tab)),
      })),
      ...VIEW_COMMANDS.map((c) => ({
        id: `view-${c.view}`,
        group: "Actions",
        label: c.label,
        hint: c.hint,
        icon: c.icon,
        run: exec((s) => s.setActiveView(c.view)),
      })),
      {
        id: "toggle-theme",
        group: "Actions",
        label: theme === "dark" ? "Switch to Light Theme" : "Switch to Dark Theme",
        icon: theme === "dark" ? <Sun className="h-4 w-4" /> : <Moon className="h-4 w-4" />,
        run: exec((s) => s.toggleTheme()),
      },
      ...(modelsAll ?? [])
        .filter((m) => m.ready !== false)
        .map((m) => ({
          id: `model-${m.id}`,
          group: "Models",
          label: m.display_name || m.id,
          hint: m.connection_label ? `${m.provider ?? ""} · ${m.connection_label}` : m.provider,
          icon: <MessageSquare className="h-3.5 w-3.5" />,
          run: exec((s) => s.setSessionModel(m.id)),
        })),
      ...sessionOrder.flatMap((sid) => {
        const s = sessionsById[sid];
        if (!s || s.archived) return [];
        return [{
          id: `session-${sid}`,
          group: "Recent Threads",
          label: s.title || "New thread",
          icon: <MessageSquare className="h-3.5 w-3.5" />,
          run: exec((st) => st.openSession(sid)),
        }];
      }),
    ];
    return list;
  }, [modelsAll, sessionOrder, sessionsById, theme]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return items;
    const local = items.filter((i) => i.label.toLowerCase().includes(q) || i.group.toLowerCase().includes(q) || Boolean(i.hint?.toLowerCase().includes(q)));
    return recallItems.length ? [...local, ...recallItems] : local;
  }, [items, query, recallItems]);

  useEffect(() => { setSelectedIndex(0); }, [query, open]);
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView?.({ block: "nearest" });
  }, [selectedIndex, filtered]);

  return (
    <Dialog.Root open={open} onOpenChange={(v) => { useAppStore.getState().setCommandPaletteOpen(v); if (!v) setQuery(""); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 backdrop-blur-[1px]" />
        <Dialog.Content
          aria-describedby={undefined}
          className="fixed top-[14%] left-1/2 z-50 w-[min(560px,92vw)] -translate-x-1/2 overflow-hidden rounded-xl border border-[var(--border-strong)] bg-[var(--surface)] shadow-2xl"
        >
          <Dialog.Title className="sr-only">Command Palette</Dialog.Title>
          <div className="flex items-center gap-2 border-b border-[var(--border)] px-3.5 py-2.5">
            <Search className="h-4 w-4 text-[var(--text-muted)]" />
            <input
              autoFocus
              role="combobox"
              aria-expanded="true"
              aria-controls="command-palette-listbox"
              aria-activedescendant={filtered[selectedIndex] ? `palette-opt-${filtered[selectedIndex].id}` : undefined}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setSelectedIndex((i) => Math.min(i + 1, Math.max(0, filtered.length - 1)));
                } else if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setSelectedIndex((i) => Math.max(0, i - 1));
                } else if (e.key === "Enter" && filtered[selectedIndex]) {
                  e.preventDefault();
                  filtered[selectedIndex].run();
                }
              }}
              placeholder="Search threads, Knowledge Base, Personal Apps, Canvas, or commands…"
              className="w-full bg-transparent text-sm text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none"
            />
            <kbd className="rounded border border-[var(--border)] px-1.5 py-0.5 text-meta text-[var(--text-muted)]">ESC</kbd>
          </div>
          <div id="command-palette-listbox" ref={listRef} role="listbox" className="max-h-[min(348px,54dvh)] overflow-y-auto overscroll-contain scroll-py-6 px-1.5">
            {filtered.length === 0 ? (
              <div className="py-8 text-center text-xs text-[var(--text-muted)]">No commands match “{query}”</div>
            ) : (
              filtered.map((item, idx) => (
                <Fragment key={item.id}>
                {(idx === 0 || filtered[idx - 1].group !== item.group) && <div className="flex h-6 items-center px-2.5 text-meta text-[var(--text-muted)]">{item.group}</div>}
                <button
                  id={`palette-opt-${item.id}`}
                  role="option"
                  aria-selected={idx === selectedIndex}
                  type="button"
                  onMouseEnter={() => setSelectedIndex(idx)}
                  onClick={item.run}
                  className={`flex h-9 w-full items-center gap-2.5 rounded-md px-2.5 text-left text-control transition ${
                    idx === selectedIndex
                      ? "bg-[var(--surface-active)] text-[var(--text)]"
                      : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"
                  }`}
                >
                  <span className="text-[var(--text-muted)]">{item.icon}</span>
                  <span className="min-w-0 flex-1 truncate">{item.label}</span>
                  {item.hint && <span className="shrink-0 text-meta text-[var(--text-muted)]">{item.hint}</span>}
                </button></Fragment>
              ))
            )}
          </div>
          <div className="flex h-8 items-center justify-between border-t border-[var(--border)] px-4 text-meta text-[var(--text-muted)]"><span>↑ ↓ to browse · Enter to open</span><span>{filtered.length} results{filtered.length > 9 ? " · Scroll for more" : ""}</span></div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
