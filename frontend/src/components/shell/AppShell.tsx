import { Suspense, lazy, useEffect, useRef, useState } from "react";
import { retainAppRuntime, useAppStore } from "../../store/appStore";
import { Sidebar } from "./Sidebar";
import { CommandPalette } from "./CommandPalette";
import { ImageLightbox } from "./ImageLightbox";
import { ToastHost } from "./ToastHost";
import { SpatialLayer } from "./SpatialLayer";
import { ThreadView } from "../chat/ThreadView";

const RightInspector = lazy(() =>
  import("../inspector/RightInspector").then((m) => ({ default: m.RightInspector })),
);
const SettingsDialog = lazy(() =>
  import("../views/SettingsDialog").then((m) => ({ default: m.SettingsDialog })),
);
const SchedulesInboxView = lazy(() =>
  import("../views/SchedulesInboxView").then((m) => ({ default: m.SchedulesInboxView })),
);
const KnowledgeView = lazy(() =>
  import("../views/KnowledgeView").then((m) => ({ default: m.KnowledgeView })),
);

export function AppShell() {
  const booted = useAppStore((s) => s.booted);
  const bootError = useAppStore((s) => s.bootError);
  const boot = useAppStore((s) => s.boot);
  const sidebarOpen = useAppStore((s) => s.sidebarOpen);
  const sidebarWidth = useAppStore((s) => s.sidebarWidth);
  const inspectorOpen = useAppStore((s) => s.inspectorOpen);
  const inspectorTab = useAppStore((s) => s.inspectorTab);
  const inspectorWidth = useAppStore((s) => s.inspectorWidth);
  const inspectorWidthManual = useAppStore((s) => s.inspectorWidthManual);
  const inspectorMode = useAppStore((s) => s.inspectorMode);
  const activeView = useAppStore((s) => s.activeView);
  const setSidebarOpen = useAppStore((s) => s.setSidebarOpen);
  const setSidebarWidth = useAppStore((s) => s.setSidebarWidth);
  const setInspectorOpen = useAppStore((s) => s.setInspectorOpen);
  const setInspectorWidth = useAppStore((s) => s.setInspectorWidth);
  const resetInspectorWidth = useAppStore((s) => s.resetInspectorWidth);
  const setInspectorMode = useAppStore((s) => s.setInspectorMode);
  const setActiveView = useAppStore((s) => s.setActiveView);
  const setCommandPaletteOpen = useAppStore((s) => s.setCommandPaletteOpen);
  const createSession = useAppStore((s) => s.createSession);

  const [viewportWidth, setViewportWidth] = useState(() => window.innerWidth);
  const isMobile = viewportWidth < 768;
  const compactPanel = viewportWidth < 1200 && !isMobile && inspectorOpen;
  const visualStage = inspectorTab === "live" || inspectorTab === "preview" || inspectorTab === "canvas";
  const autoPanelWidth = Math.round(
    Math.min(Math.max(viewportWidth * (visualStage ? 0.48 : 0.36), 440), visualStage ? 1200 : 760),
  );
  const panelWidth = Math.min(
    inspectorMode === "wide"
      ? Math.min(viewportWidth * 0.62, 1480)
      : inspectorWidthManual
        ? inspectorWidth
        : autoPanelWidth,
    Math.max(0, viewportWidth - (sidebarOpen ? sidebarWidth : 48) - 496),
  );
  const sidebarDrag = useRef<{ id: number; x: number; width: number } | null>(null);
  const drag = useRef<{ id: number; x: number; width: number } | null>(null);

  useEffect(() => {
    const resize = () => setViewportWidth(window.innerWidth);
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, []);

  useEffect(() => {
    // Collapse once on entry; a manual reopen stays open until the layout changes.
    if (compactPanel) setSidebarOpen(false);
  }, [compactPanel, setSidebarOpen]);

  useEffect(() => {
    const release = retainAppRuntime();
    void boot();
    return release;
  }, [boot]);

  // Global keyboard shortcuts (Cmd/Ctrl + K, B, \, N, ,) + Escape to exit fullscreen panel or close mobile drawer
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        const state = useAppStore.getState();
        if (state.spatialArmed) {
          e.preventDefault();
          state.setSpatialArmed(false);
          return;
        }
        if (state.inspectorMode === "fullscreen") {
          e.preventDefault();
          setInspectorMode("default");
          return;
        }
        if (isMobile && state.sidebarOpen && !state.activeView && !state.commandPaletteOpen && !state.lightboxImage) {
          e.preventDefault();
          setSidebarOpen(false);
          return;
        }
      }
      const mod = e.metaKey || e.ctrlKey;
      if (!mod) return;
      const key = e.key.toLowerCase();
      if (key === "k") {
        e.preventDefault();
        setCommandPaletteOpen(!useAppStore.getState().commandPaletteOpen);
      } else if (key === "b") {
        e.preventDefault();
        setSidebarOpen(!useAppStore.getState().sidebarOpen);
      } else if (key === "\\") {
        e.preventDefault();
        const isOpen = useAppStore.getState().inspectorOpen;
        if (isOpen) setInspectorMode("default");
        setInspectorOpen(!isOpen);
      } else if (key === "n" && !e.shiftKey) {
        e.preventDefault();
        void createSession();
      } else if (key === ",") {
        e.preventDefault();
        setActiveView(useAppStore.getState().activeView === "settings" ? null : "settings");
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [createSession, isMobile, setActiveView, setCommandPaletteOpen, setInspectorMode, setInspectorOpen, setSidebarOpen]);

  if (!booted) {
    return (
      <div className="flex h-full items-center justify-center bg-[var(--bg)] text-sm text-[var(--text-muted)]">
        Loading Kageha…
      </div>
    );
  }

  if (bootError) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 bg-[var(--bg)] p-6 text-center">
        <div className="text-sm font-medium text-[var(--danger)]">{bootError}</div>
        <button
          type="button"
          onClick={() => void boot()}
          className="rounded-lg border border-[var(--border-strong)] bg-[var(--surface)] px-3.5 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[var(--surface-hover)]"
        >
          Retry
        </button>
      </div>
    );
  }

  return (
    <div className="flex h-full w-full overflow-hidden bg-[var(--bg)] text-[var(--text)]">
      {!isMobile ? (
        <>
          <div
            style={{ width: sidebarOpen ? sidebarWidth : 48 }}
            className="hidden h-full shrink-0 md:flex"
          >
            <Sidebar collapsed={!sidebarOpen} />
          </div>
          {sidebarOpen && (
            <div
              role="separator"
              aria-orientation="vertical"
              aria-label="Resize sidebar"
              tabIndex={0}
              aria-valuemin={220}
              aria-valuemax={380}
              aria-valuenow={sidebarWidth}
              onPointerDown={(event) => {
                sidebarDrag.current = {
                  id: event.pointerId,
                  x: event.clientX,
                  width: event.currentTarget.previousElementSibling?.getBoundingClientRect().width || sidebarWidth,
                };
                event.currentTarget.setPointerCapture(event.pointerId);
              }}
              onPointerMove={(event) => {
                if (sidebarDrag.current?.id === event.pointerId) {
                  setSidebarWidth(sidebarDrag.current.width + event.clientX - sidebarDrag.current.x);
                }
              }}
              onLostPointerCapture={() => { sidebarDrag.current = null; }}
              onDoubleClick={() => setSidebarWidth(260)}
              onKeyDown={(event) => {
                if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
                event.preventDefault();
                setSidebarWidth(sidebarWidth + (event.key === "ArrowRight" ? 16 : -16));
              }}
              className="group relative hidden w-2 shrink-0 touch-none cursor-col-resize outline-none md:block"
            >
              <span className="absolute inset-y-0 left-1/2 w-px bg-[var(--border)] transition-colors group-hover:bg-[var(--border-strong)] group-focus-visible:bg-[var(--accent)]" />
            </div>
          )}
        </>
      ) : sidebarOpen ? (
        <>
          <div
            aria-hidden="true"
            onClick={() => setSidebarOpen(false)}
            className="fixed inset-0 z-30 bg-black/40 md:hidden"
          />
          <div
            role="dialog"
            aria-modal="true"
            aria-label="Navigation sidebar"
            className="fixed inset-y-0 left-0 z-40 flex h-full w-[min(280px,85vw)] md:hidden"
          >
            <Sidebar collapsed={false} />
          </div>
        </>
      ) : null}

      <main className="relative flex min-w-0 flex-1 flex-col overflow-hidden md:min-w-[480px]">
        <ThreadView />
      </main>

      {inspectorOpen && (
        <>
          {inspectorMode !== "fullscreen" && (
            <div
              role="separator"
              aria-orientation="vertical"
              aria-label="Resize Agent panel"
              tabIndex={0}
              aria-valuemin={340}
              aria-valuemax={1600}
              aria-valuenow={Math.round(panelWidth)}
              title="Drag to resize · Double-click to auto-fit screen"
              onPointerDown={(event) => {
                drag.current = { id: event.pointerId, x: event.clientX, width: event.currentTarget.nextElementSibling?.getBoundingClientRect().width ?? panelWidth };
                event.currentTarget.setPointerCapture(event.pointerId);
              }}
              onPointerMove={(event) => {
                if (drag.current?.id === event.pointerId) {
                  if (inspectorMode === "wide") setInspectorMode("default");
                  setInspectorWidth(drag.current.width + drag.current.x - event.clientX);
                }
              }}
              onLostPointerCapture={() => { drag.current = null; }}
              onDoubleClick={() => resetInspectorWidth()}
              onKeyDown={(event) => {
                if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
                event.preventDefault();
                const width = event.currentTarget.nextElementSibling?.getBoundingClientRect().width ?? panelWidth;
                if (inspectorMode === "wide") setInspectorMode("default");
                setInspectorWidth(width + (event.key === "ArrowLeft" ? 24 : -24));
              }}
              className="group relative hidden w-2 shrink-0 touch-none cursor-col-resize outline-none md:block"
            >
              <span className="absolute inset-y-0 left-1/2 w-px bg-[var(--border)] transition-colors group-hover:bg-[var(--border-strong)] group-focus-visible:bg-[var(--accent)]" />
            </div>
          )}
          <div
            style={
              inspectorMode === "fullscreen" || isMobile ? undefined : { width: panelWidth }
            }
            className={
              inspectorMode === "fullscreen"
                ? "fixed inset-0 z-40 flex h-full w-full flex-col bg-[var(--bg-subtle)]"
                : "fixed inset-0 z-40 flex h-full min-w-full flex-col border-l border-[var(--border)] bg-[var(--bg-subtle)] md:static md:z-auto md:min-w-0 md:shrink-0"
            }
          >
            <Suspense
              fallback={
                <div className="flex flex-1 items-center justify-center text-xs text-[var(--text-muted)]">
                  Loading Agent panel…
                </div>
              }
            >
              <RightInspector />
            </Suspense>
          </div>
        </>
      )}

      <CommandPalette />
      <ImageLightbox />
      <ToastHost />
      <SpatialLayer />

      <Suspense fallback={null}>
        {activeView === "settings" && <SettingsDialog onClose={() => setActiveView(null)} />}
        {activeView === "schedules" && <SchedulesInboxView onClose={() => setActiveView(null)} />}
        {activeView === "knowledge" && <KnowledgeView onClose={() => setActiveView(null)} />}
      </Suspense>
    </div>
  );
}
