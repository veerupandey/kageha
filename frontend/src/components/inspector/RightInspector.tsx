import { useRef, useState } from "react";
import * as Popover from "@radix-ui/react-popover";
import {
  AppWindow,
  Crosshair,
  FileText,
  LayoutPanelTop,
  GitBranch,
  Globe,
  Maximize2,
  Minimize2,
  Monitor,
  MoreHorizontal,
  Terminal,
  X,
} from "lucide-react";
import type { StageTabId } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { LiveInspector } from "./LiveInspector";
import { CanvasInspector } from "./CanvasInspector";
import { FilesInspector } from "./FilesInspector";
import { PreviewInspector } from "./PreviewInspector";
import { SubagentsInspector } from "./SubagentsInspector";

const STAGE_META: Record<
  StageTabId,
  { label: string; menuLabel: string; Icon: typeof Globe }
> = {
  preview: { label: "Preview", menuLabel: "App Preview", Icon: AppWindow },
  browser: { label: "Browser", menuLabel: "Browser", Icon: Globe },
  computer: { label: "Computer", menuLabel: "Computer", Icon: Monitor },
  docker: { label: "Computer (Linux)", menuLabel: "Computer (Linux)", Icon: Terminal },
  files: { label: "Files", menuLabel: "Files", Icon: FileText },
  canvas: { label: "Canvas", menuLabel: "Canvas", Icon: LayoutPanelTop },
  subagents: { label: "Subagents", menuLabel: "Subagents", Icon: GitBranch },
};

const ALL_STAGES: StageTabId[] = ["preview", "browser", "computer", "docker", "files", "canvas", "subagents"];

export function RightInspector() {
  const inspectorTab = useAppStore((s) => s.inspectorTab);
  const liveMode = useAppStore((s) => s.liveMode);
  const stageTabs = useAppStore((s) => s.stageTabs);
  const openStageTab = useAppStore((s) => s.openStageTab);
  const closeStageTab = useAppStore((s) => s.closeStageTab);
  const inspectorMode = useAppStore((s) => s.inspectorMode);
  const setInspectorMode = useAppStore((s) => s.setInspectorMode);
  const close = useAppStore((s) => s.setInspectorOpen);
  const sessionId = useAppStore((s) => s.activeSessionId);
  const agentSurface = useAppStore((s) => s.agentActiveSurface);
  const selectedFilePath = useAppStore((s) => s.selectedFilePath);
  const activePreviewTitle = useAppStore((s) =>
    s.activeSessionId ? s.previewBySession[s.activeSessionId]?.title ?? null : null,
  );
  const workersCount = useAppStore((s) =>
    s.activeSessionId ? s.runsById[s.activeSessionId]?.workers?.length ?? 0 : 0,
  );
  const spatialArmed = useAppStore((s) => s.spatialArmed);
  const [menuOpen, setMenuOpen] = useState(false);
  const tablist = useRef<HTMLDivElement>(null);

  const activeStage: StageTabId =
    inspectorTab === "live" ? liveMode : inspectorTab;

  // Show only tabs the agent (or user) actually opened — always ensure activeStage is visible.
  const visibleTabs: StageTabId[] = stageTabs.includes(activeStage)
    ? stageTabs
    : [...stageTabs, activeStage];

  const [visited, setVisited] = useState<{ sessionId: string | null; tabs: StageTabId[] }>({ sessionId, tabs: [] });
  const visitedTabs = visited.sessionId === sessionId ? visited.tabs : [];
  const mountedTabs = visibleTabs.filter((id) => id === activeStage || visitedTabs.includes(id));
  if (visited.sessionId !== sessionId || mountedTabs.length !== visitedTabs.length || mountedTabs.some((id, i) => id !== visitedTabs[i])) {
    setVisited({ sessionId, tabs: mountedTabs });
  }

  const getTabLabel = (id: StageTabId) => {
    if (id === "preview" && activePreviewTitle) {
      return activePreviewTitle;
    }
    if (id === "files" && selectedFilePath) {
      return selectedFilePath.split("/").pop() || "Files";
    }
    if (id === "subagents" && workersCount > 0) {
      return `Subagents (${workersCount})`;
    }
    return STAGE_META[id].label;
  };

  return (
    <aside
      aria-label="Agent panel"
      className="flex h-full min-w-0 flex-col bg-[var(--bg-subtle)] text-[var(--text)]"
    >
      {/* Single 40px dynamic agent tab strip */}
      <header data-spatial-control="" className="flex h-10 shrink-0 items-center justify-between gap-1 border-b border-[var(--border)] bg-[var(--bg)] px-2">
        <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto no-scrollbar">
          <div
            ref={tablist}
            role="tablist"
            aria-label="Agent panel tabs"
            className="flex items-center gap-0.5"
          >
            {visibleTabs.map((id, index) => {
              const { Icon } = STAGE_META[id];
              const active = activeStage === id;
              const driven = agentSurface === id;
              const label = getTabLabel(id);
              return (
                <div
                  key={id}
                  className={`group flex items-center rounded-md transition ${
                    active
                      ? "bg-[var(--surface-active)] text-[var(--text)]"
                      : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                  }`}
                >
                  <button
                    id={`inspector-tab-${id}`}
                    role="tab"
                    aria-selected={active}
                    aria-controls="inspector-panel"
                    tabIndex={active ? 0 : -1}
                    onClick={() => openStageTab(id)}
                    onKeyDown={(event) => {
                      let next = index;
                      if (event.key === "ArrowRight") next = (index + 1) % visibleTabs.length;
                      else if (event.key === "ArrowLeft")
                        next = (index + visibleTabs.length - 1) % visibleTabs.length;
                      else if (event.key === "Home") next = 0;
                      else if (event.key === "End") next = visibleTabs.length - 1;
                      else return;
                      event.preventDefault();
                      openStageTab(visibleTabs[next]);
                      tablist.current
                        ?.querySelectorAll<HTMLButtonElement>('[role="tab"]')
                        [next]?.focus();
                    }}
                    className="inline-flex max-w-40 items-center gap-1.5 rounded-md px-2.5 py-1 text-[13px] font-medium outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
                  >
                    {driven ? (
                      <span
                        aria-hidden="true"
                        className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-[var(--accent)]"
                      />
                    ) : (
                      <Icon size={13} className="shrink-0 opacity-75" />
                    )}
                    <span className="max-w-36 truncate">{label}</span>
                  </button>
                  {visibleTabs.length > 1 && (
                    <button
                      type="button"
                      aria-label={`Close ${label} tab`}
                      onClick={(e) => {
                        e.stopPropagation();
                        closeStageTab(id);
                      }}
                      className="mr-1 rounded p-0.5 text-[var(--text-muted)] opacity-0 transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] group-hover:opacity-100 focus-visible:opacity-100"
                    >
                      <X size={11} />
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          <button
            type="button"
            data-spatial-control=""
            aria-pressed={spatialArmed}
            aria-label="Point or link in panel"
            title={spatialArmed ? "Exit Point/Link mode (Esc)" : "Point or Link elements"}
            onClick={() => useAppStore.getState().setSpatialArmed(!spatialArmed)}
            className={`flex h-6 w-6 items-center justify-center rounded-md transition ${spatialArmed ? "bg-cyan-500/20 text-cyan-300 ring-1 ring-cyan-400/60" : "text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"}`}
          >
            <Crosshair size={13} />
          </button>
          {inspectorMode === "fullscreen" && <button type="button" aria-label="Exit full screen" title="Exit full screen (Esc)" onClick={() => setInspectorMode("default")} className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] focus-visible:outline-2 focus-visible:outline-[var(--accent)]"><Minimize2 size={14} /></button>}
          <Popover.Root open={menuOpen} onOpenChange={setMenuOpen}>
            <Popover.Trigger asChild>
              <button
                type="button"
                aria-label="Agent panel options"
                title="Agent panel options"
                className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] focus-visible:outline-2 focus-visible:outline-[var(--accent)]"
              >
                <MoreHorizontal size={14} />
              </button>
            </Popover.Trigger>
            <Popover.Portal>
              <Popover.Content
                data-spatial-control=""
                align="end"
                sideOffset={6}
                className="z-50 w-52 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-1 shadow-xl"
              >
                <div className="px-2 py-1 text-xs font-medium uppercase tracking-wider text-[var(--text-muted)]">
                  Open another surface
                </div>
                {ALL_STAGES.map((id) => {
                  const { menuLabel, Icon } = STAGE_META[id];
                  const active = activeStage === id;
                  return (
                    <button
                      key={id}
                      type="button"
                      onClick={() => {
                        openStageTab(id);
                        setMenuOpen(false);
                      }}
                      className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] transition ${
                        active
                          ? "bg-[var(--accent-soft)] text-[var(--accent)]"
                          : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                      }`}
                    >
                      <Icon size={13} className="shrink-0" />
                      <span className="truncate">{menuLabel}</span>
                    </button>
                  );
                })}
                {inspectorMode !== "fullscreen" && <button
                  type="button"
                  onClick={() => {
                    setInspectorMode("fullscreen");
                    setMenuOpen(false);
                  }}
                  className="flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-[13px] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"
                >
                  <Maximize2 size={13} /> Full screen
                </button>}
              </Popover.Content>
            </Popover.Portal>
          </Popover.Root>

          <button
            type="button"
            aria-label="Close Agent panel"
            title="Close Agent panel"
            onClick={() => {
              setInspectorMode("default");
              close(false);
            }}
            className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] focus-visible:outline-2 focus-visible:outline-[var(--accent)]"
          >
            <X size={14} />
          </button>
        </div>
      </header>

      <div
        id="inspector-panel"
        role="tabpanel"
        aria-labelledby={`inspector-tab-${activeStage}`}
        className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden"
      >
        {mountedTabs.map((id) => (
          <div key={`${sessionId}:${id}`} data-surface={id} data-surface-label={getTabLabel(id)} hidden={activeStage !== id} className={activeStage === id ? "flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden" : "hidden"}>
            {id === "preview" ? <PreviewInspector />
              : id === "files" ? <FilesInspector />
              : id === "canvas" ? <CanvasInspector />
              : id === "subagents" ? <SubagentsInspector />
              : <LiveInspector mode={id} />}
          </div>
        ))}
      </div>
    </aside>
  );
}
