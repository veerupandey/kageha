import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ChangeEvent, ClipboardEvent, ComponentProps, KeyboardEvent, MouseEvent, PointerEvent, RefObject, WheelEvent } from "react";
import * as Popover from "@radix-ui/react-popover";
import { shallow } from "zustand/vanilla/shallow";
import {
  ArrowLeft, ArrowRight, Check, ChevronDown, Circle, Copy, ExternalLink, Globe, Hand, Lock,
  Maximize2, Monitor, MoreHorizontal, Pause, Play, Plus, RefreshCw, RotateCw, Smartphone, Terminal, Upload, X,
} from "lucide-react";
import { api, makeClientRequestId } from "../../lib/api";
import { useAppStore } from "../../store/appStore";
import { dedupeActivityLabel } from "../chat/toolFormat";
import { DesktopOverlayStage } from "./DesktopOverlayStage";

type RecordValue = Record<string, unknown>;
type ViewportMode = "fit" | "desktop" | "mobile" | "native";
type AgentCursorPhase = "idle" | "browsing" | "clicking" | "scrolling" | "typing" | "loading" | "done";
type InputGate = { id?: number; timer?: number; frame?: number };

interface AgentCursorState {
  active: boolean; x: number; y: number; viewport_w: number; viewport_h: number;
  phase: AgentCursorPhase; click_seq: number; cursor_seq: number; intent: string; label: string; updated_ms: number;
}

const VIEWPORT_PRESETS: Record<"desktop" | "mobile", { label: string; width: number; height: number; mobile: boolean }> = {
  desktop: { label: "Desktop 1280×800", width: 1280, height: 800, mobile: false },
  mobile: { label: "Mobile 390×844", width: 390, height: 844, mobile: true },
};
const VALID_PHASES = new Set<AgentCursorPhase>(["idle", "browsing", "clicking", "scrolling", "typing", "loading", "done"]);
const OWNED_PROFILES = new Set(["private", "machine"]);
const iconBtn = "flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-35 focus-visible:outline-2 focus-visible:outline-[var(--accent)]";
const record = (v: unknown): RecordValue => (v !== null && typeof v === "object" && !Array.isArray(v) ? (v as RecordValue) : {});
const message = (err: unknown) => (err instanceof Error ? err.message : "The command failed. Try again.");
const clamp = (v: number, min: number, max: number) => Math.min(max, Math.max(min, v));
const isExternalProfile = (id: string) => !OWNED_PROFILES.has(id);
const formatProfileName = (id: string) => (id === "private" ? "Private browser" : id.charAt(0).toUpperCase() + id.slice(1));
const isLinuxProvider = (p: string) => p === "docker_desktop" || p === "linux_host" || p === "ssh_desktop";
const isTransientBindingError = (t: string) => /browser_binding_changed|view changed|binding|generation|stale|target_not_owned/i.test(t);
const revokeBlobUrl = (url: string) => { if (url.startsWith("blob:")) URL.revokeObjectURL(url); };
const eventModifiers = (e: { altKey?: boolean; ctrlKey?: boolean; metaKey?: boolean; shiftKey?: boolean }) =>
  (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.metaKey ? 4 : 0) | (e.shiftKey ? 8 : 0);
const formatKeyCombo = (e: { metaKey?: boolean; ctrlKey?: boolean; altKey?: boolean; shiftKey?: boolean; key: string }) =>
  [e.metaKey && "Meta", e.ctrlKey && "Control", e.altKey && "Alt", e.shiftKey && "Shift", e.key === " " ? "Space" : e.key].filter(Boolean).join("+");
const acceptsKey = (e: KeyboardEvent<HTMLElement>, taken: boolean, skipTab = false) =>
  taken && !e.nativeEvent.isComposing && !["Meta", "Control", "Shift", "Alt", ...(skipTab ? ["Tab"] : [])].includes(e.key);
const clearSessionHandoff = (sessionId: string, field: "browserHandoff" | "computerHandoff") =>
  useAppStore.setState((s) => {
    const ex = s.runsById[sessionId];
    return ex?.[field] ? { runsById: { ...s.runsById, [sessionId]: { ...ex, [field]: null } } } : {};
  });
const ACTION_BTN_CLS = "inline-flex items-center gap-1.5 rounded-md bg-[var(--surface)] font-medium text-[var(--text)] ring-1 ring-[var(--border-strong)] transition hover:bg-[var(--surface-hover)] disabled:opacity-40";

function IconButton({ label, title = label, className = iconBtn, ...props }: ComponentProps<"button"> & { label: string }) {
  return <button type="button" aria-label={label} title={title} className={className} {...props} />;
}

function LiveOption({ selected, children, ...props }: ComponentProps<"button"> & { selected: boolean }) {
  return (
    <button type="button" aria-pressed={selected} {...props}
      className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] hover:bg-[var(--surface-hover)] ${selected ? "text-[var(--accent)]" : "text-[var(--text-secondary)]"}`}>
      {children}
    </button>
  );
}

function LiveError({ error, onDismiss }: { error: string | null; onDismiss?: () => void }) {
  return error && (
    <div role="alert" className="flex max-h-24 shrink-0 items-start justify-between gap-2 overflow-y-auto border-b border-[var(--danger)]/25 bg-[var(--danger-soft)] px-3 py-1.5 text-xs text-[var(--danger)]">
      <p className="min-w-0 flex-1 break-words [overflow-wrap:anywhere]">{error}</p>
      {onDismiss && (
        <button type="button" aria-label="Dismiss error" onClick={onDismiss} className="flex h-4 w-4 shrink-0 items-center justify-center rounded opacity-70 transition hover:opacity-100">
          <X size={11} />
        </button>
      )}
    </div>
  );
}

function PreviewFrame({ cursor, taken, width, height, children, ...props }: ComponentProps<"div"> & {
  cursor: AgentCursorState | null; taken: boolean; width: number; height: number;
}) {
  return <div {...props}>{children}<AgentCursorOverlay cursor={cursor} taken={taken} fallbackWidth={width} fallbackHeight={height} /></div>;
}

function websocketUrl(path: string) {
  const url = new URL(path, window.location.href);
  url.protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
  return url;
}

function readSocketMessage(event: MessageEvent<unknown>, onJson: (data: RecordValue) => void, onFrame: (data: ArrayBuffer | Blob) => void) {
  if (event.data instanceof ArrayBuffer || event.data instanceof Blob) onFrame(event.data);
  else if (typeof event.data === "string") {
    try { onJson(record(JSON.parse(event.data))); } catch { /* Keep current frame on malformed payload. */ }
  }
}

const pendingLiveReads = new Map<string, Promise<RecordValue>>();
function liveRead(key: string, read: () => Promise<RecordValue>) {
  const pending = pendingLiveReads.get(key);
  if (pending) return pending;
  const req = read().finally(() => { if (pendingLiveReads.get(key) === req) pendingLiveReads.delete(key); });
  pendingLiveReads.set(key, req);
  return req;
}

function closeSocket(ws: WebSocket) {
  ws.onmessage = ws.onerror = ws.onclose = null;
  if (ws.readyState === WebSocket.CONNECTING) ws.onopen = () => { ws.onopen = null; ws.close(); };
  else { ws.onopen = null; ws.close(); }
}

function reconnectingSocket(path: string, target: RefObject<WebSocket | null>, handlers: {
  open?: () => void; close?: () => void; error?: () => void; message: (event: MessageEvent<unknown>) => void;
}) {
  let disposed = false, backoffMs = 500, retryTimer: number | undefined, current: WebSocket;
  const connect = () => {
    if (disposed) return;
    const ws = new WebSocket(websocketUrl(path));
    current = target.current = ws;
    ws.binaryType = "arraybuffer";
    ws.onopen = () => { if (!disposed) { backoffMs = 500; handlers.open?.(); } };
    ws.onmessage = (e) => { if (!disposed) handlers.message(e); };
    ws.onerror = () => { if (!disposed) handlers.error?.(); };
    ws.onclose = () => {
      if (disposed) return;
      if (target.current === ws) target.current = null;
      handlers.close?.();
      retryTimer = window.setTimeout(connect, backoffMs);
      backoffMs = Math.min(2000, Math.round(backoffMs * 1.5));
    };
  };
  connect();
  return () => {
    disposed = true;
    window.clearTimeout(retryTimer);
    if (target.current === current) target.current = null;
    if (current) closeSocket(current);
  };
}

function framePoint(event: { clientX: number; clientY: number }, el: HTMLElement | null, width: number, height: number, bounded = false) {
  if (!el) return null;
  const rect = el.getBoundingClientRect();
  if (!rect.width || !rect.height || !width || !height) return null;
  const x = (event.clientX - rect.left) / rect.width;
  const y = (event.clientY - rect.top) / rect.height;
  if (!bounded) return { x: Math.round(x * width), y: Math.round(y * height) };
  if (x < 0 || y < 0 || x > 1 || y > 1) return null;
  return { x: clamp(Math.floor(x * width), 0, Math.max(0, Math.floor(width) - 1)), y: clamp(Math.floor(y * height), 0, Math.max(0, Math.floor(height) - 1)) };
}

const pointerInput = (point: { x: number; y: number }, e: PointerEvent<HTMLCanvasElement>, clickCount?: number) => ({
  ...point,
  button: e.button === 2 ? "right" : e.button === 1 ? "middle" : "left",
  clickCount: clamp(clickCount ?? (e.detail || 1), 1, 3),
  modifiers: eventModifiers(e),
});

function keyInput(e: KeyboardEvent<HTMLElement>) {
  e.preventDefault(); e.stopPropagation();
  return e.key.length === 1 && !e.metaKey && !e.ctrlKey && !e.altKey ? { text: e.key } : { key: formatKeyCombo(e) };
}

function useLiveCommand(alive: RefObject<boolean>, setError: (e: string | null) => void, setBusy: (b: boolean) => void) {
  return async (task: () => Promise<void>, busy = true, onError?: (reason: unknown) => Promise<void> | void) => {
    if (busy) setBusy(true);
    setError(null);
    try { await task(); }
    catch (reason) {
      if (alive.current && !(reason instanceof Error && reason.name === "AbortError")) {
        if (onError) await onError(reason);
        else setError(message(reason));
      }
    } finally { if (busy && alive.current) setBusy(false); }
  };
}

function parseAgentCursor(raw: unknown): AgentCursorState | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const o = raw as RecordValue, x = Number(o.x), y = Number(o.y);
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  const active = o.active === true;
  const rawPhase = typeof o.phase === "string" ? (o.phase as AgentCursorPhase) : "browsing";
  const updatedMs = Number(o.updated_ms ?? o.updatedMs);
  return {
    active, x, y,
    viewport_w: Number(o.viewport_w ?? o.viewportWidth) || 0,
    viewport_h: Number(o.viewport_h ?? o.viewportHeight) || 0,
    phase: VALID_PHASES.has(rawPhase) ? rawPhase : "browsing",
    click_seq: Number(o.click_seq ?? o.clickSeq) || 0,
    cursor_seq: Number(o.cursor_seq ?? o.cursorSeq) || 0,
    intent: typeof o.intent === "string" ? o.intent : "",
    label: typeof o.label === "string" ? o.label : "",
    updated_ms: Number.isFinite(updatedMs) && updatedMs > 0 ? updatedMs : active ? Date.now() : 0,
  };
}

function extractFileChooser(raw: unknown): RecordValue | null {
  const obj = record(raw), id = obj.chooserId ?? obj.chooser_id ?? obj.id;
  return typeof id === "string" && id.length > 0 ? obj : null;
}

function tabDisplayTitle(tab: RecordValue, index: number): string {
  const title = typeof tab.title === "string" ? tab.title.trim() : "";
  if (title) return title;
  const url = typeof tab.url === "string" ? tab.url.trim() : "";
  if (url) {
    try { const h = new URL(url).hostname; if (h) return h.replace(/^www\./, ""); } catch { /* raw url */ }
    return url;
  }
  return `Tab ${index + 1}`;
}

function tabMeta(tab: RecordValue, index: number) {
  const handle = tab.tabHandle ?? tab.target_id ?? tab.id;
  const label = tabDisplayTitle(tab, index);
  const active = tab.active === true;
  const handoff = tab.handoff && typeof tab.handoff === "object" ? record(tab.handoff) : null;
  const worker = tab.worker && typeof tab.worker === "object" ? record(tab.worker) : null;
  const waitingHandoff = Boolean(handoff && (handoff.state === "waiting" || handoff.state === "taken"));
  const workerActive = Boolean(worker?.active === true);
  const title = [worker?.label ? String(worker.label) : null, waitingHandoff && handoff?.reason ? `Needs your input: ${String(handoff.reason)}` : null, String(tab.url ?? label)].filter(Boolean).join(" · ");
  return { handle, label, active, waitingHandoff, workerActive, title };
}

function TabDot({ waitingHandoff, workerActive, active, aria = false }: { waitingHandoff: boolean; workerActive: boolean; active: boolean; aria?: boolean }) {
  if (waitingHandoff) return <span aria-label={aria ? "Waiting for input" : undefined} className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-[var(--warning)]" />;
  if (workerActive) return <span aria-label={aria ? "Worker running" : undefined} className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-[var(--accent)]" />;
  return <Globe size={11} className={`shrink-0 ${active ? "text-[var(--accent)]" : aria ? "opacity-60" : "opacity-70"}`} />;
}

function TabListMenu({ heading, tabs, busy, onSelect }: {
  heading: string; tabs: ReturnType<typeof tabMeta>[]; busy: boolean; onSelect: (handle: string) => void;
}) {
  return (
    <Popover.Portal>
      <Popover.Content align="end" sideOffset={6} className="z-50 max-h-72 w-64 overflow-y-auto rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-1 shadow-xl">
        <p className="px-2 py-1 text-xs text-[var(--text-muted)]">{heading}</p>
        {tabs.map((t, i) => (
          <LiveOption key={String(t.handle ?? i)} selected={t.active} disabled={busy || !t.handle} onClick={() => onSelect(String(t.handle))}>
            <TabDot waitingHandoff={t.waitingHandoff} workerActive={t.workerActive} active={t.active} />
            <span className="min-w-0 flex-1 truncate">{t.label}</span>
            {t.active && <Check size={12} className="shrink-0" />}
          </LiveOption>
        ))}
      </Popover.Content>
    </Popover.Portal>
  );
}

function safeExternalHttpUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try { const u = new URL(trimmed); return u.protocol === "http:" || u.protocol === "https:" ? u.href : null; } catch { return null; }
}

function resolveAddressInput(raw: string): string {
  const v = raw.trim();
  if (/^[a-z][a-z\d+.-]*:/i.test(v)) return v;
  if (!/\s/.test(v) && (/^(localhost|127\.0\.0\.1|\[::1\])(:\d+)?(\/|$)/i.test(v) || /\.[a-z]{2,}(\/|$|:|\?|#)/i.test(v) || /^\d{1,3}(\.\d{1,3}){3}(:\d+)?(\/|$)/.test(v)))
    return /^(localhost|127\.0\.0\.1|\[::1\])/i.test(v) ? `http://${v}` : `https://${v}`;
  return `https://www.google.com/search?q=${encodeURIComponent(v)}`;
}

function decodeComputerWsJpeg(buffer: ArrayBuffer): { blob: Blob; width: number; height: number } | null {
  if (buffer.byteLength < 29) return null;
  const view = new DataView(buffer);
  if (view.getUint8(0) !== 1 || (view.getUint8(1) & 0x04) === 0) return null;
  const width = view.getUint16(10, false), height = view.getUint16(12, false);
  const offset = 29 + view.getUint8(22) + view.getUint16(23, false);
  const sampleLen = view.getUint32(25, false);
  if (sampleLen === 0 || offset + sampleLen > buffer.byteLength) return null;
  return { blob: new Blob([new Uint8Array(buffer, offset, sampleLen)], { type: "image/jpeg" }), width, height };
}

function AgentCursorOverlay({ cursor, taken, fallbackWidth, fallbackHeight }: {
  cursor: AgentCursorState | null; taken: boolean; fallbackWidth: number; fallbackHeight: number;
}) {
  const [expired, setExpired] = useState<AgentCursorState | null>(null);
  useEffect(() => {
    if (!cursor || taken) return;
    const timer = window.setTimeout(() => setExpired(cursor), Math.max(0, 2500 - (Date.now() - cursor.updated_ms)));
    return () => window.clearTimeout(timer);
  }, [cursor, taken]);
  if (!cursor || taken || (!cursor.active && expired === cursor)) return null;
  const pctX = clamp((cursor.x / (cursor.viewport_w || fallbackWidth || 1280)) * 100, 0, 100);
  const pctY = clamp((cursor.y / (cursor.viewport_h || fallbackHeight || 800)) * 100, 0, 100);
  const label = expired !== cursor ? (cursor.label || cursor.intent).trim() : "";
  return (
    <div className="pointer-events-none absolute inset-0 z-20 overflow-hidden" aria-hidden="true">
      <div data-testid="agent-cursor" data-phase={cursor.phase} data-click-seq={cursor.click_seq} data-x={Math.round(cursor.x)} data-y={Math.round(cursor.y)}
        style={{ transform: `translate3d(${pctX}%, ${pctY}%, 0)`, transition: "transform 200ms ease-out" }} className="absolute inset-0">
        <svg width="20" height="22" viewBox="0 0 20 22" fill="var(--accent)" className="absolute -top-0.5 -left-0.5"><path d="M2.2 1.8L17.6 10.6L10.4 12.2L7.3 19.2L2.2 1.8Z" /></svg>
        {label && <span data-testid="agent-cursor-label" className={`absolute max-w-44 truncate rounded-md bg-[var(--surface-elevated)] px-2 py-1 text-xs text-[var(--text)] ${pctX > 72 ? "-translate-x-full -left-2" : "left-4"} ${pctY > 85 ? "-translate-y-full -top-2" : "top-4"}`}>{label}</span>}
      </div>
    </div>
  );
}

export function LiveInspector({ mode: requestedMode }: { mode?: "browser" | "computer" | "docker" } = {}) {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const liveMode = useAppStore((s) => s.liveMode);
  const mode = requestedMode ?? liveMode;
  const handoff = useAppStore((s) => (s.activeSessionId ? s.runsById[s.activeSessionId]?.browserHandoff : null));
  if (!sessionId) return <p className="p-6 text-sm text-[var(--text-muted)]">Open a session to view its Agent panel.</p>;
  return mode === "browser"
    ? <BrowserStage key={sessionId} sessionId={sessionId} handoff={handoff ?? null} />
    : <DesktopStage key={`${sessionId}:${mode}`} sessionId={sessionId} mode={mode} />;
}

function releaseGate(gate: InputGate, ack?: number) {
  if (gate.id == null || (ack != null && ack < gate.id)) return false;
  window.clearTimeout(gate.timer);
  gate.timer = gate.id = undefined;
  return true;
}
function armGate(gate: InputGate, id: number) {
  releaseGate(gate);
  gate.id = id;
  gate.timer = window.setTimeout(() => releaseGate(gate, id), 250);
}
function cancelFrame(gate: InputGate) {
  if (gate.frame != null) window.cancelAnimationFrame(gate.frame);
  gate.frame = undefined;
}

function BrowserStage({ sessionId, handoff }: { sessionId: string; handoff: RecordValue | null }) {
  const liveVersion = useAppStore((s) => s.liveVersion);
  const [state, setState] = useState<RecordValue>({});
  const [address, setAddress] = useState("");
  const [connection, setConnection] = useState("Connecting");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [reconnect, setReconnect] = useState(0);
  const [hasFrame, setHasFrame] = useState(false);
  const [frameDims, setFrameDims] = useState({ width: 0, height: 0 });
  const [stageDims, setStageDims] = useState({ width: 0, height: 0 });
  const [agentCursor, setAgentCursor] = useState<AgentCursorState | null>(null);
  const [viewportMode, setViewportMode] = useState<ViewportMode>("fit");
  const [menuOpen, setMenuOpen] = useState(false);
  const [profileMenuOpen, setProfileMenuOpen] = useState(false);
  const [tabsMenuOpen, setTabsMenuOpen] = useState(false);
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [fileChooser, setFileChooser] = useState<RecordValue | null>(null);
  const [uploadingFiles, setUploadingFiles] = useState(false);
  const [switchingProfile, setSwitchingProfile] = useState(false);
  const [handBackPickerOpen, setHandBackPickerOpen] = useState(false);
  const [teachGoal, setTeachGoal] = useState("");

  const socket = useRef<WebSocket | null>(null), liveSocket = useRef<WebSocket | null>(null);
  const stageRef = useRef<HTMLDivElement>(null), canvasRef = useRef<HTMLCanvasElement>(null), imeRef = useRef<HTMLTextAreaElement>(null);
  const addressInputRef = useRef<HTMLInputElement>(null), fileChooserInputRef = useRef<HTMLInputElement>(null), activeTabRef = useRef<HTMLDivElement>(null);
  const stateRef = useRef(state), viewportModeRef = useRef<ViewportMode>(viewportMode), frameDimsRef = useRef({ width: 0, height: 0 });
  const paintedViewportRef = useRef<{ width: number; height: number } | null>(null);
  const hasLiveFrameRef = useRef(false), latestPendingBlobRef = useRef<Blob | null>(null), decodingRef = useRef(false);
  const inputSequence = useRef(0), mounted = useRef(true);
  const runCommand = useLiveCommand(mounted, setError, setBusy);
  const lastPointer = useRef<{ x: number; y: number } | null>(null);
  const lastClickRef = useRef<{ x: number; y: number; button: number; time: number; count: number } | null>(null);
  const pendingMoveRef = useRef<{ x: number; y: number; buttons: number; modifiers: number; allowAutoTake: boolean } | null>(null);
  const pendingWheelRef = useRef<{ x: number; y: number; deltaX: number; deltaY: number; modifiers: number; inspect: boolean } | null>(null);
  const pendingKeysRef = useRef<Array<{ action: string; body: RecordValue; cut?: boolean }>>([]);
  const pendingCutIdsRef = useRef<Set<number>>(new Set());
  const passiveWheelIdsRef = useRef<Set<number>>(new Set());
  const windowEntryRef = useRef<{ tabHandle: string; tabCount: number } | null>(null);
  const prevWindowModeRef = useRef(false);
  const hover = useRef<InputGate>({}), wheelFrameRef = useRef<number | undefined>(undefined);
  const composingRef = useRef(false);
  const activePressRef = useRef<{ pointerId: number; button: number; downX: number; downY: number; clickCount: number; moved: boolean } | null>(null);
  const resizeTimerRef = useRef<number | null>(null);
  const lastSentLayoutRef = useRef<{ width: number; height: number; dpr: number; mobile: boolean } | null>(null);
  const autoTakePendingRef = useRef(false), bindingRetryCountRef = useRef(0), stateRefreshInFlightRef = useRef(false), stateRequestRef = useRef(0);

  const cssCursor = typeof state.cssCursor === "string" && state.cssCursor ? state.cssCursor : "default";
  const isLoading = state.loading === true, isBrowserStepActive = state.isBrowserStepActive === true;
  const isAppleScript = state.externalTransport === "applescript";
  const taken = state.lockedBy === "user" && (state.controlGeneration != null || isAppleScript);
  const windowMode = taken && state.presentation === "window";
  const bindingId = typeof state.bindingId === "string" ? state.bindingId : "";
  const tabs = useMemo(() => (Array.isArray(state.tabs) ? state.tabs.map(record) : []), [state.tabs]);
  const activeTabKey = useMemo(() => {
    const active = tabs.find((t) => t.active === true);
    return active ? String(active.tabHandle ?? active.target_id ?? active.id ?? "") : "";
  }, [tabs]);
  useEffect(() => {
    if (activeTabKey) activeTabRef.current?.scrollIntoView?.({ inline: "nearest", block: "nearest" });
    setFileChooser(null);
  }, [activeTabKey]);
  const manual = record(state.manualHandoff ?? handoff);
  const teaching = record(state.teaching);
  const teachingActive = teaching.active === true;
  const teachingSteps = typeof teaching.steps === "number" ? teaching.steps : 0;
  const teachingRedacted = typeof teaching.redacted === "number" ? teaching.redacted : 0;
  const teachingTruncated = teaching.truncated === true;
  const teachingId = typeof teaching.teachingId === "string" ? teaching.teachingId : undefined;

  const apply = useCallback((update: RecordValue) => {
    const prev = stateRef.current;
    stateRef.current = {
      ...prev, ...update,
      loading: typeof update.loading === "boolean" ? update.loading : prev.loading,
      cssCursor: typeof update.cssCursor === "string" && update.cssCursor ? update.cssCursor : prev.cssCursor,
      isBrowserStepActive: typeof update.isBrowserStepActive === "boolean" ? update.isBrowserStepActive : prev.isBrowserStepActive,
    };
    setState(stateRef.current);
    if (typeof update.url === "string") {
      const editing = typeof document !== "undefined" && addressInputRef.current != null && document.activeElement === addressInputRef.current;
      if (!editing || update.url !== prev.url) setAddress(update.url);
    }
    if ("fileChooser" in update) setFileChooser(extractFileChooser(update.fileChooser));
  }, []);

  const drawImageToCanvas = useCallback((source: CanvasImageSource, width: number, height: number) => {
    const canvas = canvasRef.current;
    if (canvas && width > 0 && height > 0) {
      if (canvas.width !== width) canvas.width = width;
      if (canvas.height !== height) canvas.height = height;
      try { canvas.getContext("2d")?.drawImage(source, 0, 0); } catch { /* noop */ }
    }
    if (width > 0 && height > 0 && (frameDimsRef.current.width !== width || frameDimsRef.current.height !== height)) {
      frameDimsRef.current = { width, height };
      setFrameDims({ width, height });
    }
    const vp = record(stateRef.current.viewport);
    const cssW = Number(vp.width) || width, cssH = Number(vp.height) || height;
    if (cssW > 0 && cssH > 0) paintedViewportRef.current = { width: cssW, height: cssH };
    setHasFrame(true);
  }, []);

  const enqueueBinaryFrame = useCallback((raw: ArrayBuffer | Blob) => {
    const blob = raw instanceof Blob && raw.type ? raw : new Blob([raw], { type: "image/jpeg" });
    hasLiveFrameRef.current = true;
    if (typeof createImageBitmap !== "function") { setHasFrame(true); return; }
    latestPendingBlobRef.current = blob;
    if (decodingRef.current) return;
    decodingRef.current = true;
    void (async () => {
      try {
        while (mounted.current && latestPendingBlobRef.current) {
          const nextBlob = latestPendingBlobRef.current;
          latestPendingBlobRef.current = null;
          try {
            const bmp = await createImageBitmap(nextBlob);
            if (mounted.current) drawImageToCanvas(bmp, bmp.width, bmp.height);
            bmp.close();
          } catch { /* Keep previous canvas frame */ }
        }
      } finally { decodingRef.current = false; }
    })();
  }, [drawImageToCanvas]);

  const refreshBrowserStateSilently = useCallback(() => {
    if (stateRefreshInFlightRef.current) return;
    stateRefreshInFlightRef.current = true;
    const req = ++stateRequestRef.current;
    const path = `/api/sessions/${encodeURIComponent(sessionId)}/browser/state`;
    void liveRead(path, () => api.json<RecordValue>(path))
      .then((v) => { if (mounted.current && stateRequestRef.current === req) apply(v); })
      .catch(() => {})
      .finally(() => { stateRefreshInFlightRef.current = false; });
  }, [sessionId, apply]);

  const sendNativeLayout = useCallback((keepalive = false) => {
    const cur = stateRef.current, b = String(cur.bindingId ?? "");
    if (cur.connected === false || cur.externalTransport === "applescript" || !b || b.includes(":empty:")) return;
    lastSentLayoutRef.current = null;
    const ws = socket.current;
    if (ws?.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ id: ++inputSequence.current, action: "layout", mode: "native" }));
    } else if (keepalive && typeof fetch === "function") {
      void fetch(`/api/sessions/${encodeURIComponent(sessionId)}/browser/layout`, {
        method: "POST", credentials: "same-origin", keepalive: true,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ bindingId: b, mode: "native" }),
      }).catch(() => {});
    } else {
      void api.browserCommand(sessionId, "layout", { bindingId: b, mode: "native" }).catch(() => {});
    }
  }, [sessionId]);

  const sendResize = useCallback((width: number, height: number, dpr: number, mobile: boolean, force = false) => {
    const cur = stateRef.current, b = String(cur.bindingId ?? ""), p = String(cur.selectedProfile ?? cur.profile ?? "private");
    const ext = cur.owned === false || isExternalProfile(p);
    if (cur.connected === false || cur.presentation === "window" || cur.externalTransport === "applescript" || !b || b.includes(":empty:")) return;
    if (ext && typeof document !== "undefined" && document.visibilityState === "hidden") return;
    const layout = { width: clamp(Math.round(width), 320, 3840), height: clamp(Math.round(height), 240, 2160), dpr: clamp(Number.isFinite(dpr) ? dpr : 1, 1, 2), mobile };
    const prev = lastSentLayoutRef.current;
    if (!force && prev && prev.width === layout.width && prev.height === layout.height && prev.dpr === layout.dpr && prev.mobile === layout.mobile) return;
    lastSentLayoutRef.current = layout;
    const ws = socket.current;
    if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ id: ++inputSequence.current, action: "resize", ...layout }));
    else if (cur.connected !== false && cur.bindingId) void api.browserCommand(sessionId, "layout", layout).catch(() => {});
  }, [sessionId]);

  const syncLayoutNow = useCallback((force = false, modeOverride?: ViewportMode) => {
    const activeMode = modeOverride ?? viewportModeRef.current;
    if (activeMode === "native") {
      sendNativeLayout();
      return;
    }
    const dpr = clamp(window.devicePixelRatio || 1, 1, 2);
    if (activeMode !== "fit") {
      const { width, height, mobile } = VIEWPORT_PRESETS[activeMode];
      sendResize(width, height, dpr, mobile, force);
      return;
    }
    const el = stageRef.current;
    if (el && el.clientWidth > 0 && el.clientHeight > 0) sendResize(el.clientWidth, el.clientHeight, dpr, false, force);
  }, [sendNativeLayout, sendResize]);

  const handleMetaEnvelope = useCallback((data: RecordValue) => {
    const patch: RecordValue = {};
    if (typeof data.bindingId === "string" && data.bindingId) patch.bindingId = data.bindingId;
    if (typeof data.targetId === "string" && data.targetId) patch.targetId = data.targetId;
    if (typeof data.url === "string") patch.url = data.url;
    if (typeof data.title === "string") patch.title = data.title;
    if (typeof data.loading === "boolean") patch.loading = data.loading;
    if (typeof data.width === "number" && typeof data.height === "number" && data.width > 0 && data.height > 0) patch.viewport = { width: data.width, height: data.height };
    if (typeof data.cssCursor === "string" && data.cssCursor) patch.cssCursor = data.cssCursor;
    if (typeof data.isBrowserStepActive === "boolean") patch.isBrowserStepActive = data.isBrowserStepActive;
    if (data.teaching !== undefined) patch.teaching = data.teaching;
    if (Object.keys(patch).length > 0) apply(patch);
  }, [apply]);

  const handlePointerEnvelope = useCallback((data: RecordValue) => {
    setAgentCursor("cursor" in data ? (data.cursor === null ? null : parseAgentCursor(data.cursor)) : parseAgentCursor(data));
    if (typeof data.isBrowserStepActive === "boolean") apply({ isBrowserStepActive: data.isBrowserStepActive });
  }, [apply]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      cancelFrame(hover.current); releaseGate(hover.current);
      if (wheelFrameRef.current != null) { window.cancelAnimationFrame(wheelFrameRef.current); wheelFrameRef.current = undefined; }
      pendingKeysRef.current = [];
      if (resizeTimerRef.current != null) { window.clearTimeout(resizeTimerRef.current); resizeTimerRef.current = null; }
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    const req = ++stateRequestRef.current;
    const path = `/api/sessions/${encodeURIComponent(sessionId)}/browser/state`;
    void liveRead(path, () => api.json<RecordValue>(path))
      .then((v) => { if (!cancelled && stateRequestRef.current === req) { setError(null); apply(v); } })
      .catch((r: unknown) => { if (!cancelled && stateRequestRef.current === req && !(r instanceof Error && r.name === "AbortError")) setError(message(r)); });
    return () => { cancelled = true; };
  }, [sessionId, reconnect, liveVersion, apply]);

  const applyEnvelope = useCallback((data: RecordValue) => {
    if (data.kind === "meta") { handleMetaEnvelope(data); return true; }
    if (data.kind === "pointer") { handlePointerEnvelope(data); return true; }
    if (data.kind === "state") { apply(record(data.state)); return true; }
    return false;
  }, [apply, handleMetaEnvelope, handlePointerEnvelope]);

  useEffect(() => reconnectingSocket(`/api/sessions/${encodeURIComponent(sessionId)}/browser/live-ws`, liveSocket, {
    message: (e) => readSocketMessage(e, applyEnvelope, enqueueBinaryFrame),
  }), [sessionId, reconnect, applyEnvelope, enqueueBinaryFrame]);

  useEffect(() => reconnectingSocket(`/api/sessions/${encodeURIComponent(sessionId)}/browser/ws`, socket, {
    open: () => { setConnection("Connected"); setError(null); refreshBrowserStateSilently(); syncLayoutNow(true); },
    error: () => setConnection("Disconnected"),
    close: () => {
      autoTakePendingRef.current = false; activePressRef.current = null; pendingKeysRef.current = [];
      pendingCutIdsRef.current.clear(); passiveWheelIdsRef.current.clear();
      releaseGate(hover.current);
      if (wheelFrameRef.current != null) { window.cancelAnimationFrame(wheelFrameRef.current); wheelFrameRef.current = undefined; }
      setConnection("Disconnected"); apply({ lockedBy: null, controlGeneration: null });
    },
    message: (e) => readSocketMessage(e, (data) => {
      if (data.kind === "ack") {
        const ackId = typeof data.id === "number" ? data.id : undefined;
        const wasCut = ackId != null && pendingCutIdsRef.current.delete(ackId);
        const wasPassiveWheel = ackId != null && passiveWheelIdsRef.current.delete(ackId);
        if (releaseGate(hover.current, ackId) && pendingMoveRef.current?.buttons === 0 && !activePressRef.current) flushPendingMove(true);
        const chooser = extractFileChooser(data.fileChooser);
        if (chooser) setFileChooser(chooser);
        const current = stateRef.current;
        if (typeof data.cssCursor === "string" && data.cssCursor && data.cssCursor !== current.cssCursor) apply({ cssCursor: data.cssCursor });
        if (data.teaching !== undefined && !shallow(data.teaching, current.teaching)) apply({ teaching: data.teaching });
        if (typeof data.clipboard === "string" && data.clipboard) {
          if (wasCut) {
            if (navigator.clipboard?.writeText) {
              void navigator.clipboard.writeText(data.clipboard).then(
                () => { if (mounted.current) sendWsInput("press", { key: "Backspace" }); },
                () => { if (mounted.current) setError("Could not write to clipboard; text was not deleted."); },
              );
            } else {
              setError("Clipboard access unavailable; text was not deleted.");
            }
          } else {
            void navigator.clipboard?.writeText(data.clipboard).catch(() => {});
          }
        }
        if (data.leaseAcquired === true || (autoTakePendingRef.current && data.controlGeneration != null)) {
          autoTakePendingRef.current = false;
          apply({
            lockedBy: "user",
            controlGeneration: data.controlGeneration,
            ...(typeof data.bindingId === "string" && data.bindingId ? { bindingId: data.bindingId } : {}),
            ...(typeof data.targetId === "string" && data.targetId ? { targetId: data.targetId } : {}),
          });
          const queued = pendingKeysRef.current.splice(0);
          for (const item of queued) {
            const id = sendWsInput(item.action, item.body);
            if (item.cut && id != null) pendingCutIdsRef.current.add(id);
          }
        } else if (data.ok === true && data.controlGeneration != null && stateRef.current.lockedBy === "user") {
          apply({ controlGeneration: data.controlGeneration });
        }
        if (data.ok === false) {
          if (wasPassiveWheel) return;
          autoTakePendingRef.current = false;
          pendingKeysRef.current = [];
          const errText = String(data.error ?? data.message ?? "");
          if (isTransientBindingError(errText)) {
            bindingRetryCountRef.current += 1;
            refreshBrowserStateSilently();
            if (bindingRetryCountRef.current >= 3) setError(errText);
          } else if (/browser control changed|take control/i.test(errText)) {
            refreshBrowserStateSilently(); setError(errText);
          } else if (errText) setError(errText);
        } else if (data.ok === true) { bindingRetryCountRef.current = 0; setError(null); }
        return;
      }
      if (applyEnvelope(data)) return;
      if (data.error) {
        const errText = String(data.error);
        if (isTransientBindingError(errText)) refreshBrowserStateSilently(); else setError(errText);
      }
    }, enqueueBinaryFrame),
  }), [sessionId, reconnect, apply, applyEnvelope, enqueueBinaryFrame, refreshBrowserStateSilently, syncLayoutNow]);

  useEffect(() => {
    const el = stageRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const scheduleResize = (w: number, h: number) => {
      if (viewportModeRef.current !== "fit" || w <= 0 || h <= 0) return;
      if (resizeTimerRef.current != null) window.clearTimeout(resizeTimerRef.current);
      resizeTimerRef.current = window.setTimeout(() => {
        resizeTimerRef.current = null;
        if (viewportModeRef.current === "fit") sendResize(w, h, clamp(window.devicePixelRatio || 1, 1, 2), false);
      }, 120);
    };
    const observer = new ResizeObserver((entries) => {
      const rect = entries[entries.length - 1]?.contentRect;
      const w = rect?.width ?? el.clientWidth, h = rect?.height ?? el.clientHeight;
      if (w > 0 && h > 0) setStageDims((p) => (p.width === Math.round(w) && p.height === Math.round(h) ? p : { width: Math.round(w), height: Math.round(h) }));
      scheduleResize(w, h);
    });
    observer.observe(el);
    if (el.clientWidth > 0 && el.clientHeight > 0) setStageDims({ width: el.clientWidth, height: el.clientHeight });
    return () => { observer.disconnect(); if (resizeTimerRef.current != null) { window.clearTimeout(resizeTimerRef.current); resizeTimerRef.current = null; } };
  }, [sendResize]);

  useEffect(() => {
    if (!taken || busy) return;
    let valid = true, renewing = false;
    const renew = async () => {
      const cur = stateRef.current, b = typeof cur.bindingId === "string" ? cur.bindingId : "";
      if (renewing || !b || cur.lockedBy !== "user" || cur.controlGeneration == null) return;
      renewing = true;
      try {
        const res = await api.browserCommand(sessionId, "lease", { action: "renew", bindingId: b, controlGeneration: cur.controlGeneration });
        if (valid && stateRef.current.lockedBy === "user") apply({ lockedBy: res.lockedBy ?? "user", controlGeneration: res.controlGeneration ?? stateRef.current.controlGeneration });
      } catch (r) {
        if (valid) {
          const errText = message(r);
          if (/browser control (changed|expired)/i.test(errText)) refreshBrowserStateSilently(); else setError(errText);
        }
      } finally { renewing = false; }
    };
    const timer = window.setInterval(() => void renew(), 15_000);
    const visible = () => { if (document.visibilityState === "visible") void renew(); };
    document.addEventListener("visibilitychange", visible);
    return () => { valid = false; window.clearInterval(timer); document.removeEventListener("visibilitychange", visible); };
  }, [sessionId, taken, busy, apply, refreshBrowserStateSilently]);

  const frameObj = record(state.frame);
  const hasPage = Boolean((typeof frameObj.url === "string" && frameObj.url) || tabs.length > 0 || (typeof state.url === "string" && state.url) || state.viewport != null || record(state.screencast).available === true);
  const hasVisualBinding = Boolean(bindingId && !bindingId.includes(":empty:") && state.connected !== false && hasPage);
  const frameBaseUrl = !hasVisualBinding ? "" : (typeof frameObj.url === "string" && frameObj.url) || `/api/sessions/${encodeURIComponent(sessionId)}/browser/frame?binding=${encodeURIComponent(bindingId)}`;
  const snapshotUrl = frameBaseUrl ? `${frameBaseUrl}${frameBaseUrl.includes("?") ? "&" : "?"}v=${String(state.frameVersion ?? 0)}_${liveVersion}_${reconnect}` : "";

  useEffect(() => {
    if (!hasVisualBinding || !snapshotUrl || hasLiveFrameRef.current || typeof Image === "undefined") return;
    let cancelled = false;
    const img = new Image();
    img.onload = () => { if (!cancelled && mounted.current && !hasLiveFrameRef.current) drawImageToCanvas(img, img.naturalWidth, img.naturalHeight); };
    img.src = snapshotUrl;
    return () => { cancelled = true; };
  }, [hasVisualBinding, snapshotUrl, drawImageToCanvas]);

  useEffect(() => {
    if (windowMode && !prevWindowModeRef.current) {
      windowEntryRef.current = { tabHandle: activeTabKey, tabCount: tabs.length };
    } else if (!windowMode && prevWindowModeRef.current) {
      windowEntryRef.current = null;
      lastSentLayoutRef.current = null;
      syncLayoutNow(true);
    }
    prevWindowModeRef.current = windowMode;
  }, [windowMode, activeTabKey, tabs.length, syncLayoutNow]);

  function command(endpoint: string, body: RecordValue = {}, recoverControl = false) {
    const isPromote = endpoint === "promote";
    const prevProfile = String(stateRef.current.selectedProfile ?? stateRef.current.profile ?? "private");
    const send = () => api.browserCommand(sessionId, endpoint, { bindingId: stateRef.current.bindingId, controlGeneration: stateRef.current.controlGeneration, ...body });
    return runCommand(async () => {
      if (isPromote) setSwitchingProfile(true);
      try {
        const res = await send();
        if (!mounted.current) return;
        const nextProfile = String(res.selectedProfile ?? res.profile ?? prevProfile);
        if (isPromote && nextProfile !== prevProfile) {
          hasLiveFrameRef.current = false;
          lastSentLayoutRef.current = null;
          setHasFrame(false);
        }
        apply(res);
        if (endpoint === "lease" && (body.action === "return" || body.action === "defer-handoff")) {
          setHandBackPickerOpen(false);
          clearSessionHandoff(sessionId, "browserHandoff");
        }
      } finally { if (isPromote && mounted.current) setSwitchingProfile(false); }
    }, true, async (reason) => {
      const errText = message(reason);
      if (recoverControl && /take control before sending input/i.test(errText) && !isBrowserStepActive) {
        try {
          const lease = await api.browserCommand(sessionId, "lease", { action: "take", bindingId: stateRef.current.bindingId });
          if (!mounted.current) return;
          apply(lease);
          const retried = await send();
          if (mounted.current) apply(retried);
        } catch (retryErr) { if (mounted.current) setError(message(retryErr)); }
        return;
      }
      if (isTransientBindingError(errText)) refreshBrowserStateSilently(); else setError(errText);
    });
  }
  const browserAction = (body: RecordValue) => command("action", body, true);

  function sendWsInput(action: string, body: RecordValue = {}, allowAutoTake = false, allowInspect = false): number | null {
    const cur = stateRef.current, isTaken = cur.lockedBy === "user" && cur.controlGeneration != null;
    if (!isTaken && !allowAutoTake && !allowInspect) return null;
    const ws = socket.current;
    if (!ws || ws.readyState !== WebSocket.OPEN) { if (isTaken) setError("Reconnect before sending browser input."); return null; }
    const activeTabs = Array.isArray(cur.tabs) ? cur.tabs.map(record) : [];
    const targetId = (typeof cur.targetId === "string" && cur.targetId) || String(activeTabs.find((t) => t.active === true)?.tabHandle ?? "");
    const id = ++inputSequence.current;
    ws.send(JSON.stringify({
      id,
      action,
      bindingId: cur.bindingId,
      ...(targetId ? { targetId } : {}),
      controlGeneration: cur.controlGeneration,
      ...(allowAutoTake && !isTaken ? { autoTake: true } : {}),
      ...body,
    }));
    return id;
  }

  function dispatchKeyOrQueue(action: string, body: RecordValue, cut = false) {
    flushPendingWheel();
    const cur = stateRef.current, isTaken = cur.lockedBy === "user" && cur.controlGeneration != null;
    if (isTaken) {
      const id = sendWsInput(action, body);
      if (cut && id != null) pendingCutIdsRef.current.add(id);
      return;
    }
    if (autoTakePendingRef.current) {
      if (pendingKeysRef.current.length < 64) pendingKeysRef.current.push({ action, body, cut });
      return;
    }
    const b = typeof cur.bindingId === "string" ? cur.bindingId : "";
    if (cur.isBrowserStepActive !== true && b && !b.includes(":empty:") && cur.connected !== false) {
      autoTakePendingRef.current = true;
      const id = sendWsInput(action, body, true);
      if (cut && id != null) pendingCutIdsRef.current.add(id);
    }
  }

  function coordinates(event: { clientX: number; clientY: number }) {
    const el = canvasRef.current;
    if (!el) return null;
    const rect = el.getBoundingClientRect(), vp = record(stateRef.current.viewport), painted = paintedViewportRef.current;
    const width = Number(vp.width) || painted?.width || frameDimsRef.current.width || el.width || rect.width;
    const height = Number(vp.height) || painted?.height || frameDimsRef.current.height || el.height || rect.height;
    return framePoint(event, el, width, height, true);
  }

  function flushPendingMove(dispatch = false) {
    cancelFrame(hover.current);
    const next = pendingMoveRef.current;
    pendingMoveRef.current = null;
    if (!dispatch || !next) return;
    const { allowAutoTake, ...body } = next;
    const id = sendWsInput("move", body, allowAutoTake);
    if (id !== null && body.buttons === 0) armGate(hover.current, id);
  }

  function flushPendingWheel() {
    if (wheelFrameRef.current != null) { window.cancelAnimationFrame(wheelFrameRef.current); wheelFrameRef.current = undefined; }
    const next = pendingWheelRef.current;
    if (!next) return;
    const ws = socket.current;
    if (ws && ws.bufferedAmount > 65_536) {
      wheelFrameRef.current = window.requestAnimationFrame(flushPendingWheel);
      return;
    }
    pendingWheelRef.current = null;
    const { inspect, ...body } = next;
    const id = sendWsInput("wheel", inspect ? { ...body, inspect: true } : body, false, inspect);
    if (inspect && id != null) passiveWheelIdsRef.current.add(id);
  }

  function handlePointerDown(event: PointerEvent<HTMLCanvasElement>) {
    const canAutoTake = !taken && !isBrowserStepActive && hasVisualBinding;
    if (!taken && !canAutoTake) return;
    event.preventDefault();
    flushPendingMove(false);
    flushPendingWheel();
    const point = coordinates(event);
    if (!point) return;
    lastPointer.current = point;
    (imeRef.current ?? event.currentTarget).focus({ preventScroll: true });
    try { event.currentTarget.setPointerCapture(event.pointerId); } catch { /* jsdom */ }
    const now = Date.now(), prev = lastClickRef.current;
    const multi = prev != null && prev.button === event.button && now - prev.time <= 500 && Math.hypot(point.x - prev.x, point.y - prev.y) <= 10;
    const clickCount = event.detail > 1 ? clamp(event.detail, 1, 3) : multi ? clamp(prev.count + 1, 1, 3) : 1;
    lastClickRef.current = { x: point.x, y: point.y, button: event.button, time: now, count: clickCount };
    activePressRef.current = { pointerId: event.pointerId, button: event.button, downX: point.x, downY: point.y, clickCount, moved: false };
    if (canAutoTake) autoTakePendingRef.current = true;
    sendWsInput("mousedown", pointerInput(point, event, clickCount), canAutoTake);
  }

  function handlePointerUp(event: PointerEvent<HTMLCanvasElement>) {
    const allowAutoTake = !taken && autoTakePendingRef.current;
    if (!taken && !allowAutoTake) return;
    const press = activePressRef.current;
    if (event.type === "lostpointercapture" && !press) return;
    event.preventDefault();
    flushPendingMove(Boolean(press?.moved));
    activePressRef.current = null;
    const point = coordinates(event) ?? lastPointer.current;
    lastPointer.current = null;
    if (point) {
      const clickCount = press?.button === event.button ? press.clickCount : lastClickRef.current?.button === event.button ? lastClickRef.current.count : 1;
      sendWsInput("mouseup", pointerInput(point, event, clickCount), allowAutoTake);
    }
    try { if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId); } catch { /* jsdom */ }
  }

  function handlePointerMove(event: PointerEvent<HTMLCanvasElement>) {
    const allowAutoTake = !taken && autoTakePendingRef.current;
    if (!taken && !allowAutoTake) return;
    const point = coordinates(event);
    if (!point) return;
    lastPointer.current = point;
    const press = activePressRef.current;
    if (press && event.buttons === 0) {
      activePressRef.current = null;
      flushPendingMove(false);
      sendWsInput("mouseup", { ...point, button: press.button === 2 ? "right" : press.button === 1 ? "middle" : "left", clickCount: press.clickCount, modifiers: eventModifiers(event) }, allowAutoTake);
    } else if (press && !press.moved && Math.hypot(point.x - press.downX, point.y - press.downY) > 2) {
      press.moved = true;
    }
    pendingMoveRef.current = { ...point, buttons: event.buttons, modifiers: eventModifiers(event), allowAutoTake };
    if (event.buttons === 0 && hover.current.id != null) return;
    hover.current.frame ??= window.requestAnimationFrame(() => {
      hover.current.frame = undefined;
      if (pendingMoveRef.current?.buttons === 0 && hover.current.id != null) return;
      flushPendingMove(true);
    });
  }

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onNativeWheel = (e: globalThis.WheelEvent) => {
      const cur = stateRef.current, isTaken = cur.lockedBy === "user" && cur.controlGeneration != null;
      const b = typeof cur.bindingId === "string" ? cur.bindingId : "";
      const agentBusy = cur.isBrowserStepActive === true || cur.lockedBy === "agent" || cur.agentLocked === true;
      const canInspect = !isTaken && !agentBusy && Boolean(b && !b.includes(":empty:") && cur.connected !== false);
      if (!isTaken && !canInspect) return;
      e.preventDefault();
      const point = coordinates(e);
      if (!point) return;
      const scale = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 800 : 1, dx = e.deltaX * scale, dy = e.deltaY * scale;
      if (dx === 0 && dy === 0) return;
      const prev = pendingWheelRef.current;
      pendingWheelRef.current = { ...point, modifiers: eventModifiers(e), deltaX: (prev?.deltaX ?? 0) + dx, deltaY: (prev?.deltaY ?? 0) + dy, inspect: !isTaken && canInspect };
      wheelFrameRef.current ??= window.requestAnimationFrame(flushPendingWheel);
    };
    canvas.addEventListener("wheel", onNativeWheel, { passive: false });
    return () => canvas.removeEventListener("wheel", onNativeWheel);
  }, [sessionId]);

  function handleKeyDown(e: KeyboardEvent<HTMLElement>, fromIme = false) {
    const activeControl = taken || autoTakePendingRef.current;
    if (!acceptsKey(e, activeControl) || composingRef.current) return;
    const accel = (e.metaKey || e.ctrlKey) && !e.altKey;
    const lower = e.key.toLowerCase();
    // Let native Cmd/Ctrl+V fire onPaste so the OS clipboard works reliably without permission prompts.
    if (accel && !e.shiftKey && lower === "v") return;
    if (accel && !e.shiftKey && (lower === "c" || lower === "x")) {
      e.preventDefault(); e.stopPropagation();
      dispatchKeyOrQueue("copy", {}, lower === "x");
      return;
    }
    // For the hidden IME textarea, let ordinary printable characters flow through onInput/compositionEnd.
    if (fromIme && e.key.length === 1 && !e.metaKey && !e.ctrlKey && !e.altKey) return;
    const input = keyInput(e);
    dispatchKeyOrQueue(input.text !== undefined ? "type" : "press", input);
  }

  function handlePaste(e: ClipboardEvent<HTMLElement>) {
    if (!taken && !autoTakePendingRef.current) return;
    const text = e.clipboardData.getData("text/plain");
    if (!text) return;
    e.preventDefault(); e.stopPropagation();
    dispatchKeyOrQueue("type", { text });
  }

  function handleImeInput(e: ChangeEvent<HTMLTextAreaElement>) {
    if (composingRef.current) return;
    const text = e.target.value;
    e.target.value = "";
    if (text && (taken || autoTakePendingRef.current)) dispatchKeyOrQueue("type", { text });
  }

  async function handleFileChooserChange(event: ChangeEvent<HTMLInputElement>) {
    const files = event.target.files ? Array.from(event.target.files) : [];
    event.target.value = "";
    const chooserId = String(fileChooser?.chooserId ?? fileChooser?.chooser_id ?? fileChooser?.id ?? "");
    if (!files.length || !chooserId) return;
    setUploadingFiles(true); setError(null);
    try {
      const selection = { bindingId: String(stateRef.current.bindingId ?? ""), controlGeneration: Number(stateRef.current.controlGeneration ?? 0), chooserId, files: files.map((f) => ({ name: f.name, size: f.size })) };
      const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}/browser/attach-files`, {
        method: "POST", credentials: "same-origin",
        headers: { "Content-Type": "application/octet-stream", "X-Kageha-File-Selection": encodeURIComponent(JSON.stringify(selection)) },
        body: new Blob(files, { type: "application/octet-stream" }),
      });
      if (!res.ok) throw new Error((await res.text().catch(() => "")) || `File upload failed (${res.status})`);
      if (mounted.current) setFileChooser(null);
    } catch (r) { if (mounted.current) setError(message(r)); }
    finally { if (mounted.current) setUploadingFiles(false); }
  }

  function selectViewportMode(next: ViewportMode) {
    setViewportMode(next); viewportModeRef.current = next; setMenuOpen(false);
    if (resizeTimerRef.current != null) { window.clearTimeout(resizeTimerRef.current); resizeTimerRef.current = null; }
    syncLayoutNow(true, next);
  }

  const profileOptions = useMemo(() => {
    const discovered = Array.isArray(state.discoveredBrowsers) ? state.discoveredBrowsers.map(record) : [];
    const available = Array.isArray(state.availableProfiles) ? state.availableProfiles : [];
    const seen = new Set<string>();
    return [
      { id: "private", name: "Private browser", transport: "cdp" },
      ...discovered.map((b) => ({ id: typeof b.id === "string" ? b.id : "", name: typeof b.name === "string" ? b.name : "", transport: typeof b.transport === "string" ? b.transport : "cdp" })),
      ...available.map((id) => ({ id: typeof id === "string" ? id : "", name: "", transport: "cdp" })),
    ].filter(({ id }) => Boolean(id) && !seen.has(id) && Boolean(seen.add(id))).map(({ id, name, transport }) => ({ id, name: name || formatProfileName(id), transport }));
  }, [state.discoveredBrowsers, state.availableProfiles]);

  const activeProfile = (typeof state.selectedProfile === "string" && state.selectedProfile) || (typeof state.profile === "string" && state.profile) || "private";
  const externalProfile = isExternalProfile(activeProfile);
  const canOpenWindow = state.canOpenWindow === true || isAppleScript;
  const externalPreviewUrl = typeof state.externalPreviewUrl === "string" && state.externalPreviewUrl ? state.externalPreviewUrl : "";
  const showTabStrip = state.connected === true || tabs.length > 0 || hasVisualBinding;
  const showStage = !isAppleScript && (hasVisualBinding || hasFrame);
  const agentWorking = !taken && (isBrowserStepActive || state.lockedBy === "agent" || state.agentLocked === true || Boolean(agentCursor?.active));
  const committedHref = safeExternalHttpUrl(typeof state.url === "string" ? state.url : "");
  const externalHref = committedHref ?? safeExternalHttpUrl(address);
  const canNavigate = !busy && !isAppleScript && (hasVisualBinding || state.connected === true) && (taken || !agentWorking);
  const supportsViewportPresets = !isAppleScript;
  const vpRec = record(state.viewport);
  const fallbackCursorW = Number(vpRec.width) || frameDims.width || 1280;
  const fallbackCursorH = Number(vpRec.height) || frameDims.height || 800;
  const activeProfileLabel = profileOptions.find((p) => p.id === activeProfile)?.name ?? formatProfileName(activeProfile);
  const shortProfileLabel = activeProfile === "private" ? "Private" : activeProfileLabel.replace(/^Google\s+/i, "");
  const openWindowFullLabel = externalProfile ? `Switch to ${activeProfileLabel}` : "Open Window";
  const windowBtnAria = windowMode ? `Show ${activeProfileLabel} window` : openWindowFullLabel;
  const windowBtnText = stageDims.width > 0 && stageDims.width < 420 ? ""
    : stageDims.width > 0 && stageDims.width < 540 ? (windowMode ? `In ${shortProfileLabel}` : "Window")
    : (windowMode ? `In ${activeProfileLabel}` : openWindowFullLabel);
  const isExternalView = externalProfile || state.owned === false;
  const presetMode = viewportMode === "desktop" || viewportMode === "mobile" ? viewportMode : null;
  const srcW = presetMode ? VIEWPORT_PRESETS[presetMode].width : (frameDims.width || fallbackCursorW);
  const srcH = presetMode ? VIEWPORT_PRESETS[presetMode].height : (frameDims.height || fallbackCursorH);
  const aspectMismatch = stageDims.width > 0 && stageDims.height > 0 && srcW > 0 && srcH > 0
    && Math.abs(srcW / srcH - stageDims.width / stageDims.height) > 0.02;
  const preserveAspect = viewportMode !== "fit" || aspectMismatch;
  const stageDisconnected = !isAppleScript && (connection === "Disconnected" || switchingProfile) && showStage;
  const tabItems = tabs.map(tabMeta);
  const needsTabChoiceOnReturn = windowMode && tabItems.length > 1 && windowEntryRef.current != null
    && (activeTabKey !== windowEntryRef.current.tabHandle || tabItems.length !== windowEntryRef.current.tabCount);

  const handleReturnControl = async (chosenTabHandle?: string) => {
    setHandBackPickerOpen(false);
    if (chosenTabHandle && chosenTabHandle !== activeTabKey) {
      await command("action", { action: "tab_select", tabHandle: chosenTabHandle });
    }
    await command("lease", { action: "return", ...(manual.id ? { handoffId: manual.id } : {}) });
  };

  const handleFinishTeach = useCallback(async () => {
    const goal = teachGoal.trim();
    await runCommand(async () => {
      const { teachingTrace: trace, ...next } = await api.browserCommand(sessionId, "teach", {
        action: "finish",
        controlGeneration: stateRef.current.controlGeneration,
        ...(teachingId ? { teachingId } : {}),
      });
      if (!mounted.current) return;
      apply(next);
      setTeachGoal("");
      if (trace && typeof trace === "object") {
        const goalLine = goal ? `Goal: ${goal}\n` : "";
        const truncNote = (trace as Record<string, unknown>).truncated === true
          ? "Note: This demonstration hit the 40-step / 8 KiB trace cap and is truncated; verify any remaining steps before saving.\n"
          : "";
        const prompt = `[Watch-Me-Once Browser Demonstration]\n${goalLine}${truncNote}Use your \`teach-from-demonstration\` skill to distill this privacy-scrubbed semantic trace into a reusable, parameterized \`SKILL.md\` and save it via \`skill_author(op: "save", provenance: "demonstration", ...)\`.\n\n\`\`\`json\n${JSON.stringify(trace)}\n\`\`\``;
        void useAppStore.getState().sendMessage(prompt, { sessionId });
      }
    });
  }, [apply, runCommand, sessionId, teachGoal, teachingId]);

  const fittedFrameStyle = useMemo(() => {
    if (!showStage || !preserveAspect) return undefined;
    if (stageDims.width > 0 && stageDims.height > 0 && srcW > 0 && srcH > 0) {
      const pad = viewportMode === "native" || (isExternalView && viewportMode === "fit") ? 0 : viewportMode !== "fit" || aspectMismatch ? 16 : 8;
      const scale = Math.min(Math.max(160, stageDims.width - pad) / srcW, Math.max(120, stageDims.height - pad) / srcH);
      return { width: `${Math.max(1, Math.floor(srcW * scale))}px`, height: `${Math.max(1, Math.floor(srcH * scale))}px` };
    }
    return { aspectRatio: `${srcW} / ${srcH}`, height: viewportMode === "mobile" ? "calc(100% - 16px)" : undefined, width: viewportMode === "desktop" ? "calc(100% - 16px)" : "100%" };
  }, [showStage, preserveAspect, isExternalView, viewportMode, aspectMismatch, srcW, srcH, stageDims.width, stageDims.height]);

  useEffect(() => {
    if (connection !== "Connected" || !hasVisualBinding || windowMode || viewportMode === "native") return;
    syncLayoutNow(true);
  }, [connection, bindingId, hasVisualBinding, activeTabKey, windowMode, viewportMode, syncLayoutNow]);

  useEffect(() => {
    if (!isExternalView || isAppleScript) return;
    const onVisibility = () => {
      if (document.visibilityState === "hidden") {
        if (lastSentLayoutRef.current != null) sendNativeLayout(true);
      } else if (document.visibilityState === "visible" && !windowMode && viewportModeRef.current !== "native") {
        syncLayoutNow(true);
      }
    };
    const onPageHide = () => { if (lastSentLayoutRef.current != null) sendNativeLayout(true); };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("pagehide", onPageHide);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("pagehide", onPageHide);
      if (lastSentLayoutRef.current != null) sendNativeLayout(true);
    };
  }, [isExternalView, isAppleScript, windowMode, sendNativeLayout, syncLayoutNow]);

  return (
    <section aria-label="Live browser" className="flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-[var(--bg)]">
      <div aria-label="Browser tabs" className="flex h-8.5 shrink-0 min-w-0 items-end justify-between gap-1.5 bg-[var(--bg)] px-2 pt-1.5">
        <Popover.Root open={profileMenuOpen} onOpenChange={setProfileMenuOpen}>
          <Popover.Trigger asChild>
            <button type="button" aria-label="Switch browser" title={`Active browser: ${activeProfileLabel}`} disabled={busy}
              className="mb-1 inline-flex h-6 shrink-0 items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-2 text-[11px] font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-40">
              <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${state.connected === true ? "bg-[var(--success)]" : "bg-[var(--text-muted)]"}`} />
              <span className="max-w-28 truncate">{activeProfileLabel}</span>
              <ChevronDown size={10} className="shrink-0 opacity-70" />
            </button>
          </Popover.Trigger>
          <Popover.Portal>
            <Popover.Content align="start" sideOffset={6} className="z-50 w-56 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-1 shadow-xl">
              <p className="px-2 py-1 text-xs text-[var(--text-muted)]">Browser</p>
              {profileOptions.map((p) => (
                <LiveOption key={p.id} selected={activeProfile === p.id} disabled={busy}
                  onClick={() => { setProfileMenuOpen(false); void command("promote", { target: `profile:${p.id}`, consent: true }); }}>
                  <span className="min-w-0 flex-1 truncate">{p.name}</span>
                  {p.transport === "applescript" && <span className="rounded bg-[var(--surface)] px-1 py-0.5 text-[10px] text-[var(--text-muted)]">Window</span>}
                  {activeProfile === p.id && <Check size={12} className="shrink-0" />}
                </LiveOption>
              ))}
            </Popover.Content>
          </Popover.Portal>
        </Popover.Root>
        <div className="no-scrollbar flex min-w-0 flex-1 items-end gap-0.5 overflow-x-auto">
          {showTabStrip && tabItems.map((t, i) => (
            <div key={String(t.handle ?? i)} ref={t.active ? activeTabRef : undefined}
              className={`group flex h-7 max-w-44 min-w-0 shrink-0 items-center gap-1.5 px-2.5 text-xs transition ${
                t.active ? "rounded-t-lg border-x border-t border-[var(--border)] bg-[var(--bg-subtle)] font-medium text-[var(--text)]" : "mb-0.5 h-6 rounded-md text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-secondary)]"
              }`}>
              <TabDot waitingHandoff={t.waitingHandoff} workerActive={t.workerActive} active={t.active} aria />
              <button type="button" aria-pressed={t.active} disabled={busy || !t.handle} title={t.title}
                onClick={() => void command("action", { action: "tab_select", tabHandle: t.handle })} className="min-w-0 flex-1 truncate text-left outline-none">
                {t.label}
              </button>
              {!isAppleScript && t.handle != null && (
                <button type="button" aria-label={`Close ${t.label}`} title="Close tab" disabled={busy}
                  onClick={(e) => { e.stopPropagation(); void browserAction({ action: "tab_close", tabHandle: t.handle }); }}
                  className={`flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-30 ${t.active ? "opacity-75 hover:opacity-100" : "opacity-0 group-hover:opacity-80 hover:opacity-100"}`}>
                  <X size={10} />
                </button>
              )}
            </div>
          ))}
        </div>
        <div className="mb-1 flex shrink-0 items-center gap-1">
          {showTabStrip && !isAppleScript && (
            <button type="button" aria-label="New tab" title="New tab" disabled={busy} onClick={() => void browserAction({ action: "tab_new" })}
              className="flex h-5.5 w-5.5 shrink-0 items-center justify-center rounded-full text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-35">
              <Plus size={12} />
            </button>
          )}
          {tabItems.length > 3 && (
            <Popover.Root open={tabsMenuOpen} onOpenChange={setTabsMenuOpen}>
              <Popover.Trigger asChild>
                <button type="button" aria-label={`All browser tabs (${tabItems.length})`} title="Switch browser tab"
                  className="inline-flex h-6 shrink-0 items-center gap-0.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-1.5 text-[11px] font-medium tabular-nums text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
                  <span>{tabItems.length}</span><ChevronDown size={10} />
                </button>
              </Popover.Trigger>
              <TabListMenu heading={`Open tabs (${tabItems.length})`} tabs={tabItems} busy={busy}
                onSelect={(h) => { setTabsMenuOpen(false); void command("action", { action: "tab_select", tabHandle: h }); }} />
            </Popover.Root>
          )}
          {(canOpenWindow || windowMode) && (
            <button type="button" aria-label={windowBtnAria} title={windowBtnAria} disabled={busy}
              onClick={() => void command("lease", { action: "take", presentation: "window", ...(activeTabKey ? { tabHandle: activeTabKey } : {}), ...(!windowMode && manual.id ? { handoffId: manual.id } : {}) })}
              className={`inline-flex h-6 shrink-0 items-center gap-1 whitespace-nowrap rounded-full border px-2 text-[11px] font-medium transition disabled:opacity-40 ${
                windowMode ? "border-[var(--accent)]/40 bg-[var(--accent-soft)] text-[var(--accent)] hover:brightness-110" : "border-[var(--border)] bg-[var(--surface)] text-[var(--text)] hover:bg-[var(--surface-hover)]"
              }`}>
              <ExternalLink size={11} />{windowBtnText}
            </button>
          )}
        </div>
      </div>

      <form className="flex h-10 shrink-0 min-w-0 items-center gap-1 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-2"
        onSubmit={(e) => {
          e.preventDefault();
          const v = address.trim();
          if (v && !isAppleScript) void browserAction({ action: "navigate", url: resolveAddressInput(v) });
        }}>
        <div className="flex shrink-0 items-center gap-0.5">
          <IconButton label="Back" title="Back" disabled={!canNavigate || !hasVisualBinding} className={`${iconBtn} rounded-full`} onClick={() => void browserAction({ action: "back" })}><ArrowLeft size={13} /></IconButton>
          <IconButton label="Forward" title="Forward" disabled={!canNavigate || !hasVisualBinding} className={`${iconBtn} rounded-full`} onClick={() => void browserAction({ action: "forward" })}><ArrowRight size={13} /></IconButton>
          <IconButton label="Reload" title="Reload" disabled={isAppleScript ? busy : (!canNavigate || !hasVisualBinding)} className={`${iconBtn} rounded-full`}
            onClick={() => void (isAppleScript ? command("action", { action: "reload" }) : browserAction({ action: "reload" }))}>
            <RotateCw size={12.5} />
          </IconButton>
        </div>
        <div className="mx-0.5 flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--bg)] px-2.5 transition focus-within:border-[var(--accent)]/60 focus-within:ring-2 focus-within:ring-[var(--accent)]/15">
          {committedHref?.startsWith("https://") ? <Lock size={11} className="shrink-0 text-[var(--success)]" /> : <Globe size={11} className="shrink-0 text-[var(--text-muted)]" />}
          <input ref={addressInputRef} aria-label="Browser address" placeholder="Search or enter URL…" value={address} onChange={(e) => setAddress(e.target.value)} disabled={!canNavigate}
            className="w-0 min-w-0 flex-1 bg-transparent text-[13px] text-[var(--text)] outline-none placeholder:text-[var(--text-muted)] disabled:text-[var(--text-secondary)]" />
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {!isAppleScript && !teachingActive && !agentWorking && connection === "Connected" && (state.connected === true || hasVisualBinding) && (
            <button type="button" disabled={busy} aria-label="Teach skill" title="Watch-me-once: demonstrate a workflow to save as a reusable skill (typed values & passwords are never recorded)"
              onClick={() => void command("teach", { action: "start" })}
              className="inline-flex h-7 shrink-0 items-center gap-1 whitespace-nowrap rounded-full border border-[var(--border-strong)] bg-[var(--surface)] px-2.5 text-xs font-medium text-[var(--text)] transition hover:bg-[var(--surface-hover)] disabled:opacity-40">
              <Circle size={9} className="fill-[var(--danger)] text-[var(--danger)]" />Teach
            </button>
          )}
          {taken && !teachingActive ? (
            <Popover.Root open={needsTabChoiceOnReturn && handBackPickerOpen} onOpenChange={setHandBackPickerOpen}>
              <Popover.Trigger asChild>
                <button type="button" disabled={busy} onClick={(e) => { if (!needsTabChoiceOnReturn) { e.preventDefault(); void handleReturnControl(); } }}
                  className="inline-flex h-7 shrink-0 items-center gap-1 whitespace-nowrap rounded-full bg-[var(--accent)] px-2.5 text-xs font-medium text-[var(--bg)] transition hover:brightness-110 disabled:opacity-40">
                  <Hand size={12} />Hand Back
                </button>
              </Popover.Trigger>
              {needsTabChoiceOnReturn && <TabListMenu heading="Continue on which tab?" tabs={tabItems} busy={busy} onSelect={(h) => void handleReturnControl(h)} />}
            </Popover.Root>
          ) : agentWorking && !isAppleScript ? (
            <button type="button" disabled={busy || connection !== "Connected"}
              onClick={() => void command("lease", { action: "take", ...(manual.id ? { handoffId: manual.id } : {}) })}
              className="inline-flex h-7 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full border border-[var(--accent)]/40 bg-[var(--accent-soft)] px-2.5 text-xs font-medium text-[var(--accent)] transition hover:brightness-110 disabled:opacity-40">
              <span aria-hidden="true" className="h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--accent)]" />Take Over
            </button>
          ) : null}
          <Popover.Root open={menuOpen} onOpenChange={setMenuOpen}>
            <Popover.Trigger asChild><button type="button" aria-label="Browser options" className={`${iconBtn} rounded-full`}><MoreHorizontal size={13} /></button></Popover.Trigger>
            <Popover.Portal>
              <Popover.Content align="end" sideOffset={6} className="z-50 w-52 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-1 shadow-xl">
                {supportsViewportPresets && (
                  <>
                    <p className="px-2 py-1 text-xs text-[var(--text-muted)]">Viewport</p>
                    {([
                      ["fit", "Fit Panel", Maximize2],
                      ...(isExternalView ? ([["native", "Native window", ExternalLink]] as const) : []),
                      ["desktop", VIEWPORT_PRESETS.desktop.label, Monitor],
                      ["mobile", VIEWPORT_PRESETS.mobile.label, Smartphone],
                    ] as const).map(([id, label, Icon]) => (
                      <LiveOption key={id} selected={viewportMode === id} onClick={() => selectViewportMode(id)}><Icon size={13} />{label}</LiveOption>
                    ))}
                  </>
                )}
                {externalHref && (
                  <>
                    <p className={`${supportsViewportPresets ? "mt-1 border-t border-[var(--border)] pt-1.5 " : ""}px-2 pb-1 text-xs text-[var(--text-muted)]`}>Page</p>
                    <LiveOption selected={false} onClick={() => { void navigator.clipboard?.writeText(externalHref).catch(() => {}); setCopiedUrl(true); window.setTimeout(() => { if (mounted.current) setCopiedUrl(false); }, 1500); }}>
                      {copiedUrl ? <Check size={13} className="text-[var(--success)]" /> : <Copy size={13} />}{copiedUrl ? "Copied URL" : "Copy URL"}
                    </LiveOption>
                  </>
                )}
                <LiveOption selected={false} disabled={busy} onClick={() => { setMenuOpen(false); setError(null); setReconnect((v) => v + 1); }}>
                  <RefreshCw size={13} />Reconnect
                </LiveOption>
              </Popover.Content>
            </Popover.Portal>
          </Popover.Root>
        </div>
      </form>

      {isLoading && <div aria-label="Page loading" className="relative h-0.5 w-full shrink-0 overflow-hidden bg-[var(--accent-soft)]"><div className="kageha-loading-bar h-full w-1/3 rounded-full bg-[var(--accent)]" /></div>}
      {teachingActive && (
        <div role="status" className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-[var(--danger)]/25 bg-[var(--danger-soft)] px-3 py-1.5 text-xs text-[var(--text)]">
          <div className="flex min-w-0 flex-wrap items-center gap-1.5">
            <span aria-hidden="true" className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-[var(--danger)]" />
            <span className="font-medium">
              {teachingSteps > 0 ? `Teaching · ${teachingSteps} ${teachingSteps === 1 ? "step" : "steps"}` : "Teaching · click & interact below"}
              {teachingRedacted > 0 ? ` · ${teachingRedacted} redacted` : ""}
              {teachingTruncated ? " · cap reached" : ""}
            </span>
            <span className="hidden text-[11px] text-[var(--text-muted)] xl:inline">· passwords &amp; typed values never recorded</span>
          </div>
          <div className="flex min-w-0 flex-1 flex-wrap items-center justify-end gap-1.5">
            <input type="text" aria-label="Teaching goal" value={teachGoal} onChange={(e) => setTeachGoal(e.target.value)}
              onKeyDown={(e) => { if (e.key === "Enter" && !busy) { e.preventDefault(); void handleFinishTeach(); } }}
              placeholder="Skill goal (optional)…"
              className="h-6 min-w-[140px] flex-1 max-w-56 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 text-xs text-[var(--text)] outline-none focus:border-[var(--accent)]" />
            <button type="button" disabled={busy} onClick={() => void handleFinishTeach()}
              className="h-6 shrink-0 rounded-md bg-[var(--accent)] px-2.5 text-xs font-medium text-[var(--bg)] transition hover:brightness-110 disabled:opacity-40">
              Finish &amp; Save Skill
            </button>
            <button type="button" disabled={busy} onClick={() => {
              setTeachGoal("");
              void command("teach", { action: "cancel", controlGeneration: stateRef.current.controlGeneration, ...(teachingId ? { teachingId } : {}) });
            }}
              className="h-6 shrink-0 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 text-xs text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] disabled:opacity-40">
              Cancel
            </button>
          </div>
        </div>
      )}
      <input ref={fileChooserInputRef} type="file" multiple={Boolean(fileChooser?.multiple)} className="hidden" onChange={(e) => void handleFileChooserChange(e)} />
      {fileChooser && (
        <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--accent)]/25 bg-[var(--accent-soft)] px-3 py-1.5 text-xs text-[var(--text)]">
          <div className="flex items-center gap-1.5"><Upload size={12} className="shrink-0 text-[var(--accent)]" /><span>{fileChooser.multiple ? "Page requested file uploads" : "Page requested a file upload"}</span></div>
          <div className="flex items-center gap-1.5">
            <button type="button" disabled={uploadingFiles} onClick={() => fileChooserInputRef.current?.click()} className="rounded-md bg-[var(--accent)] px-2.5 py-0.5 text-[13px] font-medium text-[var(--bg)] transition hover:brightness-110 disabled:opacity-50">{uploadingFiles ? "Uploading…" : "Choose file"}</button>
            <button type="button" aria-label="Dismiss file chooser" onClick={() => setFileChooser(null)} className="rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"><X size={12} /></button>
          </div>
        </div>
      )}
      {Boolean(manual.reason || manual.label) && (
        <div className="flex shrink-0 items-start justify-between gap-2 border-b border-[var(--warning)]/25 bg-[var(--warning-soft)] px-3 py-1.5 text-xs text-[var(--warning)]">
          <div className="flex min-w-0 items-start gap-2">
            <span className="mt-1 h-2 w-2 shrink-0 rounded-full bg-[var(--warning)]" />
            <span className="break-words">{String(manual.reason || manual.label)}</span>
          </div>
          {typeof manual.id === "string" && manual.id && (
            <button type="button" disabled={busy} onClick={() => void command("lease", { action: "defer-handoff", handoffId: manual.id })}
              className="shrink-0 rounded-md px-2 py-0.5 text-[11px] font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-40">Skip</button>
          )}
        </div>
      )}
      <LiveError error={error} onDismiss={() => setError(null)} />

      <div ref={stageRef} data-testid="browser-stage"
        className={`relative flex min-h-0 min-w-0 flex-1 items-center justify-center overflow-hidden ${preserveAspect ? "bg-[var(--bg-subtle)]" : "bg-[var(--bg)]"} ${agentWorking ? "ring-2 ring-inset ring-[var(--accent)]/60" : taken ? "ring-1 ring-inset ring-[var(--accent)]/35" : ""}`}>
        <PreviewFrame cursor={agentCursor} taken={taken} width={fallbackCursorW} height={fallbackCursorH}
          className={`${!showStage ? "hidden" : !preserveAspect ? "relative h-full w-full overflow-hidden" : viewportMode === "native" || (isExternalView && viewportMode === "fit") ? "relative max-h-full max-w-full overflow-hidden bg-white" : "relative max-h-full max-w-full overflow-hidden rounded-lg border border-[var(--border-strong)] bg-white shadow-md"} focus-within:ring-2 focus-within:ring-inset focus-within:ring-[var(--accent)]/70 ${stageDisconnected ? "opacity-45 pointer-events-none" : ""}`}
          style={fittedFrameStyle}>
          <textarea ref={imeRef} aria-hidden="true" tabIndex={-1} autoComplete="off" autoCorrect="off" autoCapitalize="off" spellCheck={false}
            className="pointer-events-none absolute top-0 left-0 h-px w-px resize-none opacity-0"
            onKeyDown={(e) => handleKeyDown(e, true)} onPaste={handlePaste} onChange={handleImeInput}
            onCompositionStart={() => { composingRef.current = true; }}
            onCompositionEnd={(e) => {
              composingRef.current = false;
              const text = e.currentTarget.value;
              e.currentTarget.value = "";
              if (text && (taken || autoTakePendingRef.current)) dispatchKeyOrQueue("type", { text });
            }} />
          <canvas ref={canvasRef} role="img" aria-label="Live browser viewport" tabIndex={showStage ? 0 : -1} style={{ cursor: cssCursor || "default" }}
            className={`block h-full w-full select-none outline-none ${taken ? "touch-none" : ""}`}
            onPointerDown={handlePointerDown} onPointerUp={handlePointerUp} onPointerMove={handlePointerMove} onPointerCancel={handlePointerUp} onLostPointerCapture={handlePointerUp}
            onContextMenu={(e) => { if (taken || (!agentWorking && hasVisualBinding)) e.preventDefault(); }}
            onKeyDown={(e) => handleKeyDown(e, false)} onPaste={handlePaste} />
        </PreviewFrame>
        {stageDisconnected && (
          <div role="status" className="absolute inset-0 z-30 flex flex-col items-center justify-center gap-2 bg-[var(--bg)]/40 backdrop-blur-[1px]">
            <div className="flex items-center gap-2 rounded-full border border-[var(--border-strong)] bg-[var(--surface-elevated)] px-3 py-1.5 text-xs font-medium text-[var(--text)] shadow-lg">
              <RefreshCw size={12} className="animate-spin text-[var(--accent)]" />
              <span>{switchingProfile ? "Switching browser…" : "Reconnecting…"}</span>
              {!switchingProfile && (
                <button type="button" onClick={() => { setError(null); setReconnect((v) => v + 1); }}
                  className="ml-1 rounded-full bg-[var(--surface)] px-2 py-0.5 text-[11px] text-[var(--accent)] hover:bg-[var(--surface-hover)]">Retry</button>
              )}
            </div>
          </div>
        )}
        {isAppleScript && (
          <div className="flex h-full w-full flex-col items-center justify-center gap-3 p-4 text-center">
            {externalPreviewUrl ? (
              <img src={externalPreviewUrl} alt={`${activeProfileLabel} window snapshot`}
                className="max-h-[calc(100%-3rem)] max-w-full rounded-lg border border-[var(--border-strong)] object-contain shadow-md" />
            ) : (
              <>
                <Globe size={26} strokeWidth={1.25} className="text-[var(--text-muted)]" />
                <p className="max-w-xs text-xs text-[var(--text-muted)]">{activeProfileLabel} runs in its native macOS window. Use the toolbar button to switch windows, then click Hand Back.</p>
              </>
            )}
            <button type="button" disabled={busy} onClick={() => void command("action", { action: "reload" })} className={`${ACTION_BTN_CLS} px-3 py-1.5 text-xs`}>
              <RotateCw size={12} />Refresh snapshot
            </button>
          </div>
        )}
        {!isAppleScript && !showStage && (
          <div className="flex flex-col items-center justify-center gap-3 px-6 text-center">
            <Globe size={26} strokeWidth={1.25} className="text-[var(--text-muted)]" />
            <p className="text-xs text-[var(--text-muted)]">{state.connected === true ? "Browser ready — enter a URL or search above." : "Browser activates automatically when the agent navigates."}</p>
            {state.connected !== true && (
              <button type="button" disabled={busy} onClick={() => void command("connect")} className={`${ACTION_BTN_CLS} px-3.5 py-1.5 text-[13px]`}>
                <Play size={12} />{busy ? "Starting…" : "Launch browser"}
              </button>
            )}
          </div>
        )}
        <span role="status" className="sr-only">{taken ? "You have control" : agentWorking ? "Agent interacting" : connection}</span>
      </div>
    </section>
  );
}

function DesktopStage({ sessionId, mode }: { sessionId: string; mode: "computer" | "docker" }) {
  const liveVersion = useAppStore((s) => s.liveVersion);
  const agentActiveSurface = useAppStore((s) => s.agentActiveSurface);
  const activityLabel = useAppStore((s) => s.runsById[sessionId]?.activityLabel ?? null);
  const [state, setState] = useState<RecordValue>({});
  const [frameSrc, setFrameSrc] = useState("");
  const [frameSize, setFrameSize] = useState({ width: 0, height: 0 });
  const [frameId, setFrameId] = useState("");
  const [pointerHint, setPointerHint] = useState<RecordValue | null>(null);
  const [streamStatus, setStreamStatus] = useState<"idle" | "live" | "snapshot">("idle");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);
  const imageRef = useRef<HTMLImageElement>(null), wsRef = useRef<WebSocket | null>(null);
  const streamStatusRef = useRef<"idle" | "live" | "snapshot">("idle"), blobUrlRef = useRef(""), aliveRef = useRef(true), snapshotRequestRef = useRef(0);
  const runCommand = useLiveCommand(aliveRef, setError, setBusy);

  const provider = typeof state.provider === "string" ? state.provider : mode === "docker" ? "docker_desktop" : "local_mac";
  const linuxBackend = isLinuxProvider(provider);
  const providerMatchesMode = mode === "docker" ? linuxBackend : !linuxBackend;
  const taken = state.lockedBy === "user" || state.userControl === true || Boolean(state.interruptionReason);
  const agentAccess = (linuxBackend ? state.inputAuthorized ?? state.agentAccess : state.agentAccess) !== false;
  const connected = state.connected === true, available = state.available !== false;
  const permsObj = record(state.permissions);
  const missingMacPerms = provider === "local_mac" ? (["input_monitoring", "accessibility", "screen_recording"] as const).filter((k) => permsObj[k] === false) : [];
  const agentControlling = providerMatchesMode && connected && !taken && agentAccess && (state.lockedBy === "agent" || state.agentBound === true || agentActiveSurface === mode);
  const appTitle = typeof state.app === "string" && state.app ? state.app : null;

  const desktopCursor = useMemo<AgentCursorState | null>(() => {
    if (taken) return null;
    const raw = record(pointerHint ?? state.agentPointer);
    const vw = frameSize.width || Number(raw.width) || 1280, vh = frameSize.height || Number(raw.height) || 800;
    const events = Array.isArray(raw.events) ? raw.events : [], latest = record(events.at(-1));
    const point = record(Array.isArray(latest.points) ? latest.points.at(-1) : null), nx = Number(point.x), ny = Number(point.y);
    const vp = { active: true, viewport_w: vw, viewport_h: vh, updated_ms: Date.now() };
    if (Number.isFinite(nx) && Number.isFinite(ny)) {
      const kind = typeof latest.kind === "string" ? latest.kind : "move", seq = Number(latest.sequence) || events.length;
      return parseAgentCursor({
        ...vp, x: nx <= 1 && ny <= 1 ? nx * vw : nx, y: nx <= 1 && ny <= 1 ? ny * vh : ny,
        phase: kind === "click" ? "clicking" : kind === "scroll" ? "scrolling" : "browsing",
        click_seq: kind === "click" ? seq : 0, cursor_seq: seq, intent: kind,
        label: ({ click: "Clicking", drag: "Dragging", move: "Moving" } as Record<string, string>)[kind] ?? kind,
      });
    }
    if (typeof raw.x === "number" && typeof raw.y === "number") {
      const m = typeof raw.method === "string" ? raw.method : null;
      return parseAgentCursor({ ...vp, x: raw.x, y: raw.y, phase: "clicking", click_seq: 1, cursor_seq: 1, intent: m ?? "acting", label: m ?? "Agent" });
    }
    return null;
  }, [taken, pointerHint, state.agentPointer, frameSize.width, frameSize.height]);

  const replaceFrameBlob = useCallback((url: string) => { revokeBlobUrl(blobUrlRef.current); blobUrlRef.current = url; setFrameSrc(url); }, []);

  const fetchPreviewSnapshot = useCallback(async (providerHint?: string) => {
    const req = ++snapshotRequestRef.current;
    try {
      const res = await liveRead(`preview:${sessionId}:${providerHint ?? ""}`, () => api.getComputerPreview(sessionId, providerHint));
      if (!aliveRef.current || snapshotRequestRef.current !== req) return;
      if (res.status === "ok") {
        const result = record(res.result), img = record(result.image), data = typeof img.data === "string" ? img.data : "";
        if (data) { revokeBlobUrl(blobUrlRef.current); blobUrlRef.current = ""; setFrameSrc(`data:${typeof img.mime_type === "string" ? img.mime_type : "image/jpeg"};base64,${data}`); setStreamStatus("snapshot"); }
        if (typeof res.frame_id === "string") setFrameId(res.frame_id);
        const w = Number(result.width) || 0, h = Number(result.height) || 0;
        if (w && h) setFrameSize({ width: w, height: h });
        if (res.agent_pointer && typeof res.agent_pointer === "object") setPointerHint(record(res.agent_pointer));
        setError(null);
      } else if (res.error) {
        const msg = typeof res.error === "string" ? res.error : typeof record(res.error).message === "string" ? String(record(res.error).message) : null;
        if (msg && !/no selected window|no preview grant|select an open window|not running|workstation is off/i.test(msg)) setError(msg);
      }
    } catch { /* Optional when idle */ }
  }, [sessionId]);

  useEffect(() => { aliveRef.current = true; return () => { aliveRef.current = false; revokeBlobUrl(blobUrlRef.current); blobUrlRef.current = ""; }; }, []);

  useEffect(() => {
    let cancelled = false;
    void liveRead(`computer:${sessionId}:${liveVersion}:${refreshTick}`, () => api.getComputerState(sessionId))
      .then((nextState) => {
        if (cancelled) return;
        setState(nextState);
        const curP = typeof nextState.provider === "string" ? nextState.provider : "";
        const matches = mode === "docker" ? isLinuxProvider(curP) : !isLinuxProvider(curP);
        if (matches && (nextState.connected === true || nextState.previewAvailable === true)
          && (mode === "docker" || isLinuxProvider(curP) || (streamStatusRef.current !== "live" && (nextState.app || nextState.agentBound)))) {
          void fetchPreviewSnapshot(isLinuxProvider(curP) ? curP : undefined);
        }
      })
      .catch((r: unknown) => { if (!cancelled && !(r instanceof Error && r.name === "AbortError")) setError(message(r)); });
    return () => { cancelled = true; };
  }, [sessionId, mode, liveVersion, refreshTick, fetchPreviewSnapshot]);

  useEffect(() => {
    if (mode !== "computer" || linuxBackend || !available) return;
    return reconnectingSocket(`/api/sessions/${encodeURIComponent(sessionId)}/computer/ws?codec=jpeg&fps=15`, wsRef, {
      message: (e) => {
        if (e.data instanceof ArrayBuffer) {
          const decoded = decodeComputerWsJpeg(e.data);
          if (decoded) {
            snapshotRequestRef.current += 1;
            replaceFrameBlob(URL.createObjectURL(decoded.blob));
            if (decoded.width && decoded.height) setFrameSize({ width: decoded.width, height: decoded.height });
            streamStatusRef.current = "live"; setStreamStatus("live");
          }
          return;
        }
        if (typeof e.data !== "string") return;
        try {
          const msg = record(JSON.parse(e.data));
          if (msg.type === "status" && msg.state) setState(record(msg.state));
          else if (msg.type === "frame_id" && typeof msg.frame_id === "string") setFrameId(msg.frame_id);
          else if (msg.type === "fallback") { streamStatusRef.current = "idle"; void fetchPreviewSnapshot(); }
        } catch { /* ignore */ }
      },
      close: () => { streamStatusRef.current = "idle"; },
      error: () => { streamStatusRef.current = "idle"; void fetchPreviewSnapshot(); },
    });
  }, [sessionId, mode, linuxBackend, available, refreshTick, replaceFrameBlob, fetchPreviewSnapshot]);

  const selectProvider = (target: "local_mac" | "docker_desktop") => runCommand(async () => {
    const serverP = typeof state.provider === "string" ? state.provider : undefined;
    const next = target === "docker_desktop" && linuxBackend ? await api.computerOp(sessionId, "refresh", {}, serverP) : await api.computerOp(sessionId, "provider", { provider: target });
    if (!aliveRef.current) return;
    setState(next); setFrameSrc(""); setFrameId(""); setRefreshTick((t) => t + 1);
    if (target === "docker_desktop") void fetchPreviewSnapshot(typeof next.provider === "string" ? next.provider : serverP);
  });

  const toggleLease = () => runCommand(async () => {
    const action = taken ? "return" : "take";
    const next = await api.computerOp(sessionId, "lease", { action }, linuxBackend ? provider : undefined);
    if (!aliveRef.current) return;
    setState(next);
    if (action === "return") clearSessionHandoff(sessionId, "computerHandoff");
    if (linuxBackend) void fetchPreviewSnapshot(provider);
  });

  const toggleAgentAccess = () => linuxBackend ? runCommand(async () => {
    const next = await api.computerOp(sessionId, "access", { allow: !agentAccess }, provider);
    if (aliveRef.current) setState(next);
  }) : undefined;

  async function sendManualAction(payload: RecordValue) {
    if (!taken) return;
    let activeFrameId = frameId;
    if (!activeFrameId) { await fetchPreviewSnapshot(linuxBackend ? provider : undefined); activeFrameId = frameId; }
    await runCommand(async () => {
      await api.computerOp(sessionId, "action", { ...(activeFrameId ? { frame_id: activeFrameId } : {}), ...(!linuxBackend ? { request_id: makeClientRequestId("man") } : {}), ...payload }, linuxBackend ? provider : undefined);
      if (aliveRef.current) void fetchPreviewSnapshot(linuxBackend ? provider : undefined);
    }, false);
  }

  const desktopCoords = (e: { clientX: number; clientY: number }) => imageRef.current
    ? framePoint(e, imageRef.current, frameSize.width || imageRef.current.naturalWidth, frameSize.height || imageRef.current.naturalHeight) : null;
  const focusActualScreen = () => linuxBackend ? undefined : runCommand(async () => { await api.computerOp(sessionId, "focus", {}); }, false);

  function dispatchDesktopClick(e: MouseEvent<HTMLImageElement>, button: string) {
    const coords = desktopCoords(e);
    if (!coords) return;
    e.currentTarget.focus();
    void sendManualAction({ action: "click", x: coords.x, y: coords.y, button });
  }
  function handleViewportClick(e: MouseEvent<HTMLImageElement>) {
    if (!taken) { if (!linuxBackend) void focusActualScreen(); return; }
    dispatchDesktopClick(e, e.button === 1 ? "middle" : "left");
  }
  function handleViewportContextMenu(e: MouseEvent<HTMLImageElement>) {
    if (!taken) return;
    e.preventDefault();
    dispatchDesktopClick(e, "right");
  }
  function handleViewportWheel(e: WheelEvent<HTMLImageElement>) {
    if (!taken) return;
    const direction = Math.abs(e.deltaY) >= Math.abs(e.deltaX) ? (e.deltaY > 0 ? "down" : "up") : (e.deltaX > 0 ? "right" : "left");
    void sendManualAction({ action: "scroll", direction, amount: 3 });
  }
  function handleViewportKey(e: KeyboardEvent<HTMLImageElement>) {
    if (!acceptsKey(e, taken, true)) return;
    const input = keyInput(e);
    void sendManualAction({ action: input.text !== undefined ? "type" : "key", ...input });
  }

  const statusLabel = taken ? "You have control" : !agentAccess ? "Agent paused" : agentControlling ? "Agent controlling"
    : !providerMatchesMode ? (mode === "docker" ? "Linux desktop off" : "Local desktop standby")
    : connected ? (streamStatus === "live" ? "Live" : "Connected") : available ? "Ready" : "Unavailable";

  return (
    <section className="flex h-full min-h-0 flex-col bg-[var(--bg)]" aria-label={`${mode === "docker" ? "Linux desktop" : "Computer"} live view`}>
      <div className="flex h-9 shrink-0 items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-3">
        <div className="flex min-w-0 items-center gap-2">
          <span role="status" className={`inline-flex items-center gap-1.5 text-[13px] font-medium ${taken ? "text-[var(--warning)]" : !agentAccess ? "text-[var(--danger)]" : agentControlling ? "text-[var(--accent)]" : "text-[var(--text-secondary)]"}`}>
            <span aria-hidden="true" className={`h-1.5 w-1.5 rounded-full ${taken ? "bg-[var(--warning)]" : !agentAccess ? "bg-[var(--danger)]" : agentControlling ? "animate-pulse bg-[var(--accent)]" : connected && providerMatchesMode ? "bg-[var(--success)]" : "bg-[var(--text-muted)]"}`} />
            {statusLabel}
          </span>
          {appTitle && <span className="truncate text-xs text-[var(--text-muted)]" title={appTitle}>· {appTitle}</span>}
        </div>
        <div className="flex items-center gap-0.5">
          {linuxBackend && taken && <IconButton disabled={busy} onClick={() => void sendManualAction({ action: "terminal" })} label="Open terminal" title="Open terminal"><Terminal size={13} /></IconButton>}
          {linuxBackend && <IconButton disabled={busy} onClick={() => void toggleAgentAccess()} label={agentAccess ? "Pause agent" : "Allow agent"} title={agentAccess ? "Pause agent desktop access" : "Allow agent desktop access"}>{agentAccess ? <Pause size={13} /> : <Play size={13} />}</IconButton>}
          <IconButton disabled={busy} label="Refresh desktop view" title="Refresh" onClick={() => { setError(null); setRefreshTick((t) => t + 1); if (providerMatchesMode) void fetchPreviewSnapshot(linuxBackend ? provider : undefined); }}><RefreshCw size={12} /></IconButton>
          {!linuxBackend && frameSrc && <IconButton disabled={busy} label="Open on screen" title="Jump to actual app window on screen" onClick={() => void focusActualScreen()}><ExternalLink size={12} /></IconButton>}
          {mode === "docker" && (
            <Popover.Root>
              <Popover.Trigger asChild><button type="button" aria-label="Computer options" className={iconBtn}><MoreHorizontal size={13} /></button></Popover.Trigger>
              <Popover.Portal>
                <Popover.Content align="end" sideOffset={6} className="z-50 rounded-xl border border-[var(--border)] bg-[var(--surface-elevated)] p-1 shadow-xl">
                  <button type="button" disabled={busy} onClick={() => void runCommand(async () => { await api.machineCommand(sessionId, "/machine stop"); if (aliveRef.current) setRefreshTick((t) => t + 1); })}
                    className="rounded-md px-2 py-1.5 text-[13px] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]">Stop workstation</button>
                </Popover.Content>
              </Popover.Portal>
            </Popover.Root>
          )}
        </div>
      </div>

      <LiveError error={error} onDismiss={() => setError(null)} />

      <div className={`relative flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-[var(--bg)] ${agentControlling ? "ring-1 ring-inset ring-[var(--accent)]/60" : ""}`}>
        {providerMatchesMode && frameSrc ? (
          <div className="flex h-full w-full items-center justify-center overflow-auto">
            <PreviewFrame className="relative inline-flex max-h-full max-w-full" cursor={desktopCursor} taken={taken} width={frameSize.width || 1280} height={frameSize.height || 800}>
              <img ref={imageRef} src={frameSrc} alt={mode === "docker" ? "Live Linux desktop viewport" : "Live computer viewport"}
                title={taken ? "Click to interact" : !linuxBackend ? "Click to open actual window on screen" : undefined} draggable={false} tabIndex={taken ? 0 : -1}
                className={`block max-h-full max-w-full select-none object-contain outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] ${taken ? "cursor-crosshair" : !linuxBackend ? "cursor-pointer" : ""}`}
                onClick={handleViewportClick} onContextMenu={handleViewportContextMenu} onWheel={handleViewportWheel} onKeyDown={handleViewportKey}
                onPaste={(e) => { if (!taken) return; const t = e.clipboardData.getData("text"); if (t) { e.preventDefault(); void sendManualAction({ action: "type", text: t }); } }} />
              <DesktopOverlayStage sessionId={sessionId} />
            </PreviewFrame>
          </div>
        ) : (
          <div className="flex flex-col items-center justify-center gap-3 px-6 text-center">
            <Monitor size={26} strokeWidth={1.25} className="text-[var(--text-muted)]" />
            <div className="space-y-1">
              <p className="text-xs font-medium text-[var(--text-secondary)]">{mode === "docker" ? "Computer (Linux)" : "Computer"}</p>
              <p className="max-w-xs text-[13px] leading-relaxed text-[var(--text-muted)]">{mode === "docker" ? "Activates automatically when the agent uses the Linux desktop." : "Activates automatically when the agent controls your desktop."}</p>
            </div>
            {missingMacPerms.length > 0 && (
              <div className="flex flex-wrap justify-center gap-1.5">
                {missingMacPerms.map((kind) => (
                  <button key={kind} type="button" disabled={busy}
                    onClick={() => void runCommand(async () => { const next = await api.computerOp(sessionId, "permission", { kind, open_settings: true }); if (aliveRef.current) setState((p) => ({ ...p, permissions: next })); })}
                    className="rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-2.5 py-1 text-[12px] font-medium text-[var(--text)] transition hover:bg-[var(--surface-hover)] disabled:opacity-40">
                    Allow {kind === "input_monitoring" ? "Input Monitoring" : kind === "accessibility" ? "Accessibility" : "Screen Recording"}
                  </button>
                ))}
              </div>
            )}
            {(!providerMatchesMode || mode === "docker") && (
              <button type="button" disabled={busy} onClick={() => void selectProvider(mode === "docker" ? "docker_desktop" : "local_mac")}
                className="inline-flex items-center gap-1.5 rounded-md bg-[var(--surface)] px-3.5 py-1.5 text-[13px] font-medium text-[var(--text)] ring-1 ring-[var(--border-strong)] transition hover:bg-[var(--surface-hover)] disabled:opacity-40">
                <Play size={12} />{busy ? "Starting…" : mode === "docker" ? "Start Linux Desktop" : "Switch to Computer"}
              </button>
            )}
          </div>
        )}
        {agentControlling && (
          <div role="status" className="pointer-events-none absolute top-3 left-1/2 z-10 flex -translate-x-1/2 items-center gap-2 rounded-full bg-[var(--text)] px-3 py-1 text-xs font-medium text-[var(--bg)] shadow-lg">
            <span aria-hidden="true" className="h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--accent)]" />
            <span className="max-w-52 truncate">{dedupeActivityLabel(activityLabel) || (mode === "docker" ? "Agent controlling Linux desktop…" : "Agent controlling desktop…")}</span>
          </div>
        )}
        {providerMatchesMode && (
          <button type="button" disabled={busy || !available} onClick={() => void toggleLease()}
            className={`absolute bottom-3 left-3 z-10 inline-flex items-center gap-1.5 rounded-md bg-[var(--surface-elevated)] px-3 py-1.5 text-[13px] disabled:opacity-40 ${taken ? "text-[var(--accent)]" : "text-[var(--text)]"}`}>
            <Hand size={13} />{taken ? "Hand Back" : "Take Over"}
          </button>
        )}
      </div>
    </section>
  );
}
